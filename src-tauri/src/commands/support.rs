//! Get help: this computer shared over Boundary, from inside OraxDesk.
//!
//! Everything OraxDesk Support does for the person being helped is here too,
//! so someone who already has OraxDesk needs nothing else: a code or an
//! invitation, approving the helper, control and their tools as separate
//! choices, what the tools did, pairing, and unattended access with its
//! helpers, password and start at sign in.
//!
//! Both apps keep their files in the same Boundary data folder. A computer
//! with both has one ID, one list of paired helpers and one connection mode,
//! and a lock lets only one of them answer unattended connections at a time.
//!
//! The model is polled, the way the Support app's window polls it: a task
//! drains the session, the listener and the code service every 150 ms, and
//! the main window is sent a fresh [`View`] whenever it changed. Every
//! command polls and sends straight after it acts, so nothing waits a tick.

use boundary_provision::{autostart, network::Profile};
use boundary_session::{
    unattended::{self, Access, Listener, Notice, SecretKey, MIN_PASSWORD},
    Approval, Event, Grants, Session,
};
use parking_lot::Mutex;
use serde::Serialize;
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

/// The event the main window listens on for a new [`View`].
pub const SUPPORT_EVENT: &str = "support://state";
/// How many lines of what a helper's tools did are kept on screen.
const ACTIVITY_LINES: usize = 8;
/// OraxDesk's own sign in entry, separate from OraxDesk Support's.
const AUTOSTART: autostart::Entry = autostart::Entry {
    name: "OraxDesk",
    label: "com.deskvncviewer.desktop.background",
    file: "deskvnc",
};

pub(crate) fn owns_autostart(app: &AppHandle) -> bool {
    app.config().identifier == "com.deskvncviewer.desktop"
}

pub(crate) fn migrate_autostart() {
    let _ = autostart::migrate(AUTOSTART, "DeskVNC");
}
#[cfg(all(windows, not(debug_assertions)))]
pub(crate) fn initialize_windows_autostart(store: &vnc_store::Store) {
    const INITIALIZED: &str = "windows_autostart_initialized";
    let result = (|| -> anyhow::Result<()> {
        if store.get_setting(INITIALIZED)?.is_none() {
            if !autostart::enabled(AUTOSTART) {
                autostart::set(AUTOSTART, true)?;
            }
            store.set_setting(INITIALIZED, "true")?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        tracing::warn!(%error, "could not initialize Windows startup");
    }
}
/// How often a switched on but stopped listener tries again, for when
/// OraxDesk Support held the lock and has since quit.
const RETRY: Duration = Duration::from_secs(15);

pub struct Support {
    model: Mutex<Model>,
    /// The last view sent, so an unchanged one is not sent again.
    sent: Mutex<serde_json::Value>,
}

struct Pending {
    name: String,
    peer: String,
    tools: bool,
    separate_grants: bool,
    answer: oneshot::Sender<Approval>,
}

/// A helper connected with nobody's approval, held so the person at the
/// computer can see it and end it.
struct Active {
    /// Stays the same for the whole session, so a click lands on the helper
    /// it was meant for even if another one left in the meantime.
    id: u64,
    name: String,
    peer: String,
    control: bool,
    tools: bool,
    activity: Vec<String>,
    clipboard_too_long: bool,
    session: Session,
}

/// A helper that is not paired, and has no password, asking to come in by
/// this computer's ID. Nobody answering within a minute turns them away.
struct Ask {
    name: String,
    peer: String,
    tools: bool,
    separate_grants: bool,
    answer: oneshot::Sender<unattended::Asked>,
}

struct Codes {
    lease: Option<boundary_codes::Lease>,
    pending: Option<(
        JoinHandle<()>,
        oneshot::Receiver<anyhow::Result<boundary_codes::Lease>>,
    )>,
    message: String,
}
impl Codes {
    fn clear(&mut self) {
        if let Some((task, _)) = self.pending.take() {
            task.abort();
        }
        self.lease = None;
        self.message.clear();
    }
}

struct Model {
    displays: Vec<boundary_platform::Display>,
    display: Option<u32>,
    screen_permission: bool,
    input_permission: bool,
    permission_check: Instant,
    network: Profile,
    network_error: Option<String>,
    code_service: String,
    codes: Codes,
    session: Option<Session>,
    connected: bool,
    control: bool,
    tools_offered: bool,
    tools: bool,
    activity: Vec<String>,
    received_files: Vec<PathBuf>,
    clipboard_too_long: bool,
    invitation: String,
    status: String,
    error: bool,
    pending: Option<Pending>,
    approved_name: String,
    separate_grants: bool,
    helper: Option<(String, String)>,
    // Unattended access.
    access_path: PathBuf,
    machine: String,
    key: Option<SecretKey>,
    access: Access,
    listener: Option<Listener>,
    claim: Option<std::fs::File>,
    /// The address directory's settings, resolved once and held.
    ///
    /// They are read from the OS keychain, and a keychain read can take
    /// seconds on Linux, so they are resolved OFF the model lock before the
    /// listener starts and then simply read from here. A field that is
    /// resolved while the lock is held is a field that can freeze the whole
    /// support panel.
    directory: Option<boundary_session::DirectoryOptions>,
    /// Every helper in unattended right now; up to the listener's limit.
    active: Vec<Active>,
    next_active: u64,
    ask: Option<Ask>,
    reachable: bool,
    message: String,
    message_error: bool,
    failure_reason: Option<UnattendedFailure>,
    autostart: bool,
    autostart_available: bool,
    last_start: Option<Instant>,
}

/// What the window shows. Rebuilt from the model on every poll.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    displays: Vec<DisplayView>,
    display: Option<u32>,
    screen_permission: bool,
    input_permission: bool,
    status: String,
    error: bool,
    /// A session of ours is running: creating, waiting or connected.
    sharing: bool,
    connected: bool,
    invitation: Option<String>,
    code: Option<String>,
    code_busy: bool,
    codes_available: bool,
    code_message: String,
    code_service: String,
    pending: Option<PendingView>,
    helper: Option<HelperView>,
    control: bool,
    tools_offered: bool,
    tools: bool,
    grants: Grants,
    audio_available: bool,
    separate_grants: bool,
    activity: Vec<String>,
    received_files: usize,
    clipboard_too_long: bool,
    route: Option<String>,
    warning: Option<String>,
    network: Profile,
    network_label: String,
    network_error: Option<String>,
    unattended: UnattendedView,
}
#[derive(Serialize)]
struct DisplayView {
    id: u32,
    name: String,
}
#[derive(Serialize)]
struct PendingView {
    name: String,
    peer: String,
    tools: bool,
    #[serde(rename = "separateGrants")]
    separate_grants: bool,
}
#[derive(Serialize)]
struct HelperView {
    name: String,
    peer: String,
    paired: bool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UnattendedView {
    enabled: bool,
    receive_requests: bool,
    reachable: bool,
    machine_id: String,
    autostart: bool,
    autostart_available: bool,
    helpers: Vec<unattended::Helper>,
    has_password: bool,
    password_full_access: bool,
    min_password: usize,
    message: String,
    error: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure_reason: Option<UnattendedFailure>,
    active: Vec<ActiveView>,
    ask: Option<PendingView>,
}
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "kebab-case")]
enum UnattendedFailure {
    ReceiverBusy,
    NoDisplay,
}
#[derive(Serialize)]
struct ActiveView {
    id: u64,
    name: String,
    control: bool,
    tools: bool,
    grants: Grants,
    activity: Vec<String>,
    #[serde(rename = "clipboardTooLong")]
    clipboard_too_long: bool,
}

