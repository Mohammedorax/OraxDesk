#[path = "region.rs"]
mod region;
enum Screen {
    Encoded(Vec<u8>),
    Regions(region::Snapshot),
}
use crate::{
    Audio, ConnectionFailure, Desktop, Frame, Grants, Input, Invitation, ScreenQuality, tools,
    wire::{self, Message},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use iroh::{
    Endpoint, RelayMode,
    endpoint::{Connection, presets},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

pub enum Approval {
    Deny,
    View,
    Control,
}
pub enum Event {
    Status(String),
    Invitation(String),
    /// On the host's side: a helper asks to be let in. `tools` is whether
    /// the helper can send commands and file requests. To allow them, call
    /// [`Session::set_tools`] before answering.
    Approval {
        name: String,
        peer: String,
        tools: bool,
        separate_grants: bool,
        answer: oneshot::Sender<Approval>,
    },
    Connected {
        peer: String,
        control: bool,
        screen_quality: bool,
        extended_keys: bool,
    },
    Control(bool),
    /// On the helper's side: the person changed whether commands and files
    /// are allowed.
    Tools(bool),
    Clipboard(String),
    /// On the host, the current clipboard was too large to share.
    ClipboardTooLong(bool),
    /// On the host's side: one line for each command or file request the
    /// helper ran, so the person can see what was done.
    Activity(String),
    ReceivedFile(String),
    /// On the helper's side: the person helped chose to let this helper in
    /// any time. `machine` is the ID to save and connect to later.
    Paired {
        machine: String,
        name: String,
    },
    Finished(Result<()>),
}
/// Observed selected transport. This does not infer a NAT type or failure cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Direct,
    Relay,
    Unknown,
}
#[derive(Clone, Debug, Default)]
pub struct Connectivity {
    pub route: Option<Route>,
    pub rtt: Option<Duration>,
    /// A screen is currently taking longer than expected to transfer.
    pub screen_slow: bool,
    pub warning: Option<String>,
}
#[derive(Clone)]
pub struct HostOptions {
    /// Public relays carry encrypted QUIC packets. No directory is used.
    pub relay: bool,
    pub relay_url: Option<String>,
    /// Restrict the host to an existing routed interface, with no public fallback.
    pub bind_ip: Option<std::net::IpAddr>,
    /// Where the address of an UNATTENDED machine is published, and where a
    /// helper looks one up.
    ///
    /// `None` means the public n0 directory, which is what every deployment
    /// used before. `Some` points it at a registry the deployment controls,
    /// which is the difference between depending on somebody else's
    /// directory and owning one.
    ///
    /// It changes WHERE the address is published and nothing else. The
    /// transport is still iroh's QUIC with its own hole punching, the
    /// authorisation is still the machine's own access file, and no media
    /// passes through it.
    pub directory: Option<DirectoryOptions>,
}

/// How to reach the directory, and who to sign with.
#[derive(Clone)]
pub struct DirectoryOptions {
    /// The registry's origin, as `https://host`.
    pub url: String,
    /// The key the registry calls are signed with, when the machine publishes.
    ///
    /// A helper that only looks up other machines has none, and publishes
    /// nothing: a helper is not a machine anyone connects to.
    pub signing_key: Option<iroh::SecretKey>,
}
impl Default for HostOptions {
    fn default() -> Self {
        Self {
            relay: true,
            relay_url: None,
            bind_ip: None,
            directory: None,
        }
    }
}

impl HostOptions {
    /// Point the address directory at the registry named by the environment.
    ///
    /// `ORAX_REGISTRY_URL` is the same variable the app already uses for the
    /// registry, so there is one setting for it and not two. A deployment
    /// that sets it gets its own directory; a deployment that does not keeps
    /// publishing to n0 exactly as before.
    ///
    /// `signing_key` is the key the machine signs its publications with. A
    /// helper that only looks other machines up passes none: a helper is not a
    /// machine anyone connects to, so it publishes nothing.
    pub fn with_directory_from_env(mut self, signing_key: Option<iroh::SecretKey>) -> Self {
        if let Some(url) = std::env::var("ORAX_REGISTRY_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            self.directory = Some(DirectoryOptions { url, signing_key });
        }
        self
    }
}
#[derive(Clone, Copy)]
struct Permission {
    allowed: bool,
    generation: u64,
}
enum DesktopCommand {
    Input(Input),
    Clipboard(String),
}

pub struct Session {
    pub events: mpsc::Receiver<Event>,
    pub frames: watch::Receiver<Option<Arc<Frame>>>,
    pub connectivity: watch::Receiver<Connectivity>,
    pub audio: mpsc::Receiver<Audio>,
    input: mpsc::Sender<DesktopCommand>,
    screen_quality: watch::Sender<Option<ScreenQuality>>,
    control: watch::Sender<Permission>,
    /// On the host's side, whether the person allows commands and files. On
    /// the helper's side, what the host last said about it.
    tools: watch::Sender<Grants>,
    client: watch::Receiver<Option<tools::Client>>,
    pairing: mpsc::Sender<(String, String)>,
    cancel: CancellationToken,
}
impl Session {
    pub(crate) fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }
    /// On the host's side: allow or stop the helper's commands and file
    /// requests. It takes effect for the next request that arrives, and the
    /// helper is told.
    pub fn set_tools(&self, allowed: bool) {
        self.set_grants(Grants::legacy(allowed));
    }
    pub fn set_grants(&self, grants: Grants) {
        self.tools.send_replace(grants);
    }
    pub fn grants(&self) -> Grants {
        *self.tools.borrow()
    }
    /// On the host's side, whether commands and files are allowed now.
    pub fn tools_allowed(&self) -> bool {
        self.grants().tools
    }
    /// On the helper's side: how to send commands and file requests, once the
    /// host has let this helper in and said it serves them. `None` before
    /// that, after the session ends, and with a host too old to serve them.
    pub fn tools(&self) -> Option<tools::Client> {
        self.client.borrow().clone()
    }
    /// On the host's side, during a session: tell the helper it may connect
    /// any time to the unattended machine `machine`, named `name`. Saving the
    /// helper as trusted is the caller's job, in the same place it keeps the
    /// unattended access list.
    pub fn offer_pairing(&self, machine: String, name: String) -> Result<()> {
        self.pairing
            .try_send((machine, name))
            .map_err(|_| anyhow!("The session has ended"))
    }
    pub fn stop(&self) {
        self.set_control(false);
        self.cancel.cancel();
    }
    pub fn set_control(&self, allowed: bool) {
        self.control.send_modify(|p| {
            p.allowed = allowed;
            p.generation += 1;
        });
    }
    pub async fn send_clipboard(&self, text: String) -> Result<()> {
        if self.grants().clipboard {
            tokio::time::timeout(
                Duration::from_secs(2),
                self.input.send(DesktopCommand::Clipboard(text)),
            )
            .await
            .context("Clipboard input queue stalled")?
            .map_err(|_| anyhow::anyhow!("Clipboard input queue closed"))?;
        }
        Ok(())
    }

    pub fn set_screen_quality(&self, quality: ScreenQuality) {
        self.screen_quality.send_if_modified(|current| {
            if *current == Some(quality) {
                return false;
            }
            *current = Some(quality);
            true
        });
    }

    pub fn input(&self, input: Input) -> Result<()> {
        input.validate()?;
        match self.input.try_send(DesktopCommand::Input(input)) {
            Ok(()) => Ok(()),
            // A move is superseded by the next one, so while the link is
            // slow a full queue drops it. Ending the session for it froze
            // the picture for the person moving the mouse.
            Err(mpsc::error::TrySendError::Full(DesktopCommand::Input(Input::Move { .. }))) => {
                Ok(())
            }
            Err(_) => {
                // Never silently lose a key release when the queue fills.
                self.stop();
                bail!("Input queue is full or disconnected. Session stopped");
            }
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}
pub(crate) struct Worker {
    pub(crate) resumable_uploads: Option<Arc<tools::ResumableUploads>>,
    connectivity: watch::Sender<Connectivity>,
    events: mpsc::Sender<Event>,
    frames: watch::Sender<Option<Arc<Frame>>>,
    input: mpsc::Receiver<DesktopCommand>,
    screen_quality: watch::Receiver<Option<ScreenQuality>>,
    audio: mpsc::Sender<Audio>,
    control: watch::Receiver<Permission>,
    control_tx: watch::Sender<Permission>,
    pub(crate) tools_tx: watch::Sender<Grants>,
    client: watch::Sender<Option<tools::Client>>,
    pairing: mpsc::Receiver<(String, String)>,
    cancel: CancellationToken,
}
pub(crate) fn channels() -> (Session, Worker) {
    let (connectivity_tx, connectivity) = watch::channel(Connectivity::default());
    let (events_tx, events) = mpsc::channel(32);
    let (frames_tx, frames) = watch::channel(None);
    let (audio_tx, audio) = mpsc::channel(24);
    let (input, input_rx) = mpsc::channel(128);
    let (screen_quality, requested_quality) = watch::channel(None);
    let (pairing, pairing_rx) = mpsc::channel(4);
    let (control, control_rx) = watch::channel(Permission {
        allowed: false,
        generation: 0,
    });
    // Off until somebody says otherwise, on both sides.
    let (tools_tx, _) = watch::channel(Grants::default());
    let (client_tx, client) = watch::channel(None);
    let cancel = CancellationToken::new();
    (
        Session {
            connectivity,
            events,
            frames,
            audio,
            input,
            screen_quality,
            control: control.clone(),
            tools: tools_tx.clone(),
            client,
            pairing,
            cancel: cancel.clone(),
        },
        Worker {
            resumable_uploads: None,
            connectivity: connectivity_tx,
            events: events_tx,
            frames: frames_tx,
            audio: audio_tx,
            input: input_rx,
            screen_quality: requested_quality,
            control: control_rx,
            control_tx: control.clone(),
            tools_tx,
            client: client_tx,
            pairing: pairing_rx,
            cancel,
        },
    )
}
impl Worker {
    pub(crate) fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }
    pub(crate) async fn emit(&self, event: Event) -> Result<()> {
        self.events
            .send(event)
            .await
            .map_err(|_| anyhow!("Window closed"))
    }
}
pub fn host<F>(options: HostOptions, desktop: F) -> Session
where
    F: FnOnce() -> Result<Box<dyn Desktop>> + Send + 'static,
{
    let (session, mut worker) = channels();
    tokio::spawn(async move {
        let cancel = worker.cancel.clone();
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(()),
            result = run_host(&mut worker, options, desktop) => result,
        };
        worker.cancel.cancel();
        let _ = worker.emit(Event::Finished(result)).await;
    });
    session
}
pub fn viewer(ticket: String, name: String, options: HostOptions) -> Session {
    viewer_as(ticket, name, options, None)
}
/// A viewer that connects with a lasting identity, so that if the person
/// being helped pairs this helper, later unattended connections are
/// recognised. `None` is a fresh identity for this session only.
pub fn viewer_as(
    ticket: String,
    name: String,
    options: HostOptions,
    key: Option<iroh::SecretKey>,
) -> Session {
    viewer_inner(ticket, name, options, key, false)
}
/// [`viewer_as`] for a helper whose tools send commands and file requests,
/// such as OraxDesk's agent plane. The person is asked about those
/// separately, and [`Session::tools`] is how they are sent once allowed.
pub fn viewer_with_tools(
    ticket: String,
    name: String,
    options: HostOptions,
    key: Option<iroh::SecretKey>,
) -> Session {
    viewer_inner(ticket, name, options, key, true)
}
fn viewer_inner(
    ticket: String,
    name: String,
    options: HostOptions,
    key: Option<iroh::SecretKey>,
    tools: bool,
) -> Session {
    let (session, mut worker) = channels();
    tokio::spawn(async move {
        let cancel = worker.cancel.clone();
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(()),
            result = run_viewer(&mut worker, ticket, name, options, key, tools) => result,
        };
        worker.cancel.cancel();
        let _ = worker.emit(Event::Finished(result)).await;
    });
    session
}
/// Whether an endpoint's address goes into, or comes out of, the public
/// address directory that lets a machine be reached by its ID alone.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lookup {
    /// Attended sessions: the invitation carries the address.
    Off,
    /// An unattended machine, so helpers can find it by ID.
    Publish,
    /// A helper finding an unattended machine by ID. Nothing is published
    /// about the helper.
    Resolve,
    /// An unattended machine publishing to a registry the deployment controls,
    /// instead of to the public n0 directory.
    PublishDirectory,
    /// A helper finding an unattended machine through that registry.
    ResolveDirectory,
}
async fn endpoint(options: &HostOptions) -> Result<Endpoint> {
    endpoint_with(options, None, Lookup::Off).await
}
pub(crate) async fn endpoint_with(
    options: &HostOptions,
    key: Option<iroh::SecretKey>,
    lookup: Lookup,
) -> Result<Endpoint> {
    ensure!(
        options.bind_ip.is_none() || !options.relay,
        "Private interface mode cannot enable a relay"
    );
    let relay = if !options.relay {
        RelayMode::Disabled
    } else if let Some(url) = options.relay_url.as_ref().filter(|s| !s.trim().is_empty()) {
        RelayMode::Custom(iroh::RelayMap::from(parse_relay_url(url)?))
    } else {
        RelayMode::Default
    };
    let mut builder = match lookup {
        // The invitation includes the address; publishing a directory entry is unnecessary.
        Lookup::Off => Endpoint::builder(presets::Minimal),
        Lookup::Publish => Endpoint::builder(presets::N0),
        Lookup::Resolve => Endpoint::builder(presets::Minimal)
            .address_lookup(iroh::address_lookup::PkarrResolver::n0_dns())
            .address_lookup(iroh::address_lookup::DnsAddressLookup::n0_dns()),
        // The same two, pointed at a registry the deployment controls.
        Lookup::PublishDirectory | Lookup::ResolveDirectory => {
            let directory = directory(options, key.clone(), lookup)?;
            // The n0 publisher and resolver stay in place as well: a registry
            // that is down, or a machine that has not published there yet,
            // must not make the machine unreachable. The directory is an
            // additional source, never the only one.
            let mut builder = match lookup {
                Lookup::PublishDirectory => Endpoint::builder(presets::N0),
                _ => Endpoint::builder(presets::Minimal)
                    .address_lookup(iroh::address_lookup::PkarrResolver::n0_dns())
                    .address_lookup(iroh::address_lookup::DnsAddressLookup::n0_dns()),
            };
            builder = builder.address_lookup(directory);
            builder
        }
    };
    builder = builder
        .relay_mode(relay)
        .alpns(vec![wire::ALPN.to_vec()])
        .dns_resolver(crate::dns::resolver());
    if let Some(key) = key {
        builder = builder.secret_key(key);
    }
    if let Some(ip) = options.bind_ip {
        ensure!(
            !ip.is_unspecified() && !ip.is_multicast(),
            "Choose a specific local interface address"
        );
        builder = builder
            .clear_ip_transports()
            .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
            .bind_addr(std::net::SocketAddr::new(ip, 0))?;
    }
    Ok(builder.bind().await?)
}
/// Build the directory an endpoint publishes to, or looks up in.
///
/// A machine publishes with its registry key, so the directory can tell that
/// the address belongs to the device that claims it. A helper only looks up,
/// and publishes nothing: a helper is not a machine anyone connects to.
fn directory(
    options: &HostOptions,
    key: Option<iroh::SecretKey>,
    lookup: Lookup,
) -> Result<orax_registry::directory::Directory> {
    let Some(settings) = options.directory.as_ref() else {
        anyhow::bail!("no directory is configured");
    };
    let client = orax_registry::Client::new(&settings.url)
        .map_err(|error| anyhow::anyhow!("the registry is misconfigured: {error}"))?;
    Ok(match lookup {
        Lookup::PublishDirectory => {
            let identity =
                key.ok_or_else(|| anyhow::anyhow!("a machine needs its own key to publish"))?;
            let registry = settings
                .signing_key
                .clone()
                .ok_or_else(|| anyhow::anyhow!("the registry key is missing"))?;
            orax_registry::directory::Directory::publisher(
                client,
                orax_registry::DeviceKeys::new(identity, registry)
                    .map_err(|error| anyhow::anyhow!("{error}"))?,
            )
        }
        // Every other lookup READS. Being explicit about it matters: a
        // wildcard arm would turn a future variant into a reader by
        // accident, and a reader that was meant to publish publishes nothing
        // without saying so.
        Lookup::ResolveDirectory | Lookup::Resolve | Lookup::Publish | Lookup::Off => {
            orax_registry::directory::Directory::reader(client)
        }
    })
}
pub fn validate_relay_url(value: &str) -> Result<()> {
    parse_relay_url(value).map(|_| ())
}
fn parse_relay_url(value: &str) -> Result<iroh::RelayUrl> {
    let url = value
        .trim()
        .parse::<iroh::RelayUrl>()
        .map_err(|_| anyhow!("Enter a valid HTTP or HTTPS iroh relay URL"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https") && url.host_str().is_some(),
        "Use an HTTP or HTTPS iroh relay URL. TURN servers and tunnel hostnames are not interchangeable with iroh relays"
    );
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Relay URLs must not contain credentials, query parameters or fragments"
    );
    Ok(url)
}
fn route_snapshot(connection: &Connection) -> (Route, Option<Duration>) {
    let paths = connection.paths();
    match paths.iter().find(|path| path.is_selected()) {
        Some(path) => (
            if path.is_ip() {
                Route::Direct
            } else if path.is_relay() {
                Route::Relay
            } else {
                Route::Unknown
            },
            Some(path.rtt()),
        ),
        None => (Route::Unknown, None),
    }
}
async fn monitor_route(
    connection: &Connection,
    updates: &watch::Sender<Connectivity>,
    screen_started: &watch::Receiver<Option<Instant>>,
) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = connection.closed() => return,
            _ = tick.tick() => {
                let (route, rtt) = route_snapshot(connection);
                let screen_slow = screen_started.borrow()
                    .is_some_and(|started| started.elapsed() >= Duration::from_secs(1));
                updates.send_modify(|info| {
                    info.route = Some(route);
                    info.rtt = rtt;
                    info.screen_slow = screen_slow;
                });
            }
        }
    }
}
struct EndpointGuard(Endpoint);
impl Drop for EndpointGuard {
    fn drop(&mut self) {
        let endpoint = self.0.clone();
        tokio::spawn(async move {
            endpoint.close().await;
        });
    }
}
/// Takes the tools client away when a helper's session ends, however it ends.
struct ForgetClient<'a>(&'a watch::Sender<Option<tools::Client>>);
impl Drop for ForgetClient<'_> {
    fn drop(&mut self) {
        self.0.send_replace(None);
    }
}
struct Close(Connection);
impl Drop for Close {
    fn drop(&mut self) {
        self.0.close(0u8.into(), b"Session ended");
    }
}

