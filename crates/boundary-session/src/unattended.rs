//! Unattended access: reaching a machine when nobody is there to approve.
//!
//! An attended session is let in by a person clicking Allow. Here nobody is
//! there, so the machine decides from what it was told beforehand, kept in an
//! access file beside its identity key:
//!
//! * **Paired helpers.** During an ordinary attended session the person being
//!   helped can choose to let that helper in any time. The helper is recorded
//!   by the key it connected with. The encrypted handshake proves that key on
//!   every connection, so a paired helper sends no password and there is no
//!   secret to steal from it in transit or in a chat log.
//! * **A password**, optional, for a first connection when pairing in person
//!   was not possible. It is checked against an Argon2id hash and travels only
//!   inside a connection to a key the helper already named. Three wrong
//!   attempts pause that peer for fifteen minutes, so a mistyped helper cannot
//!   lock everybody out; distributed guessing slows down after five failures.
//!
//! The machine keeps one identity for good, so its ID is something a helper
//! can save, and it publishes its current address to the n0 address
//! directory under that ID, which is how a helper finds it with nothing but
//! the ID. Only one session runs at a time.

use crate::{
    Approval, Desktop, Event, Grants, HostOptions, Session,
    session::{self, Lookup},
    wire::{self, Message},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
/// A lasting identity, for a machine or a helper.
pub use iroh::SecretKey;
use iroh::{EndpointAddr, EndpointId};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// The shortest unattended password accepted.
pub const MIN_PASSWORD: usize = 10;
const GLOBAL_SOFT_FAILURES: usize = 5;
/// One peer's own budget: a mistyped helper locks itself out, not the world.
const PEER_LOCKOUT_FAILURES: usize = 3;
const LOCKOUT: Duration = Duration::from_secs(15 * 60);
// OWASP's Argon2id baseline: 19 MiB, two passes, one lane.
const ARGON_MEMORY_KIB: u32 = 19_456;
const ARGON_PASSES: u32 = 2;

/// Load this machine's or this helper's lasting key, making one the first
/// time. The file holds the key in hex and is readable by its owner only.
pub fn load_or_create_key(path: &Path) -> Result<SecretKey> {
    if let Ok(text) = std::fs::read_to_string(path) {
        let bytes: [u8; 32] = hex_decode(text.trim())
            .and_then(|b| b.try_into().ok())
            .context("The identity file is damaged. Remove it to make a new identity")?;
        return Ok(SecretKey::from_bytes(&bytes));
    }
    let key = SecretKey::generate();
    write_private(path, hex_encode(&key.to_bytes()).as_bytes())?;
    Ok(key)
}

/// The ID a helper connects to, for this key.
pub fn machine_id(key: &SecretKey) -> String {
    key.public().to_string()
}

/// Who may come in unattended, and whether anyone may at all.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Access {
    /// Off means every unattended connection is refused, paired or not.
    #[serde(default)]
    pub enabled: bool,
    /// Local approval is available by default while the desktop app is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receive_requests: Option<bool>,
    #[serde(default)]
    pub helpers: Vec<Helper>,
    /// Argon2id, as `salt$hash` in hex. Never the password itself.
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    password_full_access: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Helper {
    /// The helper's key, as proved by the handshake.
    pub id: String,
    /// The name the helper gave when they were paired.
    pub name: String,
    /// Whether they may use mouse and keyboard, or only watch.
    #[serde(default = "yes")]
    pub control: bool,
    /// Whether their tools may run commands and copy files. Off unless the
    /// person turned it on for this helper, including for every helper paired
    /// before it existed.
    #[serde(default)]
    pub tools: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commands: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<bool>,
    #[serde(default)]
    pub clipboard: bool,
    #[serde(default)]
    pub audio: bool,
    /// Unix seconds.
    pub added: u64,
}
impl Helper {
    pub fn grants(&self) -> Grants {
        Grants {
            tools: self.commands.unwrap_or(self.tools),
            files: self.files.unwrap_or(self.tools),
            clipboard: self.clipboard,
            audio: self.audio,
        }
    }

    pub fn set_grants(&mut self, grants: Grants) {
        // A downgraded host knows only the combined flag. Never turn a
        // one-sided grant into both permissions on that build.
        self.tools = grants.legacy_allowed();
        self.commands = Some(grants.tools);
        self.files = Some(grants.files);
        self.clipboard = grants.clipboard;
        self.audio = grants.audio;
    }
}

fn yes() -> bool {
    true
}
impl Access {
    pub fn receives_requests(&self) -> bool {
        self.receive_requests.unwrap_or(true)
    }

    /// A missing access file allows local approval only.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).context("The unattended access settings are damaged")
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).context("Cannot read the unattended access settings"),
        }
    }
    /// Write the access file, readable by its owner only, replacing it whole
    /// so a crash mid write never leaves half a list.
    pub fn save(&self, path: &Path) -> Result<()> {
        write_private(path, &serde_json::to_vec_pretty(self)?)
    }
    /// Let this helper in any time. Replaces an earlier entry for the same key.
    pub fn trust(&mut self, id: &str, name: &str, control: bool) -> Result<()> {
        EndpointId::from_str(id.trim()).map_err(|_| anyhow!("That is not a helper ID"))?;
        ensure!(
            !name.trim().is_empty() && name.len() <= 80 && !name.chars().any(char::is_control),
            "Enter a helper name of at most 80 bytes"
        );
        self.helpers.retain(|h| h.id != id.trim());
        self.helpers.push(Helper {
            id: id.trim().to_string(),
            name: name.trim().to_string(),
            control,
            tools: false,
            commands: None,
            files: None,
            clipboard: false,
            audio: false,
            added: wire::now(),
        });
        Ok(())
    }
    /// Allow or stop a paired helper's commands and file requests. `false`
    /// when no helper has that ID.
    pub fn allow_tools(&mut self, id: &str, allowed: bool) -> bool {
        match self.helpers.iter_mut().find(|h| h.id == id.trim()) {
            Some(helper) => {
                helper.set_grants(Grants::legacy(allowed));
                true
            }
            None => false,
        }
    }
    pub fn forget(&mut self, id: &str) {
        self.helpers.retain(|h| h.id != id);
    }
    /// Set the unattended password, or remove it with `None`.
    pub fn set_password(&mut self, password: Option<&str>) -> Result<()> {
        let stored = password.map(Self::hash_password).transpose()?;
        self.apply_password_hash(stored, false);
        Ok(())
    }
    /// The stored form of a password: `salt$hash`, both hex.
    ///
    /// Argon2id is deliberately slow, so a caller that must not hold a lock
    /// across the work does the derivation here, off the runtime, and applies
    /// the result with [`Access::apply_password_hash`]. Deriving and applying
    /// in one step is what makes a whole-list snapshot-and-replace tempting,
    /// and a snapshot taken before the derivation silently puts back whatever
    /// changed while it ran.
    pub fn hash_password(password: &str) -> Result<String> {
        ensure!(
            password.chars().count() >= MIN_PASSWORD,
            "Use at least {MIN_PASSWORD} characters for an unattended password"
        );
        let mut salt = [0u8; 16];
        getrandom::fill(&mut salt).map_err(|e| anyhow!("Cannot make a salt: {e}"))?;
        let hash = derive(password, &salt)?;
        Ok(format!("{}${}", hex_encode(&salt), hex_encode(&hash)))
    }
    /// Apply an already-derived password, or remove it with `None`.
    ///
    /// Only the password is touched. Everything else in the access list is
    /// whatever it is at the moment this is called, so a helper removed while
    /// the derivation was running stays removed.
    pub fn apply_password_hash(&mut self, stored: Option<String>, full_access: bool) {
        self.password_full_access = stored.is_some() && full_access;
        self.password = stored;
    }
    pub fn password_full_access(&self) -> bool {
        self.has_password() && self.password_full_access
    }
    pub fn has_password(&self) -> bool {
        self.password.is_some()
    }
    fn helper(&self, id: &str) -> Option<&Helper> {
        self.helpers.iter().find(|h| h.id == id)
    }
    fn password_matches(&self, password: &str) -> bool {
        use subtle::ConstantTimeEq;
        let Some((salt, hash)) = self.password.as_deref().and_then(|p| p.split_once('$')) else {
            return false;
        };
        let (Some(salt), Some(hash)) = (hex_decode(salt), hex_decode(hash)) else {
            return false;
        };
        derive(password, &salt).is_ok_and(|candidate| bool::from(candidate.ct_eq(&hash)))
    }
}
fn derive(password: &str, salt: &[u8]) -> Result<[u8; 32]> {
    let params = argon2::Params::new(ARGON_MEMORY_KIB, ARGON_PASSES, 1, Some(32))
        .map_err(|e| anyhow!("{e}"))?;
    let argon = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut out = [0u8; 32];
    argon
        .hash_password_into(password.as_bytes(), salt, &mut out)
        .map_err(|e| anyhow!("{e}"))?;
    Ok(out)
}