fn keep(activity: &mut Vec<String>, line: String) {
    activity.push(line);
    let excess = activity.len().saturating_sub(ACTIVITY_LINES);
    activity.drain(..excess);
}

impl Model {
    fn new(autostart_available: bool) -> Self {
        let (displays, status, error) = match boundary_platform::displays() {
            Ok(displays) => (displays, "Ready".to_string(), false),
            Err(error) => (vec![], format!("Could not list displays: {error:#}"), true),
        };
        let (network, network_error) = match boundary_provision::network::load() {
            Ok(profile) => (profile, None),
            Err(error) => (Profile::default(), Some(error.to_string())),
        };
        let mut model = Self {
            display: displays.first().map(|d| d.id),
            displays,
            directory: None,
            screen_permission: boundary_platform::screen_permission(),
            input_permission: boundary_platform::input_permission(),
            permission_check: Instant::now(),
            network,
            network_error,
            code_service: String::new(),
            codes: Codes {
                lease: None,
                pending: None,
                message: String::new(),
            },
            session: None,
            connected: false,
            control: false,
            tools_offered: false,
            tools: false,
            activity: Vec::new(),
            received_files: Vec::new(),
            clipboard_too_long: false,
            invitation: String::new(),
            status,
            error,
            pending: None,
            approved_name: String::new(),
            separate_grants: false,
            helper: None,
            access_path: PathBuf::new(),
            machine: String::new(),
            key: None,
            access: Access::default(),
            listener: None,
            claim: None,
            active: Vec::new(),
            next_active: 0,
            ask: None,
            reachable: false,
            message: String::new(),
            message_error: false,
            failure_reason: None,
            autostart: autostart_available && autostart::enabled(AUTOSTART),
            autostart_available,
            last_start: None,
        };
        match load_unattended() {
            Ok((path, key, access)) => {
                model.machine = unattended::machine_id(&key);
                model.access_path = path;
                model.key = Some(key);
                model.access = access;
            }
            Err(error) => model.fail(format!("{error:#}")),
        }
        model
    }

    fn fail(&mut self, message: String) {
        self.message = message;
        self.message_error = true;
        self.failure_reason = None;
    }
    fn say(&mut self, message: impl Into<String>) {
        self.message = message.into();
        self.message_error = false;
        self.failure_reason = None;
    }

    // ---- attended ----