async fn run_host<F>(worker: &mut Worker, options: HostOptions, desktop: F) -> Result<()>
where
    F: FnOnce() -> Result<Box<dyn Desktop>> + Send + 'static,
{
    worker
        .emit(Event::Status("Preparing your invitation".into()))
        .await?;
    let endpoint = endpoint(&options).await?;
    let _endpoint_guard = EndpointGuard(endpoint.clone());
    if options.relay
        && tokio::time::timeout(Duration::from_secs(12), endpoint.online())
            .await
            .is_err()
    {
        worker.connectivity.send_modify(|info| {
            info.warning = Some("Relay unavailable. Only directly reachable addresses may work. Check the relay and network settings before sharing this invitation".into());
        });
    }
    let mut secret = [0; 32];
    getrandom::fill(&mut secret).map_err(|e| anyhow!("Cannot generate invitation: {e}"))?;
    let invite = Invitation {
        version: 1,
        address: endpoint.addr(),
        secret,
        expires: wire::now() + wire::INVITE_SECONDS,
    };
    worker.emit(Event::Invitation(invite.encode()?)).await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(wire::INVITE_SECONDS);
    loop {
        let incoming = tokio::time::timeout_at(deadline, endpoint.accept())
            .await
            .context("Invitation expired. Create a new invitation")?
            .context("Listener closed")?;
        let handshake = async {
            let connection = incoming.await?;
            let guard = Close(connection.clone());
            let (send, mut recv) = connection.accept_bi().await?;
            let (name, tools, jpeg, regions, separate_grants) =
                wire::validate_hello(wire::read(&mut recv).await?, &invite)?;
            Ok::<_, anyhow::Error>((
                guard,
                send,
                recv,
                name,
                tools,
                jpeg,
                regions,
                separate_grants,
            ))
        };
        let Ok(Ok((guard, mut send, recv, name, tools, jpeg, regions, separate_grants))) =
            tokio::time::timeout(Duration::from_secs(5), handshake).await
        else {
            continue;
        };
        let connection = &guard.0;
        let peer = connection.remote_id().to_string();
        let (answer, decision) = oneshot::channel();
        // Whatever an earlier helper was allowed is not this one's.
        worker.tools_tx.send_replace(Grants::default());
        worker
            .emit(Event::Approval {
                name,
                peer: peer.clone(),
                tools,
                separate_grants,
                answer,
            })
            .await?;
        if separate_grants && wire::write(&mut send, &Message::Pending).await.is_err() {
            continue;
        }
        let decision = tokio::select! {
            _ = connection.closed() => continue,
            decision = tokio::time::timeout_at(deadline.min(tokio::time::Instant::now() + Duration::from_secs(60)), decision) => decision,
        };
        let allowed = match decision {
            Ok(Ok(Approval::View)) => false,
            Ok(Ok(Approval::Control)) => true,
            _ => {
                let _ = wire::write(&mut send, &Message::Denied).await;
                continue;
            }
        };
        // The invitation is consumed by this session, even if the peer later disconnects.
        let result = serve(
            worker,
            connection,
            send,
            recv,
            peer,
            allowed,
            tools,
            jpeg,
            regions,
            separate_grants,
            desktop,
        )
        .await;
        drop(guard);
        endpoint.close().await;
        return result;
    }
}
/// Run one session that has been let in: start the desktop, send screens,
/// apply input within the permission the person set, and stop when either
/// side does. Shared by attended and unattended sessions, so the rules for
/// what a helper can do are written once.
///
/// `tools` is whether the helper said it can send commands and file
/// requests. Whether it may is the session's own tools permission, which the
/// caller set before this and the person can change at any time.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn serve<F>(
    worker: &mut Worker,
    connection: &Connection,
    mut send: iroh::endpoint::SendStream,
    mut recv: iroh::endpoint::RecvStream,
    peer: String,
    allowed: bool,
    tools: bool,
    jpeg: bool,
    regions: bool,
    separate_grants: bool,
    desktop: F,
) -> Result<()>
where
    F: FnOnce() -> Result<Box<dyn Desktop>> + Send + 'static,
{
    let mut tools_rx = worker.tools_tx.subscribe();
    if !tools {
        // A helper that cannot send them is never allowed them, whatever was set.
        worker.tools_tx.send_replace(Grants::default());
    }
    let separate_grants = tools && separate_grants;
    let tools_now = *tools_rx.borrow_and_update();
    worker.control_tx.send_modify(|p| {
        p.allowed = allowed;
        p.generation += 1;
    });
    let permission_rx = worker.control.clone();
    let input_permission = worker.control.clone();
    let (input_tx, input_rx) = mpsc::channel(128);
    let (screen_tx, screen_rx) = watch::channel(None::<Arc<Screen>>);
    let (screen_started, screen_transfer) = watch::channel(None);
    let (quality_tx, quality_rx) = watch::channel(None);
    let connectivity = worker.connectivity.subscribe();
    let (clipboard_tx, mut clipboard_rx) = watch::channel(None);
    let (audio_tx, mut audio_rx) = mpsc::channel::<Audio>(24);
    let grants = worker.tools_tx.subscribe();
    let desktop_grants = worker.tools_tx.clone();
    let media_events = worker.events.clone();
    let cancel = worker.cancel.clone();
    let capture = tokio::task::spawn_blocking(move || {
        let media = DesktopMedia {
            grants: desktop_grants,
            clipboard_tx,
            audio_tx,
            events: media_events,
            separate_grants,
            clipboard_enabled: false,
            audio_enabled: false,
            clipboard: None,
        };
        desktop_loop(
            desktop,
            input_rx,
            permission_rx,
            screen_tx,
            cancel,
            media,
            ScreenSettings {
                jpeg,
                regions,
                quality: quality_rx,
                connectivity,
            },
        )
    });
    wire::write(
        &mut send,
        &Message::Granted {
            control: allowed,
            tools: tools.then_some(tools_now.legacy_allowed()),
            grants: separate_grants.then_some(tools_now),
            screen_quality: jpeg.then_some(true),
            extended_keys: Some(true),
            upload_resume: (separate_grants && worker.resumable_uploads.is_some()).then_some(true),
            file_integrity: separate_grants.then_some(true),
        },
    )
    .await?;
    worker
        .emit(Event::Connected {
            peer,
            control: allowed,
            screen_quality: jpeg,
            extended_keys: true,
        })
        .await?;
    // Ignore the initial false UI value; subsequent changes are local permission decisions.
    worker.control.borrow_and_update();
    let read_input = async {
        loop {
            let message: Message =
                tokio::time::timeout(Duration::from_secs(5), wire::read(&mut recv))
                    .await
                    .context("Helper stopped responding")??;
            match message {
                Message::Ping => {}
                Message::ScreenQuality(quality) if jpeg => {
                    quality_tx.send_replace(Some(quality));
                }
                Message::Clipboard(text) if separate_grants => {
                    let clipboard_allowed = grants.borrow().clipboard;
                    if clipboard_allowed {
                        // Queue the clipboard before reading the following paste keys.
                        tokio::time::timeout(
                            Duration::from_secs(2),
                            input_tx.send((0, DesktopCommand::Clipboard(text))),
                        )
                        .await
                        .context("Clipboard desktop queue stalled")?
                        .map_err(|_| anyhow::anyhow!("Clipboard desktop queue closed"))?;
                    }
                }
                Message::Input(input) => {
                    input.validate()?;
                    let permission = *input_permission.borrow();
                    if permission.allowed || matches!(input, Input::Release) {
                        match input_tx
                            .try_send((permission.generation, DesktopCommand::Input(input)))
                        {
                            Ok(()) => {}
                            // The next move supersedes this one; dropping it
                            // while the screen is busy beats ending the session.
                            Err(mpsc::error::TrySendError::Full((
                                _,
                                DesktopCommand::Input(Input::Move { .. }),
                            ))) => {}
                            Err(_) => bail!("Input rate exceeded. Session stopped"),
                        }
                    }
                }
                _ => bail!("Unexpected helper message"),
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    let write_control = async {
        let mut clipboard_too_long = false;
        loop {
            tokio::select! {
                changed = worker.control.changed() => {
                    changed?;
                    let control = worker.control.borrow_and_update().allowed;
                    wire::write(&mut send, &Message::Control(control)).await?;
                }
                Some((machine, name)) = worker.pairing.recv() => {
                    wire::write(&mut send, &Message::Paired { machine, name }).await?;
                }
                changed = clipboard_rx.changed(), if separate_grants => {
                    changed?;
                    let text = clipboard_rx.borrow_and_update().clone();
                    if !grants.borrow().clipboard { continue; }
                    let had_text = text.is_some();
                    let message = text.and_then(wire::clipboard_message);
                    let too_long = had_text && message.is_none();
                    if too_long != clipboard_too_long {
                        clipboard_too_long = too_long;
                        let _ = worker.events.send(Event::ClipboardTooLong(too_long)).await;
                    }
                    if let Some(message) = message {
                        wire::write(&mut send, &message).await?;
                    }
                }
                changed = tools_rx.changed(), if tools => {
                    changed?;
                    let now = *tools_rx.borrow_and_update();
                    if !now.clipboard && clipboard_too_long {
                        clipboard_too_long = false;
                        let _ = worker.events.send(Event::ClipboardTooLong(false)).await;
                    }
                    let change = if separate_grants {
                        Message::Grants(now)
                    } else {
                        Message::Tools(now.legacy_allowed())
                    };
                    wire::write(&mut send, &change).await?;
                }
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    let activity = worker.events.clone();
    let received = worker.events.clone();
    let serve_tools = async {
        if !tools {
            return std::future::pending::<Result<()>>().await;
        }
        tools::serve(
            connection,
            worker.tools_tx.subscribe(),
            separate_grants,
            worker.resumable_uploads.clone(),
            move |line| {
                let activity = activity.clone();
                tokio::spawn(async move {
                    let _ = activity.send(Event::Activity(line)).await;
                });
            },
            move |path| {
                let received = received.clone();
                tokio::spawn(async move {
                    let _ = received.send(Event::ReceivedFile(path)).await;
                });
            },
        )
        .await
    };
    let send_audio = async {
        while let Some(packet) = audio_rx.recv().await {
            if grants.borrow().audio
                && let Some(bytes) = packet.encode()
            {
                let _ = connection.send_datagram(bytes.into());
            }
        }
        std::future::pending::<()>().await;
    };
    let result = tokio::select! {
        _ = send_audio => Ok(()),
        _ = monitor_route(connection, &worker.connectivity, &screen_transfer) => Ok(()),
        result = read_input => result,
        result = write_control => result,
        result = serve_tools => result,
        result = send_screens(connection, screen_rx, screen_started) => result,
        result = capture => result.context("Capture worker failed")?,
        _ = connection.closed() => Ok(()),
    };
    result
}

struct DesktopMedia {
    grants: watch::Sender<Grants>,
    clipboard_tx: watch::Sender<Option<String>>,
    audio_tx: mpsc::Sender<Audio>,
    events: mpsc::Sender<Event>,
    separate_grants: bool,
    clipboard_enabled: bool,
    audio_enabled: bool,
    clipboard: Option<String>,
}

impl DesktopMedia {
    fn update_permissions(&mut self, desktop: &mut dyn Desktop) {
        let grants = *self.grants.borrow();
        let clipboard = self.separate_grants && grants.clipboard;
        let audio = self.separate_grants && grants.audio;
        if clipboard != self.clipboard_enabled {
            self.clipboard_enabled = clipboard;
            // Do not send clipboard contents copied before sharing began.
            self.clipboard = if clipboard {
                desktop.clipboard()
            } else {
                self.clipboard_tx.send_replace(None);
                desktop.stop_clipboard();
                None
            };
        }
        if audio != self.audio_enabled {
            self.audio_enabled = audio;
            if audio {
                if let Err(error) = desktop.start_audio(self.audio_tx.clone()) {
                    self.grants.send_modify(|grants| grants.audio = false);
                    let _ = self.events.try_send(Event::Activity(format!(
                        "System audio unavailable: {error:#}"
                    )));
                }
            } else {
                desktop.stop_audio();
            }
        }
    }

    fn set_clipboard(&mut self, desktop: &mut dyn Desktop, text: String) {
        if self.clipboard_enabled
            && self.grants.borrow().clipboard
            && desktop.set_clipboard(text.clone())
        {
            self.clipboard = Some(text);
            self.clipboard_tx.send_replace(None);
        }
    }

    fn poll_clipboard(&mut self, desktop: &mut dyn Desktop) {
        if self.clipboard_enabled
            && self.grants.borrow().clipboard
            && let Some(text) = desktop.clipboard()
            && self.clipboard.as_ref() != Some(&text)
        {
            self.clipboard = Some(text.clone());
            self.clipboard_tx.send_replace(Some(text));
        }
    }
}

#[cfg(test)]
mod clipboard_tests {
    use super::*;
    use crate::Key;
    use std::sync::Mutex;

    struct TestDesktop(String);

    impl Desktop for TestDesktop {
        fn capture(&mut self) -> Result<Frame> {
            unreachable!("clipboard test does not capture the desktop")
        }

        fn input(&mut self, _: Input) -> Result<()> {
            Ok(())
        }

        fn release(&mut self) {}

        fn clipboard(&mut self) -> Option<String> {
            Some(self.0.clone())
        }

        fn set_clipboard(&mut self, text: String) -> bool {
            self.0 = text;
            true
        }
    }

    #[test]
    fn repeated_paste_restores_the_text_after_an_unobserved_local_copy() {
        let (grants, _) = watch::channel(Grants {
            clipboard: true,
            ..Grants::default()
        });
        let mut media = DesktopMedia {
            grants,
            clipboard_tx: watch::channel(None).0,
            audio_tx: mpsc::channel(1).0,
            events: mpsc::channel(1).0,
            separate_grants: true,
            clipboard_enabled: true,
            audio_enabled: false,
            clipboard: Some("helper text".into()),
        };
        let mut desktop = TestDesktop("new local text".into());

        media.set_clipboard(&mut desktop, "helper text".into());
        assert_eq!(desktop.0, "helper text");

        media.grants.send_modify(|grants| grants.clipboard = false);
        media.set_clipboard(&mut desktop, "not granted".into());
        assert_eq!(desktop.0, "helper text");
    }

    struct PasteObserver {
        clipboard: Arc<Mutex<String>>,
        pasted: mpsc::UnboundedSender<String>,
        control_down: bool,
    }

    impl Desktop for PasteObserver {
        fn capture(&mut self) -> Result<Frame> {
            Ok(Frame {
                captured_ms: None,
                width: 1,
                height: 1,
                rgba: vec![0, 0, 0, 255],
            })
        }

        fn input(&mut self, input: Input) -> Result<()> {
            match input {
                Input::Key {
                    key: Key::Control,
                    down,
                } => self.control_down = down,
                Input::Key {
                    key: Key::Letter('v'),
                    down: true,
                } if self.control_down => {
                    self.pasted.send(self.clipboard.lock().unwrap().clone())?;
                }
                _ => {}
            }
            Ok(())
        }

        fn release(&mut self) {
            self.control_down = false;
        }

        fn clipboard(&mut self) -> Option<String> {
            Some(self.clipboard.lock().unwrap().clone())
        }

        fn set_clipboard(&mut self, text: String) -> bool {
            *self.clipboard.lock().unwrap() = text;
            true
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clipboard_precedes_paste_over_a_live_boundary_connection() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(20), async {
            let network = HostOptions {
                relay: false,
                bind_ip: Some("127.0.0.1".parse()?),
                ..Default::default()
            };
            let desktop_clipboard = Arc::new(Mutex::new("نص سابق على الجهاز المستقبِل".into()));
            let (pasted, mut observations) = mpsc::unbounded_channel();
            let mut host = host(network.clone(), {
                let clipboard = desktop_clipboard.clone();
                move || {
                    Ok(Box::new(PasteObserver {
                        clipboard,
                        pasted,
                        control_down: false,
                    }))
                }
            });
            let ticket = loop {
                match host
                    .events
                    .recv()
                    .await
                    .context("Host closed before invitation")?
                {
                    Event::Invitation(ticket) => break ticket,
                    Event::Finished(error) => bail!("Host ended before invitation: {error:?}"),
                    _ => {}
                }
            };
            let helper = viewer_with_tools(ticket, "Clipboard test".into(), network, None);
            loop {
                match host
                    .events
                    .recv()
                    .await
                    .context("Host closed before approval")?
                {
                    Event::Approval {
                        answer,
                        separate_grants,
                        ..
                    } => {
                        ensure!(separate_grants, "Helper did not negotiate clipboard grants");
                        host.set_grants(Grants {
                            clipboard: true,
                            ..Default::default()
                        });
                        answer
                            .send(Approval::Control)
                            .map_err(|_| anyhow!("Helper disconnected"))?;
                        break;
                    }
                    Event::Finished(error) => bail!("Host ended before approval: {error:?}"),
                    _ => {}
                }
            }
            let mut grants = helper.tools.subscribe();
            grants.wait_for(|state| state.clipboard).await?;
            let press_paste = |session: &Session| -> Result<()> {
                for (key, down) in [
                    (Key::Control, true),
                    (Key::Letter('v'), true),
                    (Key::Letter('v'), false),
                    (Key::Control, false),
                ] {
                    session.input(Input::Key { key, down })?;
                }
                Ok(())
            };

            let local_text = "نص عربي\nBoundary clipboard ✓";
            for paste in 1..=2 {
                helper.send_clipboard(local_text.into()).await?;
                press_paste(&helper)?;
                let observed = observations
                    .recv()
                    .await
                    .context("Receiving desktop stopped")?;
                assert_eq!(
                    observed, local_text,
                    "paste {paste} used an outdated clipboard"
                );
                *desktop_clipboard.lock().unwrap() = "نسخة محلية جديدة".into();
            }

            host.set_grants(Grants::default());
            grants.wait_for(|state| !state.clipboard).await?;
            helper
                .send_clipboard("Text without permission".into())
                .await?;
            press_paste(&helper)?;
            assert_eq!(
                observations.recv().await.as_deref(),
                Some("نسخة محلية جديدة")
            );
            Ok(())
        })
        .await
        .context("Loopback clipboard test timed out")?
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ScreenProfile {
    interval_ms: u64,
    jpeg_quality: u8,
    bounds: Option<(u32, u32)>,
    grayscale: bool,
}

struct ScreenSettings {
    jpeg: bool,
    regions: bool,
    quality: watch::Receiver<Option<ScreenQuality>>,
    connectivity: watch::Receiver<Connectivity>,
}

impl ScreenProfile {
    fn for_quality(requested: Option<ScreenQuality>, slow: bool) -> Self {
        use ScreenQuality::*;
        let (interval_ms, jpeg_quality, bounds, grayscale) = match (requested, slow) {
            (Some(High), _) => (83, 84, None, false),
            (Some(Low), _) | (Some(Auto), true) => (167, 48, Some((1280, 800)), false),
            (Some(BlackAndWhite), _) => (167, 52, Some((1280, 800)), true),
            (Some(Medium | Auto), _) | (None, _) => (125, crate::JPEG_QUALITY, None, false),
        };
        Self {
            interval_ms,
            jpeg_quality,
            bounds,
            grayscale,
        }
    }
}

#[derive(Default)]
struct CaptureCadence {
    unchanged: u8,
}

impl CaptureCadence {
    fn observe(&mut self, changed: bool, interval_ms: u64) -> Duration {
        if changed {
            self.unchanged = 0;
        } else {
            self.unchanged = self.unchanged.saturating_add(1).min(8);
        }
        let multiplier = 1 + u64::from(self.unchanged / 2);
        Duration::from_millis((interval_ms * multiplier).min(500))
    }
}

#[test]
fn static_picture_backs_off_but_resumes_on_change() {
    let mut cadence = CaptureCadence::default();
    for _ in 0..20 {
        cadence.observe(false, 125);
    }
    assert_eq!(cadence.observe(false, 125), Duration::from_millis(500));
    assert_eq!(cadence.observe(true, 125), Duration::from_millis(125));
}

#[test]
fn input_is_dispatched_while_capture_is_blocked() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone)]
    struct Probe {
        count: Arc<AtomicUsize>,
        started: std::sync::mpsc::Sender<()>,
        stop: CancellationToken,
    }
    impl Desktop for Probe {
        fn capture_factory(&self) -> Result<Option<crate::CaptureFactory>> {
            let source = self.clone();
            Ok(Some(Box::new(move || Ok(Box::new(source)))))
        }
        fn capture(&mut self) -> Result<Frame> {
            self.started.send(())?;
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.count.load(Ordering::Acquire) < 2 {
                anyhow::ensure!(Instant::now() < deadline, "input waited for capture");
                std::thread::sleep(Duration::from_millis(5));
            }
            self.stop.cancel();
            Ok(Frame {
                captured_ms: None,
                width: 1,
                height: 1,
                rgba: vec![0; 4],
            })
        }
        fn input(&mut self, _: Input) -> Result<()> {
            self.count.fetch_add(1, Ordering::Release);
            Ok(())
        }
        fn release(&mut self) {}
    }

    let (started, capturing) = std::sync::mpsc::channel();
    let cancel = CancellationToken::new();
    let probe = Probe {
        count: Arc::default(),
        started,
        stop: cancel.clone(),
    };
    let (tx, rx) = mpsc::channel(4);
    let sender = std::thread::spawn(move || {
        capturing.recv_timeout(Duration::from_secs(5)).unwrap();
        for event in [Input::Move { x: 0.5, y: 0.5 }, Input::Text("a".into())] {
            tx.blocking_send((1, DesktopCommand::Input(event))).unwrap();
        }
    });
    desktop_loop(
        || Ok(Box::new(probe)),
        rx,
        watch::channel(Permission {
            allowed: true,
            generation: 1,
        })
        .1,
        watch::channel(None).0,
        cancel,
        DesktopMedia {
            grants: watch::channel(Grants::default()).0,
            clipboard_tx: watch::channel(None).0,
            audio_tx: mpsc::channel(1).0,
            events: mpsc::channel(1).0,
            separate_grants: true,
            clipboard_enabled: false,
            audio_enabled: false,
            clipboard: None,
        },
        ScreenSettings {
            jpeg: true,
            regions: true,
            quality: watch::channel(None).1,
            connectivity: watch::channel(Connectivity::default()).1,
        },
    )
    .unwrap();
    sender.join().unwrap();
}

fn desktop_loop<F>(
    factory: F,
    mut input: mpsc::Receiver<(u64, DesktopCommand)>,
    permission: watch::Receiver<Permission>,
    screens: watch::Sender<Option<Arc<Screen>>>,
    cancel: CancellationToken,
    mut media: DesktopMedia,
    ScreenSettings {
        jpeg,
        regions,
        mut quality,
        mut connectivity,
    }: ScreenSettings,
) -> Result<()>
where
    F: FnOnce() -> Result<Box<dyn Desktop>>,
{
    struct Release(Box<dyn Desktop>);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.release();
        }
    }
    let mut desktop = Release(factory()?);
    use std::sync::atomic::{AtomicBool, Ordering};
    let wake = AtomicBool::new(false);
    let mut capture_at = Instant::now();
    let mut cadence = CaptureCadence::default();
    let mut last_frame: Option<Arc<Frame>> = None;
    let mut high_latency = false;
    let mut slow_screen_until = None;
    let mut profile = ScreenProfile::for_quality(None, false);
    let mut capture = |source: &mut dyn Desktop| -> Result<Duration> {
        if wake.swap(false, Ordering::Relaxed) && cadence.unchanged >= 2 {
            cadence = CaptureCadence::default();
            capture_at = Instant::now();
        }
        let connectivity_changed = connectivity.has_changed().unwrap_or(false);
        let slowdown_elapsed = slow_screen_until.is_some_and(|until| until <= Instant::now());
        if quality.has_changed().unwrap_or(false) || connectivity_changed || slowdown_elapsed {
            if slowdown_elapsed {
                slow_screen_until = None;
            }
            if connectivity_changed {
                let connection = connectivity.borrow_and_update();
                if let Some(rtt) = connection.rtt {
                    high_latency =
                        rtt >= Duration::from_millis(if high_latency { 250 } else { 450 });
                }
                if connection.screen_slow {
                    slow_screen_until = Some(Instant::now() + Duration::from_secs(5));
                }
            }
            let slow_screen = slow_screen_until.is_some_and(|until| until > Instant::now());
            let requested = *quality.borrow_and_update();
            let mut next = ScreenProfile::for_quality(requested, high_latency || slow_screen);
            if regions && !high_latency && !slow_screen && next.bounds.is_none() {
                next.interval_ms = if requested == Some(ScreenQuality::High) {
                    16
                } else {
                    33
                };
            }
            if next != profile {
                profile = next;
                last_frame = None;
                cadence = CaptureCadence::default();
                capture_at = Instant::now();
            }
        }
        let capture_started = Instant::now();
        if capture_started >= capture_at {
            let time = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_millis() as u64);
            let mut frame = source.capture()?;
            frame.captured_ms = time;
            let frame = Arc::new(frame);
            // Dedupe BEFORE the encoder. `send_screens` dedupes too, but
            // only after the expensive part: a still desktop otherwise costs
            // a full-screen JPEG or PNG encode eight times a second for the
            // whole life of the session, on the machine being controlled.
            // The compare is a memcmp and the move below keeps it copy-free.
            let unchanged = last_frame.as_ref().is_some_and(|last| {
                last.width == frame.width && last.height == frame.height && last.rgba == frame.rgba
            });
            if !unchanged {
                let encoded = Arc::new(if regions {
                    Screen::Regions(region::Snapshot {
                        frame: frame.clone(),
                        profile,
                    })
                } else {
                    Screen::Encoded(if jpeg {
                        frame.encode_jpeg_with(
                            profile.jpeg_quality,
                            profile.grayscale,
                            profile.bounds,
                        )?
                    } else {
                        frame.encode()?
                    })
                });
                if !cancel.is_cancelled() {
                    screens.send_replace(Some(encoded));
                }
                last_frame = Some(frame);
            }
            capture_at = capture_started + cadence.observe(!unchanged, profile.interval_ms);
        }
        Ok(capture_at
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(8)))
    };
    let mut last_input = Instant::now();
    let mut clipboard_at = Instant::now();
    let mut generation = permission.borrow().generation;
    let capture_factory = desktop.0.capture_factory()?;
    let mut dispatch = |desktop: &mut Release| -> Result<()> {
        let current = *permission.borrow();
        if current.generation != generation || last_input.elapsed() > Duration::from_secs(2) {
            desktop.0.release();
            last_input = Instant::now();
        }
        generation = current.generation;
        media.update_permissions(&mut *desktop.0);
        for _ in 0..128 {
            let Ok((epoch, event)) = input.try_recv() else {
                break;
            };
            if cancel.is_cancelled() {
                break;
            }
            match event {
                DesktopCommand::Clipboard(text) => media.set_clipboard(&mut *desktop.0, text),
                DesktopCommand::Input(input) => {
                    let current = *permission.borrow();
                    if matches!(input, Input::Release) {
                        desktop.0.release();
                    } else if current.allowed && current.generation == epoch {
                        desktop.0.input(input)?;
                        // Wake the capture cadence on accepted input, including
                        // a desktop backed off because it was static.
                        wake.store(true, Ordering::Relaxed);
                    }
                    last_input = Instant::now();
                }
            }
        }
        if cancel.is_cancelled() {
            return Ok(());
        }
        if Instant::now() >= clipboard_at {
            media.poll_clipboard(&mut *desktop.0);
            clipboard_at = Instant::now() + Duration::from_millis(250);
        }
        Ok(())
    };
    let pause = Duration::from_millis(8);
    if let Some(open_capture) = capture_factory {
        let stop = cancel.child_token();
        std::thread::scope(|scope| -> Result<()> {
            let worker = scope.spawn(|| -> Result<()> {
                let _stop_on_exit = stop.clone().drop_guard();
                let mut source = open_capture()?;
                while !stop.is_cancelled() {
                    std::thread::sleep(capture(&mut *source)?);
                }
                Ok(())
            });
            let input_result = (|| -> Result<()> {
                let _stop_on_exit = stop.clone().drop_guard();
                while !stop.is_cancelled() {
                    dispatch(&mut desktop)?;
                    std::thread::sleep(pause);
                }
                Ok(())
            })();
            desktop.0.release();
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("Screen capture thread panicked"))??;
            input_result
        })
    } else {
        while !cancel.is_cancelled() {
            dispatch(&mut desktop)?;
            std::thread::sleep(capture(&mut *desktop.0)?);
        }
        Ok(())
    }
}
/// How long one screen may take to reach the helper before it is given up.
/// A whole screen is several hundred kilobytes, and on a slow uplink, such as
/// a cellular one through a relay, it can take seconds. Giving up sooner threw
/// away nearly every screen there and left the helper looking at a still
/// picture. Only the newest screen is ever waiting, so a slow link gets fewer
/// screens rather than late ones.
const SCREEN_DEADLINE: Duration = Duration::from_secs(15);