/// How long the person at the computer has to answer a helper who asks.
/// The helper waits a little longer than this for the grant.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(60);

/// The person's answer to a helper who asked to come in.
pub struct Asked {
    pub approval: Approval,
    /// Let their tools run commands and copy files.
    pub tools: bool,
    pub grants: Option<Grants>,
    /// Pair them, so they come in later without asking.
    pub pair: bool,
}

/// What an unattended machine reports while it listens.
pub enum Notice {
    /// Listening, and reachable by `machine`. `address` is the full current
    /// address, for a helper on the same network or a test.
    Ready {
        machine: String,
        address: EndpointAddr,
    },
    Status(String),
    /// A helper is in. Whoever holds `session` owns it: dropping it, or
    /// calling `stop`, ends it, and `set_control` changes what the helper
    /// may do, exactly as in an attended session.
    Connected {
        name: String,
        peer: String,
        control: bool,
        session: Session,
    },
    /// A helper that is not paired, and has no password, asks to come in.
    /// The person at the computer answers on `answer`. Nobody answering
    /// within a minute, or dropping it, turns the helper away.
    Ask {
        name: String,
        peer: String,
        /// The helper can send commands and file requests.
        tools: bool,
        separate_grants: bool,
        answer: tokio::sync::oneshot::Sender<Asked>,
    },
    /// A helper was turned away, and why.
    Refused {
        name: String,
        peer: String,
        reason: String,
    },
    /// The listener stopped, for good.
    Finished(Result<()>),
}
pub struct Listener {
    pub notices: mpsc::Receiver<Notice>,
    cancel: CancellationToken,
}
impl Listener {
    /// Stop listening. A session in progress ends with it.
    pub fn stop(&self) {
        self.cancel.cancel();
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Listen for unattended helpers as the machine `key` names. `access_path`
/// is read again on every knock, so a change made in another window or by
/// another process applies to the next connection with nothing restarted.
pub fn listen<F>(options: HostOptions, key: SecretKey, access_path: PathBuf, desktop: F) -> Listener
where
    F: Fn() -> Result<Box<dyn Desktop>> + Send + Sync + 'static,
{
    spawn_listener(options, key, access_path, ListenerMode::Unattended, desktop)
}

/// Listen in the signed-in app, where a person can approve a connection by number.
pub fn listen_with_requests<F>(
    options: HostOptions,
    key: SecretKey,
    access_path: PathBuf,
    desktop: F,
) -> Listener
where
    F: Fn() -> Result<Box<dyn Desktop>> + Send + Sync + 'static,
{
    spawn_listener(options, key, access_path, ListenerMode::Desktop, desktop)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListenerMode {
    Unattended,
    Desktop,
    Login,
}

/// Listen as [`listen`] does, on a computer where nobody has signed in yet.
/// Nobody is there to approve a helper who is not paired, so one is turned
/// away rather than asked about, and nothing is offered to a helper's tools:
/// at the sign in screen a command would run as the system, not as a person.
pub fn listen_at_login<F>(
    options: HostOptions,
    key: SecretKey,
    access_path: PathBuf,
    desktop: F,
) -> Listener
where
    F: Fn() -> Result<Box<dyn Desktop>> + Send + Sync + 'static,
{
    spawn_listener(options, key, access_path, ListenerMode::Login, desktop)
}

fn spawn_listener<F>(
    options: HostOptions,
    key: SecretKey,
    access_path: PathBuf,
    mode: ListenerMode,
    desktop: F,
) -> Listener
where
    F: Fn() -> Result<Box<dyn Desktop>> + Send + Sync + 'static,
{
    let (notices_tx, notices) = mpsc::channel(32);
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let desktop = Arc::new(desktop);
    tokio::spawn(async move {
        let result = tokio::select! {
            biased;
            _ = stop.cancelled() => Ok(()),
            result = run_listener(&notices_tx, &stop, options, key, &access_path, mode, desktop) => result,
        };
        let _ = notices_tx.send(Notice::Finished(result)).await;
    });
    Listener { notices, cancel }
}

async fn run_listener<F>(
    notices: &mpsc::Sender<Notice>,
    stop: &CancellationToken,
    options: HostOptions,
    key: SecretKey,
    access_path: &Path,
    mode: ListenerMode,
    desktop: Arc<F>,
) -> Result<()>
where
    F: Fn() -> Result<Box<dyn Desktop>> + Send + Sync + 'static,
{
    let machine = machine_id(&key);
    // A machine with a registry of its own publishes there as well as to
    // n0, so a deployment does not depend on somebody else's directory to
    // find its own machines.
    //
    // The registry key decides, not the mere presence of a directory. A
    // directory WITHOUT a signing key is a directory this machine can READ
    // but not write, and a machine that cannot write to it must still
    // publish to n0: publishing to nothing at all would leave the machine
    // unreachable by anybody, which is a far worse outcome than publishing
    // to one directory instead of two.
    let lookup = match options
        .directory
        .as_ref()
        .and_then(|d| d.signing_key.as_ref())
    {
        Some(_) => Lookup::PublishDirectory,
        None => Lookup::Publish,
    };
    // The signing key is NOT loaded here: the registry key lives in the
    // keychain, and this crate is the protocol, not the credential store. The
    // caller puts it in the options, and a machine with no registry publishes
    // to n0 only, as it always did.
    let endpoint = session::endpoint_with(&options, Some(key), lookup).await?;
    let _close = Closing(endpoint.clone());
    if options.relay
        && tokio::time::timeout(Duration::from_secs(12), endpoint.online())
            .await
            .is_err()
    {
        let _ = notices
            .send(Notice::Status(
                "The relay is not reachable yet. Helpers on other networks may not get through until it is".into(),
            ))
            .await;
    }
    notices
        .send(Notice::Ready {
            machine,
            address: endpoint.addr(),
        })
        .await
        .map_err(|_| anyhow!("Nobody is listening for notices"))?;
    let mut throttle = Throttle::default();
    let seats = Arc::new(tokio::sync::Semaphore::new(MAX_HELPERS));
    let pending = Arc::new(tokio::sync::Semaphore::new(MAX_HELPERS));
    let approval_prompt = Arc::new(tokio::sync::Mutex::new(()));
    let resumable_uploads = Arc::new(crate::tools::ResumableUploads::default());
    let mut cleanup = tokio::time::interval(Duration::from_secs(60));
    loop {
        let incoming = tokio::select! {
            incoming = endpoint.accept() => incoming.context("The listener closed")?,
            _ = cleanup.tick() => {
                resumable_uploads.expire();
                continue;
            }
        };
        let knock = async {
            let connection = incoming.await?;
            let (send, mut recv) = connection.accept_bi().await?;
            let message: Message = wire::read(&mut recv).await?;
            Ok::<_, anyhow::Error>((connection, send, recv, message))
        };
        let Ok(Ok((connection, mut send, recv, message))) =
            tokio::time::timeout(Duration::from_secs(5), knock).await
        else {
            continue;
        };
        let peer = connection.remote_id().to_string();
        let Message::Knock {
            version: 2,
            name,
            password,
            tools,
            jpeg,
            regions,
            separate_grants,
        } = message
        else {
            refuse(connection, send, "This computer accepts only unattended connections on this ID. Ask for an invitation instead".into());
            continue;
        };
        let name =
            if !name.trim().is_empty() && name.len() <= 80 && !name.chars().any(char::is_control) {
                name.trim().to_string()
            } else {
                "Unnamed helper".to_string()
            };
        let login = mode == ListenerMode::Login;
        let decision = match Access::load(access_path) {
            Ok(access) => {
                let decision = if mode == ListenerMode::Desktop
                    && !access.enabled
                    && access.receives_requests()
                {
                    Decision::Ask
                } else {
                    authorize(&access, &peer, password.as_deref(), &mut throttle).await
                };
                if mode == ListenerMode::Desktop
                    && decision == Decision::Ask
                    && !access.receives_requests()
                {
                    Decision::Refuse("Connection requests are switched off on that computer".into())
                } else {
                    decision
                }
            }
            Err(error) => Decision::Refuse(format!("{error:#}")),
        };
        let pending_approval = if !login && decision == Decision::Ask {
            match pending.clone().try_acquire_owned() {
                Ok(slot) => Some(slot),
                Err(_) => {
                    let reason =
                        "Too many helpers are waiting for approval. Try again shortly".to_string();
                    refuse(connection, send, reason.clone());
                    let _ = notices.send(Notice::Refused { name, peer, reason }).await;
                    continue;
                }
            }
        } else {
            None
        };
        let access_path = access_path.to_owned();
        let desktop = desktop.clone();
        let stop = stop.clone();
        let notices = notices.clone();
        let seats = seats.clone();
        let approval_prompt = approval_prompt.clone();
        let resumable_uploads = resumable_uploads.clone();
        tokio::spawn(async move {
            let decision = match decision {
                Decision::Ask if login => Decision::Refuse(
                    "Nobody has signed in on that computer, so nobody can approve you. Ask to be paired, or use its unattended password".into(),
                ),
                Decision::Ask => {
                    let deadline = tokio::time::Instant::now() + ASK_TIMEOUT;
                    if separate_grants && wire::write(&mut send, &Message::Pending).await.is_err() {
                        return;
                    }
                    // A human answers one prompt at a time. Waiting here leaves
                    // the listener free to admit helpers who already have access.
                    let turn = tokio::select! {
                        _ = stop.cancelled() => return,
                        _ = connection.closed() => return,
                        turn = tokio::time::timeout_at(deadline, approval_prompt.lock()) => turn,
                    };
                    match turn {
                        Ok(_turn) => tokio::select! {
                            _ = stop.cancelled() => return,
                            _ = connection.closed() => return,
                            answer = tokio::time::timeout_at(
                                deadline,
                                ask(&notices, &access_path, &name, &peer, tools, separate_grants),
                            ) => match answer {
                                Ok(decision) => decision,
                                Err(_) => Decision::Refuse("Nobody answered at that computer within a minute. Ask the person there to approve you, or to pair you".into()),
                            },
                        },
                        Err(_) => Decision::Refuse("Too many helpers are waiting for approval. Try again shortly".into()),
                    }
                }
                other => other,
            };
            drop(pending_approval);
            let tools = tools && !login;
            let (control, grants) = match decision {
                Decision::Grant(control, grants) => (control, grants),
                Decision::Ask => unreachable!("answered above"),
                Decision::Refuse(reason) => {
                    refuse(connection, send, reason.clone());
                    let _ = notices.send(Notice::Refused { name, peer, reason }).await;
                    return;
                }
            };
            let Ok(seat) = seats.try_acquire_owned() else {
                let reason = format!(
                    "That computer already has {MAX_HELPERS} helpers connected. Try again when one leaves"
                );
                refuse(connection, send, reason.clone());
                let _ = notices.send(Notice::Refused { name, peer, reason }).await;
                return;
            };
            let (session, mut worker) = session::channels();
            if !login {
                worker.resumable_uploads = Some(resumable_uploads);
            }
            worker
                .tools_tx
                .send_replace(if tools { grants } else { Grants::default() });
            // The session ends when whoever holds it lets go, or when this listener stops.
            let ended = session.cancel_token();
            if notices
                .send(Notice::Connected {
                    name: name.clone(),
                    peer: peer.clone(),
                    control,
                    session,
                })
                .await
                .is_err()
            {
                connection.close(0u8.into(), b"Session ended");
                return;
            }
            let result = tokio::select! {
                _ = stop.cancelled() => Ok(()),
                _ = ended.cancelled() => Ok(()),
                result = session::serve(&mut worker, &connection, send, recv, peer, control, tools, jpeg, regions, separate_grants, move || desktop()) => result,
            };
            connection.close(0u8.into(), b"Session ended");
            drop(seat);
            // Whoever holds the session hears that it ended, so a banner
            // saying the helper is in does not outlive the helper.
            let reason = result.as_ref().err().map(|error| format!("{error:#}"));
            let _ = worker
                .emit(Event::Finished(match &reason {
                    Some(reason) => Err(anyhow!("{reason}")),
                    None => Ok(()),
                }))
                .await;
            if let Some(reason) = reason {
                let _ = notices
                    .send(Notice::Status(format!("{name}'s session ended: {reason}")))
                    .await;
            }
        });
    }
}

/// How many helpers may be connected unattended at once.
pub const MAX_HELPERS: usize = 10;

/// Tell a helper why it was turned away, and close once it has heard.
///
/// Closing at once could beat the message to the helper, which then saw only
/// "connection lost" and no reason. The helper closes when it reads the
/// refusal; three seconds is the most this waits for it, off the listener so
/// the next knock is not held up.
fn refuse(
    connection: iroh::endpoint::Connection,
    mut send: iroh::endpoint::SendStream,
    reason: String,
) {
    tokio::spawn(async move {
        let _ = wire::write(&mut send, &Message::Refused(reason)).await;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(3), connection.closed()).await;
        connection.close(0u8.into(), b"refused");
    });
}

/// What happens to a helper that knocks.
#[derive(Debug, PartialEq, Eq)]
enum Decision {
    /// In, with control or not, and with its tools allowed or not.
    Grant(bool, Grants),
    /// Not paired and no password: the person at the computer decides.
    Ask,
    Refuse(String),
}

/// Ask the person at the computer about a helper, and pair it if they say so.
async fn ask(
    notices: &mpsc::Sender<Notice>,
    access_path: &Path,
    name: &str,
    peer: &str,
    tools: bool,
    separate_grants: bool,
) -> Decision {
    let (answer, reply) = tokio::sync::oneshot::channel();
    if notices
        .send(Notice::Ask {
            name: name.to_string(),
            peer: peer.to_string(),
            tools,
            separate_grants,
            answer,
        })
        .await
        .is_err()
    {
        return Decision::Refuse("Nobody is at that computer to approve you".into());
    }
    let Ok(asked) = reply.await else {
        return Decision::Refuse("The person at that computer did not answer".into());
    };
    let control = match asked.approval {
        Approval::Deny => {
            return Decision::Refuse("The person at that computer declined this connection".into());
        }
        Approval::View => false,
        Approval::Control => true,
    };
    let grants = if tools {
        asked.grants.unwrap_or_else(|| Grants::legacy(asked.tools))
    } else {
        Grants::default()
    };
    if asked.pair {
        // A failed save still lets this session in; it only means the next
        // one asks again.
        let saved = Access::load(access_path).and_then(|mut access| {
            if !access.enabled {
                return Ok(());
            }
            access.trust(peer, name, control)?;
            if let Some(helper) = access.helpers.iter_mut().find(|helper| helper.id == peer) {
                helper.set_grants(grants);
            }
            access.save(access_path)
        });
        if let Err(error) = saved {
            let _ = notices
                .send(Notice::Status(format!("Could not pair {name}: {error:#}")))
                .await;
        }
    }
    Decision::Grant(control, grants)
}

/// Let a helper in, and with what, or say why not: whether it may control,
/// and whether it has additional permissions. A password gets those permissions
/// only when the owner opted in while setting it.
async fn authorize(
    access: &Access,
    peer: &str,
    password: Option<&str>,
    throttle: &mut Throttle,
) -> Decision {
    use Decision::{Ask, Grant, Refuse};
    if !access.enabled {
        return Refuse("Unattended access is switched off on that computer".into());
    }
    let full_access = access.password_full_access();
    if !(full_access && password.is_some()) {
        if let Some(helper) = access.helper(peer) {
            return Grant(helper.control, helper.grants());
        }
    }
    match password {
        Some(password) if access.has_password() => {
            if throttle.locked(peer) {
                return Refuse(
                    "Too many wrong passwords. Password access to that computer is paused for 15 minutes"
                        .into(),
                );
            }
            let access = access.clone();
            let password = password.to_string();
            // Argon2 is deliberately slow; keep it off the async threads.
            let matches = tokio::task::spawn_blocking(move || access.password_matches(&password))
                .await
                .unwrap_or(false);
            if matches {
                let grants = if full_access {
                    Grants {
                        tools: true,
                        files: true,
                        clipboard: true,
                        audio: true,
                    }
                } else {
                    Grants::default()
                };
                Grant(true, grants)
            } else {
                throttle.failed(peer);
                // A wrong guess costs the guesser time as well as an attempt.
                // The per-peer budget locks repeat offenders; the global count
                // only adds progressive delay, so five different bad actors
                // cannot pause a legitimate person out of their own machine.
                tokio::time::sleep(throttle.failure_delay()).await;
                Refuse("Wrong password for that computer".into())
            }
        }
        // No password, or one sent to a computer that has none: whoever is
        // there decides, the same way they would for an invitation.
        _ => Ask,
    }
}

/// Wrong passwords over the last fifteen minutes.
///
/// The per-peer count is a hard lock: a mistyped helper or a buggy client
/// retrying in a loop must not pause password access for everyone else. The
/// global count is a soft brake against a guesser who makes a new key for every
/// attempt; it increases delay instead of refusing a correct password.
#[derive(Default)]
struct Throttle {
    failures: VecDeque<(Instant, String)>,
}
impl Throttle {
    fn prune(&mut self) {
        while self
            .failures
            .front()
            .is_some_and(|(at, _)| at.elapsed() > LOCKOUT)
        {
            self.failures.pop_front();
        }
    }
    fn locked(&mut self, peer: &str) -> bool {
        self.prune();
        let mine = self.failures.iter().filter(|(_, who)| who == peer).count();
        mine >= PEER_LOCKOUT_FAILURES
    }
    fn failed(&mut self, peer: &str) {
        self.prune();
        self.failures.push_back((Instant::now(), peer.to_string()));
    }
    fn failure_delay(&mut self) -> Duration {
        self.prune();
        let over = self.failures.len().saturating_sub(GLOBAL_SOFT_FAILURES);
        let seconds = 1u64 << over.min(4);
        Duration::from_secs(seconds)
    }
}

/// Connect to an unattended machine by its ID, as the helper `key`.
/// `password` is only needed when this helper has not been paired.
pub fn connect(
    machine: String,
    name: String,
    password: Option<String>,
    key: SecretKey,
    options: HostOptions,
) -> Session {
    open(machine_addr(&machine), name, password, key, options, false)
}
/// [`connect`] for a helper whose tools send commands and file requests,
/// such as OraxDesk's agent plane. They run only if the computer allows them
/// for this helper.
pub fn connect_with_tools(
    machine: String,
    name: String,
    password: Option<String>,
    key: SecretKey,
    options: HostOptions,
) -> Session {
    open(machine_addr(&machine), name, password, key, options, true)
}
/// Authenticate the receiver's transport without sending a knock or opening a session.
/// Success proves that the endpoint answered now; it does not grant control.
pub async fn check_receiver(machine: &str, options: HostOptions) -> Result<bool> {
    check_receiver_at(machine_addr(machine)?, options).await
}

/// Same check using a known authenticated endpoint address.
pub async fn check_receiver_at(target: EndpointAddr, options: HostOptions) -> Result<bool> {
    let endpoint = session::endpoint_with(&options, None, receiver_lookup(&options)).await?;
    let _close = Closing(endpoint.clone());
    match tokio::time::timeout(Duration::from_secs(8), endpoint.connect(target, wire::ALPN)).await {
        Ok(Ok(connection)) => {
            connection.close(0u8.into(), b"Receiver check complete");
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn receiver_lookup(options: &HostOptions) -> Lookup {
    if options.directory.is_some() {
        Lookup::ResolveDirectory
    } else {
        Lookup::Resolve
    }
}

fn machine_addr(machine: &str) -> Result<EndpointAddr> {
    EndpointId::from_str(machine.trim())
        .map(EndpointAddr::from)
        .map_err(|_| {
            anyhow!(
                "That is not a machine ID. Copy it from the computer's unattended access settings"
            )
        })
}

/// [`connect`] with a full address, for a helper that already knows where
/// the machine is, such as one on the same network, or a test.
pub fn connect_to(
    target: Result<EndpointAddr>,
    name: String,
    password: Option<String>,
    key: SecretKey,
    options: HostOptions,
) -> Session {
    open(target, name, password, key, options, false)
}
/// [`connect_to`] for a helper whose tools send commands and file requests.
pub fn connect_to_with_tools(
    target: Result<EndpointAddr>,
    name: String,
    password: Option<String>,
    key: SecretKey,
    options: HostOptions,
) -> Session {
    open(target, name, password, key, options, true)
}
fn open(
    target: Result<EndpointAddr>,
    name: String,
    password: Option<String>,
    key: SecretKey,
    options: HostOptions,
    tools: bool,
) -> Session {
    let (session, mut worker) = session::channels();
    tokio::spawn(async move {
        let cancel = worker.cancel_token();
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(()),
            result = run_connect(&mut worker, target, name, password, key, options, tools) => result,
        };
        cancel.cancel();
        let _ = worker.emit(Event::Finished(result)).await;
    });
    session
}
async fn run_connect(
    worker: &mut session::Worker,
    target: Result<EndpointAddr>,
    name: String,
    password: Option<String>,
    key: SecretKey,
    options: HostOptions,
    tools: bool,
) -> Result<()> {
    let target = target?;
    ensure!(
        !name.trim().is_empty() && name.len() <= 80 && !name.chars().any(char::is_control),
        "Enter a helper name of at most 80 bytes"
    );
    worker
        .emit(Event::Status("Finding the computer".into()))
        .await?;
    // A helper looks the machine up in the registry as well as in n0, so a
    // machine that only ever published to a registry of its own is still
    // reachable. Neither source is the only one: a directory that is down
    // must not make a machine unreachable.
    let endpoint = session::endpoint_with(&options, Some(key), receiver_lookup(&options)).await?;
    let _close = Closing(endpoint.clone());
    let dialed = tokio::time::timeout(
        Duration::from_secs(30),
        endpoint.connect(target, wire::ALPN),
    )
    .await
    .context(crate::ConnectionFailure::TimedOut)?;
    let connection = match dialed {
        Ok(connection) => connection,
        Err(error) => {
            // The one failure a person can act on without a support call: the
            // device number is registered, but nothing published an address —
            // neither the registry directory nor n0 knows one — so there is
            // nowhere to dial. Say which switch fixes it, the moment discovery
            // runs out of sources: the 30s above is a dial budget, and a
            // machine that has no address is never worth spending it on.
            //
            // Matched on iroh's typed variant, not on its message text: an
            // upstream rewording would stop a `contains` matching in silence
            // and hand the operator back a mystery failure.
            if matches!(
                error,
                iroh::endpoint::ConnectError::Connect {
                    source: iroh::endpoint::ConnectWithOptsError::NoAddress { .. },
                    ..
                }
            ) {
                return Err(anyhow::Error::new(error)
                    .context(crate::ConnectionFailure::ReceiverUnavailable));
            }
            return Err(anyhow::Error::new(error).context(crate::ConnectionFailure::Unreachable));
        }
    };
    let (mut send, recv) = connection.open_bi().await?;
    wire::write(
        &mut send,
        &Message::Knock {
            version: 2,
            name,
            password,
            tools,
            jpeg: true,
            regions: true,
            separate_grants: tools,
        },
    )
    .await?;
    let result = session::watch_session(worker, &connection, send, recv).await;
    connection.close(0u8.into(), b"Session ended");
    result
}

struct Closing(iroh::Endpoint);
impl Drop for Closing {
    fn drop(&mut self) {
        let endpoint = self.0.clone();
        tokio::spawn(async move { endpoint.close().await });
    }
}

/// Write a file only its owner can read, replacing any old one whole.
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("The settings path has no folder")?;
    std::fs::create_dir_all(dir).with_context(|| format!("Cannot create {}", dir.display()))?;
    let tmp = path.with_extension("tmp");
    {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&tmp)
            .with_context(|| format!("Cannot write {}", tmp.display()))?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("Cannot replace {}", path.display()))?;
    Ok(())
}
fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Reject anything but the expected machine, so a helper is never let into
/// the wrong computer by a confused address.
pub fn validate_machine_id(text: &str) -> Result<()> {
    if EndpointId::from_str(text.trim()).is_err() {
        bail!("That is not a machine ID");
    }
    Ok(())
}

#[cfg(test)]
mod throttle_tests {
    use super::*;

    #[test]
    fn persisted_independent_grants_do_not_expand_in_older_builds() {
        let mut helper: Helper = serde_json::from_value(serde_json::json!({
            "id": "test", "name": "Helper", "tools": true, "added": 1
        }))
        .unwrap();
        assert!(helper.grants().files && helper.grants().tools);
        helper.set_grants(Grants {
            tools: true,
            ..Grants::default()
        });
        let saved = serde_json::to_value(&helper).unwrap();
        assert_eq!(saved["tools"], false);
        let reloaded: Helper = serde_json::from_value(saved).unwrap();
        assert!(reloaded.grants().tools);
        assert!(!reloaded.grants().files);
    }

    #[tokio::test]
    async fn full_access_code_is_opt_in_and_removal_stops_new_code_sign_ins() {
        let mut access = Access::default();
        access.enabled = true;
        let password = "the-test-access-code";
        access.set_password(Some(password)).unwrap();
        let mut throttle = Throttle::default();
        assert!(matches!(
            authorize(&access, "guest", Some(password), &mut throttle).await,
            Decision::Grant(true, grants) if grants == Grants::default()
        ));
        let stored = access.password.clone();
        access.apply_password_hash(stored, true);
        let mut access: Access =
            serde_json::from_str(&serde_json::to_string(&access).unwrap()).unwrap();
        assert!(matches!(
            authorize(&access, "guest", None, &mut throttle).await,
            Decision::Ask
        ));
        assert!(matches!(
            authorize(&access, "guest", Some("wrong"), &mut throttle).await,
            Decision::Refuse(_)
        ));
        assert!(matches!(
            authorize(&access, "guest", Some(password), &mut throttle).await,
            Decision::Grant(
                true,
                Grants {
                    tools: true,
                    files: true,
                    clipboard: true,
                    audio: true
                }
            )
        ));
        assert!(access.helpers.is_empty());
        access.apply_password_hash(None, true);
        assert!(!access.password_full_access());
        assert!(matches!(
            authorize(&access, "guest", Some(password), &mut throttle).await,
            Decision::Ask
        ));
    }

    #[test]
    fn one_peer_locks_itself_without_locking_the_world() {
        let mut throttle = Throttle::default();
        for peer in ["a", "b", "c", "d", "e"] {
            throttle.failed(peer);
        }
        assert!(!throttle.locked("a"));
        assert!(!throttle.locked("legitimate"));
        assert_eq!(throttle.failure_delay(), Duration::from_secs(1));
        throttle.failed("f");
        assert_eq!(throttle.failure_delay(), Duration::from_secs(2));
    }

    #[test]
    fn three_failures_lock_only_the_repeat_peer() {
        let mut throttle = Throttle::default();
        for _ in 0..3 {
            throttle.failed("guesser");
        }
        assert!(throttle.locked("guesser"));
        assert!(!throttle.locked("someone-else"));
    }
}