    /// Whether a code service can be used at all: the shared one, or the
    /// private one the person set. Private infrastructure never falls back
    /// to the shared service.
    fn codes_available(&self) -> bool {
        if self.code_service.trim().is_empty() {
            matches!(self.network, Profile::Automatic)
                && !boundary_codes::default_service().is_empty()
        } else {
            true
        }
    }
    fn publish_code(&mut self, ticket: String) {
        let client = match boundary_codes::Client::new(&self.code_service) {
            Ok(client) => client,
            Err(error) => {
                self.codes.message = error.to_string();
                return;
            }
        };
        let (send, reply) = oneshot::channel();
        self.codes.message.clear();
        // A registration that is still in flight is abandoned, not
        // cancelled: its handle was about to be dropped, and dropping a
        // `JoinHandle` detaches the task rather than stopping it, so the
        // abandoned request kept running and registered a code nobody was
        // waiting for. It is aborted before the new one starts.
        //
        // UNLESS it has already finished. A finished task's answer is sitting
        // in the reply channel with nobody to read it, and aborting it threw
        // the answer away: the code existed at the service and the person was
        // told nothing. So a completed registration is drained and its lease
        // is kept, and only a registration that is genuinely still running is
        // aborted.
        if let Some((previous, mut reply)) = self.codes.pending.take() {
            if previous.is_finished() {
                if let Ok(result) = reply.try_recv() {
                    match result {
                        Ok(lease) => self.codes.lease = Some(lease),
                        Err(error) => self.codes.message = error.to_string(),
                    }
                }
            } else {
                previous.abort();
            }
        }
        let task = tokio::spawn(async move {
            let _ = send.send(client.register(ticket).await);
        });
        self.codes.pending = Some((task, reply));
    }
    fn share(&mut self) -> Result<(), String> {
        if self.session.is_some() {
            return Err("This computer is already being shared".into());
        }
        if let Some(error) = &self.network_error {
            return Err(error.clone());
        }
        if !self.screen_permission {
            return Err("Screen Recording permission is needed to share".into());
        }
        let id = self
            .display
            .filter(|id| self.displays.iter().any(|d| d.id == *id))
            .ok_or("No display found to share")?;
        self.error = false;
        self.status = "Creating your code".into();
        self.session = Some(boundary_session::host(self.network.options(), move || {
            boundary_platform::open(id)
        }));
        Ok(())
    }
    fn stop(&mut self) {
        self.codes.clear();
        if let Some(session) = self.session.take() {
            session.stop();
        }
        self.pending = None;
        self.connected = false;
        self.control = false;
        self.tools_offered = false;
        self.tools = false;
        self.activity.clear();
        self.clipboard_too_long = false;
        self.invitation.clear();
        self.helper = None;
        self.status = "Session ended".into();
        self.error = false;
    }
    fn answer(&mut self, decision: Approval, grants: Grants) -> Result<(), String> {
        let pending = self
            .pending
            .take()
            .ok_or("Nobody is waiting for an answer")?;
        let offered = pending.tools && !matches!(decision, Approval::Deny);
        let grants = if offered { grants } else { Grants::default() };
        // The grant only exists if there is a session to grant it to, and
        // only if the answer was actually delivered. The host worker denies
        // the helper the moment the answer channel is dropped without a
        // value, so a helper that was turned away must not keep showing as
        // "tools allowed".
        let delivered = match &self.session {
            Some(session) => {
                session.set_grants(grants);
                pending.answer.send(decision).is_ok()
            }
            None => false,
        };
        if delivered {
            // The tools are only OFFERED if the helper was not turned away.
            //
            // A helper that was DENIED must not keep a live toggle that says
            // "this helper may run commands", because flipping it would set
            // the grant on a session the person refused. The worker's own
            // tools flag is reset at the start of the next approval, so the
            // refusal is not exploitable today; the panel showing a control
            // that means nothing is still wrong, and the control is what a
            // person reads to decide whether the helper is trusted.
            self.tools_offered = offered;
            self.separate_grants = pending.separate_grants;
            self.tools = grants.tools;
            self.approved_name = pending.name;
        } else {
            self.tools_offered = false;
            self.tools = false;
        }
        Ok(())
    }
    fn pair(&mut self) -> Result<(), String> {
        let (name, peer) = self.helper.clone().ok_or("No helper is connected")?;
        if self.session.is_none() {
            return Err("No helper is connected".into());
        }
        // Persist the trust BEFORE telling the helper. The previous order told
        // them first and then saved, so a failed save left the two sides
        // disagreeing: they believed they were paired, while a restored
        // access list did not. Now a failed save means nobody was told.
        self.access
            .trust(&peer, &name, self.control)
            .map_err(|e| format!("{e:#}"))?;
        // What they may do later starts as what they may do now.
        if let Some(helper) = self
            .access
            .helpers
            .iter_mut()
            .find(|helper| helper.id == peer)
        {
            helper.set_grants(
                self.session
                    .as_ref()
                    .map(|s| s.grants())
                    .unwrap_or_default(),
            );
        }
        self.access.enabled = true;
        self.save()?;

        // Offer last. If the offer fails, roll the durable trust back so the
        // listener never admits a helper who was told the pairing failed.
        if let Err(e) = self
            .session
            .as_ref()
            .ok_or("No helper is connected")?
            .offer_pairing(
                self.machine.clone(),
                boundary_provision::platform::computer_name(),
            )
            .map_err(|e| format!("{e:#}"))
        {
            self.access.helpers.retain(|h| h.id != peer);
            self.access.enabled = !self.access.helpers.is_empty();
            let _ = self.save();
            return Err(e);
        }
        self.start_listener();
        self.say(format!(
            "{name} can now connect to this computer any time. Remove them under Unattended access to stop it"
        ));
        Ok(())
    }

    // ---- unattended ----

    fn save(&mut self) -> Result<(), String> {
        if let Err(error) = self.access.save(&self.access_path) {
            let message = format!("{error:#}");
            self.fail(message.clone());
            // The in-memory access now says something the file does not, and
            // the interface is built from the in-memory copy. Put the file's
            // version back, so what the person is shown is what is stored:
            // otherwise a helper they removed still shows as paired, and the
            // NEXT successful save writes the in-memory copy and makes the
            // removal real only after the fact.
            if let Ok(stored) = Access::load(&self.access_path) {
                self.access = stored;
            }
            return Err(message);
        }
        Ok(())
    }
    fn start_listener(&mut self) {
        let Some(key) = self.key.clone() else { return };
        if self.listener.is_some() {
            return;
        }
        self.last_start = Some(Instant::now());
        // The primary display: nobody is there to pick another.
        if self.displays.is_empty() {
            self.displays = boundary_platform::displays().unwrap_or_default();
            self.display = self.displays.first().map(|d| d.id);
        }
        let Some(display) = self.displays.first().map(|d| d.id) else {
            self.fail("No display found to share unattended".into());
            self.failure_reason = Some(UnattendedFailure::NoDisplay);
            return;
        };
        match boundary_provision::platform::claim_unattended() {
            Ok(Some(claim)) => self.claim = Some(claim),
            Ok(None) => {
                self.fail("OraxDesk Support on this computer is already answering unattended connections. OraxDesk takes over when it quits".into());
                self.failure_reason = Some(UnattendedFailure::ReceiverBusy);
                return;
            }
            Err(error) => {
                self.fail(format!("{error:#}"));
                return;
            }
        }
        // The address directory, when a registry is configured: the machine
        // publishes its address there as well as to iroh's public directory,
        // so a deployment does not depend on somebody else's directory to
        // find its own machines.
        //
        // The settings were resolved OFF the lock when they were read, and
        // they are only READ here. Resolving them under the lock would mean
        // an OS keychain round trip on the poll task's runtime worker, with
        // the whole support panel waiting for it.
        let options = match self.directory.clone() {
            Some(directory) => boundary_session::HostOptions {
                relay: true,
                relay_url: None,
                bind_ip: None,
                directory: Some(directory),
            },
            None => boundary_session::HostOptions::default(),
        };
        self.listener = Some(unattended::listen_with_requests(
            options,
            key,
            self.access_path.clone(),
            move || boundary_platform::open(display),
        ));
        self.say("Starting the connection receiver");
    }
    fn halt(&mut self) {
        self.listener = None;
        self.claim = None;
        self.active.clear();
        // Dropping the answer turns the helper away.
        self.ask = None;
        self.reachable = false;
    }
    fn set_unattended(&mut self, enabled: bool) -> Result<(), String> {
        self.access.enabled = enabled;
        self.save()?;
        if enabled {
            self.start_listener();
        } else {
            self.halt();
            if self.access.receives_requests() {
                self.start_listener();
            } else {
                self.say("Unattended access and connection requests are off");
            }
        }
        Ok(())
    }