async fn send_screens(
    connection: &Connection,
    mut screens: watch::Receiver<Option<Arc<Screen>>>,
    screen_started: watch::Sender<Option<Instant>>,
) -> Result<()> {
    let mut last: Option<Arc<Screen>> = None;
    let mut retry = false;
    let mut serial = 0u64;
    loop {
        if retry {
            // After a timeout, a static desktop may have no new capture.
            // Retry the latest screen with a bounded pause in case the peer
            // repeatedly stops the stream.
            tokio::time::sleep(Duration::from_millis(250)).await;
        } else {
            screens.changed().await?;
        }
        let bytes = screens
            .borrow_and_update()
            .clone()
            .context("Missing screen")?;
        // A still screen is captured eight times a second; sending the same
        // picture again only costs the link.
        if !retry && last.as_ref().is_some_and(|last| Arc::ptr_eq(last, &bytes)) {
            retry = false;
            continue;
        }
        serial += 1;
        let payload;
        let wire_bytes = match &*bytes {
            Screen::Encoded(data) => data.as_slice(),
            Screen::Regions(_) => {
                let current = bytes.clone();
                let base = if retry { None } else { last.clone() };
                payload = tokio::task::spawn_blocking(move || {
                    let Screen::Regions(current) = &*current else {
                        unreachable!()
                    };
                    current.encode(
                        base.as_deref().and_then(|item| match item {
                            Screen::Regions(old) => Some(old),
                            _ => None,
                        }),
                        serial,
                    )
                })
                .await??;
                &payload
            }
        };
        let mut stream = connection.open_uni().await?;
        screen_started.send_replace(Some(Instant::now()));
        let result = tokio::time::timeout(SCREEN_DEADLINE, async {
            match stream.write_all(wire_bytes).await {
                Err(iroh::endpoint::WriteError::Stopped(_)) => return Ok(false),
                other => other?,
            }
            stream.finish()?;
            if matches!(&*bytes, Screen::Regions(_)) {
                // Advance the delta base only after the receiver reconstructed this exact frame.
                loop {
                    let mut ack = connection.accept_uni().await?;
                    let data = ack.read_to_end(8).await?;
                    if data.as_slice() == serial.to_le_bytes() {
                        return Ok(true);
                    }
                }
            }
            Ok::<_, anyhow::Error>(stream.stopped().await?.is_none())
        })
        .await;
        screen_started.send_replace(None);
        retry = true;
        match result {
            Ok(result) => {
                if result? {
                    last = Some(bytes);
                    retry = false;
                }
            }
            Err(_) => {
                let _ = stream.reset(1u8.into());
            }
        }
    }
}
fn viewer_network_options(invitation: &Invitation, mut options: HostOptions) -> HostOptions {
    let advertised = invitation
        .address
        .relay_urls()
        .next()
        .map(ToString::to_string);
    if advertised.is_none() {
        options.relay = false;
        options.relay_url = None;
    } else if options.relay && options.relay_url.is_none() {
        options.relay_url = advertised;
    }
    options
}
async fn run_viewer(
    worker: &mut Worker,
    ticket: String,
    name: String,
    options: HostOptions,
    key: Option<iroh::SecretKey>,
    tools: bool,
) -> Result<()> {
    let invitation = Invitation::decode(&ticket)?;
    // A host without a relay address must not cause the helper to use public relays.
    // For a relayed ticket, use its advertised relay rather than adding n0 defaults.
    let options = viewer_network_options(&invitation, options);
    ensure!(
        !name.trim().is_empty() && name.len() <= 80 && !name.chars().any(char::is_control),
        "Enter a helper name of at most 80 bytes"
    );
    worker
        .emit(Event::Status(
            "Connecting to the person needing help".into(),
        ))
        .await?;
    let endpoint = endpoint_with(&options, key, Lookup::Off).await?;
    let _endpoint_guard = EndpointGuard(endpoint.clone());
    let connection = tokio::time::timeout(
        Duration::from_secs(25),
        endpoint.connect(invitation.address, wire::ALPN),
    )
    .await
    .context(ConnectionFailure::TimedOut)??;
    let guard = Close(connection.clone());
    let (mut send, recv) = connection.open_bi().await?;
    wire::write(
        &mut send,
        &Message::Hello {
            version: 1,
            secret: invitation.secret,
            name,
            tools,
            jpeg: true,
            regions: true,
            separate_grants: tools,
        },
    )
    .await?;
    let result = watch_session(worker, &connection, send, recv).await;
    drop(guard);
    endpoint.close().await;
    result
}
/// The helper's side of a session once its request is on the wire: wait to
/// be let in, then show screens, send input and keep the session alive.
/// Shared by invitations and unattended connections.
pub(crate) async fn watch_session(
    worker: &mut Worker,
    connection: &Connection,
    mut send: iroh::endpoint::SendStream,
    mut recv: iroh::endpoint::RecvStream,
) -> Result<()> {
    worker
        .emit(Event::Status(
            "Checking authorization on the remote computer".into(),
        ))
        .await?;
    let grant: Message = tokio::time::timeout(Duration::from_secs(65), async {
        match wire::read(&mut recv).await? {
            Message::Pending => {
                worker
                    .emit(Event::Status(
                        "Waiting for the person to approve sharing".into(),
                    ))
                    .await?;
                wire::read(&mut recv).await
            }
            grant => Ok(grant),
        }
    })
    .await
    .context(ConnectionFailure::ApprovalTimedOut)??;
    let (control, tools, grants, screen_quality, extended_keys, upload_resume, file_integrity) =
        match grant {
            Message::Granted {
                control,
                tools,
                grants,
                screen_quality,
                extended_keys,
                upload_resume,
                file_integrity,
            } => (
                control,
                tools,
                grants,
                screen_quality == Some(true),
                extended_keys == Some(true),
                upload_resume == Some(true),
                file_integrity == Some(true),
            ),
            Message::Refused(reason) => bail!("{reason}"),
            _ => return Err(ConnectionFailure::Declined.into()),
        };
    // Only a host that answered about tools serves them. One that did not is
    // older than they are, and a request sent to it would wait on a stream
    // nothing reads.
    if let Some(allowed) = tools {
        worker
            .tools_tx
            .send_replace(grants.unwrap_or_else(|| Grants::legacy(allowed)));
        worker.client.send_replace(Some(tools::Client::new(
            connection.clone(),
            worker.tools_tx.subscribe(),
            grants.is_some(),
            upload_resume,
            file_integrity,
        )));
    }
    let _forget = ForgetClient(&worker.client);
    worker
        .emit(Event::Connected {
            peer: connection.remote_id().to_string(),
            control,
            screen_quality,
            extended_keys,
        })
        .await?;
    let events = worker.events.clone();
    let tools_tx = worker.tools_tx.clone();
    let read_control = async {
        loop {
            match wire::read::<Message>(&mut recv).await? {
                Message::Control(value) => {
                    events.send(Event::Control(value)).await?;
                }
                Message::Tools(value) if tools.is_some() => {
                    tools_tx.send_replace(Grants::legacy(value));
                    events.send(Event::Tools(value)).await?;
                }
                Message::Grants(value) if grants.is_some() => {
                    tools_tx.send_replace(value);
                    events.send(Event::Tools(value.tools)).await?;
                }
                Message::Clipboard(text) if grants.is_some() => {
                    if tools_tx.borrow().clipboard {
                        events.send(Event::Clipboard(text)).await?;
                    }
                }
                Message::Paired { machine, name } => {
                    events.send(Event::Paired { machine, name }).await?;
                }
                _ => bail!("Unexpected host message"),
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    let write_input = async {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            let message = tokio::select! {
                event = worker.input.recv() => match event.context("Window closed")? {
                    DesktopCommand::Input(input) => Message::Input(input),
                    DesktopCommand::Clipboard(text) => {
                        if !tools_tx.borrow().clipboard { continue; }
                        let Some(message) = wire::clipboard_message(text) else { continue; };
                        message
                    }
                },
                _ = tick.tick() => Message::Ping,
                changed = worker.screen_quality.changed(), if screen_quality => {
                    changed?;
                    let quality = *worker.screen_quality.borrow_and_update();
                    let Some(quality) = quality else { continue; };
                    Message::ScreenQuality(quality)
                }
            };
            tokio::time::timeout(Duration::from_secs(3), wire::write(&mut send, &message))
                .await
                .context(ConnectionFailure::InputStalled)??;
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    let read_audio = async {
        if grants.is_none() {
            return std::future::pending::<Result<()>>().await;
        }
        loop {
            let bytes = connection.read_datagram().await?;
            if tools_tx.borrow().audio
                && let Some(packet) = Audio::decode(&bytes)
            {
                let _ = worker.audio.try_send(packet);
            }
        }
    };
    let (screen_started, screen_transfer) = watch::channel(None);
    let read_frames = async {
        loop {
            let mut stream = connection.accept_uni().await?;
            screen_started.send_replace(Some(Instant::now()));
            let received = tokio::time::timeout(
                SCREEN_DEADLINE,
                stream.read_to_end(wire::MAX_FRAME + region::HEADER),
            )
            .await;
            screen_started.send_replace(None);
            let bytes = match received {
                Ok(Ok(bytes)) => bytes,
                Ok(Err(iroh::endpoint::ReadToEndError::Read(
                    iroh::endpoint::ReadError::Reset(_),
                ))) => continue,
                Ok(Err(error)) => return Err(error.into()),
                Err(_) => {
                    let _ = stream.stop(1u8.into());
                    continue;
                }
            };
            let serial = region::serial(&bytes);
            let base = worker.frames.borrow().clone();
            let frame = tokio::task::spawn_blocking(move || region::decode(&bytes, base)).await??;
            worker.frames.send_replace(Some(Arc::new(frame)));
            if let Some(serial) = serial {
                let mut ack = connection.open_uni().await?;
                ack.write_all(&serial.to_le_bytes()).await?;
                ack.finish()?;
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    let result = tokio::select! {
        _ = monitor_route(connection, &worker.connectivity, &screen_transfer) => Ok(()),
        result = read_control => result,
        result = write_input => result,
        result = read_frames => result,
        result = read_audio => result,
        _ = connection.closed() => Ok(()),
    };
    // A route observer can complete as soon as QUIC closes. Preserve the
    // transport error for the reconnect policy regardless of which future
    // observed it first, while honoring an explicit end from the host.
    match connection.close_reason() {
        Some(iroh::endpoint::ConnectionError::ApplicationClosed(close))
            if close.error_code == 0u8.into() && close.reason.as_ref() == b"Session ended" =>
        {
            Ok(())
        }
        Some(error) => Err(error.into()),
        None => result,
    }
}

#[cfg(test)]
mod relay_tests {
    use super::*;

    #[tokio::test]
    async fn stopped_frame_is_retried_without_a_new_capture() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(15), async {
            let host = endpoint(&HostOptions {
                relay: false,
                bind_ip: Some("127.0.0.1".parse()?),
                ..Default::default()
            })
            .await?;
            let viewer = endpoint(&HostOptions {
                relay: false,
                ..Default::default()
            })
            .await?;
            let _host_guard = EndpointGuard(host.clone());
            let _viewer_guard = EndpointGuard(viewer.clone());
            let (sender, receiver) = tokio::try_join!(
                async {
                    viewer
                        .connect(host.addr(), wire::ALPN)
                        .await
                        .map_err(anyhow::Error::from)
                },
                async {
                    host.accept()
                        .await
                        .context("Listener closed")?
                        .await
                        .map_err(anyhow::Error::from)
                },
            )?;
            let (publish, screens) = watch::channel(None);
            let (started, _) = watch::channel(None);
            let frame = Arc::new(vec![42; 4 * 1024 * 1024]);
            publish.send_replace(Some(Arc::new(Screen::Encoded((*frame).clone()))));
            tokio::select! {
                result = send_screens(&sender, screens, started) => {
                    bail!("Screen sender ended before retry: {result:?}");
                }
                result = async {
                    let mut first = receiver.accept_uni().await?;
                    first.stop(1u8.into())?;
                    let mut second = receiver.accept_uni().await?;
                    let received = second.read_to_end(wire::MAX_FRAME).await?;
                    ensure!(received == *frame, "Retried frame contents changed");
                    Ok::<(), anyhow::Error>(())
                } => result,
            }
        })
        .await
        .context("Static screen retry timed out")?
    }

    #[test]
    fn relay_urls_reject_other_protocols_and_embedded_secrets() {
        for bad in [
            "turn:relay.example",
            "ftp://relay.example",
            "https://user:secret@relay.example",
            "https://relay.example?token=secret",
            "https://relay.example/#secret",
        ] {
            assert!(parse_relay_url(bad).is_err());
        }
        assert!(parse_relay_url("https://relay.example").is_ok());
        assert!(parse_relay_url("http://127.0.0.1:3340").is_ok());
    }

    #[tokio::test]
    async fn private_host_advertises_only_bound_address_and_disables_helper_relay() -> Result<()> {
        let ip = "127.0.0.1".parse()?;
        let endpoint = endpoint(&HostOptions {
            relay: false,
            relay_url: None,
            bind_ip: Some(ip),
            directory: None,
        })
        .await?;
        let _guard = EndpointGuard(endpoint.clone());
        let address = endpoint.addr();
        ensure!(
            address.relay_urls().next().is_none(),
            "Private host advertised a relay"
        );
        let ips: Vec<_> = address.ip_addrs().collect();
        ensure!(
            !ips.is_empty() && ips.iter().all(|addr| addr.ip() == ip),
            "Private host advertised another interface"
        );
        let invitation = Invitation {
            version: 1,
            address,
            secret: [0; 32],
            expires: wire::now() + 60,
        };
        let viewer = viewer_network_options(&invitation, HostOptions::default());
        ensure!(
            !viewer.relay && viewer.relay_url.is_none(),
            "Private ticket enabled helper relay"
        );
        Ok(())
    }

    #[tokio::test]
    #[ignore = "contacts public n0 relays; run explicitly"]
    async fn public_relay_carries_a_frame_without_direct_ip_transport() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(45), async {
            let host = Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Default)
                .clear_ip_transports()
                .alpns(vec![wire::ALPN.to_vec()])
                .bind()
                .await?;
            let _host_guard = EndpointGuard(host.clone());
            let viewer = Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Default)
                .clear_ip_transports()
                .bind()
                .await?;
            let _viewer_guard = EndpointGuard(viewer.clone());
            host.online().await;
            viewer.online().await;
            let address = host.addr();
            ensure!(
                address.ip_addrs().next().is_none(),
                "Test must not use a direct address"
            );
            let (sender, receiver) = tokio::try_join!(
                async {
                    viewer
                        .connect(address, wire::ALPN)
                        .await
                        .map_err(anyhow::Error::from)
                },
                async {
                    host.accept()
                        .await
                        .context("Listener closed")?
                        .await
                        .map_err(anyhow::Error::from)
                },
            )?;
            let _sender_guard = Close(sender.clone());
            let _receiver_guard = Close(receiver.clone());
            let expected = Frame {
                captured_ms: None,
                width: 2,
                height: 1,
                rgba: vec![12, 34, 56, 255, 7, 8, 9, 255],
            };
            let encoded = expected.encode()?;
            let ((), frame) = tokio::try_join!(
                async {
                    let mut stream = sender.open_uni().await?;
                    stream.write_all(&encoded).await?;
                    stream.finish()?;
                    stream.stopped().await?;
                    Ok::<(), anyhow::Error>(())
                },
                async {
                    let mut stream = receiver.accept_uni().await?;
                    Frame::decode(&stream.read_to_end(wire::MAX_FRAME).await?)
                },
            )?;
            ensure!(frame.rgba == expected.rgba, "Relay corrupted the screen");
            ensure!(
                route_snapshot(&sender).0 == Route::Relay,
                "Expected observed relay route"
            );
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("Public relay test timed out")?
    }
}
