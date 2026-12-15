#[path = "delta.rs"]
mod delta;
#[path = "hybrid.rs"]
mod hybrid;
#[path = "progressive.rs"]
pub(crate) mod progressive;
pub(crate) fn hybrid_enabled() -> bool {
    std::env::var("ORAXDESK_HYBRID").is_ok_and(|s| s == "1")
}
#[path = "network.rs"]
mod network;
#[path = "streaming.rs"]
mod streaming;
use crate::{
    Audio, ConnectionFailure, Desktop, Frame, Grants, Input, Invitation, ScreenQuality, tools,
    wire::{self, Message},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use iroh::{
    Endpoint, RelayMode,
    endpoint::{Connection, presets},
};
use std::sync::atomic::{AtomicU64, Ordering};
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
    pub network: network::Network,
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
    Refresh,
    Input(Input),
    Clipboard(String),
}

pub struct Session {
    pub video: mpsc::Receiver<crate::VideoUpdate>,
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

    /// Best effort. Never crowd a key release out of the input channel.
    pub fn request_full_picture(&self) {
        if self.input.capacity() > 8 {
            let _ = self.input.try_send(DesktopCommand::Refresh);
        }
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
    video: mpsc::Sender<crate::VideoUpdate>,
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
    let (video_tx, video) = mpsc::channel(1);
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
            video,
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
            video: video_tx,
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
    endpoint_with_port(options, key, lookup, None).await
}

pub(crate) async fn endpoint_with_port(
    options: &HostOptions,
    key: Option<iroh::SecretKey>,
    lookup: Lookup,
    preferred_port: Option<u16>,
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
    if let Some(port) = preferred_port {
        ensure!(options.bind_ip.is_none() && matches!(lookup, Lookup::ResolveDirectory));
        builder = builder.bind_addr(std::net::SocketAddr::from(([0, 0, 0, 0], port)))?;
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
    #[cfg(test)]
    if options.relay && std::env::var_os("P63_RELAY_ONLY").is_some() {
        builder = builder.clear_ip_transports();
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
#[cfg(test)]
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
    demand: Option<&AtomicU64>,
    feedback: Option<&watch::Receiver<streaming::Feedback>>,
) {
    let mut policy = network::Policy::default();
    let mut identity = None;
    let mut previous = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = connection.closed() => return,
            _ = tick.tick() => {}
        }
        let paths = connection.paths();
        let selected = paths.iter().find(|p| p.is_selected());
        let key = selected
            .as_ref()
            .map(|p| (p.id(), p.remote_addr().clone(), p.local_addr().clone()));
        if key != identity {
            policy.reset();
            identity = key;
        }
        let (route, sample) = match selected {
            Some(p) => {
                let route = if p.is_ip() {
                    Route::Direct
                } else if p.is_relay() {
                    Route::Relay
                } else {
                    Route::Unknown
                };
                let st = p.stats();
                (
                    route,
                    Some(network::Sample {
                        offered: demand
                            .map(|d| d.load(Ordering::Relaxed))
                            .unwrap_or_default(),
                        rtt: st.rtt,
                        sent: st.sent_packets.saturating_sub(st.sent_plpmtud_probes),
                        lost: st.lost_packets.saturating_sub(st.lost_plpmtud_probes),
                        bytes: st.sent_bytes,
                        estimate: st.bandwidth_estimate,
                        cwnd: st.cwnd,
                    }),
                )
            }
            None => (Route::Unknown, None),
        };
        let rtt = sample.map(|s| s.rtt);
        let blocked = screen_started
            .borrow()
            .map(|start| start.elapsed())
            .unwrap_or_default();
        let screen_slow = blocked.saturating_sub(rtt.unwrap_or_default()) >= Duration::from_secs(1);
        let now = Instant::now();
        let ack = feedback.and_then(|rx| {
            let (serial, recover) = *rx.borrow();
            (!recover).then_some(serial)
        });
        let dt = now.duration_since(previous);
        let network = match ack {
            Some(_) => policy.observe_with_ack(sample, dt, blocked, ack),
            None => policy.observe(sample, dt, blocked),
        };
        previous = now;
        updates.send_modify(|info| {
            info.route = Some(route);
            info.rtt = rtt;
            info.screen_slow = screen_slow;
            info.network = network;
        });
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
            let (name, tools, jpeg, pipeline_v1, delta_v1, avc_v1, progressive_v1, separate_grants) =
                wire::validate_hello(wire::read(&mut recv).await?, &invite)?;
            Ok::<_, anyhow::Error>((
                guard,
                send,
                recv,
                name,
                tools,
                jpeg,
                pipeline_v1,
                delta_v1,
                avc_v1,
                progressive_v1,
                separate_grants,
            ))
        };
        let Ok(Ok((
            guard,
            mut send,
            recv,
            name,
            tools,
            jpeg,
            pipeline_v1,
            delta_v1,
            avc_v1,
            progressive_v1,
            separate_grants,
        ))) = tokio::time::timeout(Duration::from_secs(5), handshake).await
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
            pipeline_v1,
            delta_v1,
            avc_v1,
            progressive_v1,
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
    pipeline_v1: bool,
    delta_v1: bool,
    avc_v1: Option<bool>,
    progressive_v1: Option<bool>,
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
    send.set_priority(2)?;
    let (ack_tx, ack_rx) = watch::channel((0, false));
    let observed_ack = ack_rx.clone();
    let delta_v1 = delta_v1 && jpeg && pipeline_v1;
    let progressive = progressive_v1 == Some(true) && delta_v1 && progressive::enabled();
    let focus = AtomicU64::new(5000);
    let agreement = crate::AvcV1::negotiate(avc_v1, Some(hybrid_enabled()), delta_v1);
    let (raw_tx, raw_rx) = watch::channel(None);
    let (screen_tx, screen_rx) = watch::channel(None::<Arc<Vec<u8>>>);
    let (screen_started, screen_transfer) = watch::channel(None);
    let (quality_tx, quality_rx) = watch::channel(None);
    let connectivity = worker.connectivity.subscribe();
    let network_rx = connectivity.clone();
    let demand = Arc::new(AtomicU64::new(0));
    let encoded_bytes = demand.clone();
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
                agreement,
                raw: delta_v1.then_some(raw_tx),
                jpeg,
                quality: quality_rx,
                encoded_bytes,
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
            refresh_v1: delta_v1.then_some(true),
            upload_resume: (separate_grants && worker.resumable_uploads.is_some()).then_some(true),
            file_integrity: separate_grants.then_some(true),
            pipeline_v1: pipeline_v1.then_some(true),
            delta_v1: delta_v1.then_some(true),
            avc_v1: agreement.map(|_| true),
            progressive_v1: progressive.then_some(true),
        },
    )
    .await?;
    worker
        .emit(Event::Connected {
            peer,
            control: allowed,
            screen_quality: jpeg,
        })
        .await?;
    // Ignore the initial false UI value; subsequent changes are local permission decisions.
    worker.control.borrow_and_update();
    let read_input = async {
        let mut last_refresh: Option<Instant> = None;
        loop {
            let message: Message =
                tokio::time::timeout(Duration::from_secs(5), wire::read(&mut recv))
                    .await
                    .context("Helper stopped responding")??;
            match message {
                Message::Ping => {}
                Message::RequestFullPicture if delta_v1 => {
                    if last_refresh.is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
                        && input_tx.capacity() > 8
                        && input_tx.try_send((0, DesktopCommand::Refresh)).is_ok()
                    {
                        last_refresh = Some(Instant::now());
                    }
                }
                Message::ScreenAck { serial, recover } if pipeline_v1 => {
                    ack_tx.send_if_modified(|v| {
                        if serial > v.0 {
                            *v = (serial, recover);
                            true
                        } else {
                            false
                        }
                    });
                }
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
                        if progressive && let Input::Move { y, .. } = &input {
                            focus.store((*y * 10000.0) as u64, Ordering::Relaxed);
                        }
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
        _ = monitor_route(connection, &worker.connectivity, &screen_transfer,Some(&demand),Some(&observed_ack)) => Ok(()),
        result = read_input => result,
        result = write_control => result,
        result = serve_tools => result,
        result = async {
            if delta_v1 {streaming::send_adaptive(connection,raw_rx,screen_started,ack_rx,network_rx,progressive.then_some(&focus)).await} else if pipeline_v1 { streaming::send_adaptive(connection,screen_rx,screen_started,ack_rx,network_rx,None).await }
            else {send_screens(connection, screen_rx, screen_started).await}
        } => result,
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
    video_allowed: bool,
    interval_ms: u64,
    jpeg_quality: u8,
    bounds: Option<(u32, u32)>,
    grayscale: bool,
}

struct ScreenSettings {
    agreement: Option<crate::AvcV1>,
    raw: Option<watch::Sender<Option<Arc<delta::Raw>>>>,
    encoded_bytes: Arc<AtomicU64>,
    jpeg: bool,
    quality: watch::Receiver<Option<ScreenQuality>>,
    connectivity: watch::Receiver<Connectivity>,
}

impl ScreenProfile {
    fn for_quality(requested: Option<ScreenQuality>, slow: bool) -> Self {
        use ScreenQuality::*;
        let (interval_ms, jpeg_quality, bounds, grayscale) = match (requested, slow) {
            (Some(High), _) => (83, 84, None, false),
            (Some(Low), _) | (Some(Auto) | None, true) => (167, 48, Some((1280, 800)), false),
            (Some(BlackAndWhite), _) => (167, 52, Some((1280, 800)), true),
            (Some(Medium | Auto), _) | (None, _) => (125, crate::JPEG_QUALITY, None, false),
        };
        Self {
            video_allowed: !matches!(requested, Some(High | BlackAndWhite)),
            interval_ms,
            jpeg_quality,
            bounds,
            grayscale,
        }
    }
}

// An interaction can precede the next normal sample by almost a full period.
// Bound the extra work to a short burst and never override a manual quality,
// an encoder's pacing, or a congested path.
#[derive(Default)]
struct InteractionPacing {
    active_until: Option<Instant>,
    earliest: Option<Instant>,
}

impl InteractionPacing {
    fn note(&mut self, input: &Input, now: Instant) {
        if matches!(
            input,
            Input::Text(_)
                | Input::Key { down: true, .. }
                | Input::Scroll { .. }
                | Input::Button { .. }
        ) {
            self.active_until = Some(now + Duration::from_millis(350));
        }
    }
    fn enabled(
        &self,
        now: Instant,
        quality: Option<ScreenQuality>,
        pressure: u8,
        adaptive: u64,
    ) -> bool {
        adaptive == 0
            && pressure == 0
            && matches!(quality, None | Some(ScreenQuality::Auto))
            && self.active_until.is_some_and(|until| now < until)
    }
    fn next(&mut self, now: Instant, interval: u64) -> Instant {
        let next = now + Duration::from_millis(interval.min(83));
        self.earliest = Some(next);
        next
    }
}

#[test]
fn interaction_pacing_is_bounded_and_respects_manual_selection() {
    let now = Instant::now();
    let mut burst = InteractionPacing::default();
    burst.note(&Input::Move { x: 0.5, y: 0.5 }, now);
    assert!(!burst.enabled(now, None, 0, 0));
    burst.note(&Input::Text("ن".into()), now);
    assert!(burst.enabled(now, Some(ScreenQuality::Auto), 0, 0));
    assert!(!burst.enabled(now, Some(ScreenQuality::Medium), 0, 0));
    assert!(!burst.enabled(now, None, 1, 0));
    assert!(!burst.enabled(now, None, 0, 125));
    assert_eq!(burst.next(now, 125), now + Duration::from_millis(83));
    assert!(!burst.enabled(now + Duration::from_millis(350), None, 0, 0));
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

fn desktop_loop<F>(
    factory: F,
    mut input: mpsc::Receiver<(u64, DesktopCommand)>,
    permission: watch::Receiver<Permission>,
    screens: watch::Sender<Option<Arc<Vec<u8>>>>,
    cancel: CancellationToken,
    mut media: DesktopMedia,
    ScreenSettings {
        agreement,
        raw,
        encoded_bytes,
        jpeg,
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
    let mut capture_at = Instant::now();
    let mut requested_at = None;
    let mut cadence = CaptureCadence::default();
    let mut burst = InteractionPacing::default();
    let mut last_input = Instant::now();
    let raw_frames = raw; // Absent for legacy full-screen senders.
    let mut state = delta::Encoder::default();
    state.hybrid.codec = agreement.and_then(|a| desktop.0.video_encoder(a));
    let classify = state.hybrid.codec.is_some();
    let interval = state.hybrid.interval.clone();
    let encoder = Arc::new(std::sync::Mutex::new(state));
    let mut generation_id = 0u64;
    let mut refresh_epoch = 0u64;
    let mut encoding_epoch = 0u64;
    let mut refresh = true;
    let mut damage = None;
    let mut last_frame: Option<Frame> = None;
    // One encoder per active desktop at most. Poll completion after input, never
    // wait for the codec on the thread that owns OS input and clipboard state.
    let mut encoding: Option<
        oneshot::Receiver<Result<(Frame, Arc<Vec<u8>>, ScreenProfile, u8, crate::perf::Capture)>>,
    > = None;

    let mut profile = ScreenProfile::for_quality(None, false);
    let mut clipboard_at = Instant::now();
    let mut generation = permission.borrow().generation;
    while !cancel.is_cancelled() {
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
                DesktopCommand::Refresh => {
                    refresh_epoch = refresh_epoch.wrapping_add(1);
                    refresh = true;
                    last_frame = None;
                    cadence = CaptureCadence::default();
                    capture_at = Instant::now();
                }
                DesktopCommand::Clipboard(text) => media.set_clipboard(&mut *desktop.0, text),
                DesktopCommand::Input(input) => {
                    let current = *permission.borrow();
                    if matches!(input, Input::Release) {
                        desktop.0.release();
                    } else if current.allowed && current.generation == epoch {
                        let now = Instant::now();
                        burst.note(&input, now);
                        desktop.0.input(input)?;
                        if burst.enabled(
                            now,
                            *quality.borrow(),
                            connectivity.borrow().network.pressure,
                            interval.load(Ordering::Relaxed),
                        ) {
                            capture_at = capture_at.min(burst.earliest.unwrap_or(now).max(now));
                        }
                        // Wake the capture cadence on accepted input, including
                        // a desktop backed off because it was static.
                        if cadence.unchanged >= 2 {
                            cadence = CaptureCadence::default();
                            capture_at = Instant::now();
                        }
                    }
                    last_input = Instant::now();
                }
            }
        }
        if cancel.is_cancelled() {
            break;
        }
        if Instant::now() >= clipboard_at {
            media.poll_clipboard(&mut *desktop.0);
            clipboard_at = Instant::now() + Duration::from_millis(250);
        }
        let connectivity_changed = connectivity.has_changed().unwrap_or(false);
        if quality.has_changed().unwrap_or(false) || connectivity_changed {
            let pressure = connectivity.borrow_and_update().network.pressure;
            let requested = *quality.borrow_and_update();
            let mut next = ScreenProfile::for_quality(requested, pressure >= 2);
            if pressure > 0 && matches!(requested, None | Some(ScreenQuality::Auto)) {
                // Slow cadence first. Keep explicit quality selections intact.
                next.interval_ms = 167;
            }
            if next != profile {
                profile = next;
                refresh = true;
                last_frame = None;
                cadence = CaptureCadence::default();
                capture_at = Instant::now();
            }
        }
        let capture_started = Instant::now();
        if let Some(rx) = encoding.as_mut() {
            match rx.try_recv() {
                Ok(result) => {
                    let (raw, encoded, used, streak, timing) = result?;
                    if profile == used && encoding_epoch == refresh_epoch && !cancel.is_cancelled()
                    {
                        if let Some(tx) = &raw_frames {
                            // Only publish results for the active capture profile.
                            tx.send_replace(Some(Arc::new(delta::Raw {
                                encoder: encoder.clone(),
                                frame: Arc::new(raw),
                                streak,
                                timing,
                                profile,
                                seq: generation_id,
                                refresh_epoch,
                                damage: damage.take(),
                                demand: encoded_bytes.clone(),
                            })));
                            refresh = false;
                        } else {
                            encoded_bytes.fetch_add(encoded.len() as u64, Ordering::Relaxed);
                            screens.send_replace(Some(encoded));
                            last_frame = Some(raw);
                        }
                    }
                    encoding = None;
                }
                Err(oneshot::error::TryRecvError::Empty) => {}
                Err(oneshot::error::TryRecvError::Closed) => bail!("Screen encoder stopped"),
            }
        }
        if encoding.is_none() && capture_started >= capture_at {
            let requested = *requested_at.get_or_insert(capture_started);
            let Some(frame) = desktop.0.poll_capture(if raw_frames.is_some() {
                refresh
            } else {
                last_frame.is_none()
            })?
            else {
                std::thread::sleep(Duration::from_millis(8));
                continue;
            };
            // Dedupe BEFORE the encoder. `send_screens` dedupes too, but
            // only after the expensive part: a still desktop otherwise costs
            // a full-screen JPEG or PNG encode eight times a second for the
            // whole life of the session, on the machine being controlled.
            // The compare is a memcmp and the move below keeps it copy-free.
            let same = |last: &Frame| {
                last.width == frame.width && last.height == frame.height && last.rgba == frame.rgba
            };
            let timing = crate::perf::enabled().then(|| crate::perf::Capture {
                poll: requested.elapsed().as_micros() as u64,
                call: capture_started.elapsed().as_micros() as u64,
                ..Default::default()
            });
            let hints = raw_frames.as_ref().and_then(|_| desktop.0.take_damage());
            let unchanged = if let Some(tx) = &raw_frames {
                // Preserve the idle cadence for CPU capture. A bounded resize changes geometry,
                // so compare that profile only after normalizing in the encoder.
                !refresh
                    && hints.is_none()
                    && profile.bounds.is_none()
                    && tx
                        .borrow()
                        .as_ref()
                        .is_some_and(|previous| same(&previous.frame))
            } else {
                last_frame.as_ref().is_some_and(same)
            };
            if !unchanged {
                last_frame = None;
                let (tx, rx) = oneshot::channel();
                encoding_epoch = refresh_epoch;
                encoding = Some(rx);
                let use_delta = raw_frames.is_some();
                if use_delta {
                    generation_id += 1;
                    damage = hints;
                }
                // Keep only one normalized reference during classification.
                // Never hold the watch lock across the scan or block OS input.
                let adjacent = raw_frames
                    .as_ref()
                    .filter(|_| classify && profile.video_allowed)
                    .and_then(|tx| tx.borrow().clone());
                tokio::task::spawn_blocking(move || {
                    if use_delta {
                        let clock = crate::perf::start();
                        let result = delta::normalize(frame, profile).map(|f| {
                            let classified = crate::perf::start();
                            let streak = hybrid::streak(
                                &f,
                                adjacent
                                    .as_ref()
                                    .filter(|p| p.profile.video_allowed)
                                    .map(|p| (p.frame.as_ref(), p.streak)),
                            );
                            let mut measured = timing.unwrap_or_default();
                            if let (Some(start), Some(mid)) = (clock, classified) {
                                measured.normalize = mid.duration_since(start).as_micros() as u64;
                                measured.classify = mid.elapsed().as_micros() as u64;
                            }
                            measured.ready = Some(Instant::now());
                            (f, Arc::new(Vec::new()), profile, streak, measured)
                        });
                        let _ = tx.send(result);
                        return;
                    }
                    let bytes = if jpeg {
                        frame.encode_jpeg_with(
                            profile.jpeg_quality,
                            profile.grayscale,
                            profile.bounds,
                        )
                    } else {
                        frame.encode()
                    };
                    let _ = tx.send(
                        bytes.map(|bytes| (frame, Arc::new(bytes), profile, 0, Default::default())),
                    );
                });
            }
            let adaptive = interval.load(Ordering::Relaxed);
            let ms = if adaptive == 0 {
                profile.interval_ms
            } else {
                adaptive
            };
            requested_at = None;
            // Polling a pending GPU request already consumed part of this
            // video period. Never issue catch-up requests for missed periods.
            let start = if adaptive == 0 {
                capture_started
            } else {
                requested
            };
            let normal = (start + cadence.observe(!unchanged, ms)).max(capture_started);
            capture_at = if burst.enabled(
                capture_started,
                *quality.borrow(),
                connectivity.borrow().network.pressure,
                adaptive,
            ) {
                burst.next(capture_started, ms).min(normal)
            } else {
                normal
            };
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    Ok(())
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
    mut screens: watch::Receiver<Option<Arc<Vec<u8>>>>,
    screen_started: watch::Sender<Option<Instant>>,
) -> Result<()> {
    let mut last: Option<Arc<Vec<u8>>> = None;
    let mut retry = false;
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
        if last.as_ref().is_some_and(|last| **last == *bytes) {
            retry = false;
            continue;
        }
        let mut stream = connection.open_uni().await?;
        screen_started.send_replace(Some(Instant::now()));
        let result = tokio::time::timeout(SCREEN_DEADLINE, async {
            match stream.write_all(&bytes).await {
                Err(iroh::endpoint::WriteError::Stopped(_)) => return Ok(false),
                other => other?,
            }
            stream.finish()?;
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
            pipeline_v1: true,
            delta_v1: true,
            avc_v1: (tools && hybrid_enabled()).then_some(true),
            progressive_v1: progressive::enabled().then_some(true),
            separate_grants: tools,
        },
    )
    .await?;
    let result = watch_session(
        worker,
        &connection,
        send,
        recv,
        tools && hybrid_enabled(),
        None,
    )
    .await;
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
    offered: bool,
    first_frame: Option<&std::sync::atomic::AtomicBool>,
) -> Result<()> {
    let received_picture = || {
        if let Some(ready) = first_frame {
            ready.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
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
    let (
        control,
        tools,
        grants,
        screen_quality,
        refresh_v1,
        upload_resume,
        file_integrity,
        pipeline_v1,
        delta_v1,
        avc,
        progressive,
    ) = match grant {
        Message::Granted {
            control,
            tools,
            grants,
            screen_quality,
            refresh_v1,
            upload_resume,
            file_integrity,
            pipeline_v1,
            delta_v1,
            avc_v1,
            progressive_v1,
        } => (
            control,
            tools,
            grants,
            screen_quality == Some(true),
            refresh_v1 == Some(true),
            upload_resume == Some(true),
            file_integrity == Some(true),
            pipeline_v1 == Some(true),
            pipeline_v1 == Some(true) && delta_v1 == Some(true),
            avc_v1 == Some(true),
            progressive_v1 == Some(true),
        ),
        Message::Refused(reason) => bail!("{reason}"),
        _ => return Err(ConnectionFailure::Declined.into()),
    };
    ensure!(
        !progressive || (delta_v1 && progressive::enabled()),
        "Unnegotiated progressive screen"
    );
    ensure!(!avc || (offered && delta_v1), "Unnegotiated AVC");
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
    send.set_priority(2)?;
    let (decoded, mut report) = watch::channel((0u64, false));
    let write_input = async {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            let message = tokio::select! {
                event = worker.input.recv() => match event.context("Window closed")? {
                    DesktopCommand::Refresh if refresh_v1 && delta_v1 => Message::RequestFullPicture,
                    DesktopCommand::Refresh => continue,
                    DesktopCommand::Input(input) => Message::Input(input),
                    DesktopCommand::Clipboard(text) => {
                        if !tools_tx.borrow().clipboard { continue; }
                        let Some(message) = wire::clipboard_message(text) else { continue; };
                        message
                    }
                },
                _ = tick.tick() => Message::Ping,
                changed=report.changed(),if pipeline_v1=>{
                    changed?;
                    let (serial,recover)=*report.borrow_and_update();
                    Message::ScreenAck{serial,recover}
                }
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
    // A blocked decoder keeps only the most recent complete packet. All v1
    // frames are independent, so a cumulative report may skip older serials.
    let (packets, mut latest) = watch::channel(None::<(u64, Option<Arc<Vec<u8>>>)>);
    let decode_latest = async {
        loop {
            latest.changed().await?;
            let (serial, data) = latest
                .borrow_and_update()
                .clone()
                .context("Missing packet")?;
            let Some(data) = data else {
                decoded.send_replace((serial, true));
                continue;
            };
            let result =
                tokio::task::spawn_blocking(move || Frame::decode(&data[streaming::HEADER..]))
                    .await?;
            match result {
                Ok(frame) => {
                    worker.frames.send_replace(Some(Arc::new(frame)));
                    received_picture();
                    decoded.send_replace((serial, false));
                }
                Err(_) => {
                    decoded.send_replace((serial, true));
                }
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    let read_frames = async {
        let mut previous = 0;
        let mut reference = None;
        let mut retired = None;
        let mut assembly = None::<progressive::Assembly>;
        let mut prediction = None;
        use crate::perf::{Stage, Stamp, start};
        let mut timing = Stamp::local();
        loop {
            let mut stream = if let Some(a) = &assembly {
                match tokio::time::timeout(
                    SCREEN_DEADLINE.saturating_sub(a.began.elapsed()),
                    connection.accept_uni(),
                )
                .await
                {
                    Ok(s) => s?,
                    Err(_) => {
                        previous = a.serial;
                        decoded.send_replace((previous, true));
                        assembly = None;
                        continue;
                    }
                }
            } else {
                connection.accept_uni().await?
            };
            let receipt = start();
            screen_started.send_replace(Some(Instant::now()));
            let received = tokio::time::timeout(
                SCREEN_DEADLINE,
                stream.read_to_end(if pipeline_v1 {
                    streaming::MAX_PACKET
                } else {
                    wire::MAX_FRAME
                }),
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
            if pipeline_v1 {
                let (serial, payload) = streaming::unpack(&bytes, previous)?;
                if progressive && bytes[16..].starts_with(progressive::MAGIC) {
                    ensure!(payload.is_some(), "Dependent preview");
                    let (pending, complete) = tokio::task::spawn_blocking(move || -> Result<_> {
                        let mut state = assembly;
                        let complete =
                            progressive::Assembly::apply(&mut state, serial, &bytes[16..])?;
                        Ok((state, complete))
                    })
                    .await??;
                    assembly = pending;
                    if complete {
                        previous = serial;
                        prediction = None;
                        let frame = Arc::new(assembly.take().unwrap().frame);
                        reference = Some((serial, frame.clone()));
                        retired = worker.frames.send_replace(Some(frame));
                        received_picture();
                        decoded.send_replace((serial, false));
                    } else if let Some(a) = &assembly
                        && reference.is_some()
                        && a.preview()
                    {
                        worker.frames.send_replace(Some(Arc::new(a.frame.clone())));
                    }
                    continue;
                }
                if let Some(a) = assembly.take() {
                    ensure!(
                        serial > a.serial && payload.is_some(),
                        "Incomplete generation"
                    );
                }
                previous = serial;
                if timing.session != 0 {
                    timing.epoch = worker.connectivity.borrow().network.epoch;
                    timing.serial = serial;
                    timing.base = u64::from_be_bytes(bytes[8..16].try_into()?);
                    if timing.base == 0 {
                        timing.generation += 1;
                    }
                    timing.since(Stage::Receive, receipt, bytes.len());
                }
                let decode_start = start();
                if delta_v1 {
                    if avc && bytes[16..].starts_with(hybrid::MAGIC) {
                        reference = None;
                        retired = None;
                        let prior = prediction.take();
                        let presented = async {
                            let (width, height, key) = hybrid::parse(&bytes, prior)?;
                            let (uploaded, rx) = oneshot::channel();
                            worker.frames.send_replace(None);
                            worker
                                .video
                                .send(crate::VideoUpdate {
                                    timing,
                                    width,
                                    height,
                                    key,
                                    bytes: bytes[24..].to_vec(),
                                    uploaded,
                                })
                                .await
                                .map_err(|_| anyhow!("Video sink closed"))?;
                            ensure!(rx.await?, "Video rejected");
                            received_picture();
                            Ok::<_, anyhow::Error>((serial, width, height))
                        };
                        prediction = tokio::time::timeout(Duration::from_millis(1200), presented)
                            .await
                            .ok()
                            .and_then(Result::ok);
                        timing.since(Stage::Sink, decode_start, bytes.len());
                        decoded.send_replace((serial, prediction.is_none()));
                        continue;
                    }
                    prediction = None;
                    let prior = reference.take();
                    let spare = retired.take();
                    match tokio::task::spawn_blocking(move || {
                        delta::decode_reusing(&bytes, prior, spare)
                    })
                    .await?
                    {
                        Ok(frame) => {
                            timing.since(Stage::Decode, decode_start, 0);
                            let commit = start();
                            let frame = Arc::new(frame);
                            reference = Some((serial, frame.clone()));
                            retired = worker.frames.send_replace(Some(frame));
                            received_picture();
                            decoded.send_replace((serial, false));
                            timing.since(Stage::Commit, commit, 0);
                        }
                        Err(_) => {
                            decoded.send_replace((serial, true));
                        }
                    }
                    continue;
                }
                let valid = payload.is_some();
                packets.send_replace(Some((serial, valid.then(|| Arc::new(bytes)))));
            } else {
                let frame = tokio::task::spawn_blocking(move || Frame::decode(&bytes)).await??;
                worker.frames.send_replace(Some(Arc::new(frame)));
                received_picture();
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    let result = tokio::select! {
        _ = monitor_route(connection, &worker.connectivity, &screen_transfer,None,None) => Ok(()),
        result = read_control => result,
        result = write_input => result,
        result = read_frames => result,
        result = decode_latest, if pipeline_v1 && !delta_v1 => result,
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
            publish.send_replace(Some(frame.clone()));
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
        use iroh::defaults::prod;
        // QA only. Neither the production relay map nor saved preferences change.
        let region = std::env::var("ORAX_QA_RELAY").unwrap_or_default();
        let mode = || -> Result<RelayMode> {
            let relay = match region.as_str() {
                "" => return Ok(RelayMode::Default),
                "eu" => prod::default_eu_relay(),
                "ap" => prod::default_ap_relay(),
                "east" => prod::default_na_east_relay(),
                "west" => prod::default_na_west_relay(),
                _ => anyhow::bail!("Unknown QA relay region"),
            };
            Ok(RelayMode::Custom(iroh::RelayMap::from_iter([relay])))
        };
        tokio::time::timeout(Duration::from_secs(45), async {
            let start = std::time::Instant::now();
            let host = Endpoint::builder(presets::Minimal)
                .relay_mode(mode()?)
                .clear_ip_transports()
                .alpns(vec![wire::ALPN.to_vec()])
                .bind()
                .await?;
            let _host_guard = EndpointGuard(host.clone());
            let viewer = Endpoint::builder(presets::Minimal)
                .relay_mode(mode()?)
                .clear_ip_transports()
                .bind()
                .await?;
            let _viewer_guard = EndpointGuard(viewer.clone());
            host.online().await;
            viewer.online().await;
            let ready = start.elapsed();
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
                width: 2,
                height: 1,
                rgba: vec![12, 34, 56, 255, 7, 8, 9, 255],
            };
            let encoded = expected.encode()?;
            let ((), (frame, decoded)) = tokio::try_join!(
                async {
                    let mut stream = sender.open_uni().await?;
                    stream.write_all(&encoded).await?;
                    stream.finish()?;
                    stream.stopped().await?;
                    Ok::<(), anyhow::Error>(())
                },
                async {
                    let mut stream = receiver.accept_uni().await?;
                    let frame = Frame::decode(&stream.read_to_end(wire::MAX_FRAME).await?)?;
                    Ok::<_, anyhow::Error>((frame, start.elapsed()))
                },
            )?;
            ensure!(frame.rgba == expected.rgba, "Relay corrupted the screen");
            ensure!(
                route_snapshot(&sender).0 == Route::Relay,
                "Expected observed relay route"
            );
            println!(
                "region={} setup_ms={} ready_to_decode_ms={} total_ms={}",
                region,
                ready.as_millis(),
                (decoded - ready).as_millis(),
                decoded.as_millis()
            );
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("Public relay test timed out")?
    }
}