    // ---- polling ----

    /// Drain everything. `true` when the window should come forward: a
    /// helper is asking to be let in, or came in unattended.
    fn poll(&mut self) -> bool {
        let mut raise = false;
        if self.permission_check.elapsed() > Duration::from_secs(1) {
            self.screen_permission = boundary_platform::screen_permission();
            self.input_permission = boundary_platform::input_permission();
            self.permission_check = Instant::now();
        }
        if let Some((_, reply)) = self.codes.pending.as_mut() {
            match reply.try_recv() {
                Ok(result) => {
                    self.codes.pending = None;
                    match result {
                        Ok(lease) => self.codes.lease = Some(lease),
                        Err(error) => self.codes.message = error.to_string(),
                    }
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    self.codes.pending = None;
                    self.codes.message = "Code request stopped".into();
                }
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
        }
        let mut finished = None;
        let mut invitation = None;
        let mut received = Vec::new();
        if let Some(session) = self.session.as_mut() {
            while let Ok(event) = session.events.try_recv() {
                match event {
                    Event::Status(status) => {
                        self.status = status;
                        self.error = false;
                    }
                    Event::Invitation(ticket) => invitation = Some(ticket),
                    Event::Approval {
                        name,
                        peer,
                        tools,
                        separate_grants,
                        answer,
                    } => {
                        self.pending = Some(Pending {
                            name,
                            peer,
                            tools,
                            separate_grants,
                            answer,
                        });
                        raise = true;
                    }
                    Event::Connected { peer, control, .. } => {
                        self.codes.clear();
                        self.pending = None;
                        self.connected = true;
                        self.control = control;
                        self.invitation.clear();
                        self.status = format!("Connected to {}", &peer[..16.min(peer.len())]);
                        self.helper = Some((self.approved_name.clone(), peer));
                    }
                    Event::Control(control) => self.control = control,
                    // On the helper's side only.
                    Event::Tools(_) | Event::Clipboard(_) | Event::Paired { .. } => {}
                    Event::Activity(line) => keep(&mut self.activity, line),
                    Event::ReceivedFile(path) => received.push(path),
                    Event::ClipboardTooLong(value) => self.clipboard_too_long = value,
                    Event::Finished(result) => finished = Some(result),
                }
            }
        }
        for path in received {
            self.keep_received_file(path);
        }
        if let Some(ticket) = invitation {
            // With a code service the invitation becomes a short code on its
            // own, so the code is simply there.
            let codes = self.codes_available();
            if codes {
                self.publish_code(ticket.clone());
            }
            self.invitation = ticket;
            self.status = if codes {
                "Waiting for your helper. The code expires in 10 minutes".into()
            } else {
                "Waiting for your helper. The invitation expires in 10 minutes".into()
            };
        }
        if self.pending.as_ref().is_some_and(|p| p.answer.is_closed()) {
            self.pending = None;
        }
        if let Some(result) = finished {
            self.stop();
            if let Err(error) = result {
                self.status = format!("{error:#}");
                self.error = true;
            }
        }
        raise |= self.poll_unattended();
        raise
    }

    fn poll_unattended(&mut self) -> bool {
        let mut arrived = false;
        let mut finished = None;
        if let Some(listener) = self.listener.as_mut() {
            while let Ok(notice) = listener.notices.try_recv() {
                match notice {
                    Notice::Ready { .. } => {
                        self.reachable = true;
                        self.message = if self.access.enabled {
                            "Unattended access is on. Paired helpers can connect any time".into()
                        } else {
                            "Ready to receive connection requests".into()
                        };
                        self.message_error = false;
                        self.failure_reason = None;
                    }
                    Notice::Status(status) => {
                        self.message = status;
                        self.message_error = false;
                        self.failure_reason = None;
                    }
                    Notice::Connected {
                        name,
                        peer,
                        control,
                        session,
                        ..
                    } => {
                        // A helper the person just chose to pair was saved
                        // before it was let in; show the list as it now is.
                        if let Ok(access) = Access::load(&self.access_path) {
                            self.access = access;
                        }
                        self.next_active += 1;
                        self.active.push(Active {
                            id: self.next_active,
                            name,
                            peer,
                            control,
                            tools: session.tools_allowed(),
                            activity: Vec::new(),
                            clipboard_too_long: false,
                            session,
                        });
                        arrived = true;
                    }
                    Notice::Ask {
                        name,
                        peer,
                        tools,
                        separate_grants,
                        answer,
                    } => {
                        if !self.access.receives_requests() {
                            continue;
                        }
                        self.ask = Some(Ask {
                            name,
                            peer,
                            tools,
                            separate_grants,
                            answer,
                        });
                        arrived = true;
                    }
                    Notice::Refused { name, reason, .. } => {
                        self.message = format!("Turned away {name}: {reason}");
                        self.message_error = false;
                        self.failure_reason = None;
                    }
                    Notice::Finished(result) => finished = Some(result),
                }
            }
        }
        if self.ask.as_ref().is_some_and(|ask| ask.answer.is_closed()) {
            // The helper gave up, or nobody answered in time.
            self.ask = None;
        }
        let mut received = Vec::new();
        self.active.retain_mut(|active| loop {
            match active.session.events.try_recv() {
                Ok(Event::Control(control)) => active.control = control,
                Ok(Event::Activity(line)) => keep(&mut active.activity, line),
                Ok(Event::ReceivedFile(path)) => received.push(path),
                Ok(Event::ClipboardTooLong(value)) => active.clipboard_too_long = value,
                Ok(Event::Finished(_)) | Err(mpsc::error::TryRecvError::Disconnected) => {
                    break false;
                }
                Ok(_) => {}
                Err(mpsc::error::TryRecvError::Empty) => break true,
            }
        });
        for path in received {
            self.keep_received_file(path);
        }
        if let Some(result) = finished {
            self.halt();
            if let Err(error) = result {
                self.fail(format!("Unattended access stopped: {error:#}"));
            }
        }
        if (self.access.enabled || self.access.receives_requests())
            && self.listener.is_none()
            && self.last_start.is_none_or(|t| t.elapsed() > RETRY)
        {
            self.start_listener();
        }
        arrived
    }

    fn keep_received_file(&mut self, path: String) {
        let path = PathBuf::from(path);
        if path.is_absolute() && !self.received_files.contains(&path) {
            if self.received_files.len() == 32 {
                self.received_files.remove(0);
            }
            self.received_files.push(path);
        }
    }

    fn view(&self) -> View {
        let connectivity = self
            .session
            .as_ref()
            .map(|s| s.connectivity.borrow().clone())
            .unwrap_or_default();
        let route = connectivity.route.filter(|_| self.connected).map(|route| {
            let label = match route {
                boundary_session::Route::Direct => "Direct connection",
                boundary_session::Route::Relay => "Relayed connection",
                boundary_session::Route::Unknown => "Checking connection path",
            };
            match connectivity.rtt {
                Some(rtt) => format!("{label}, round trip {} ms", rtt.as_millis()),
                None => label.to_string(),
            }
        });
        View {
            displays: self
                .displays
                .iter()
                .map(|d| DisplayView {
                    id: d.id,
                    name: d.name.clone(),
                })
                .collect(),
            display: self.display,
            screen_permission: self.screen_permission,
            input_permission: self.input_permission,
            status: self.status.clone(),
            error: self.error,
            sharing: self.session.is_some(),
            connected: self.connected,
            invitation: Some(self.invitation.clone()).filter(|i| !i.is_empty()),
            code: self.codes.lease.as_ref().map(|lease| lease.display()),
            code_busy: self.codes.pending.is_some(),
            codes_available: self.codes_available(),
            code_message: self.codes.message.clone(),
            code_service: self.code_service.clone(),
            pending: self.pending.as_ref().map(|p| PendingView {
                name: p.name.clone(),
                peer: p.peer.clone(),
                tools: p.tools,
                separate_grants: p.separate_grants,
            }),
            helper: self.helper.as_ref().map(|(name, peer)| HelperView {
                name: name.clone(),
                peer: peer.clone(),
                paired: self.access.helpers.iter().any(|h| &h.id == peer),
            }),
            control: self.control,
            tools_offered: self.tools_offered,
            tools: self.tools,
            grants: self
                .session
                .as_ref()
                .map(Session::grants)
                .unwrap_or_default(),
            audio_available: cfg!(windows),
            separate_grants: self.separate_grants,
            activity: self.activity.clone(),
            received_files: self.received_files.len(),
            clipboard_too_long: self.clipboard_too_long,
            route,
            warning: connectivity.warning,
            network: self.network.clone(),
            network_label: self.network.label(),
            network_error: self.network_error.clone(),
            unattended: UnattendedView {
                enabled: self.access.enabled,
                receive_requests: self.access.receives_requests(),
                reachable: self.reachable,
                machine_id: self.machine.clone(),
                autostart: self.autostart,
                autostart_available: self.autostart_available,
                helpers: self.access.helpers.clone(),
                has_password: self.access.has_password(),
                password_full_access: self.access.password_full_access(),
                min_password: MIN_PASSWORD,
                message: self.message.clone(),
                error: self.message_error,
                failure_reason: self.failure_reason,
                active: self
                    .active
                    .iter()
                    .map(|a| ActiveView {
                        id: a.id,
                        name: a.name.clone(),
                        control: a.control,
                        tools: a.tools,
                        grants: a.session.grants(),
                        activity: a.activity.clone(),
                        clipboard_too_long: a.clipboard_too_long,
                    })
                    .collect(),
                ask: self.ask.as_ref().map(|a| PendingView {
                    name: a.name.clone(),
                    peer: a.peer.clone(),
                    tools: a.tools,
                    separate_grants: a.separate_grants,
                }),
            },
        }
    }
}

fn load_unattended() -> anyhow::Result<(PathBuf, SecretKey, Access)> {
    use anyhow::Context;
    let dir = boundary_provision::platform::data_dir()?;
    let key = unattended::load_or_create_key(&dir.join("machine.key"))
        .context("Cannot load this computer's identity")?;
    let path = dir.join("access.json");
    let access = Access::load(&path)?;
    Ok((path, key, access))
}

fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        // Windows can refuse focus to a background process. The taskbar flash
        // is the fallback that still tells the person an approval is waiting.
        let _ = window.request_user_attention(Some(tauri::UserAttentionType::Critical));
    }
}

impl Support {
    /// Poll, send the view if it changed, and bring the window forward when
    /// someone needs an answer.
    fn refresh(&self, app: &AppHandle) {
        let (raise, new_files, view) = {
            let mut model = self.model.lock();
            let had_files = !model.received_files.is_empty();
            let raise = model.poll();
            (
                raise,
                !had_files && !model.received_files.is_empty(),
                model.view(),
            )
        };
        if raise {
            show_main(app);
        } else if new_files {
            if let Some(window) = app
                .get_webview_window("main")
                .filter(|window| window.is_focused().is_ok_and(|focused| !focused))
            {
                let _ =
                    window.request_user_attention(Some(tauri::UserAttentionType::Informational));
            }
        }
        let Ok(value) = serde_json::to_value(&view) else {
            return;
        };
        let mut sent = self.sent.lock();
        if *sent != value {
            let _ = app.emit(SUPPORT_EVENT, &value);
            *sent = value;
        }
    }
    /// Act on the model, then refresh at once.
    fn act<T>(
        &self,
        app: &AppHandle,
        action: impl FnOnce(&mut Model) -> Result<T, String>,
    ) -> Result<T, String> {
        let result = action(&mut self.model.lock());
        self.refresh(app);
        result
    }
}

/// Make the model and start polling. Unattended access, if the person
/// switched it on, starts on the first poll.
pub fn install(app: &AppHandle) {
    let support = Arc::new(Support {
        model: Mutex::new(Model::new(owns_autostart(app))),
        sent: Mutex::new(serde_json::Value::Null),
    });
    app.manage(support.clone());
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // The address directory's settings are read ONCE, here, before the
        // poll loop starts, and off the model's lock.
        //
        // They come from the OS keychain, and on Linux that is a round trip
        // to the secret service which can take seconds. Reading it under the
        // lock, from the poll task, would freeze the whole support panel
        // while the keychain answered, and it would do it on a runtime
        // worker the rest of the app needs.
        // The registry the device NUMBER is registered in is the directory
        // the ADDRESS is published to. Resolving one in the app's origin and
        // the other in n0 splits one machine across two directories, which is
        // how a registered computer ends up unreachable by number.
        let origin = match app.try_state::<crate::state::AppState>() {
            Some(state) => crate::commands::registry::helper_directory_url(&state).await,
            None => None,
        };
        match crate::commands::registry::machine_directory_options_for(origin) {
            Ok(directory) => {
                support.model.lock().directory = directory;
            }
            // A registry that cannot be read is not a reason to refuse
            // unattended access: the machine still publishes to n0, and the
            // helper can still reach it.
            Err(error) => {
                tracing::warn!("the address directory is not configured: {error}");
            }
        }
        loop {
            support.refresh(&app);
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    });
}

type Shared<'a> = State<'a, Arc<Support>>;

#[tauri::command]
pub async fn support_state(support: Shared<'_>) -> Result<View, String> {
    Ok(support.model.lock().view())
}
/// Copy only files committed by the receiving session, on a local click.
#[tauri::command]
pub async fn support_received_files(
    app: AppHandle,
    support: Shared<'_>,
    copy: bool,
) -> Result<(), String> {
    let files = support.model.lock().received_files.clone();
    if copy {
        let files = files.clone();
        super::blocking(move || {
            let existing: Vec<_> = files
                .into_iter()
                .filter(|path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()))
                .collect();
            anyhow::ensure!(
                !existing.is_empty(),
                "The received files are no longer available"
            );
            boundary_platform::copy_files_to_clipboard(&existing)
        })
        .await?;
    }
    support.act(&app, |model| {
        model.received_files.retain(|path| !files.contains(path));
        Ok(())
    })
}

#[tauri::command]
pub async fn support_refresh_displays(app: AppHandle, support: Shared<'_>) -> Result<(), String> {
    support.act(&app, |m| {
        let displays = boundary_platform::displays().map_err(|e| format!("{e:#}"))?;
        if !m
            .display
            .is_some_and(|id| displays.iter().any(|d| d.id == id))
        {
            m.display = displays.first().map(|d| d.id);
        }
        m.displays = displays;
        Ok(())
    })
}
#[tauri::command]
pub async fn support_set_display(
    app: AppHandle,
    support: Shared<'_>,
    id: u32,
) -> Result<(), String> {
    support.act(&app, |m| {
        if !m.displays.iter().any(|d| d.id == id) {
            return Err("That display is no longer connected".into());
        }
        m.display = Some(id);
        Ok(())
    })
}
#[tauri::command]
pub async fn support_set_code_service(
    app: AppHandle,
    support: Shared<'_>,
    url: String,
) -> Result<(), String> {
    support.act(&app, |m| {
        if m.codes.lease.is_some() || m.codes.pending.is_some() {
            return Err("Change the code service when no code is showing".into());
        }
        if !url.trim().is_empty() {
            boundary_codes::Client::new(url.trim()).map_err(|e| e.to_string())?;
        }
        m.code_service = url.trim().to_string();
        Ok(())
    })
}
#[tauri::command]
pub async fn support_share(app: AppHandle, support: Shared<'_>) -> Result<(), String> {
    support.act(&app, Model::share)
}
#[tauri::command]
pub async fn support_stop(app: AppHandle, support: Shared<'_>) -> Result<(), String> {
    support.act(&app, |m| {
        m.stop();
        Ok(())
    })
}
/// Show the full invitation instead of waiting for, or showing, a code.
#[tauri::command]
pub async fn support_full_invitation(app: AppHandle, support: Shared<'_>) -> Result<(), String> {
    support.act(&app, |m| {
        m.codes.clear();
        Ok(())
    })
}
#[tauri::command]
pub async fn support_answer(
    app: AppHandle,
    support: Shared<'_>,
    decision: String,
    allow_tools: bool,
    grants: Option<Grants>,
) -> Result<(), String> {
    let decision = match decision.as_str() {
        "control" => Approval::Control,
        "view" => Approval::View,
        "deny" => Approval::Deny,
        _ => return Err("Unknown answer".into()),
    };
    support.act(&app, |m| {
        if matches!(decision, Approval::Control) && !m.input_permission {
            return Err(
                "Accessibility permission is needed for control. You can allow viewing now".into(),
            );
        }
        m.answer(
            decision,
            grants.unwrap_or_else(|| Grants::legacy(allow_tools)),
        )
    })
}
#[tauri::command]
pub async fn support_set_control(
    app: AppHandle,
    support: Shared<'_>,
    allowed: bool,
) -> Result<(), String> {
    support.act(&app, |m| {
        let session = m.session.as_ref().ok_or("No helper is connected")?;
        if allowed && !m.input_permission {
            return Err("Control needs Accessibility permission".into());
        }
        session.set_control(allowed);
        m.control = allowed;
        Ok(())
    })
}
#[tauri::command]
pub async fn support_set_tools(
    app: AppHandle,
    support: Shared<'_>,
    allowed: bool,
    grants: Option<Grants>,
) -> Result<(), String> {
    support.act(&app, |m| {
        if !m.tools_offered {
            return Err("This helper sends no commands".into());
        }
        let session = m.session.as_ref().ok_or("No helper is connected")?;
        let grants = grants.unwrap_or_else(|| Grants::legacy(allowed));
        session.set_grants(grants);
        m.tools = grants.tools;
        Ok(())
    })
}
#[tauri::command]
pub async fn support_pair(app: AppHandle, support: Shared<'_>) -> Result<(), String> {
    support.act(&app, Model::pair)
}
#[tauri::command]
pub async fn support_set_unattended(
    app: AppHandle,
    support: Shared<'_>,
    enabled: bool,
) -> Result<(), String> {
    support.act(&app, |m| m.set_unattended(enabled))
}
#[tauri::command]
pub async fn support_set_helper(
    app: AppHandle,
    support: Shared<'_>,
    id: String,
    control: bool,
    tools: bool,
    grants: Option<Grants>,
) -> Result<(), String> {
    support.act(&app, |m| {
        let helper = m
            .access
            .helpers
            .iter_mut()
            .find(|h| h.id == id)
            .ok_or("That helper is no longer paired")?;
        helper.control = control;
        let grants = grants.unwrap_or_else(|| Grants::legacy(tools));
        helper.set_grants(grants);
        m.save()?;
        for active in m.active.iter_mut().filter(|active| active.peer == id) {
            active.session.set_control(control);
            active.session.set_grants(grants);
            active.control = control;
            active.tools = grants.tools;
        }
        Ok(())
    })
}
#[tauri::command]
pub async fn support_remove_helper(
    app: AppHandle,
    support: Shared<'_>,
    id: String,
) -> Result<(), String> {
    support.act(&app, |m| {
        let name = m
            .access
            .helpers
            .iter()
            .find(|h| h.id == id)
            .map(|h| h.name.clone())
            .ok_or("That helper is no longer paired")?;
        m.access.forget(&id);
        m.save()?;
        m.active.retain(|active| active.peer != id);
        m.say(format!("{name} can no longer connect unattended"));
        Ok(())
    })
}
#[tauri::command]
pub async fn support_set_password(
    app: AppHandle,
    support: Shared<'_>,
    password: Option<String>,
    full_access: Option<bool>,
) -> Result<(), String> {
    // Argon2 takes a moment, so it runs off the runtime's worker. Only the
    // DERIVED HASH comes back.
    //
    // This used to snapshot the whole access list, derive the password
    // against that copy, and then write the copy back over the live one.
    // Anything that changed in between was silently reverted, and the
    // reverting direction that mattered was the security one: a helper
    // removed while the derivation ran was put back, and the next save
    // persisted it, so the computer kept accepting a helper the person had
    // just taken access away from.
    let removing = password.is_none();
    let full_access = full_access.unwrap_or(false);
    if full_access
        && password
            .as_deref()
            .is_some_and(|value| value.chars().count() < 16)
    {
        return Err("Use at least 16 characters for a full-access code".into());
    }
    let stored = match password {
        None => None,
        Some(password) => Some(
            tokio::task::spawn_blocking(move || {
                boundary_session::unattended::Access::hash_password(&password)
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("{e:#}"))?,
        ),
    };
    support.act(&app, |m| {
        let mut updated = m.access.clone();
        updated.apply_password_hash(stored, full_access);
        updated
            .save(&m.access_path)
            .map_err(|error| format!("{error:#}"))?;
        m.access = updated;
        m.say(if removing {
            "Unattended password removed"
        } else {
            "Unattended password set"
        });
        Ok(())
    })
}
#[tauri::command]
pub async fn support_set_receive_requests(
    app: AppHandle,
    support: Shared<'_>,
    enabled: bool,
) -> Result<(), String> {
    support.act(&app, |m| {
        m.access.receive_requests = Some(enabled);
        m.save()?;
        if enabled {
            m.start_listener();
        } else {
            m.ask = None;
            if !m.access.enabled {
                m.halt();
            }
        }
        Ok(())
    })
}

#[tauri::command]
pub async fn support_set_autostart(
    app: AppHandle,
    support: Shared<'_>,
    enabled: bool,
) -> Result<(), String> {
    if !owns_autostart(&app) {
        return Err("Startup is only managed by the primary OraxDesk installation".into());
    }
    // The registry write is a child process and a wait for it, so it runs off
    // the runtime's worker and OUTSIDE the model lock. The lock is what the
    // support view is rebuilt under, every 150 ms, so holding it across a
    // process launch makes the whole panel wait for `reg.exe`.
    let written = tokio::task::spawn_blocking(move || autostart::set(AUTOSTART, enabled))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"));
    support.act(&app, |m| match written {
        Ok(()) => {
            m.autostart = enabled;
            Ok(())
        }
        Err(message) => {
            // The panel says what happened, rather than the command failing
            // in the dark with the switch still showing the old state.
            m.fail(message.clone());
            Err(message)
        }
    })
}
/// End one unattended helper's session.
#[tauri::command]
pub async fn support_end_unattended(
    app: AppHandle,
    support: Shared<'_>,
    id: u64,
) -> Result<(), String> {
    support.act(&app, |m| {
        if let Some(index) = m.active.iter().position(|a| a.id == id) {
            let active = m.active.remove(index);
            active.session.stop();
            m.say(format!("Ended {}'s session", active.name));
        }
        Ok(())
    })
}
/// Answer a helper who is not paired and asked to come in by this
/// computer's ID. `pair` lets them connect later without asking.
#[tauri::command]
pub async fn support_answer_ask(
    app: AppHandle,
    support: Shared<'_>,
    decision: String,
    allow_tools: bool,
    grants: Option<Grants>,
    pair: bool,
) -> Result<(), String> {
    let approval = match decision.as_str() {
        "control" => Approval::Control,
        "view" => Approval::View,
        "deny" => Approval::Deny,
        _ => return Err("Unknown answer".into()),
    };
    support.act(&app, |m| {
        if matches!(approval, Approval::Control) && !m.input_permission {
            return Err(
                "Accessibility permission is needed for control. You can allow viewing now".into(),
            );
        }
        let ask = m.ask.take().ok_or("Nobody is asking to connect")?;
        let allowed = !matches!(approval, Approval::Deny);
        let grants = if allowed && ask.tools {
            grants.unwrap_or_else(|| Grants::legacy(allow_tools))
        } else {
            Grants::default()
        };
        let pair = allowed && pair && m.access.enabled;
        ask.answer
            .send(unattended::Asked {
                approval,
                tools: grants.tools,
                grants: Some(grants),
                pair,
            })
            .map_err(|_| format!("{} stopped waiting", ask.name))?;
        // The listener saves a pairing before it lets the helper in, and the
        // list is reloaded when they arrive; reading it here would race it.
        Ok(())
    })
}
/// Stop one unattended helper's commands for the rest of their session.
#[tauri::command]
pub async fn support_stop_unattended_tools(
    app: AppHandle,
    support: Shared<'_>,
    id: u64,
    permission: Option<String>,
) -> Result<(), String> {
    support.act(&app, |m| {
        let Some(active) = m.active.iter_mut().find(|a| a.id == id) else {
            return Ok(());
        };
        let mut grants = active.session.grants();
        match permission.as_deref() {
            Some("files") => grants.files = false,
            Some("clipboard") => grants.clipboard = false,
            Some("audio") => grants.audio = false,
            Some("tools") => grants.tools = false,
            Some(_) => return Err("Invalid support permission".into()),
            None => grants = Grants::default(),
        }
        active.session.set_grants(grants);
        active.tools = grants.tools;
        let name = active.name.clone();
        m.say(format!(
            "{name}'s additional permissions have been stopped in this session"
        ));
        Ok(())
    })
}
#[tauri::command]
pub async fn support_request_screen_permission() -> Result<(), String> {
    boundary_platform::request_screen_permission();
    Ok(())
}
#[tauri::command]
pub async fn support_open_input_settings() -> Result<(), String> {
    boundary_platform::open_input_settings().map_err(|e| format!("{e:#}"))
}

/// Open the OS date and time settings, for a registry that rejected this
/// computer's clock or an invitation that looked expired on the other side.
#[tauri::command]
pub async fn support_open_time_settings() -> Result<(), String> {
    boundary_platform::open_time_settings().map_err(|e| format!("{e:#}"))
}
#[tauri::command]
pub async fn support_save_network(
    app: AppHandle,
    support: Shared<'_>,
    profile: Profile,
) -> Result<(), String> {
    if support.model.lock().session.is_some() {
        return Err("End the session before changing how this computer connects".into());
    }
    profile.check_local().map_err(|e| e.to_string())?;
    // The write is a temp file, an fsync and a rename, which is a disk wait
    // and not something to do on a runtime worker while the model lock is
    // held.
    //
    // It is also a window: the session check happened before it, and a
    // session can START while the disk is busy. The check is therefore made
    // again when the result is applied, under the lock, so the profile is
    // never written over a live session.
    let wanted = profile.clone();
    let written = tokio::task::spawn_blocking(move || boundary_provision::network::save(&profile))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Could not save settings: {e}"));
    support.act(&app, |m| match written {
        Ok(()) => {
            // The session may have started while the settings were being
            // written. Applying them over a live session would change how the
            // computer connects while somebody is connected to it.
            if m.session.is_some() {
                let message =
                    "End the session before changing how this computer connects".to_string();
                m.fail(message.clone());
                return Err(message);
            }
            m.network = wanted;
            m.network_error = None;
            m.status = "Connection settings saved".into();
            m.error = false;
            Ok(())
        }
        Err(message) => {
            m.fail(message.clone());
            Err(message)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_keeps_the_newest_lines() {
        let mut lines = Vec::new();
        for n in 0..(ACTIVITY_LINES + 3) {
            keep(&mut lines, n.to_string());
        }
        assert_eq!(lines.len(), ACTIVITY_LINES);
        assert_eq!(lines.first().map(String::as_str), Some("3"));
    }

    /// Poll the model until `done` says so.
    async fn until(model: &mut Model, what: &str, mut done: impl FnMut(&mut Model) -> bool) {
        for _ in 0..300 {
            model.poll();
            if done(model) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("timed out waiting for {what}. Status: {}", model.status);
    }

    /// The whole attended path on this computer's real screen: share, a
    /// helper with tools knocks, the person allows viewing and their tools,
    /// a command runs and shows in the activity, then stopping the tools
    /// stops the next command and ending the session ends it.
    ///
    /// Ignored by default because it captures the real display, which a
    /// headless CI runner does not have. Run it with `--ignored`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore]
    async fn a_helper_is_approved_runs_a_command_and_is_stopped() {
        use boundary_session::tools::{Reply, Request};
        let mut model = Model::new(false);
        // Loopback only: no relay, no code service, nothing leaves this
        // computer. `options` does not validate, so loopback is allowed here.
        model.network = Profile::Private {
            address: "127.0.0.1".parse().unwrap(),
        };
        model.network_error = None;
        model.share().unwrap();
        until(&mut model, "the invitation", |m| !m.invitation.is_empty()).await;
        assert!(
            !model.codes_available(),
            "a private network uses no code service"
        );

        let helper = boundary_session::viewer_with_tools(
            model.invitation.clone(),
            "Test helper".into(),
            boundary_session::HostOptions {
                relay: false,
                ..Default::default()
            },
            None,
        );
        until(&mut model, "the approval", |m| m.pending.is_some()).await;
        let pending = model.view().pending.unwrap();
        assert_eq!(pending.name, "Test helper");
        assert!(pending.tools);
        model.answer(Approval::View, Grants::legacy(true)).unwrap();
        until(&mut model, "the connection", |m| m.connected).await;
        assert!(model.tools && model.tools_offered && !model.control);

        let client = {
            let mut client = None;
            for _ in 0..100 {
                client = helper.tools();
                if client.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            client.expect("the helper got no tools client")
        };
        let run = Request::Run {
            command: "echo get-help-works".into(),
            cwd: None,
            env: vec![],
            timeout_ms: 20_000,
            max_output: 65_536,
        };
        let (reply, body) = client
            .call(&run, &[], Duration::from_secs(30))
            .await
            .unwrap();
        assert!(
            matches!(reply, Reply::Ran { code: Some(0), .. }),
            "{reply:?}"
        );
        assert!(String::from_utf8_lossy(&body).contains("get-help-works"));
        until(&mut model, "the activity line", |m| {
            m.activity.iter().any(|l| l.contains("get-help-works"))
        })
        .await;

        model.session.as_ref().unwrap().set_tools(false);
        model.tools = false;
        let (reply, _) = client
            .call(&run, &[], Duration::from_secs(30))
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Refused(_)), "{reply:?}");

        model.stop();
        assert!(model.session.is_none() && !model.connected);
        drop(helper);
    }
}
