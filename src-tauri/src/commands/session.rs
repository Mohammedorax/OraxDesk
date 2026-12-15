//! Session commands: connect, event forwarding, input, lifecycle.
//!
//! Data paths (PRD/01 §3, §5):
//! - Framebuffer updates and cursor shapes go to the webview **binary** over
//!   the `tauri::ipc::Channel` captured at connect time
//!   (`InvokeResponseBody::Raw`, framing in `crate::framing` /
//!   `src-tauri/FRAME_FORMAT.md`). They go straight through: a credit scheme
//!   tried here in 0.26.0 held frames until the webview acknowledged one and
//!   asked the server for a repaint on overflow, which fed the starvation it
//!   reacted to. Staleness is bounded in the renderer instead, where the work
//!   happens and where shedding cannot ask the server for more.
//! - Everything else goes as small JSON via
//!   `emit_to(window_label, "session://event", …)`.
//! - Input comes back as a raw binary body (`send_input`).
//!
//! SECURITY INVARIANT: stored credentials are loaded in Rust (on a blocking
//! thread) while building `ConnectOptions`, they NEVER pass through JS.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tauri::ipc::{Channel, InvokeBody, InvokeResponseBody};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::mpsc;
use vnc_core::{
    ClientCommand, ConnectOptions, ProtocolEvent, ProtocolKind, ProtocolOptions, QualityPreset,
    RdpEvent, SessionEvent, SessionState,
};

use crate::state::{AppState, ExistingWindow, MachineKey, PendingCredentialSave, SessionEntry};
use crate::windows::validate_session_id;
use crate::{framing, windows};

/// App-wide session lifecycle broadcast (`emit`, every window), so the Library
/// can track which machines are connected without owning any session window.
///
/// Flat payloads on a `type` discriminator:
/// `{ type: "started", sessionId, profileId, address, port }`,
/// `{ type: "state", sessionId, state, failed }` (tag and terminal error flag only),
/// `{ type: "route", sessionId, route }` (Boundary route changes only),
/// `{ type: "ended", sessionId, durationS }`,
/// `{ type: "host-adopted", sessionId, profileId, address, port }` (an ad-hoc
/// session just gained a host profile, see [`adopt_session_host`]; the Library
/// re-reads its host list on it).
pub const SESSIONS_EVENT: &str = "sessions://event";
/// The shell asking the library webview to open a machine the way a click
/// does. Sent by the agent plane's opener, see `commands::agent`. The webview
/// answers by calling `open_session_window` itself, which is what lets the
/// session land in a tab: the tab strip and the tab-or-window preference both
/// live in that webview, and the shell can build neither.
pub const AGENT_OPEN_EVENT: &str = "library://agent-open";

/// App-wide per-session stats broadcast (`emit`, 1 Hz per connected session):
/// `{ sessionId, profileId, address, port, stats }`, top-level keys camelCase,
/// `stats` a full snake_case `SessionStats`.
pub const SESSIONS_STATS_EVENT: &str = "sessions://stats";

/// Map a profile's `quality_pref` string (PRD/03 §5 schema) onto the core
/// preset. Unknown values fall back to Auto.
fn parse_quality(pref: &str) -> QualityPreset {
    QualityPreset::parse_or_auto(pref)
}

/// Convert a non-framebuffer session event to its JSON payload
/// (`session://event`). Returns `None` for events that travel on the binary
/// channel instead. Server-derived strings (desktop name, clipboard, error
/// text) are forwarded verbatim as JSON string values; the UI must render
/// them as text only, never HTML.
fn event_json(session_id: &str, event: &SessionEvent) -> Option<serde_json::Value> {
    use serde_json::json;
    let mut value = match event {
        SessionEvent::StateChanged(s) => json!({ "type": "state-changed", "state": s }),
        SessionEvent::DesktopResize { width, height } => {
            json!({ "type": "desktop-resize", "width": width, "height": height })
        }
        SessionEvent::DesktopName(name) => json!({ "type": "desktop-name", "name": name }),
        SessionEvent::ScreenLayout { screens } => json!({
            "type": "screen-layout",
            // `flags` stays behind: the RFB spec assigns it no meaning yet.
            "screens": screens.iter().map(|s| json!({
                "id": s.id, "x": s.x, "y": s.y, "width": s.width, "height": s.height,
            })).collect::<Vec<_>>(),
        }),
        SessionEvent::CursorPosition { x, y } => {
            json!({ "type": "cursor-position", "x": x, "y": y })
        }
        SessionEvent::ClipboardText(text) => json!({ "type": "clipboard-text", "text": text }),
        SessionEvent::ClipboardNotify { formats } => {
            json!({ "type": "clipboard-notify", "formats": formats })
        }
        SessionEvent::Bell => json!({ "type": "bell" }),
        SessionEvent::CertificatePrompt {
            fingerprint,
            subject,
            is_change,
            scheme,
        } => json!({
            "type": "certificate-prompt",
            "fingerprint": fingerprint,
            "subject": subject,
            "isChange": is_change,
            // Plumbing, not copy: the UI never shows this, it just hands it
            // back to `trust_certificate` so the pin lands under the right key.
            "scheme": scheme,
        }),
        SessionEvent::CredentialsRequired(req) => {
            json!({ "type": "credentials-required", "request": req })
        }
        SessionEvent::Stats(stats) => json!({ "type": "stats", "stats": stats }),
        SessionEvent::Error(message) => json!({ "type": "error", "message": message }),
        // Binary channel traffic, not JSON.
        SessionEvent::FramebufferUpdate { .. } | SessionEvent::CursorUpdate(_) => return None,
        // The samples go to the audio device, never to the webview: a JSON
        // array of PCM is the audio equivalent of shipping a whole
        // framebuffer across IPC. What the UI is told is the FORMAT, and it
        // is told once per change rather than once per packet, which needs
        // state this function does not have; `forward_events` does it.
        SessionEvent::Audio(_) => return None,
        // Addressed to the agent that issued the intent, not to the webview.
        // The person at this window issued nothing and has nothing to do about
        // it, and the agent plane reads the driver's event stream directly, so
        // turning a refusal into a toast would be news for the wrong reader
        // (PRDAgentPlug/00 R28). Dropped HERE and only here: the driver already
        // answered, which is the requirement.
        //
        // A served answer is dropped here for the same reason and one more of
        // its own: it carries what a remote machine printed, and remote output
        // is data, never instruction (AGENT_BRIEF D6). Turning it into a toast
        // would put a remote machine's bytes in our own UI for a person who
        // asked for none of it (PRDAgentPlug/00 R51b).
        SessionEvent::AgentRefused(_) | SessionEvent::AgentServed(_) => return None,
        SessionEvent::Protocol(ProtocolEvent::Rdp(event)) => rdp_event_json(event)?,
        SessionEvent::Protocol(ProtocolEvent::Boundary {
            control,
            tools,
            files,
            clipboard,
            audio,
            screen_quality,
        }) => {
            json!({ "type": "boundary-control", "control": control, "tools": tools, "files": files, "clipboard": clipboard, "audio": audio, "screenQuality": screen_quality })
        }
        SessionEvent::Protocol(ProtocolEvent::BoundaryNetwork {
            route,
            rtt_ms,
            screen_slow,
            received_fps,
        }) => {
            let route = route_tag(*route);
            json!({ "type": "boundary-network", "route": route, "rttMs": rtt_ms, "screenSlow": screen_slow, "receivedFps": received_fps })
        }
        // Terminal bytes never become JSON. They go out on the binary channel
        // (`framing::encode_pty`) for the same reason framebuffer rectangles
        // do: base64 in a JSON envelope costs a third more bytes plus escaping
        // plus a `Value` allocation per chunk, and a fast-scrolling build log
        // makes that the bottleneck. `forward_events` routes them.
        SessionEvent::Protocol(ProtocolEvent::Ssh(
            remote_core::events::SshEvent::Output(_)
            | remote_core::events::SshEvent::ResetTerminal(_),
        )) => return None,
        SessionEvent::Protocol(ProtocolEvent::Ssh(event)) => ssh_event_json(event.clone())?,
        // A protocol this build's `remote-core` knows about and this match
        // does not. Dropped rather than guessed at, and the compiler makes
        // adding one a decision here rather than a silent omission.
        SessionEvent::Protocol(_) => return None,
    };
    if let serde_json::Value::Object(map) = &mut value {
        map.insert("sessionId".into(), json!(session_id));
    }
    Some(value)
}

/// Flatten one `RdpEvent` into the JSON the webview sees.
///
/// The field names on the Rust side are `remote-core`'s and this function
/// does not reshape them; it renames two for the wire (`username` becomes
/// `user`, `session_id` becomes `remoteSessionId`) and adds nothing. Every
/// string in here is SERVER SUPPLIED, so the UI renders it as text and never
/// as HTML, exactly as it already does for `desktop-name`.
///
/// The ERRINFO table is not restated here or in TypeScript: `rdp-pdu` owns
/// it, the driver has already turned the code into a symbol and a sentence,
/// and this passes all three through so a bug report can carry the raw value.
/// The SSH news that is small enough, and rare enough, to be JSON.
///
/// Only the metadata: which multiplexer got attached, whether it resumed real
/// work, and the occasional notice. The byte streams are handled above.
fn ssh_event_json(event: remote_core::events::SshEvent) -> Option<serde_json::Value> {
    use remote_core::events::SshEvent;
    Some(match event {
        SshEvent::Attached {
            multiplexer,
            resumed,
        } => serde_json::json!({
            "type": "ssh-attached",
            // `null` for a plain login shell, either by choice or because the
            // host had no multiplexer. The UI tells those apart by the notice
            // that accompanies the second case.
            "multiplexer": multiplexer.map(|m| serde_json::to_value(m).ok()).unwrap_or(None),
            // True only when the attach found a session already running, which
            // is the case where the user's work survived a drop.
            "resumed": resumed,
        }),
        SshEvent::Notice(message) => {
            serde_json::json!({ "type": "ssh-notice", "message": message })
        }
        // Handled on the binary channel by the caller.
        SshEvent::Output(_) | SshEvent::ResetTerminal(_) => return None,
        // A variant a newer `remote-core` added. Dropped rather than guessed
        // at, the same rule the outer match follows.
        _ => return None,
    })
}

fn rdp_event_json(event: &RdpEvent) -> Option<serde_json::Value> {
    use serde_json::json;
    Some(match event {
        RdpEvent::LogonInfo {
            domain,
            username,
            session_id,
        } => json!({
            "type": "logon-info",
            "domain": domain,
            "user": username,
            "remoteSessionId": session_id,
        }),
        RdpEvent::LogonError {
            notification_type,
            notification_data,
            message,
        } => json!({
            "type": "logon-error",
            "notificationType": notification_type,
            "notificationData": notification_data,
            "message": message,
        }),
        RdpEvent::ErrorInfo {
            code,
            symbol,
            message,
        } => json!({
            "type": "error-info",
            "code": code,
            "symbol": symbol,
            "message": message,
        }),
        RdpEvent::Redirected { target, session_id } => json!({
            // Plumbing for the connecting overlay only: the driver performs
            // the redirect itself, the UI just stops naming the old host.
            "type": "redirect",
            "target": target,
            "remoteSessionId": session_id,
        }),
        // Deliberately payloadless: the cookie is a bearer secret and the
        // UI's only legitimate interest is "a fast reconnect is possible now".
        RdpEvent::AutoReconnectArmed => json!({ "type": "auto-reconnect-armed" }),
        RdpEvent::LicenseWarning { message } => {
            json!({ "type": "license-warning", "message": message })
        }
        // A variant added to `remote-core` since this was written. Ignored
        // rather than half rendered; the UI ignores unknown `type` values for
        // the same reason.
        _ => return None,
    })
}

/// Everything the event-forwarding task needs to settle a "remember this
/// password" intent once (and only once) the server has accepted it.
struct CredentialSaveCtx {
    store: Arc<vnc_store::Store>,
    credentials: Arc<vnc_store::CredentialStore>,
    pending: Arc<Mutex<HashMap<String, PendingCredentialSave>>>,
    /// Outstanding prompts, so a late-subscribing window can recover one.
    prompts: Arc<Mutex<HashMap<String, vnc_core::CredentialRequest>>>,
}

/// Write a proven credential to the keychain and flip the profile's
/// `has_password` flag.
///
/// Only ever called once the server has accepted the password (see
/// [`authentication_proves_the_credential`] and [`PendingCredentialSave`]). Keychain
/// and SQLite IO are synchronous, hence `spawn_blocking`.
fn persist_credentials(
    ctx: &CredentialSaveCtx,
    profile_id: String,
    pending: PendingCredentialSave,
) {
    let store = ctx.store.clone();
    let credentials = ctx.credentials.clone();
    tauri::async_runtime::spawn_blocking(move || {
        write_credentials(&store, &credentials, &profile_id, &pending);
    });
}

/// The blocking half of [`persist_credentials`]. Split out so the adopt-a-host
/// path can write the profile and its credential on one blocking thread,
/// in that order.
fn write_credentials(
    store: &vnc_store::Store,
    credentials: &vnc_store::CredentialStore,
    profile_id: &str,
    pending: &PendingCredentialSave,
) {
    if store.ensure_writable().is_err() {
        return;
    }
    // Merge rather than replace: a host may already have an SSH
    // passphrase stored alongside its VNC password.
    if let Err(e) = credentials.update(profile_id, |existing| pending.merge_into(existing)) {
        tracing::warn!(profile = %profile_id, "failed to save credentials: {e}");
        return;
    }
    // Mirror the flag the library uses to draw the key icon. A failure
    // here is cosmetic, the secret itself is already stored.
    if let Err(e) = store.set_has_password(profile_id, true) {
        tracing::warn!(profile = %profile_id, "failed to set has_password: {e}");
    }
    tracing::info!(profile = %profile_id, "saved credentials after a successful connect");
}

/// Where a proven credential belongs.
///
/// Split out of [`settle_pending_credentials`] so the rule can be tested
/// without a running app, in particular the one that is easy to break: a
/// session that asked for nothing must reach [`CredentialHome::Nowhere`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum CredentialHome {
    /// Do nothing. Either nothing was asked for (a plain quick connect must
    /// leave no trace in the library at all) or the session is already gone,
    /// in which case there is no endpoint left to attribute the secret to.
    Nowhere,
    /// The session's saved host profile.
    Profile(String),
    /// An ad-hoc session that asked to be remembered. Credentials are keyed by
    /// host id, so its endpoint has to become a host profile first.
    AdoptEndpoint { address: String, port: u16 },
}

fn credential_home(save_requested: bool, session: Option<&SessionEntry>) -> CredentialHome {
    let Some(entry) = session.filter(|_| save_requested) else {
        return CredentialHome::Nowhere;
    };
    match &entry.profile_id {
        Some(profile_id) => CredentialHome::Profile(profile_id.clone()),
        None => CredentialHome::AdoptEndpoint {
            address: entry.address.clone(),
            port: entry.port,
        },
    }
}

/// Turn an ad-hoc session into a saved host so its remembered password has
/// somewhere to live, then store the password against it.
///
/// Everything after the profile write is deliberately in the same blocking
/// closure: the credential must not be written under an id the hosts table
/// does not have yet, and the Library must not be told about a host before it
/// can read it back.
#[allow(clippy::too_many_arguments)] // internal plumbing fan-out, not an API
fn adopt_session_host(
    app: &AppHandle,
    ctx: &CredentialSaveCtx,
    sessions: &Arc<Mutex<HashMap<String, SessionEntry>>>,
    session_id: &str,
    protocol: ProtocolKind,
    address: String,
    port: u16,
    pending: PendingCredentialSave,
) {
    let app = app.clone();
    let store = ctx.store.clone();
    let credentials = ctx.credentials.clone();
    let sessions = sessions.clone();
    let session_id = session_id.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        // The session's own protocol, not a default: quick connecting to
        // `rdp://box`, ticking remember and getting a saved host that says
        // VNC would be a bug, and the profile would then dial the wrong
        // protocol for ever after.
        let profile = match store.adopt_endpoint_for(protocol, &address, port) {
            Ok(profile) => profile,
            Err(e) => {
                tracing::warn!(session = %session_id, "could not save a host for this session: {e}");
                return;
            }
        };
        // From here this is a saved-host session: thumbnail claiming, cert
        // trust and a later credential change all read `profile_id`, and all
        // of them should now behave as they would for a host the user had
        // added by hand.
        if let Some(entry) = sessions.lock().get_mut(&session_id) {
            // Freeze the endpoint identity BEFORE adopting the profile, or a
            // second quick-connect to the same address stops matching this
            // live session and opens a duplicate window.
            if entry.dedup_key.is_none() {
                entry.dedup_key = Some(entry.machine_key());
            }
            entry.profile_id = Some(profile.id.clone());
        }
        // The connection this host was born from is live, so the tile would
        // otherwise claim the machine has never been connected to.
        if let Err(e) = store.touch_connected(&profile.id) {
            tracing::warn!(profile = %profile.id, "failed to record the connection: {e}");
        }
        write_credentials(&store, &credentials, &profile.id, &pending);
        tracing::info!(
            session = %session_id, profile = %profile.id,
            "saved a host profile for an ad-hoc session that remembered its password"
        );
        // The Library owns no session window, so this broadcast is the only
        // way the new host appears without the user reopening the window.
        let _ = app.emit(
            SESSIONS_EVENT,
            serde_json::json!({
                "type": "host-adopted",
                "sessionId": session_id,
                "profileId": profile.id,
                "address": profile.address,
                "port": profile.port,
                "protocol": profile.protocol,
            }),
        );
    });
}

/// What a stored credential blob gives the driver for one protocol.
///
/// Split out of `connect_session` so the choice of fields can be tested
/// without a keychain or a window. `configured_domain` is the RDP profile's
/// own domain setting, `None` for every other protocol.
fn stored_credentials_for(
    kind: ProtocolKind,
    stored: vnc_store::StoredCredentials,
    configured_domain: Option<String>,
    vnc_password_only: bool,
) -> vnc_core::Credentials {
    match kind {
        ProtocolKind::Rdp => vnc_core::Credentials {
            username: stored.rdp_user,
            password: stored.rdp_password,
            // The profile's configured domain wins over the stored one: the
            // blob is where a domain typed at a prompt lands, the setting is
            // where the user deliberately put one.
            domain: configured_domain
                .filter(|d| !d.is_empty())
                .or(stored.rdp_domain),
        },
        // SSH has no logon domain. The username is the remote account; an
        // empty one means "the same user as here", which the driver resolves,
        // so it is left empty rather than guessed at here.
        ProtocolKind::Ssh => vnc_core::Credentials {
            username: stored.ssh_user,
            // The account password, not the key passphrase: those unlock
            // different things and conflating them would offer a passphrase
            // as a password.
            password: stored.ssh_password,
            domain: None,
        },
        // VeNCrypt user/pass wins when present; the plain VNC password is the
        // fallback (vnc-core picks what the negotiated security type needs).
        // The user name is the one the host editor saves for Apple Screen
        // Sharing too, so a Mac with both stored connects without a prompt,
        // and one with only the name gets a prompt with the name filled in.
        // RFB has no logon domain.
        //
        // A host set to "VNC password only" takes the plain VNC password
        // first: one saved earlier under Apple auth would otherwise win over
        // the password typed after switching, and connect with the wrong one.
        _ if vnc_password_only => vnc_core::Credentials {
            username: None,
            password: stored.vnc_password.or(stored.vencrypt_pass),
            domain: None,
        },
        _ => vnc_core::Credentials {
            username: stored.vencrypt_user,
            password: stored.vencrypt_pass.or(stored.vnc_password),
            domain: None,
        },
    }
}

/// Whether reaching `Connected` is proof that the credential was accepted.
///
/// For VNC it always is: every RFB security type either authenticates or
/// fails the handshake. For RDP it is only true when CredSSP ran. With NLA
/// off the credentials go out in the Client Info PDU and Windows evaluates
/// them inside the session, so the connection completes whether the password
/// was right or wrong, and writing it to the keychain there would store a
/// password nothing has ever accepted (PRDRDP/00 R14). Such a session settles
/// later, on the server's own logon notification, or not at all.
///
/// The method strings are `remote-core`'s stable identifiers, `nla-ntlm`,
/// `nla-kerberos` and `tls` (PRDRDP/00 R12), so the test is a prefix rather
/// than a list this file has to keep in step with phase 3.
fn connected_proves_the_credential(protocol: ProtocolKind, auth_method: Option<&str>) -> bool {
    match protocol {
        ProtocolKind::Rdp => auth_method.is_some_and(|m| m.starts_with("nla")),
        _ => true,
    }
}

/// Whether this state change is the point at which the server has accepted
/// the credential, so a "remember" request can be written.
///
/// `Connected` follows [`connected_proves_the_credential`]. `Negotiating`
/// proves it for VNC only: RFB sends it straight after a security result of
/// OK, and before ServerInit, so a session that authenticated and then died
/// (an SSH tunnel dropping under it is the case from issue #9) used to throw
/// away a password the server had just accepted. RDP is deliberately left on
/// `Connected` and the logon notification. Its `Negotiating` also follows a
/// fallback from failed network level authentication to plain TLS, which
/// proves nothing about the password.
fn authentication_proves_the_credential(
    protocol: ProtocolKind,
    state: &SessionState,
    auth_method: Option<&str>,
) -> bool {
    match state {
        SessionState::Connected => connected_proves_the_credential(protocol, auth_method),
        SessionState::Negotiating => protocol == ProtocolKind::Vnc,
        _ => false,
    }
}

/// Write whatever this session asked to remember, now that something has
/// proved it. Called from at most one place per session.
fn persist_now(
    app: &AppHandle,
    ctx: &CredentialSaveCtx,
    sessions: &Arc<Mutex<HashMap<String, SessionEntry>>>,
    session_id: &str,
) {
    let pending = ctx.pending.lock().remove(session_id);
    let (home, protocol) = {
        let sessions = sessions.lock();
        let entry = sessions.get(session_id);
        (
            credential_home(pending.is_some(), entry),
            entry.map(SessionEntry::protocol).unwrap_or_default(),
        )
    };
    match (home, pending) {
        (CredentialHome::Profile(profile_id), Some(pending)) => {
            persist_credentials(ctx, profile_id, pending)
        }
        (CredentialHome::AdoptEndpoint { address, port }, Some(pending)) => adopt_session_host(
            app, ctx, sessions, session_id, protocol, address, port, pending,
        ),
        // Nothing asked for, or nothing left to attribute it to.
        _ => {}
    }
}

/// React to a state change for the pending-credential lifecycle.
///
/// Only a state that proves the credential persists anything, see
/// [`authentication_proves_the_credential`]; every terminal state drops the
/// intent without touching the keychain.
fn settle_pending_credentials(
    app: &AppHandle,
    ctx: &CredentialSaveCtx,
    sessions: &Arc<Mutex<HashMap<String, SessionEntry>>>,
    session_id: &str,
    state: &SessionState,
    auth_method: Option<&str>,
) {
    match state {
        SessionState::Connected | SessionState::Negotiating => {
            let protocol = sessions
                .lock()
                .get(session_id)
                .map(SessionEntry::protocol)
                .unwrap_or_default();
            if authentication_proves_the_credential(protocol, state, auth_method) {
                persist_now(app, ctx, sessions, session_id);
            } else if matches!(state, SessionState::Connected) {
                // Held, not dropped: the logon notification may still arrive
                // and prove it. The event stream closing drops it unwritten.
                tracing::debug!(
                    session = %session_id,
                    "connected without network level authentication, waiting for a logon before saving"
                );
            }
        }
        SessionState::Disconnected { .. } => {
            // Never persist a password the server did not accept. Anything
            // still pending here was never proved.
            let dropped = ctx.pending.lock().remove(session_id).is_some();
            if dropped {
                tracing::debug!(session = %session_id, "dropped unsaved credentials (disconnected)");
            }
        }
        _ => {}
    }
}

/// The machine a session is talking to, carried on every [`SESSIONS_EVENT`] /
/// [`SESSIONS_STATS_EVENT`] broadcast so the Library can map a session onto a
/// tile (profile id, or address:port for an ad-hoc connect) without a lookup.
struct SessionEndpoint {
    profile_id: Option<String>,
    address: String,
    port: u16,
    protocol: ProtocolKind,
}

/// The "this machine is opening" claim, released when it goes out of scope.
///
/// `open_session_window` claims the machine so that a second connect gesture
/// inside the gap between asking for a window and the window connecting finds
/// the first one. `connect_session` is the other half of that handshake: it
/// releases the claim when the session is established, and it has to release
/// it when it is NOT, or the machine counts as "already open" for the whole
/// grace period after a connect that failed.
struct OpeningClaim {
    windows: Arc<Mutex<HashMap<String, crate::state::PendingWindow>>>,
    id: String,
    released: bool,
}

impl OpeningClaim {
    fn new(windows: Arc<Mutex<HashMap<String, crate::state::PendingWindow>>>, id: String) -> Self {
        Self {
            windows,
            id,
            released: false,
        }
    }

    /// Give the claim back now. The session is established, so the machine is
    /// open for a different reason.
    fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        self.windows.lock().remove(&self.id);
    }

    /// Keep the claim.
    ///
    /// The claim is what makes a second connect gesture find the first one,
    /// and it is released when the connect ENDS. A connect that is waiting on
    /// a person has not ended: the machine is opening, a fingerprint dialog
    /// is on the screen, and a second gesture in that window would otherwise
    /// find nothing and open a SECOND window for the same machine.
    ///
    /// The approval that answers the dialog comes back through this same
    /// command, and its claim removes the entry when it is done.
    fn hold(&mut self) {
        self.released = true;
    }
}

impl Drop for OpeningClaim {
    fn drop(&mut self) {
        self.release();
    }
}

/// The kebab-case tag of a `SessionState`, exactly as serde spells it in the
/// per-window `state-changed` event, extracted from the serialized form so
/// the two can never drift apart.
fn state_tag(state: &SessionState) -> Option<String> {
    let value = serde_json::to_value(state).ok()?;
    Some(value.get("state")?.as_str()?.to_string())
}

fn route_tag(route: remote_core::events::BoundaryRoute) -> &'static str {
    use remote_core::events::BoundaryRoute;
    match route {
        BoundaryRoute::Direct => "direct",
        BoundaryRoute::Relay => "relay",
        BoundaryRoute::Unknown => "unknown",
    }
}

// The supervisor emits Error immediately before a terminal failure. A user
// cancellation also emits Disconnected, but without that preceding Error.
// Never broadcast server-provided error text or authentication details.
fn library_state_event(
    session_id: &str,
    state: &SessionState,
    preceding_error: bool,
) -> Option<serde_json::Value> {
    let tag = state_tag(state)?;
    Some(serde_json::json!({
        "type": "state",
        "sessionId": session_id,
        "state": tag,
        "failed": preceding_error && matches!(state, SessionState::Disconnected { .. }),
    }))
}

#[test]
fn library_failures_are_explicit_and_redacted() {
    let end = SessionState::Disconnected {
        reason: "private.example".into(),
        can_retry: false,
        symbol: Some("private-value".into()),
    };
    assert_eq!(
        library_state_event("a", &end, true).unwrap(),
        serde_json::json!({"type":"state","sessionId":"a","state":"disconnected","failed":true})
    );
    assert_eq!(
        library_state_event("a", &end, false).unwrap()["failed"],
        false
    );
    assert_eq!(
        library_state_event("a", &SessionState::Connected, true).unwrap()["failed"],
        false
    );
}

/// Bounds apply to both queue shapes: many tiny events and a few huge frames.
const SESSION_EVENT_BYTE_BUDGET: usize = 64 * 1024 * 1024;
const SESSION_EVENT_EVENT_BUDGET: usize = 256;
const PTY_UNACKED_BYTE_BUDGET: usize = 64 * 1024 * 1024;
const RESYNC_REQUEST_GAP: Duration = Duration::from_millis(250);

/// Payload bytes an event keeps alive while queued. Protected events are
/// billed too: protection from deletion must not mean exemption from limits.
fn session_event_bytes(event: &SessionEvent) -> usize {
    use remote_core::events::{ProtocolEvent, SshEvent};
    match event {
        SessionEvent::FramebufferUpdate { rects, .. } => {
            12usize.saturating_add(rects.iter().map(framing::encoded_rect_len).sum())
        }
        SessionEvent::DesktopName(name)
        | SessionEvent::ClipboardText(name)
        | SessionEvent::Error(name) => name.len(),
        SessionEvent::ScreenLayout { screens } => screens.len() * 16,
        SessionEvent::CursorUpdate(shape) => shape.pixels.len(),
        SessionEvent::Audio(packet) => packet.pcm.len().saturating_mul(2),
        SessionEvent::CertificatePrompt {
            fingerprint,
            subject,
            ..
        } => fingerprint.len().saturating_add(subject.len()),
        SessionEvent::Protocol(ProtocolEvent::Ssh(SshEvent::Output(data)))
        | SessionEvent::Protocol(ProtocolEvent::Ssh(SshEvent::ResetTerminal(data))) => data.len(),
        SessionEvent::Protocol(ProtocolEvent::Ssh(SshEvent::Notice(message))) => message.len(),
        _ => 0,
    }
}

const HIDDEN_FRAME_GAP: std::time::Duration = std::time::Duration::from_millis(500);

fn presentation_due(visible: bool, last: Option<Instant>, now: Instant) -> bool {
    visible || last.is_none_or(|last| now.saturating_duration_since(last) >= HIDDEN_FRAME_GAP)
}

/// Limit hidden presentation before decoding or queuing. An active agent
/// still needs the complete stream for its mirror and damage tracking.
fn prepare_session_event(
    app: &AppHandle,
    session_id: &str,
    event: SessionEvent,
    last_presented: &mut Option<Instant>,
) -> Option<SessionEvent> {
    let SessionEvent::FramebufferUpdate { rects, damage } = event else {
        return Some(event);
    };
    let state = app.try_state::<AppState>();
    let visible = state.as_ref().is_none_or(|state| {
        state
            .sessions
            .lock()
            .get(session_id)
            .is_none_or(|entry| entry.facts.lock().presentation_visible)
    });
    let now = Instant::now();
    let present = presentation_due(visible, *last_presented, now);
    let tracked = state
        .as_ref()
        .is_some_and(|state| state.agent.tracks_frames(session_id));
    let reference_barrier = rects.iter().any(|rect| {
        matches!(
            rect.payload,
            remote_core::events::RectPayload::CopyRect { .. }
                | remote_core::events::RectPayload::H264 { .. }
        )
    });
    if !present && !tracked && !reference_barrier {
        return None;
    }
    let rects = framing::decode_jpeg_rects(rects);
    if let Some(state) = state {
        state.agent.feed(session_id, &rects);
    }
    if present || reference_barrier {
        if present {
            *last_presented = Some(now);
        }
        Some(SessionEvent::FramebufferUpdate { rects, damage })
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueueClass {
    /// SSH, lifecycle, credentials and other events that apply backpressure.
    Protected,
    /// Self-contained pixels, audio and cursor state; only the oldest may go.
    Replaceable { frame: bool },
    /// CopyRect/H.264 and every older event are dependency-sensitive.
    ReferenceBarrier,
}

struct QueuedSessionEvent {
    event: SessionEvent,
    bytes: usize,
    class: QueueClass,
    sequence: u64,
}

impl QueuedSessionEvent {
    fn new(event: SessionEvent) -> Self {
        use remote_core::events::RectPayload;
        let class = match &event {
            SessionEvent::FramebufferUpdate { rects, .. }
                if rects.iter().any(|rect| {
                    matches!(
                        rect.payload,
                        RectPayload::CopyRect { .. } | RectPayload::H264 { .. }
                    )
                }) =>
            {
                QueueClass::ReferenceBarrier
            }
            SessionEvent::FramebufferUpdate { .. } => QueueClass::Replaceable { frame: true },
            SessionEvent::CursorUpdate(_)
            | SessionEvent::CursorPosition { .. }
            | SessionEvent::Audio(_) => QueueClass::Replaceable { frame: false },
            _ => QueueClass::Protected,
        };
        let bytes = session_event_bytes(&event);
        Self {
            event,
            bytes,
            class,
            sequence: 0,
        }
    }

    fn pty_bytes(&self) -> usize {
        use remote_core::events::{ProtocolEvent, SshEvent};
        match &self.event {
            SessionEvent::Protocol(ProtocolEvent::Ssh(SshEvent::Output(data)))
            | SessionEvent::Protocol(ProtocolEvent::Ssh(SshEvent::ResetTerminal(data))) => {
                data.len()
            }
            _ => 0,
        }
    }

    fn replacement_cover(&self) -> Option<remote_core::geometry::Rect> {
        use remote_core::events::RectPayload;
        let SessionEvent::FramebufferUpdate { rects, .. } = &self.event else {
            return None;
        };
        let [decoded] = rects.as_slice() else {
            return None;
        };
        match decoded.payload {
            RectPayload::Rgba(_) | RectPayload::Jpeg(_) => Some(decoded.rect),
            _ => None,
        }
    }

    fn damage(&self) -> Option<remote_core::geometry::Rect> {
        match &self.event {
            SessionEvent::FramebufferUpdate { damage, .. } => Some(*damage),
            _ => None,
        }
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
struct TrimReport {
    events: usize,
    bytes: usize,
    needs_resync: bool,
}

fn rect_contains(outer: remote_core::geometry::Rect, inner: remote_core::geometry::Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && u32::from(inner.x) + u32::from(inner.width)
            <= u32::from(outer.x) + u32::from(outer.width)
        && u32::from(inner.y) + u32::from(inner.height)
            <= u32::from(outer.y) + u32::from(outer.height)
}

/// One linear retain pass. Reference barriers pin themselves and everything
/// older; controls and SSH are never candidates. Uncovered frame loss is
/// reported explicitly so the caller can request a real non-incremental update.
fn trim_event_queue(queue: &mut VecDeque<QueuedSessionEvent>, bytes: &mut usize) -> TrimReport {
    let mut report = TrimReport::default();
    if queue.len() <= SESSION_EVENT_EVENT_BUDGET && *bytes <= SESSION_EVENT_BYTE_BUDGET {
        return report;
    }
    let barrier = queue
        .iter()
        .rev()
        .find(|entry| entry.class == QueueClass::ReferenceBarrier)
        .map_or(0, |entry| entry.sequence);
    let newest_frame = queue
        .iter()
        .rev()
        .find(|entry| entry.damage().is_some())
        .map_or(0, |entry| entry.sequence);
    let newest_other = queue
        .iter()
        .rev()
        .find(|entry| matches!(entry.class, QueueClass::Replaceable { frame: false }))
        .map_or(0, |entry| entry.sequence);
    let newest_cover = queue
        .iter()
        .find(|entry| entry.sequence == newest_frame)
        .and_then(QueuedSessionEvent::replacement_cover);
    let mut events = queue.len();
    queue.retain(|entry| {
        let over = events > SESSION_EVENT_EVENT_BUDGET || *bytes > SESSION_EVENT_BYTE_BUDGET;
        let replaceable = matches!(entry.class, QueueClass::Replaceable { .. });
        let covered = newest_cover.is_some_and(|cover| {
            entry
                .damage()
                .is_some_and(|damage| rect_contains(cover, damage))
        });
        let drop = over
            && replaceable
            && entry.sequence > barrier
            && entry.sequence != newest_frame
            && entry.sequence != newest_other;
        if !drop {
            return true;
        }
        if matches!(entry.class, QueueClass::Replaceable { frame: true }) && !covered {
            report.needs_resync = true;
        }
        events -= 1;
        *bytes = bytes.saturating_sub(entry.bytes);
        report.events += 1;
        report.bytes = report.bytes.saturating_add(entry.bytes);
        false
    });
    report
}

#[derive(Default)]
struct PushOutcome {
    pending: Option<QueuedSessionEvent>,
    trimmed: TrimReport,
}

#[derive(Default)]
struct SessionEventQueue {
    entries: VecDeque<QueuedSessionEvent>,
    bytes: usize,
    next_sequence: u64,
}

impl SessionEventQueue {
    fn push(&mut self, mut entry: QueuedSessionEvent) -> PushOutcome {
        self.next_sequence = self.next_sequence.saturating_add(1);
        entry.sequence = self.next_sequence;
        self.bytes = self.bytes.saturating_add(entry.bytes);
        self.entries.push_back(entry);
        let trimmed = trim_event_queue(&mut self.entries, &mut self.bytes);
        let over = self.entries.len() > SESSION_EVENT_EVENT_BUDGET
            || self.bytes > SESSION_EVENT_BYTE_BUDGET;
        // A single indivisible event is allowed through alone. Splitting a
        // clipboard or terminal event would change its meaning; waiting for
        // everything older to drain preserves both bounds and byte exactness.
        if over && self.entries.len() > 1 {
            let pending = self.entries.pop_back().expect("the new event is last");
            self.bytes = self.bytes.saturating_sub(pending.bytes);
            return PushOutcome {
                pending: Some(pending),
                trimmed,
            };
        }
        PushOutcome {
            pending: None,
            trimmed,
        }
    }

    fn pop_front(&mut self) -> Option<QueuedSessionEvent> {
        let entry = self.entries.pop_front()?;
        self.bytes = self.bytes.saturating_sub(entry.bytes);
        Some(entry)
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Debug, Default)]
struct PtyFlowState {
    unacked_bytes: usize,
    closed: bool,
}

/// Real consumer credit for lossless terminal bytes, independent of the
/// lossy pixel queue. The frontend acknowledges only after `term.write`.
#[derive(Debug, Default)]
struct PtyFlowControl {
    state: Mutex<PtyFlowState>,
    notify: tokio::sync::Notify,
}

impl PtyFlowControl {
    async fn acquire(&self, bytes: usize) -> bool {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.state.lock();
                if state.closed {
                    return false;
                }
                let alone_oversize = state.unacked_bytes == 0 && bytes > PTY_UNACKED_BYTE_BUDGET;
                if alone_oversize
                    || state.unacked_bytes.saturating_add(bytes) <= PTY_UNACKED_BYTE_BUDGET
                {
                    state.unacked_bytes = state.unacked_bytes.saturating_add(bytes);
                    return true;
                }
            }
            notified.await;
        }
    }

    fn release(&self, bytes: usize) {
        let mut state = self.state.lock();
        state.unacked_bytes = state.unacked_bytes.saturating_sub(bytes);
        drop(state);
        self.notify.notify_waiters();
    }

    fn reset(&self) {
        let mut state = self.state.lock();
        state.unacked_bytes = 0;
        drop(state);
        self.notify.notify_waiters();
    }

    fn close(&self) {
        let mut state = self.state.lock();
        state.closed = true;
        state.unacked_bytes = 0;
        drop(state);
        self.notify.notify_waiters();
    }
}

type PtyFlows = Mutex<HashMap<String, Arc<PtyFlowControl>>>;

fn pty_flows() -> &'static PtyFlows {
    static FLOWS: std::sync::OnceLock<PtyFlows> = std::sync::OnceLock::new();
    FLOWS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pty_flow(session_id: &str) -> Option<Arc<PtyFlowControl>> {
    pty_flows().lock().get(session_id).cloned()
}

#[derive(Default)]
struct ResyncRequests {
    last_request: Option<Instant>,
    trailing_scheduled: bool,
}

async fn request_resync(
    commands: &mpsc::Sender<ClientCommand>,
    report: &TrimReport,
    requests: &mut ResyncRequests,
) -> bool {
    if !report.needs_resync {
        return true;
    }
    let now = Instant::now();
    let wait = requests.last_request.map_or(Duration::ZERO, |last| {
        RESYNC_REQUEST_GAP.saturating_sub(now.saturating_duration_since(last))
    });
    if wait.is_zero() {
        if commands.send(ClientCommand::Refresh).await.is_err() {
            return false;
        }
        requests.last_request = Some(now);
        requests.trailing_scheduled = false;
        return true;
    }
    if !requests.trailing_scheduled {
        // Coalesce bursts without forgetting the last loss. The trailing
        // request runs even if no further session event arrives.
        requests.trailing_scheduled = true;
        let commands = commands.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(wait).await;
            let _ = commands.send(ClientCommand::Refresh).await;
        });
    }
    true
}

async fn relay_session_events<F>(
    mut rx: mpsc::Receiver<SessionEvent>,
    tx: mpsc::Sender<SessionEvent>,
    commands: mpsc::Sender<ClientCommand>,
    pty: Arc<PtyFlowControl>,
    mut prepare: F,
) where
    F: FnMut(SessionEvent) -> Option<SessionEvent> + Send,
{
    let mut queue = SessionEventQueue::default();
    let mut pending = None;
    let mut input_open = true;
    let mut resync = ResyncRequests::default();
    'relay: loop {
        if pending.is_none() && input_open && queue.is_empty() {
            match rx.recv().await {
                Some(event) => {
                    if let Some(event) = prepare(event) {
                        pending = Some(QueuedSessionEvent::new(event));
                    }
                }
                None => input_open = false,
            }
        }
        if let Some(entry) = pending.take() {
            let outcome = queue.push(entry);
            pending = outcome.pending;
            if !request_resync(&commands, &outcome.trimmed, &mut resync).await {
                break;
            }
        }
        // Drain available input BEFORE taking the front event. Without this
        // order a fast stream is forwarded one event per loop turn, so a
        // burst of frames never meets the trim policy as a burst.
        if input_open {
            for _ in 0..128 {
                if pending.is_some() {
                    break;
                }
                let Ok(event) = rx.try_recv() else { break };
                let Some(event) = prepare(event) else {
                    continue;
                };
                let outcome = queue.push(QueuedSessionEvent::new(event));
                pending = outcome.pending;
                if !request_resync(&commands, &outcome.trimmed, &mut resync).await {
                    break 'relay;
                }
            }
        }
        let Some(entry) = queue.pop_front() else {
            if !input_open && pending.is_none() {
                break;
            }
            continue;
        };
        let pty_bytes = entry.pty_bytes();
        if pty_bytes > 0 {
            tokio::select! {
                _ = tx.closed() => break 'relay,
                acquired = pty.acquire(pty_bytes) => {
                    if !acquired {
                        break 'relay;
                    }
                }
            }
        }
        if tx.send(entry.event).await.is_err() {
            if pty_bytes > 0 {
                pty.release(pty_bytes);
            }
            break;
        }
    }
    pty.close();
}

/// Relay driver events through count-and-byte bounded queues. Lossless events
/// wait for room; only replaceable events can be shed, with explicit resync.
fn bound_session_events(
    app: AppHandle,
    session_id: String,
    rx: mpsc::Receiver<SessionEvent>,
    commands: mpsc::Sender<ClientCommand>,
    pty: Arc<PtyFlowControl>,
) -> mpsc::Receiver<SessionEvent> {
    let (tx, out) = mpsc::channel::<SessionEvent>(16);
    tauri::async_runtime::spawn(async move {
        let mut last_presented = None;
        relay_session_events(rx, tx, commands, pty, move |event| {
            prepare_session_event(&app, &session_id, event, &mut last_presented)
        })
        .await;
    });
    out
}

/// A video upload can release only its current viewer's pending picture.
#[tauri::command]
pub fn ack_boundary_video(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    token: u32,
    ok: bool,
) -> Result<(), String> {
    let sessions = state.sessions.lock();
    if !sessions
        .get(&session_id)
        .is_some_and(|entry| entry.window_label == window.label())
    {
        return Err("session viewer is no longer current".into());
    }
    state
        .protocols
        .boundary
        .video_uploaded(&session_id, token, ok);
    Ok(())
}

/// The frontend returns terminal credit only after consuming the bytes.
#[tauri::command]
pub fn ack_session_pty(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    bytes: usize,
) -> Result<(), String> {
    let owns_viewer = state
        .sessions
        .lock()
        .get(&session_id)
        .is_some_and(|entry| entry.window_label == window.label());
    if !owns_viewer {
        return Err("session viewer is no longer current".into());
    }
    if let Some(flow) = pty_flow(&session_id) {
        flow.release(bytes);
    }
    Ok(())
}

#[cfg(test)]
mod event_budget_tests {
    use super::*;
    use remote_core::events::{ProtocolEvent, SshEvent};
    use remote_core::geometry::Rect;
    use remote_core::{DecodedRect, RectPayload};

    #[test]
    fn hidden_previews_are_throttled_and_visible_frames_are_immediate() {
        let now = Instant::now();
        assert!(presentation_due(false, None, now));
        assert!(!presentation_due(false, Some(now), now));
        assert!(presentation_due(false, Some(now), now + HIDDEN_FRAME_GAP));
        assert!(presentation_due(true, Some(now), now));
    }

    fn frame_at(x: u16) -> SessionEvent {
        SessionEvent::FramebufferUpdate {
            rects: vec![DecodedRect {
                rect: Rect::new(x, 0, 1, 1),
                payload: RectPayload::Rgba(bytes::Bytes::from_static(&[0; 4])),
            }],
            damage: Rect::new(x, 0, 1, 1),
        }
    }

    fn frame() -> SessionEvent {
        frame_at(0)
    }

    fn copy_frame() -> SessionEvent {
        SessionEvent::FramebufferUpdate {
            rects: vec![DecodedRect {
                rect: Rect::new(0, 0, 1, 1),
                payload: RectPayload::CopyRect { src_x: 1, src_y: 1 },
            }],
            damage: Rect::new(0, 0, 1, 1),
        }
    }

    fn h264_frame(keyframe: bool) -> SessionEvent {
        SessionEvent::FramebufferUpdate {
            rects: vec![DecodedRect {
                rect: Rect::new(0, 0, 1, 1),
                payload: RectPayload::H264 {
                    data: vec![1, 2, 3],
                    flags: 0,
                    context_id: 0,
                    reset: keyframe,
                    keyframe,
                },
            }],
            damage: Rect::new(0, 0, 1, 1),
        }
    }

    #[test]
    fn over_budget_drops_old_pixels_but_keeps_control_events_and_requests_resync() {
        let huge = SESSION_EVENT_BYTE_BUDGET + 1;
        let mut queue = SessionEventQueue::default();
        for event in [frame(), SessionEvent::Bell, frame_at(1)] {
            let mut entry = QueuedSessionEvent::new(event);
            // Controls are billed zero; only the two frames consume the
            // payload budget in this fixture.
            entry.bytes = if matches!(entry.event, SessionEvent::Bell) {
                0
            } else {
                huge
            };
            queue.next_sequence += 1;
            entry.sequence = queue.next_sequence;
            queue.bytes += entry.bytes;
            queue.entries.push_back(entry);
        }
        let report = trim_event_queue(&mut queue.entries, &mut queue.bytes);
        assert_eq!(queue.entries.len(), 2);
        assert!(matches!(queue.entries[0].event, SessionEvent::Bell));
        assert!(matches!(
            queue.entries[1].event,
            SessionEvent::FramebufferUpdate { .. }
        ));
        assert_eq!(queue.bytes, huge);
        assert!(report.needs_resync);
        assert_eq!(report.events, 1);
    }

    #[test]
    fn a_single_oversize_frame_is_not_dropped() {
        let mut queue = SessionEventQueue::default();
        let mut entry = QueuedSessionEvent::new(frame());
        entry.bytes = SESSION_EVENT_BYTE_BUDGET + 1;
        let outcome = queue.push(entry);
        assert!(outcome.pending.is_none());
        assert_eq!(queue.entries.len(), 1);
        assert_eq!(queue.bytes, SESSION_EVENT_BYTE_BUDGET + 1);
    }

    #[test]
    fn copyrect_and_h264_pin_the_reference_chain() {
        for barrier in [copy_frame(), h264_frame(false), h264_frame(true)] {
            let mut queue = SessionEventQueue::default();
            for event in [frame(), barrier, SessionEvent::Bell] {
                let mut entry = QueuedSessionEvent::new(event);
                entry.bytes = SESSION_EVENT_BYTE_BUDGET;
                queue.next_sequence += 1;
                entry.sequence = queue.next_sequence;
                queue.bytes += entry.bytes;
                queue.entries.push_back(entry);
            }
            let report = trim_event_queue(&mut queue.entries, &mut queue.bytes);
            assert_eq!(report.events, 0);
            assert_eq!(queue.entries.len(), 3);
            assert!(!report.needs_resync);
        }
    }

    #[test]
    fn protected_events_apply_backpressure_instead_of_exceeding_the_count_cap() {
        let mut queue = SessionEventQueue::default();
        for _ in 0..SESSION_EVENT_EVENT_BUDGET {
            assert!(queue
                .push(QueuedSessionEvent::new(SessionEvent::Bell))
                .pending
                .is_none());
        }
        let outcome = queue.push(QueuedSessionEvent::new(SessionEvent::Error("last".into())));
        assert!(matches!(
            outcome.pending.unwrap().event,
            SessionEvent::Error(_)
        ));
        assert_eq!(queue.entries.len(), SESSION_EVENT_EVENT_BUDGET);
    }

    #[test]
    fn a_fully_replaced_frame_does_not_request_a_redundant_resync() {
        let mut queue = SessionEventQueue::default();
        for event in [frame(), frame()] {
            let mut entry = QueuedSessionEvent::new(event);
            entry.bytes = SESSION_EVENT_BYTE_BUDGET;
            queue.next_sequence += 1;
            entry.sequence = queue.next_sequence;
            queue.bytes += entry.bytes;
            queue.entries.push_back(entry);
        }
        let report = trim_event_queue(&mut queue.entries, &mut queue.bytes);
        assert_eq!(report.events, 1);
        assert!(!report.needs_resync);
    }

    #[tokio::test]
    async fn ssh_output_over_64_mib_is_lossless_and_a_slow_consumer_backpressures_the_driver() {
        let (input_tx, input_rx) = mpsc::channel(1);
        let (output_tx, mut output_rx) = mpsc::channel(1);
        let (commands, _command_rx) = mpsc::channel(4);
        let flow = Arc::new(PtyFlowControl::default());
        let relay_flow = flow.clone();
        let relay = tokio::spawn(relay_session_events(
            input_rx, output_tx, commands, relay_flow, Some,
        ));
        let big = vec![b'x'; SESSION_EVENT_BYTE_BUDGET + 1024];
        let output = |data: Vec<u8>| {
            SessionEvent::Protocol(ProtocolEvent::Ssh(SshEvent::Output(data.into())))
        };
        input_tx.send(output(big.clone())).await.unwrap();
        while output_rx.capacity() != 0 {
            tokio::task::yield_now().await;
        }
        input_tx.send(output(b"second".to_vec())).await.unwrap();
        input_tx.send(SessionEvent::Bell).await.unwrap();
        let rest = {
            let sender = input_tx.clone();
            let sender2 = sender.clone();
            let blocked = sender2.send(output(b"third".to_vec()));
            tokio::pin!(blocked);
            assert!(
                tokio::time::timeout(Duration::from_millis(40), &mut blocked)
                    .await
                    .is_err()
            );

            let first = output_rx.recv().await.unwrap();
            let SessionEvent::Protocol(ProtocolEvent::Ssh(SshEvent::Output(first))) = first else {
                panic!("expected terminal output");
            };
            assert_eq!(first.as_ref(), big);
            flow.release(first.len());
            let mut rest = Vec::new();
            // Drain the second chunk and the Bell before awaiting the blocked
            // sender: otherwise the relay's bounded output channel is full and
            // neither side can make progress.
            for _ in 0..2 {
                match output_rx.recv().await.unwrap() {
                    SessionEvent::Protocol(ProtocolEvent::Ssh(SshEvent::Output(data))) => {
                        rest.extend_from_slice(&data);
                        flow.release(data.len());
                    }
                    SessionEvent::Bell => rest.push(b'!'),
                    other => panic!("unexpected event: {other:?}"),
                }
            }
            blocked.as_mut().await.unwrap();
            match output_rx.recv().await.unwrap() {
                SessionEvent::Protocol(ProtocolEvent::Ssh(SshEvent::Output(data))) => {
                    rest.extend_from_slice(&data);
                    flow.release(data.len());
                }
                other => panic!("unexpected event: {other:?}"),
            }
            rest
        };
        assert_eq!(rest, b"second!third");
        drop(input_tx);
        relay.await.unwrap();
    }

    #[tokio::test]
    async fn an_uncovered_drop_queues_a_real_refresh_command() {
        let (input_tx, input_rx) = mpsc::channel(8);
        let (output_tx, mut output_rx) = mpsc::channel(8);
        let (commands, mut command_rx) = mpsc::channel(2);
        let flow = Arc::new(PtyFlowControl::default());
        let large_frame = |x| SessionEvent::FramebufferUpdate {
            rects: vec![DecodedRect {
                rect: Rect::new(x, 0, 1, 1),
                payload: RectPayload::Rgba(vec![0; SESSION_EVENT_BYTE_BUDGET + 1].into()),
            }],
            damage: Rect::new(x, 0, 1, 1),
        };
        input_tx.send(large_frame(0)).await.unwrap();
        input_tx.send(large_frame(1)).await.unwrap();
        drop(input_tx);
        let relay = tokio::spawn(relay_session_events(
            input_rx, output_tx, commands, flow, Some,
        ));
        assert!(matches!(
            command_rx.recv().await,
            Some(ClientCommand::Refresh)
        ));
        relay.await.unwrap();
        assert!(output_rx.recv().await.is_some());
    }
}

/// Forward a session's events, retiring the registry entry when the terminal
/// state passes through, and finishing whatever is left when the event stream
/// ends.
///
/// The entry is retired on the TERMINAL STATE rather than on the stream
/// draining, because draining waits for every sender clone to drop and a
/// Boundary `exec` task holds one for as long as its `client.call` may run
/// (`crates/boundary-driver/src/lib.rs:277`, `timeout + 15 s`). Under the old
/// schedule a Reconnect pressed in that window found the entry still
/// registered and failed with "still shutting down" (see
/// [`retire_session`]).
#[allow(clippy::too_many_arguments)] // internal plumbing fan-out, not an API
fn forward_events(
    app: AppHandle,
    sessions: Arc<Mutex<HashMap<String, SessionEntry>>>,
    creds_ctx: CredentialSaveCtx,
    session_id: String,
    view: Arc<Mutex<crate::session_view::SessionView>>,
    endpoint: SessionEndpoint,
    facts: Arc<Mutex<crate::state::SessionFacts>>,
    mut rx: mpsc::Receiver<SessionEvent>,
) {
    tauri::async_runtime::spawn(async move {
        // Two facts this task remembers across events, because the pure
        // `event_json` cannot: how the session authenticated (which decides
        // whether reaching `Connected` proved the password) and the audio
        // format last announced (so a format event is emitted on change
        // rather than once per 20 ms packet).
        let mut auth_method: Option<String> = None;
        let mut audio_format: Option<(u32, u8)> = None;
        // The sound card, created on the first block a server sends. A
        // session that never sends audio never opens a device, which matters
        // on a machine with none.
        let mut audio: Option<crate::audio::AudioPlayer> = None;
        // Whether the terminal state already took this id out of the
        // registry, so the drain-time path below does not repeat the
        // farewell — or worse, take out a REPLACEMENT that registered the
        // same id in the meantime.
        let mut retired = false;
        let mut last_route = None;
        let mut preceding_error = false;
        // The event and framebuffer channels are independently scheduled.
        // Bind each confirmed transport to an ordered marker on the binary channel.
        let mut picture_epoch = 0_u32;
        loop {
            let Some(event) = rx.recv().await else {
                // The session task has ended and dropped its sender.
                break;
            };
            if let SessionEvent::StateChanged(SessionState::Authenticating { method }) = &event {
                auth_method = Some(method.clone());
            }
            // Two facts the shell used to forward and forget. The agent plane
            // has no window to hold them for it, and it needs both: it refuses
            // an intent against a limb that is not connected, and it bounds
            // every coordinate against the framebuffer size. See
            // `crate::state::SessionFacts`.
            match &event {
                SessionEvent::StateChanged(state) => {
                    if let Some(entry) = sessions.lock().get(&session_id) {
                        entry.facts.lock().state = state.clone();
                    }
                }
                // The person at a Boundary computer allowing, or taking back,
                // commands and files. That is the consent an agent needs to be
                // on the session at all, so taking it back also takes the
                // wheel from any agent already attached.
                SessionEvent::Protocol(ProtocolEvent::Boundary {
                    control,
                    tools,
                    files,
                    clipboard,
                    audio: allowed_audio,
                    ..
                }) => {
                    if !*allowed_audio {
                        audio = None;
                        audio_format = None;
                    }
                    let was = sessions.lock().get(&session_id).map(|entry| {
                        let mut facts = entry.facts.lock();
                        facts.control = Some(*control);
                        facts.files = *files;
                        facts.clipboard = *clipboard;
                        facts.audio_allowed = *allowed_audio;
                        std::mem::replace(&mut facts.tools, *tools)
                    });
                    let revoked = (was == Some(true) && !*tools)
                        .then(|| app.try_state::<AppState>())
                        .flatten()
                        .and_then(|state| state.agent.revoke(&session_id));
                    if let Some(event) = revoked {
                        let _ = app.emit(crate::agent::AGENT_EVENT, event);
                        tracing::info!(session = %session_id, "the person at a Boundary computer took back commands and files, so its agent was stopped");
                    }
                }
                SessionEvent::DesktopResize { width, height } => {
                    if let Some(entry) = sessions.lock().get(&session_id) {
                        entry.facts.lock().size = Some((*width, *height));
                    }
                    // A resize bumps the geometry generation, which is what
                    // fences an agent's in flight coordinate against a screen
                    // that changed under it (PRDAgentPlug/00 R10). A human
                    // corrects a misplaced click in 50 ms without noticing; an
                    // agent does not, because it is waiting for a result.
                    if let Some(state) = app.try_state::<AppState>() {
                        state.agent.note_resize(&session_id, *width, *height);
                    }
                }
                // A driver's answer to an agent intent. This pump is the only
                // reader of the session's event stream, and the party waiting
                // for the answer is an `AttachedLimb` in the agent's own
                // process on the far side of the socket, so without this arm
                // the command really runs and the answer is dropped here:
                // `dvv_run` would report a timeout for work that succeeded.
                //
                // `event_json` returns `None` for both variants and that stays
                // right (`00 R50c`): they are addressed to the plane, not to
                // the person watching the window, and a served answer carries
                // a remote machine's own bytes.
                SessionEvent::AgentServed(_) | SessionEvent::AgentRefused(_) => {
                    crate::agent::server::note_agent_event(&session_id, &event);
                }
                _ => {}
            }
            if let SessionEvent::StateChanged(state) = &event {
                settle_pending_credentials(
                    &app,
                    &creds_ctx,
                    &sessions,
                    &session_id,
                    state,
                    auth_method.as_deref(),
                );
                // Any state transition means the handshake moved on, so an
                // outstanding prompt is no longer answerable.
                if !matches!(state, SessionState::Authenticating { .. }) {
                    creds_ctx.prompts.lock().remove(&session_id);
                }
                // Forget the button mask `send_input` sheds motion against.
                //
                // A reconnect keeps this registry entry but builds the
                // backend's input state from scratch, and input queued while
                // the session was down is discarded, so the cached mask can
                // outlive the only thing that made it true. A real press whose
                // mask happened to match it would then look like pure motion
                // and be dropped under backpressure. `-1` is no mask at all,
                // so the next pointer event is state changing whatever it
                // carries.
                if let Some(entry) = sessions.lock().get(&session_id) {
                    entry
                        .last_pointer_mask
                        .store(-1, std::sync::atomic::Ordering::Relaxed);
                }
                if let Some(payload) = library_state_event(&session_id, state, preceding_error) {
                    let _ = app.emit(SESSIONS_EVENT, payload);
                }
                if matches!(state, SessionState::Reconnecting { .. }) {
                    last_route = None;
                }
            }
            preceding_error = matches!(&event, SessionEvent::Error(_));
            if let SessionEvent::Protocol(ProtocolEvent::BoundaryNetwork { route, .. }) = &event {
                let tag = route_tag(*route);
                if last_route != Some(tag) {
                    last_route = Some(tag);
                    let _ = app.emit(
                        SESSIONS_EVENT,
                        serde_json::json!({"type":"route", "sessionId":session_id, "route":tag}),
                    );
                }
            }
            // Bandwidth broadcast for the Library's tile overlays, in
            // addition to the per-window stats event below.
            if let SessionEvent::Stats(stats) = &event {
                let _ = app.emit(
                    SESSIONS_STATS_EVENT,
                    serde_json::json!({
                        "sessionId": session_id,
                        "profileId": endpoint.profile_id,
                        "address": endpoint.address,
                        "port": endpoint.port,
                        "protocol": endpoint.protocol,
                        "stats": stats,
                    }),
                );
            }
            // A non-NLA RDP session cannot prove its password by connecting,
            // so the server's own logon notification is what settles it.
            if let SessionEvent::Protocol(ProtocolEvent::Rdp(RdpEvent::LogonInfo { .. })) = &event {
                persist_now(&app, &creds_ctx, &sessions, &session_id);
            }
            // The samples never become JSON; the format does, once, and again
            // only if the server changes it.
            if let SessionEvent::Audio(packet) = &event {
                let now = (packet.sample_rate, packet.channels);
                if audio_format != Some(now) {
                    audio_format = Some(now);
                    view.lock().emit(
                        &app,
                        serde_json::json!({
                            "sessionId": session_id,
                            "type": "audio-format",
                            "sampleRate": packet.sample_rate,
                            "channels": packet.channels,
                        }),
                    );
                }
            }
            // Record the question so a window that subscribed late can still
            // ask for it (see AppState::pending_prompts).
            if let SessionEvent::CredentialsRequired(req) = &event {
                creds_ctx
                    .prompts
                    .lock()
                    .insert(session_id.clone(), req.clone());
            }
            // The terminal state is the last lifecycle event a driver sends
            // (every supervisor emits it on every exit path, and the Boundary
            // driver at the end of its task), so it — not the channel
            // draining — is where this incarnation of the session id ends.
            let terminal = matches!(
                &event,
                SessionEvent::StateChanged(SessionState::Disconnected { .. })
            );
            match event {
                SessionEvent::FramebufferUpdate { rects, damage } => {
                    // `bound_session_events` already decoded JPEG and fed every
                    // update to the agent before applying the webview byte budget.
                    // What arrives here is only the person's presentation stream.
                    // Sent straight through, deliberately.
                    //
                    // This used to go through a credit scheme: hold at most a
                    // couple of frames until the webview acknowledged one, and
                    // accumulate whatever arrived while waiting. Measured
                    // against a real server pushing 13 MB/s it was much worse
                    // than the queue it replaced. The webview only has to be
                    // slightly slower than the server for the accumulator to
                    // fill, and on overflow it asked the server for a full
                    // screen repaint, which is a BIGGER frame, which starved
                    // the credit again. That loop ran every few seconds and
                    // pinned the session at 13 MB/s and 68 percent duty cycle
                    // while the picture sat still.
                    //
                    // The lesson is that the place to shed work is the place
                    // that does the work. The renderer bounds its own queue and
                    // prunes rects a later rect repaints, which cannot feed
                    // back into the protocol and so cannot storm. Flow control
                    // here, at a hop that can ask the server for more data, was
                    // the mistake.
                    // A failed send here is not back-pressure: it means the
                    // webview that opened this channel is gone (Tauri evaluates
                    // into the invoking webview, and an eval that cannot land
                    // has no reader left). Saturation still sheds frames via
                    // the renderer's own queue and must NOT set this flag.
                    // Once the webview is gone every later send fails too, so
                    // stop encoding for it — while the decode and the agent
                    // feed above keep running, because the agent plane is not
                    // the webview and must not stop perceiving.
                    let mut view = view.lock();
                    if !view.frame_channel_dead {
                        let view = &mut *view;
                        let channel = &view.channel;
                        let send = |bytes| channel.send(InvokeResponseBody::Raw(bytes));
                        let result = if endpoint.protocol == ProtocolKind::Boundary {
                            view.boundary_frames.send(rects, &damage, send)
                        } else {
                            framing::send_frame(rects, &damage, send)
                        };
                        match result {
                            Err(e) => {
                                tracing::warn!(session = %session_id, "frame channel send failed: {e}");
                                view.frame_channel_dead = true;
                            }
                            Ok(len) if protocol_trace_enabled() => {
                                tracing::info!(bytes = len, "frame -> webview");
                            }
                            Ok(_) => {}
                        }
                    }
                }
                SessionEvent::CursorUpdate(shape) => {
                    // Cache the shape, not a second clone of the encoded packet.
                    if let Err(e) = view.lock().send_cursor(shape) {
                        tracing::warn!(session = %session_id, "cursor channel send failed: {e}");
                    }
                }
                // Terminal bytes take the same binary path as pixels
                // (msg_type 3), and for the same reason: base64 in a JSON
                // envelope costs a third more bytes plus escaping plus a
                // `Value` allocation per chunk, which a fast-scrolling build
                // log turns into the bottleneck. The session has already
                // coalesced these, so one message is a batch of PTY reads.
                SessionEvent::Protocol(ProtocolEvent::Ssh(
                    remote_core::events::SshEvent::Output(data),
                )) => {
                    if let Err(e) = view.lock().send_pty(framing::PTY_STREAM_OUTPUT, &data) {
                        if let Some(flow) = pty_flow(&session_id) {
                            flow.release(data.len());
                        }
                        tracing::warn!(session = %session_id, "pty channel send failed: {e}");
                    }
                }
                // The mode reset travels on its own stream id, not as output.
                // These bytes are the app's correction for a dead session
                // (see `ssh_core::modes`), not something the server said, so a
                // UI that logs or replays output must be able to tell them
                // apart. Without them, a link cut while tmux had mouse
                // reporting on leaves the terminal spraying escape sequences
                // at the prompt on every mouse move.
                SessionEvent::Protocol(ProtocolEvent::Ssh(
                    remote_core::events::SshEvent::ResetTerminal(data),
                )) => {
                    if let Err(e) = view.lock().send_pty(framing::PTY_STREAM_RESET, &data) {
                        if let Some(flow) = pty_flow(&session_id) {
                            flow.release(data.len());
                        }
                        tracing::warn!(session = %session_id, "pty reset send failed: {e}");
                    }
                }
                // Decoded PCM goes to the sound card, not across IPC. The
                // format event above already told the UI what is playing, and
                // a JSON array of samples would be the audio equivalent of
                // shipping a whole framebuffer per block. `crate::audio` owns
                // the device on its own thread; this arm only hands it a
                // packet, which never blocks the session.
                SessionEvent::Audio(packet) => {
                    if facts.lock().audio_muted {
                        audio = None;
                    } else {
                        audio
                            .get_or_insert_with(crate::audio::AudioPlayer::start)
                            .play(packet);
                    }
                }
                other => {
                    if let Some(mut payload) = event_json(&session_id, &other) {
                        if endpoint.protocol == ProtocolKind::Boundary
                            && matches!(other, SessionEvent::StateChanged(SessionState::Connected))
                        {
                            picture_epoch = picture_epoch.wrapping_add(1).max(1);
                            payload["pictureEpoch"] = serde_json::json!(picture_epoch);
                        }
                        view.lock().emit(&app, payload);
                    }
                }
            }
            if terminal && !retired {
                retired = true;
                retire_session(&app, &sessions, &creds_ctx, &session_id);
            }
        }
        // A driver that ended WITHOUT a terminal state (a panic took the
        // session task) still gets its cleanup, on the schedule this always
        // used: the event stream draining. Everything below is skipped when
        // the terminal state already did it.
        if !retired {
            retire_session(&app, &sessions, &creds_ctx, &session_id);
        }
    });
}

/// Take a finished session out of the registry and tell the world it is
/// over.
///
/// Called when the forwarding task forwards the terminal `Disconnected`
/// state — and NOT when the event channel drains, which is what this cleanup
/// used to wait for. The channel drains only when every sender clone has
/// dropped, and a Boundary `exec` task holds one for as long as its
/// `client.call` may run (`crates/boundary-driver/src/lib.rs:277`,
/// `timeout + 15 s`), so the old schedule left the entry registered long
/// past [`reap_existing_session`]'s budget and a Reconnect clicked in that
/// window failed with "still shutting down". A terminal state, by contrast,
/// is sent by the driver task itself the moment the session ends, so
/// retiring on it is bounded by event processing rather than by how long a
/// remote command may run. The drain-time path calls this too, which is why
/// it is one function: whichever path gets here first does the work and the
/// other finds it done (`retired` in [`forward_events`]).
///
/// The registry entry goes LAST, after every farewell. `reap_existing_session`
/// waits for exactly this removal before letting a replacement register the
/// same id, so everything a person sees about the session ending — the
/// detached announcement, the `ended` in the window and in the Library — is
/// on its way before the slot frees.
fn retire_session(
    app: &AppHandle,
    sessions: &Arc<Mutex<HashMap<String, SessionEntry>>>,
    creds_ctx: &CredentialSaveCtx,
    session_id: &str,
) {
    let retired = sessions.lock().get(session_id).map(|entry| {
        // A driver can exit without a terminal event. Fence handoffs before
        // announcing retirement, even if the last protocol state was live.
        let mut facts = entry.facts.lock();
        if matches!(facts.state, SessionState::Connected) {
            facts.state = SessionState::Idle;
        }
        if let Some(view) = &entry.view {
            view.lock().cancel_handoff();
        }
        (entry.window_label.clone(), entry.started_at)
    });
    // No more input can be queued for this session, so its ordering gate
    // goes with it; a call numbered for a dead session is admitted and
    // then fails on the missing channel, which is the right answer.
    input_orders().lock().retain(|(id, _), _| id != session_id);
    if let Some(flow) = pty_flows().lock().remove(session_id) {
        flow.close();
    }

    // Any credential the user asked to remember but that never reached
    // `Connected` dies here, unwritten.
    creds_ctx.pending.lock().remove(session_id);
    // And so does an authentication prompt that was still on screen. The
    // prompt is only removed when the session moves out of
    // `Authenticating`, so a session that was cancelled while it was
    // asking for a password left its request behind for the life of the
    // process.
    if let Some(app_state) = app.try_state::<AppState>() {
        app_state.pending_prompts.lock().remove(session_id);
    }
    // An attachment must not outlive the session it attached to: the id
    // would otherwise still read as agent driven in a pane, and a later
    // session that happened to reuse it would inherit somebody else's
    // revocation.
    if let Some(state) = app.try_state::<AppState>() {
        state.agent.forget(session_id);
        let _ = app.emit(
            crate::agent::AGENT_EVENT,
            serde_json::json!({ "type": "detached", "sessionId": session_id }),
        );
    }
    let duration_s = retired
        .as_ref()
        .map(|(_, started_at)| started_at.elapsed().as_secs())
        .unwrap_or(0);
    if let Some((window_label, _)) = retired {
        let _ = app.emit_to(
            &window_label,
            "session://event",
            serde_json::json!({
                "sessionId": session_id,
                "type": "ended",
                "durationS": duration_s,
            }),
        );
    }
    let _ = app.emit(
        SESSIONS_EVENT,
        serde_json::json!({ "type": "ended", "sessionId": session_id, "durationS": duration_s }),
    );
    sessions.lock().remove(session_id);
    tracing::info!(session = %session_id, duration_s, "session ended");
}

/// What [`connect_session`] did. `Started` is the normal case; the two
/// ssh-host-key variants happen before any session is spawned, for a profile
/// whose `ssh_tunnel` is enabled and for a direct SSH session on first
/// contact. `gateway` says which: the machine you asked for, or the SSH
/// server standing in front of it. The two need different words, because
/// trusting a gateway is not trusting the machine behind it.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(
    tag = "status",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum SessionConnectOutcome {
    /// The session task is running; connect progress arrives as events.
    Started { session_id: String },
    /// First contact with an SSH host key. Show the fingerprint and, if the
    /// user accepts, call `connect_session` again with `acceptSshHostKey`
    /// set to it.
    SshHostKeyPrompt {
        host: String,
        port: u16,
        key_type: String,
        fingerprint: String,
        /// The key belongs to a tunnel gateway rather than to the machine
        /// this session is for.
        gateway: bool,
    },
    /// A pinned key changed. **Hard stop**, deliberately not acceptable from
    /// the UI (PRD/08 §4, PRD/10 §4.3).
    SshHostKeyChanged {
        host: String,
        port: u16,
        expected: String,
        actual: String,
        gateway: bool,
    },
}

/// Resolve which protocol this connect is for, from the explicit argument,
/// then the profile, then VNC.
///
/// A value this build does not know is a hard error, never a fallback.
/// Falling back to VNC would send an RFB handshake at an endpoint the user
/// configured for something else, which is the same class of mistake the cert
/// pin loop already refuses to make.
pub(crate) fn resolve_protocol(
    explicit: Option<&str>,
    profile: Option<&vnc_store::HostProfile>,
) -> Result<ProtocolKind, String> {
    match explicit.or(profile.map(|p| p.protocol.as_str())) {
        None => Ok(ProtocolKind::Vnc),
        Some(raw) => ProtocolKind::parse(raw).ok_or_else(|| {
            format!(
                "This computer was saved with a connection type this version of the app \
                 does not support ({raw}). It was probably added by a newer version."
            )
        }),
    }
}

fn device_number_candidate(address: &str, protocol: Option<&str>) -> Option<String> {
    // Only an explicit Boundary intent may reinterpret a nine-digit address as
    // a device number. A saved host whose DNS name happens to be nine digits
    // must be dialed as typed, not silently redirected through the registry;
    // the webview already resolves device numbers before invoking this command.
    if !protocol.is_some_and(|p| p.eq_ignore_ascii_case("boundary")) {
        return None;
    }
    let mut number = String::with_capacity(9);
    for character in address.chars() {
        let digit = match character {
            '0'..='9' => character,
            '\u{660}'..='\u{669}' | '\u{6f0}'..='\u{6f9}' => {
                char::from(b'0' + (character as u32 & 0xf) as u8)
            }
            '-' | '.' | '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2066}'..='\u{2069}' => continue,
            character if character.is_whitespace() => continue,
            _ => return None,
        };
        number.push(digit);
        if number.len() > 9 {
            return None;
        }
    }
    (number.len() == 9).then_some(number)
}

async fn registry_device_id(
    state: &AppState,
    address: &str,
    protocol: Option<&str>,
) -> Result<Option<(String, String)>, String> {
    let Some(number) = device_number_candidate(address, protocol) else {
        return Ok(None);
    };
    let record = super::registry::lookup_device_number(state, &number)
        .await
        .map_err(|error| format!("Could not resolve device number {number}: {error}"))?;
    Ok(Some((record.id, number)))
}

/// The viewport in physical pixels: what the webview measured, or the window.
///
/// Zero in either axis means nothing useful was measured, which is what a
/// window that has not been laid out reports, so it is treated as absent
/// rather than passed on as a desktop no pixels wide.
fn viewport(
    window: &tauri::WebviewWindow,
    width: Option<u16>,
    height: Option<u16>,
) -> Option<(u16, u16)> {
    let measured = match (width, height) {
        (Some(w), Some(h)) => Some((w, h)),
        _ => window.inner_size().ok().map(|s| {
            (
                u16::try_from(s.width).unwrap_or(u16::MAX),
                u16::try_from(s.height).unwrap_or(u16::MAX),
            )
        }),
    };
    measured.filter(|(w, h)| *w > 0 && *h > 0)
}

/// The credentials a connect starts with, from the host's keychain blob.
///
/// `with_password` false is a retry that asked to be prompted. The password
/// is left out so the driver asks for one, but the user name (and the RDP
/// domain) still come from the store: throwing them away with the password
/// is what made the Reconnect after a rejected password reopen the dialog
/// blank (issue #9).
fn credentials_from_store(
    kind: ProtocolKind,
    stored: vnc_store::StoredCredentials,
    configured_domain: Option<String>,
    with_password: bool,
    vnc_password_only: bool,
) -> vnc_core::Credentials {
    let mut creds = stored_credentials_for(kind, stored, configured_domain, vnc_password_only);
    if !with_password {
        creds.password = None;
    }
    creds
}

/// Put the user name last typed for this machine into a connect that is
/// going to prompt anyway.
///
/// Only when no password is about to be sent: then the driver is certain to
/// ask, and the name is nothing more than the prefill of that dialog. Beside
/// a stored password it would be a credential pair nobody ever typed, and
/// for RDP sending one is a bad logon against somebody's account. Only for
/// the two graphical protocols; an SSH session resolves its account its own
/// way and is left as it was.
fn prefill_typed_username(
    kind: ProtocolKind,
    creds: &mut vnc_core::Credentials,
    typed: Option<String>,
) {
    if !matches!(kind, ProtocolKind::Vnc | ProtocolKind::Rdp) || creds.password.is_some() {
        return;
    }
    if let Some(name) = typed.filter(|n| !n.trim().is_empty()) {
        creds.username = Some(name);
    }
}

/// Connect to a remote desktop.
///
/// `on_event` is the binary channel that will receive framebuffer/cursor
/// data; control events go to the *invoking window* via `session://event`,
/// so this should be called from the window that renders the session
/// (the `session-<id>` window created by [`open_session_window`]).
///
/// `session_id` may be pre-generated by the UI (so the session window can be
/// opened first and connect from inside); if omitted a fresh uuid is used.
/// Returns a [`SessionConnectOutcome`]; the session id is in `Started`.
///
/// `ignore_stored_credentials` leaves the stored password out of this
/// attempt, so the handshake raises an interactive prompt instead; the stored
/// user name still prefills it. The Reconnect button
/// sets it after an authentication failure: replaying a password the server has
/// already rejected only reproduces the failure (and, on some servers, walks
/// the account towards a lockout).
///
/// For a profile with an enabled `ssh_tunnel`, the SSH gateway is dialled
/// here, before the session spawns, so host-key and auth problems surface as
/// a returned outcome (or error) rather than as an opaque mid-handshake
/// failure. `accept_ssh_host_key` answers a previous `SshHostKeyPrompt`.
#[tauri::command]
#[allow(clippy::too_many_arguments)] // the invoke surface is the contract
pub async fn connect_session(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    profile_id: Option<String>,
    address: String,
    port: u16,
    session_id: Option<String>,
    // Which protocol to speak, for an ad-hoc connect that has no profile to
    // read it from (quick connect typed `rdp://box`). Absent means "ask the
    // profile, then VNC", so a webview build that predates this argument
    // still invokes successfully. A plain comment, not a doc comment: rustc
    // allows no doc comment on a function parameter.
    protocol: Option<String>,
    ignore_stored_credentials: Option<bool>,
    accept_ssh_host_key: Option<String>,
    // The viewport in physical pixels, so an RDP session can ask for a desktop
    // that fits it instead of the specification's 1024 by 768. The webview
    // measures this because it knows where the canvas actually is; the window
    // is the fallback for a caller that did not, and is close enough because
    // the session view is full bleed. Absent from both leaves the size to the
    // profile, which is what a fixed resolution wants anyway.
    viewport_width: Option<u16>,
    viewport_height: Option<u16>,
    audio_muted: Option<bool>,
    boundary_password: Option<String>,
    device_name: Option<String>,
    on_event: Channel<InvokeResponseBody>,
) -> Result<SessionConnectOutcome, String> {
    let id = match session_id {
        Some(id) => {
            validate_session_id(&id)?;
            id
        }
        None => uuid::Uuid::new_v4().to_string(),
    };
    // The claim `open_session_window` took on this machine is released when
    // this command ends, unless the session was actually established.
    //
    // The claim is what makes a second connect gesture inside the gap find
    // the first one. Every failure path of this command used to leave it in
    // place, so after a connect that failed the machine counted as "already
    // open" for the whole grace period, and the retry was answered with
    // "already open" and connected nothing.
    let mut claim = OpeningClaim::new(state.opening_windows.clone(), id.clone());
    // Reconnecting reuses the same session id, the window label is derived
    // from it, so a stale incarnation has to be reaped first. Rejecting
    // outright is what made the Reconnect button fail with "session already
    // exists" whenever it was pressed before the previous session had finished
    // unwinding, which is essentially always: the UI shows the terminal state
    // the moment it asks for the disconnect.
    reap_existing_session(&state, &id, window.label()).await?;

    // The profile is read once, up front, because the protocol comes out of
    // it and the protocol decides the shape of everything below.
    let profile = match &profile_id {
        Some(pid) => {
            let store = state.store.clone();
            let lookup = pid.clone();
            super::blocking(move || store.get_host(&lookup)).await?
        }
        None => None,
    };
    let hinted = protocol
        .clone()
        .or_else(|| profile.as_ref().map(|p| p.protocol.clone()));
    let (address, port, protocol) =
        match registry_device_id(&state, &address, hinted.as_deref()).await? {
            Some((id, _)) => (id, 0, Some("boundary".to_string())),
            None => (address, port, protocol),
        };
    let kind = resolve_protocol(protocol.as_deref(), profile.as_ref())?;
    if boundary_password
        .as_ref()
        .is_some_and(|password| kind != ProtocolKind::Boundary || password.len() > 4096)
    {
        return Err("Invalid session password".into());
    }
    let driver = state
        .protocols
        .get(kind)
        .ok_or_else(|| format!("this build cannot speak {kind}"))?
        .clone();

    let mut options = match kind {
        ProtocolKind::Rdp => ConnectOptions::rdp(address, port),
        ProtocolKind::Ssh => ConnectOptions::ssh(address, port),
        ProtocolKind::Boundary => ConnectOptions::boundary(address),
        _ => ConnectOptions::vnc(address, port),
    };

    // Trust-on-first-use pins.
    //
    // `trust_certificate` writes to the (host, port, scheme)-keyed `cert_pins`
    // table, so that is where they must be read from. Reading only
    // `profile.cert_pin`, a column nothing ever writes, meant "Trust this
    // computer" was stored correctly and then never looked up, so the prompt
    // returned on every connect. Keyed by endpoint, this also works for an
    // ad-hoc session, which has no profile to carry a pin at all.
    //
    // ALL schemes are loaded, not just one: which security type the server
    // will negotiate is unknown until the handshake runs, and each path
    // verifies against its own key. Handing a TLS pin to the RA2 path (or the
    // reverse) would compare unrelated fingerprints and hard stop on a server
    // that changed nothing.
    {
        let store = state.store.clone();
        let host = options.host.clone();
        let port = options.port;
        // A failed store read must NOT silently disable TOFU: a locked or
        // damaged database is exactly when pin verification matters most.
        // Refuse the connect with an actionable error instead of trusting a
        // new key with no stored pin to compare it against.
        let pins = super::blocking(move || store.list_cert_pins(&host, port))
            .await
            .map_err(|e| format!("Could not read the trusted keys for this machine: {e}"))?;
        for pin in pins {
            match vnc_core::PinScheme::parse(&pin.scheme) {
                Some(scheme) => options.cert_pins.set(scheme, Some(pin.sha256_spki)),
                // A row from a newer build. Ignored, never guessed at: a pin
                // applied to the wrong key is worse than no pin.
                None => tracing::warn!(
                    scheme = %pin.scheme,
                    "ignoring a stored pin with an unrecognised scheme"
                ),
            }
        }
    }

    // The profile's tunnel blob, applied after credentials are loaded so a
    // host-key prompt is the LAST possible early return: nothing below spawns
    // until the tunnel (when there is one) is up.
    let mut ssh_tunnel_raw: Option<String> = None;

    // Common settings every protocol reads the same way.
    if let Some(profile) = &profile {
        options.quality = parse_quality(&profile.quality_pref);
        options.view_only = profile.view_only;
        ssh_tunnel_raw = profile.ssh_tunnel.clone();
    }

    // The protocol specific half.
    match kind {
        ProtocolKind::Boundary => {}
        ProtocolKind::Ssh => {
            // Same rule as RDP below: a blob that will not parse FAILS the
            // connect rather than falling back to defaults. Silently
            // substituting them would turn a deliberate "attach to this named
            // tmux session" into "start a fresh shell", which loses the user's
            // work in exactly the situation the setting exists to protect.
            let settings = vnc_store::SshSettings::parse(
                profile.as_ref().and_then(|p| p.ssh_settings.as_deref()),
            )
            .map_err(|e| format!("This computer's terminal settings could not be read: {e}"))?
            .unwrap_or_default();
            *options.ssh_mut() = settings.options;
        }
        ProtocolKind::Rdp => {
            // A blob that will not parse FAILS the connect. Substituting
            // defaults would turn a deliberate "network level authentication
            // required" into whatever this build happens to default to.
            let settings = vnc_store::RdpSettings::parse(
                profile.as_ref().and_then(|p| p.rdp_settings.as_deref()),
            )
            .map_err(|e| format!("This computer's Remote Desktop settings could not be read: {e}"))?
            .unwrap_or_default();
            if settings.options.gateway.is_some() {
                return Err("This computer is set up to connect through an RD Gateway, \
                            which this version of the app cannot use yet."
                    .into());
            }
            let mut rdp = settings.options;
            // The host's "Share my clipboard" box. It lives on the settings
            // envelope rather than in `RdpOptions`, so it is carried across
            // here or it is never read at all.
            rdp.redirect_clipboard = settings.clipboard;
            // The name for SNI, the certificate pin and (from phase 3) the
            // Kerberos service name is the address the user configured, never
            // the socket we end up dialling: an SSH tunnel hands back a
            // loopback endpoint, and two tunnelled servers would then collide
            // on one pin key.
            rdp.server_name.get_or_insert_with(|| options.host.clone());
            rdp.window_size = viewport(&window, viewport_width, viewport_height);
            *options.rdp_mut() = rdp;
        }
        _ => {
            let vnc = options.vnc_mut();
            vnc.security_pref = profile.as_ref().and_then(|p| p.security_pref.clone());
            // Auto lossless refresh (PRD/09 §3.2): after motion stops, repaint
            // the regions that were JPEG-compressed at full quality. Global
            // preference, on a metered link the user may prefer to keep the
            // saved bandwidth.
            //
            // The store is synchronous SQLite behind a lock, so it is read on
            // a blocking thread: this is the connect path, and a thread that
            // waits for a disk while holding the connection lock is a stall
            // every window open would feel.
            let store = state.store.clone();
            vnc.lossless_refresh = super::blocking(move || store.get_setting("lossless_refresh"))
                .await
                .ok()
                .flatten()
                .map(|v| v != "false")
                .unwrap_or(true);
        }
    }

    // Stored credentials, loaded in Rust on a blocking thread (keychain IO is
    // synchronous); never routed through the webview.
    //
    // When the caller asked to be prompted, the stored PASSWORD is left out:
    // a driver only prompts for a secret it does not already have, so leaving
    // it in place is exactly what would suppress the dialog. The user name
    // stays, so the prompt that follows is prefilled rather than blank
    // (issue #9).
    if let Some(pid) = &profile_id {
        let with_password = ignore_stored_credentials != Some(true);
        if !with_password {
            tracing::info!(profile = %pid, "ignoring the stored password for this attempt");
        }
        let credentials = state.credentials.clone();
        let lookup = pid.clone();
        match super::blocking(move || credentials.load(&lookup)).await {
            Ok(Some(stored)) => {
                // The profile's configured domain wins over the stored one:
                // the blob is where a domain typed at a prompt lands, the
                // setting is where the user deliberately put one.
                let configured_domain = options
                    .rdp_options()
                    .and_then(|r| r.domain.clone())
                    .filter(|d| !d.is_empty());
                let vnc_password_only =
                    profile.as_ref().and_then(|p| p.security_pref.as_deref()) == Some("vncauth");
                options.credentials = credentials_from_store(
                    kind,
                    stored,
                    configured_domain,
                    with_password,
                    vnc_password_only,
                );
            }
            Ok(None) => {}
            // A locked/unavailable keychain shouldn't kill the connect, // the session will surface an auth prompt instead.
            Err(e) => tracing::warn!("could not load stored credentials: {e}"),
        }
    }
    {
        let key = MachineKey::new(kind, profile_id.as_deref(), &options.host, port);
        if kind == ProtocolKind::Boundary {
            if let Some(name) = device_name.as_deref().map(str::trim).filter(|n| {
                !n.is_empty()
                    && n.chars().count() <= 40
                    && !n.chars().any(|c| {
                        c.is_control()
                            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                    })
            }) {
                options.credentials.username = Some(name.to_owned());
            }
            let mut opening = state.opening_windows.lock();
            if let Some(pending) = opening.get_mut(&id) {
                if pending.window_label == window.label()
                    && pending.key == key
                    && pending.opened_at.elapsed() < crate::state::OPENING_GRACE
                {
                    if let Some(password) = pending.boundary_password.take() {
                        options.credentials.password = Some(password);
                    }
                }
            }
        }
        if let Some(password) = boundary_password.filter(|password| !password.is_empty()) {
            options.credentials.password = Some(password);
        }
        let typed = state.typed_usernames.lock().get(&key).cloned();
        prefill_typed_username(kind, &mut options.credentials, typed);
    }

    // SSH tunnel (PRD/10 §5): dial the gateway now, so an unknown host key or
    // a failed SSH auth is reported to the caller instead of burning a
    // session on it. The connector then serves every attempt the reconnect
    // supervisor makes.
    if let Some(settings) = ssh_tunnel_raw
        .as_deref()
        .map(crate::tunnel::SshTunnelSettings::parse)
        .transpose()?
        .flatten()
        .filter(|s| s.enabled)
    {
        use crate::tunnel::TunnelOutcome;
        match crate::tunnel::establish(
            &app,
            &settings,
            &options.host,
            profile_id.as_deref(),
            accept_ssh_host_key.as_deref(),
        )
        .await?
        {
            TunnelOutcome::Ready(connector) => {
                tracing::info!(session = %id, "the session will run over the ssh tunnel");
                options.connector = Some(connector);
                // VNC ONLY. The SSH layer already encrypts and authenticates
                // this path, and the classic tunnelled setup is a
                // loopback-only server offering security type None; refusing
                // it here would make the recommended configuration unusable.
                //
                // That reasoning does not transfer to RDP. Network level
                // authentication authenticates the SERVER, and an SSH gateway
                // proves the identity of the gateway, not of the Windows
                // machine reached through it, which may be a different box.
                // So an RDP session still does full TLS and NLA inside the
                // tunnel.
                if let ProtocolOptions::Vnc(vnc) = &mut options.protocol {
                    vnc.allow_insecure = true;
                }
            }
            TunnelOutcome::HostKeyPrompt {
                host,
                port,
                key_type,
                fingerprint,
            } => {
                // The connect is not over: a person is being asked whether to
                // trust this key. The claim is held so a second gesture in
                // this window finds the machine that is already opening
                // instead of opening a second window for it.
                claim.hold();
                return Ok(SessionConnectOutcome::SshHostKeyPrompt {
                    host,
                    port,
                    key_type,
                    fingerprint,
                    gateway: true,
                });
            }
            TunnelOutcome::HostKeyChanged {
                host,
                port,
                expected,
                actual,
            } => {
                // The same, for a key that CHANGED: that one is a hard stop,
                // and the person has to decide, so the machine is still
                // opening.
                claim.hold();
                return Ok(SessionConnectOutcome::SshHostKeyChanged {
                    host,
                    port,
                    expected,
                    actual,
                    gateway: true,
                });
            }
        }
    }

    // SOCKS5 proxy: a global preference rather than a per-host field, because
    // a proxy belongs to the network a person is on. An SSH tunnel, when one
    // is configured, is already the session's connector — the proxy was
    // applied to the gateway dial inside `tunnel::establish`, so it must not
    // be applied again here or the session would skip the tunnel. Read on
    // every connect so a change in Preferences reaches the next session
    // without a restart. VNC and RDP honour an injected connector; SSH rides
    // it as the carrier's dialer (`ssh-core` adapts the same connector).
    if options.connector.is_none()
        && matches!(
            kind,
            ProtocolKind::Vnc | ProtocolKind::Rdp | ProtocolKind::Ssh
        )
    {
        let store = state.store.clone();
        let stored = super::blocking(move || {
            Ok::<_, String>((
                store.get_setting(crate::proxy::ENABLED_KEY).ok().flatten(),
                store.get_setting(crate::proxy::HOST_KEY).ok().flatten(),
                store.get_setting(crate::proxy::PORT_KEY).ok().flatten(),
            ))
        })
        .await?;
        if let Some(proxy) = crate::proxy::ProxySettings::parse(
            stored.0.as_deref(),
            stored.1.as_deref(),
            stored.2.as_deref(),
        )? {
            tracing::info!(
                session = %id,
                proxy = %proxy.describe(),
                "the session will run over the socks5 proxy"
            );
            options.connector = Some(vnc_core::Connector(Arc::new(
                vnc_transport::socks5::Socks5Connector::new(proxy.host.clone(), proxy.port),
            )));
        }
    }

    // An SSH session verifies the host key inside its own run loop, where the
    // only way out is a disconnect message. First contact with a machine
    // therefore ended as an error string and a Close button, on a machine the
    // user had every intention of trusting and no way to say so. Settle it
    // here instead, the way the sidecar and the tunnel already do, so the
    // answer is a fingerprint to check and a button that pins it.
    //
    // This used to run only when `connector` was empty. A SOCKS5 proxy (and
    // an SSH tunnel) both set that field, so first contact over the proxy
    // skipped the prompt and died in the run loop. The probe dials through
    // whatever connector is already attached, so the fingerprint belongs to
    // the machine the session will actually reach.
    if kind == ProtocolKind::Ssh {
        if let Some(question) =
            decide_ssh_host_key(&app, &options, accept_ssh_host_key.as_deref()).await
        {
            // A direct SSH session asking about its host key is also a connect
            // that has not ended, so the claim is held for the same reason as
            // the tunnel's: a second gesture must find the machine that is
            // already opening.
            claim.hold();
            return Ok(question);
        }
    }

    let (event_tx, event_rx) = mpsc::channel::<SessionEvent>(16);
    let address = options.host.clone();
    let handle = driver
        .spawn(id.clone(), options, event_tx)
        .map_err(|e| e.to_string())?;
    let commands = handle.commands.clone();
    let pty = Arc::new(PtyFlowControl::default());
    pty_flows().lock().insert(id.clone(), pty.clone());

    let window_label = window.label().to_string();
    let view = Arc::new(Mutex::new(crate::session_view::SessionView::new(
        window_label.clone(),
        on_event,
    )));
    let facts = Arc::new(Mutex::new(crate::state::SessionFacts {
        audio_muted: audio_muted == Some(true),
        ..Default::default()
    }));
    state.sessions.lock().insert(
        id.clone(),
        SessionEntry {
            handle,
            window_label: window_label.clone(),
            profile_id: profile_id.clone(),
            dedup_key: None,
            address: address.clone(),
            port,
            started_at: Instant::now(),
            thumbnails: Default::default(),
            last_pointer_mask: Arc::new(std::sync::atomic::AtomicI32::new(-1)),
            facts: facts.clone(),
            view: Some(view.clone()),
        },
    );
    // The window has stopped "opening", from here the registry entry above is
    // what makes this machine count as already open.
    claim.release();
    // Announce the registration app-wide; the matching "ended" comes from the
    // forwarding task when the event stream closes.
    let _ = app.emit(
        SESSIONS_EVENT,
        serde_json::json!({
            "type": "started",
            "sessionId": &id,
            "profileId": &profile_id,
            "address": &address,
            "port": port,
            "protocol": kind,
        }),
    );
    let event_rx = bound_session_events(app.clone(), id.clone(), event_rx, commands, pty);
    forward_events(
        app,
        state.sessions.clone(),
        CredentialSaveCtx {
            store: state.store.clone(),
            credentials: state.credentials.clone(),
            pending: state.pending_credentials.clone(),
            prompts: state.pending_prompts.clone(),
        },
        id.clone(),
        view,
        SessionEndpoint {
            profile_id,
            address,
            port,
            protocol: kind,
        },
        facts,
        event_rx,
    );
    Ok(SessionConnectOutcome::Started { session_id: id })
}

/// Settle an SSH session's host key before anything is spawned.
///
/// The probe uses the connector already on `options` when there is one, so a
/// session that reaches its server through a SOCKS5 proxy or an SSH tunnel
/// learns the key of that server rather than of whatever a direct dial would
/// have found.
///
/// `None` means the key is trusted, either because it was already pinned or
/// because the user has just said so, and the connect may go ahead. `Some` is
/// a question for the user, and no session was spawned to ask it.
///
/// **It only dials for an endpoint with no pin.** That is the whole cost
/// argument: the probe exists to learn a fingerprint nobody has seen yet, and
/// once a pin exists the session's own connect checks it against the same
/// store a moment later. So the ordinary case, a machine connected to before,
/// pays nothing at all, and first contact pays one key exchange with no
/// authentication attempt behind it (see `check_host_key`).
///
/// A changed key is returned from here as a hard stop. There is no accept
/// button for it: the pin and the key the server just presented disagree,
/// and continuing would be deciding which of the two to believe.
async fn decide_ssh_host_key(
    app: &AppHandle,
    options: &ConnectOptions,
    accept: Option<&str>,
) -> Option<SessionConnectOutcome> {
    // The pin store belongs to the Files sidecar, which owns the one store
    // the whole app shares. Without it there is no decision to make here and
    // the session's own verifier still runs.
    let files = app.try_state::<crate::commands::files::FilesState>()?;
    let cfg = ssh_core::SshTermOptions::from_connect_options(options).ssh;
    let store = files.host_key_verifier();
    if store.lock().get(&cfg.host, cfg.port).is_some() {
        return None;
    }

    match ssh_transport::check_host_key(&cfg, Arc::new(store)).await {
        Ok(()) => None,
        Err(ssh_transport::Error::HostKeyUnknown {
            host,
            port,
            key_type,
            fingerprint,
        }) => {
            if accept == Some(fingerprint.as_str()) {
                files.trust_host_key(&host, port, &key_type, &fingerprint);
                None
            } else {
                Some(SessionConnectOutcome::SshHostKeyPrompt {
                    host,
                    port,
                    key_type,
                    fingerprint,
                    gateway: false,
                })
            }
        }
        // Only reachable by a race: the endpoint had no pin a moment ago, so
        // something else pinned one while this probe was in flight (two
        // windows opening the same machine on first contact). The ordinary
        // changed-key stop happens inside the session, against the same
        // store, and reads the same way to the user.
        Err(ssh_transport::Error::HostKeyChanged {
            host,
            port,
            expected,
            actual,
        }) => Some(SessionConnectOutcome::SshHostKeyChanged {
            host,
            port,
            expected,
            actual,
            gateway: false,
        }),
        // Anything else is an ordinary connect failure: unreachable, refused,
        // timed out. It belongs to the session, which has the reconnect
        // supervision and the wording for it, so this stays quiet and lets
        // the real attempt report it.
        Err(e) => {
            tracing::debug!(host = %cfg.host, port = cfg.port, "host key probe did not answer: {e}");
            None
        }
    }
}

/// How long a reconnect waits for the previous incarnation of the same session
/// id to finish unwinding before giving up.
///
/// Bounded now by how fast the forwarding task processes the terminal state
/// and retires the entry (see [`reap_existing_session`]), not by how long any
/// sender clone of its event channel may outlive the session.
const REAP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
const REAP_POLL: std::time::Duration = std::time::Duration::from_millis(20);

/// Shut down any session still registered under `id` and wait for its
/// event-forwarding task to retire the entry.
///
/// Waiting matters: that task is the only thing that removes a session from
/// the registry on its own, so inserting a replacement before it has run
/// would let the old task reap the *new* entry, leaving a live session that
/// no command can reach. What the wait is bounded BY changed: the entry is
/// retired when the terminal state passes through the forwarding task (see
/// [`retire_session`]), not when the event channel drains, so a Boundary
/// `exec` task still holding a sender clone for the length of a remote
/// command (`timeout + 15 s`) no longer expires this budget under a
/// Reconnect click. Ok(()) means the slot is free.
async fn reap_existing_session(
    state: &AppState,
    id: &str,
    window_label: &str,
) -> Result<(), String> {
    {
        let sessions = state.sessions.lock();
        let Some(entry) = sessions.get(id) else {
            return Ok(());
        };
        if entry.window_label != window_label {
            return Err("session belongs to a different viewer".into());
        }
        tracing::info!(session = %id, "replacing a previous session with the same id");
        entry.handle.shutdown();
    }

    let deadline = Instant::now() + REAP_TIMEOUT;
    while Instant::now() < deadline {
        tokio::time::sleep(REAP_POLL).await;
        if !state.sessions.lock().contains_key(id) {
            return Ok(());
        }
    }
    Err(format!(
        "the previous session ({id}) is still shutting down, try again in a moment"
    ))
}

/// Ask a session to close cleanly (RFB-level close, then task shutdown).
///
/// `try_reserve` first, and a forced shutdown after a short grace: a command
/// channel that is FULL (input queued faster than the loop drains it, or a
/// loop parked in a blocking call) would otherwise hold this command open
/// indefinitely, and the caller — a tab closing, a window going away — has
/// nothing else to clean up with. Disconnect is the one command with a
/// fallback, so waiting for a slot is never the right trade.
#[tauri::command]
pub async fn disconnect_session(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
) -> Result<(), String> {
    let sender = state.command_sender(&session_id, window.label())?;
    let permit = match sender.try_reserve() {
        Ok(permit) => Some(permit),
        Err(tokio::sync::mpsc::error::TrySendError::Full(())) => {
            // Full, not gone. Give the loop a moment to make room, then stop
            // waiting on it: the entry is reaped either way.
            // A timeout, a closed channel and a refused send all end the same
            // way here: stop waiting and let the reaping below decide. Only a
            // delivered command returns early.
            tokio::time::timeout(std::time::Duration::from_millis(250), sender.reserve())
                .await
                .ok()
                .and_then(Result::ok)
        }
        // Closed: the command loop is already gone, force-cancel below.
        Err(tokio::sync::mpsc::error::TrySendError::Closed(())) => None,
    };
    if let Some(permit) = permit {
        return commit_viewer_command(
            &state,
            &session_id,
            window.label(),
            &sender,
            permit,
            ClientCommand::Disconnect,
        );
    }
    if let Some(entry) = state.sessions.lock().get(&session_id).filter(|entry| {
        entry.window_label == window.label() && entry.handle.commands.same_channel(&sender)
    }) {
        entry.handle.shutdown();
    }
    Ok(())
}

/// Arrival-order gate for `send_input`, one per session.
///
/// The webview numbers every `send_input` call with `x-input-seq` and fires
/// the next one without waiting for the previous answer. It used to wait, and
/// that wait is where a click went to die: the press reached the socket in
/// about 30 ms, then the release sat for around half a second until the first
/// call's answer had made it back through a webview busy drawing. Two calls
/// in flight are two independent IPC requests the shell may run in either
/// order, so something has to keep a press ahead of its release. This does,
/// where it is cheap: a call is admitted once every lower number has been
/// queued, and until then it parks here rather than in the webview.
///
/// A number that never arrives must not wedge input for the rest of the
/// session, so a waiter is released after [`INPUT_ORDER_TIMEOUT`] and the
/// gap is logged. A late duplicate, or a call without the header (an older
/// webview, a test), is admitted as it arrives.
///
/// The gap has a second, worse failure: if the number that never arrived was
/// a press, its release may have been delivered already (the webview sends a
/// release-all on blur, and the grace path below sends one itself). Admitting
/// the press afterwards would land a key-down *after* the release that ended
/// it, leaving the key held on the remote for the rest of the session. So an
/// admitted release-all raises a barrier: every batch numbered at or below it
/// that arrives later is dropped, while anything newer is live input and goes
/// through. Dropping is right rather than harmless because a pre-barrier batch
/// describes keys the release has already let go of.
///
/// Invariant: no input numbered at or below an admitted release-all may ever
/// be admitted after it.
struct InputOrder {
    state: Mutex<OrderState>,
    notify: tokio::sync::Notify,
}

/// The ordering state, kept under one lock so the barrier and the admission
/// decided against it are always seen together.
struct OrderState {
    /// The lowest sequence number not yet accounted for: everything below it
    /// has been queued or dropped. Starts at 1, matching the webview.
    next: u64,
    /// The highest sequence covered by an admitted release-all, `None` until
    /// the first one. Any batch at or below it describes input that release
    /// has already ended.
    pending_release_seq: Option<u64>,
    /// A batch admitted but still committing to the command channel. It is
    /// not a missing IPC call and must never trigger gap recovery.
    active: Option<u64>,
}

impl OrderState {
    fn new() -> Self {
        Self {
            next: 1,
            pending_release_seq: None,
            active: None,
        }
    }

    /// Is `seq` older than a release-all that has already been admitted?
    /// Checked before the `next` gate: `next` may have advanced past `seq` by
    /// now, which is exactly the case an order-only gate would let through.
    fn is_stale(&self, seq: u64) -> Option<u64> {
        self.pending_release_seq.filter(|barrier| seq <= *barrier)
    }

    /// A release-all now ends input up to `seq`. The barrier only moves
    /// forward, so an older release can never undo a newer one.
    fn raise_barrier(&mut self, seq: u64) {
        self.pending_release_seq = Some(
            self.pending_release_seq
                .map_or(seq, |barrier| barrier.max(seq)),
        );
    }
}

/// What [`InputOrder::admit`] decided about one `send_input` batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Admission {
    /// Queue the batch now.
    Admitted,
    /// Queue the batch, but a predecessor is presumed lost: a release-all
    /// must be sent before it. The barrier has already been raised for every
    /// number below this one.
    AfterGap,
    /// Drop the batch: a release-all at `barrier` has already been admitted,
    /// and this number is at or below it.
    Stale { barrier: u64 },
}

/// How long a call waits for its predecessor before going anyway. Long enough
/// that a genuinely slow predecessor is not overtaken (a whole IPC round trip
/// under load measured about 500 ms), short enough that a lost call costs one
/// visible hitch rather than a dead session.
const INPUT_ORDER_TIMEOUT: Duration = Duration::from_millis(750);

impl InputOrder {
    fn new() -> Self {
        Self {
            state: Mutex::new(OrderState::new()),
            notify: tokio::sync::Notify::new(),
        }
    }

    /// One non-blocking look at the gate. `None` means `seq` still has a
    /// predecessor to wait for.
    fn check(&self, seq: u64, carries_release_all: bool) -> Option<Admission> {
        let mut state = self.state.lock();
        if let Some(barrier) = state.is_stale(seq) {
            return Some(Admission::Stale { barrier });
        }
        if state.active.is_some() || state.next < seq {
            return None;
        }
        if carries_release_all {
            state.raise_barrier(seq);
        }
        state.active = Some(seq);
        Some(Admission::Admitted)
    }

    /// Wait until `seq` may be admitted, or until a release-all makes it
    /// stale. `carries_release_all` says this batch contains the release-all
    /// event itself, so admitting it raises the barrier at `seq`. A timeout
    /// means the predecessor is presumed lost: the barrier is raised for
    /// everything below `seq` and the caller sends a release-all of its own.
    async fn admit(&self, seq: u64, carries_release_all: bool, timeout: Duration) -> Admission {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            // Registered BEFORE the check so a `done` that lands between the
            // check and the await still wakes this waiter.
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            if let Some(admission) = self.check(seq, carries_release_all) {
                if carries_release_all {
                    // Waiters at or below the new barrier must see it now.
                    self.notify.notify_waiters();
                }
                return admission;
            }

            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                // The guard is scoped so it can never be held across the
                // `Notify` await below; that made `send_input` !Send.
                let predecessor_active = {
                    let mut state = self.state.lock();
                    // A release-all may have landed while this waited; that
                    // makes the batch stale, not a gap.
                    if let Some(barrier) = state.is_stale(seq) {
                        return Admission::Stale { barrier };
                    }
                    if state.active.is_none() && state.next >= seq {
                        // `done` landed as the timer fired: admit normally.
                        if carries_release_all {
                            state.raise_barrier(seq);
                        }
                        state.active = Some(seq);
                        drop(state);
                        if carries_release_all {
                            self.notify.notify_waiters();
                        }
                        return Admission::Admitted;
                    }
                    if state.active.is_some() {
                        true
                    } else {
                        // The predecessor never came. Everything below this
                        // number is over; a release-all in the batch itself
                        // covers `seq` too because it is queued before the
                        // batch's own commands.
                        state.raise_barrier(if carries_release_all {
                            seq
                        } else {
                            seq.saturating_sub(1)
                        });
                        state.active = Some(seq);
                        false
                    }
                };
                if predecessor_active {
                    // A predecessor is admitted and waiting for channel
                    // capacity, not missing. Wait without a deadline: letting
                    // this release race its press could strand a held key.
                    let changed = self.notify.notified();
                    tokio::pin!(changed);
                    changed.as_mut().enable();
                    changed.await;
                    continue;
                }
                self.notify.notify_waiters();
                return Admission::AfterGap;
            }
        }
    }

    /// `seq` has been queued: let the next one through. Advancing past a
    /// skipped number also releases anything still waiting on it.
    fn done(&self, seq: u64) {
        {
            let mut state = self.state.lock();
            if state.active == Some(seq) {
                state.active = None;
            }
            if seq + 1 > state.next {
                state.next = seq + 1;
            }
        }
        self.notify.notify_waiters();
    }
}

/// Each viewer starts its sequence at one. The gates for both viewers are
/// removed when the session is reaped.
type InputOrders = Mutex<HashMap<(String, String), Arc<InputOrder>>>;

fn input_orders() -> &'static InputOrders {
    static ORDERS: std::sync::OnceLock<InputOrders> = std::sync::OnceLock::new();
    ORDERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Calls `done` however `send_input` exits, including an early error return:
/// a failed call that never released its number would hold every later one
/// until the timeout, once per call, for the rest of the session.
struct InputOrderDone<'a> {
    order: &'a InputOrder,
    seq: u64,
}

impl Drop for InputOrderDone<'_> {
    fn drop(&mut self) {
        self.order.done(self.seq);
    }
}

/// Raw binary input path (see FRAME_FORMAT.md "Input events").
///
/// Invoke with an `ArrayBuffer` body and an `x-session-id` header:
/// `invoke("send_input", buf, { headers: { "x-session-id": id } })`.
///
/// Never loses live state-changing input. Key events, and pointer events whose
/// button mask differs from the last one seen for this session, are awaited
/// onto the command channel: if the 256-slot queue is momentarily full (a
/// stalled session, exactly when a release matters most) this briefly blocks
/// the invoke rather than dropping it, which is acceptable backpressure onto
/// the webview. Only pointer events that merely repeat the current button
/// mask (pure motion) are shed with `try_send` when the queue is full; that
/// is genuine stale-motion, safe to drop.
///
/// This is also where human sovereignty is enforced for the seconds a stalled
/// webview can lose: a keystroke or a pressed button revokes any agent attached
/// to the session in the same call, before the input is queued. See the
/// comment on `human_took_over` below.
///
/// The one deliberate exception is input older than an admitted release-all
/// (see [`InputOrder`]): it is dropped because the release has already let go
/// of every key it could describe.
/// Whether one input batch carries a gesture a person made.
///
/// This is the rule the sovereignty gate applies, split out so it has a test
/// that does not need a running application: a keystroke is always a person,
/// pointer motion is not, a pressed button or wheel notch is, and
/// `ReleaseAllKeys` is not — the webview sends it on blur and on sequence
/// gaps, which say nothing about who is driving.
fn human_took_over(commands: &[ClientCommand]) -> bool {
    commands.iter().any(|command| match command {
        ClientCommand::Key { .. } => true,
        ClientCommand::Pointer { button_mask, .. } => *button_mask != 0,
        _ => false,
    })
}

fn motion_only(command: &ClientCommand, last_mask: &std::sync::atomic::AtomicI32) -> bool {
    match command {
        ClientCommand::Pointer { button_mask, .. } => {
            last_mask.load(std::sync::atomic::Ordering::Relaxed) == *button_mask as i32
        }
        _ => false,
    }
}

fn mask_after_commit(command: &ClientCommand) -> Option<i32> {
    match command {
        ClientCommand::Pointer { button_mask, .. } => Some(*button_mask as i32),
        ClientCommand::ReleaseAllKeys => Some(0),
        _ => None,
    }
}

#[cfg(test)]
mod takeover_tests {
    use super::{human_took_over, mask_after_commit, motion_only};
    use vnc_core::ClientCommand;

    /// The four answers the gate is built on, in one place: what a person's
    /// own hand looks like on the wire, and what merely passing the mouse
    /// over a pane looks like.
    #[test]
    fn a_keystroke_or_a_press_is_a_person_and_a_hover_is_not() {
        let key = ClientCommand::Key {
            keysym: 0x61,
            keycode: None,
            down: true,
        };
        assert!(human_took_over(&[key]), "every key event is a person");

        let click = ClientCommand::Pointer {
            x: 10,
            y: 20,
            button_mask: 1,
        };
        assert!(human_took_over(&[click]), "a pressed button is a person");

        let wheel = ClientCommand::Pointer {
            x: 10,
            y: 20,
            button_mask: 8,
        };
        assert!(human_took_over(&[wheel]), "a wheel notch is a press");

        let hover = ClientCommand::Pointer {
            x: 10,
            y: 20,
            button_mask: 0,
        };
        assert!(
            !human_took_over(&[hover]),
            "moving the mouse past a pane is not a takeover"
        );
    }

    #[test]
    fn release_all_resets_the_mask_before_a_same_mask_press_is_classified() {
        let last = std::sync::atomic::AtomicI32::new(1);
        let press = ClientCommand::Pointer {
            x: 10,
            y: 20,
            button_mask: 1,
        };
        assert!(motion_only(&press, &last), "a repeated drag is motion");
        let released = mask_after_commit(&ClientCommand::ReleaseAllKeys).unwrap();
        last.store(released, std::sync::atomic::Ordering::Relaxed);
        assert!(!motion_only(&press, &last), "a new press is never shed");
        for key_down in [true, false] {
            assert!(!motion_only(
                &ClientCommand::Key {
                    keysym: 0x61,
                    keycode: None,
                    down: key_down,
                },
                &last,
            ));
        }
    }

    /// Release-all and housekeeping commands say nothing about who is driving,
    /// and a batch that carries only them must not steal the machine back.
    #[test]
    fn release_all_and_housekeeping_are_not_takeovers() {
        for commands in [
            vec![ClientCommand::ReleaseAllKeys],
            vec![ClientCommand::Refresh],
            vec![ClientCommand::ClipboardRequest { formats: 1 }],
            vec![ClientCommand::Disconnect],
            Vec::new(),
        ] {
            assert!(!human_took_over(&commands), "{commands:?}");
        }
    }
}

#[tauri::command]
pub async fn send_input(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    request: tauri::ipc::Request<'_>,
) -> Result<(), String> {
    let session_id = request
        .headers()
        .get("x-session-id")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing x-session-id header")?
        .to_string();
    let body = match request.body() {
        InvokeBody::Raw(bytes) => bytes.as_slice(),
        InvokeBody::Json(_) => return Err("send_input expects a raw binary body".into()),
    };

    // Hold this call until every lower-numbered one has been queued. The
    // guard releases the number on every exit below, error paths included.
    let seq = request
        .headers()
        .get("x-input-seq")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());

    // Decoded before admission because the gate has to know whether this
    // batch carries the release-all itself: admitting one raises the barrier
    // that every older batch is then refused against. A malformed body still
    // consumes its number (the guard below is created for every numbered
    // call, and `done` runs on the error return too), so a bad batch cannot
    // leave its successors waiting out the timeout.
    let commands = framing::decode_input(body)?;
    let carries_release_all = commands
        .iter()
        .any(|command| matches!(command, ClientCommand::ReleaseAllKeys));
    // A person's own hand on the machine outranks an agent, at the moment of
    // the gesture and without asking either of them (`00 R11`). The webview
    // takes the wheel on pointer-down (`SplitView.tsx:422`, `Session.tsx:489`),
    // but that is one JavaScript callback that a stalled renderer can miss, and
    // a keystroke arriving before it must not land beside a robot's. So the
    // same rule is enforced here, on the only path a person's input has.
    //
    // A press is the signal, not a position: pointer motion repeats constantly
    // while a person merely moves the mouse past a pane, and revoking on that
    // would hand the machine back for a hover. `button_mask != 0` is a click
    // or a wheel notch, and every key event is a keystroke. `ReleaseAllKeys` is
    // deliberately not in this set: the webview sends it on blur and on
    // sequence gaps, which say nothing about who is driving.
    let human_took_over = human_took_over(&commands);
    let (sender, last_pointer_mask) = state.command_channel(&session_id, window.label())?;

    let order = seq.map(|_| {
        input_orders()
            .lock()
            .entry((session_id.clone(), window.label().to_string()))
            .or_insert_with(|| Arc::new(InputOrder::new()))
            .clone()
    });
    let _done = match (seq, order.as_deref()) {
        (Some(seq), Some(order)) => {
            let admission = order
                .admit(seq, carries_release_all, INPUT_ORDER_TIMEOUT)
                .await;
            if let Admission::Stale { barrier } = admission {
                // Older than a release-all that has already gone out:
                // queueing it would put its key-downs after the release
                // that ended them. Nothing is sent, and no `done`: a
                // dropped batch must not advance the gate, or a newer one
                // could overtake the release-all still being queued. The
                // admitted release's own `done` advances it.
                tracing::debug!(
                    session = %session_id,
                    seq,
                    barrier,
                    "dropping input older than an admitted release-all"
                );
                return Ok(());
            }
            // Arm cleanup BEFORE gap recovery awaits channel capacity. A
            // cancelled invoke must never strand the active admission.
            let done = InputOrderDone { order, seq };
            if admission == Admission::AfterGap {
                tracing::warn!(
                    session = %session_id,
                    seq,
                    "input sequence gap: admitting after the timeout"
                );
                // A gap means an IPC batch was LOST, and a batch carries
                // key-downs and key-ups together. The session keeps track of
                // the keys it believes are held, so it can be told to let go
                // of them: without this, a lost batch that held the key-up
                // leaves a modifier stuck down on the remote for the rest of
                // the session, and the person cannot type a capital letter
                // or copy anything until they click away.
                //
                // The session is the one that knows what it believes is
                // held, so the release is asked of it rather than guessed
                // at here. `admit` has already raised the release barrier
                // for everything below this number, so a late predecessor
                // arriving now is dropped instead of landing after it.
                let _ = send_command(
                    &state,
                    &session_id,
                    window.label(),
                    ClientCommand::ReleaseAllKeys,
                )
                .await;
            }
            Some(done)
        }
        _ => None,
    };

    state.command_sender(&session_id, window.label())?;
    if human_took_over {
        // `revoke` answers `None` when nothing is attached to this session, so
        // the ordinary human-driven session pays one map lookup per batch and
        // nothing else.
        if let Some(event) = state.agent.revoke(&session_id) {
            let _ = app.emit(crate::agent::AGENT_EVENT, event);
            tracing::info!(
                session = %session_id,
                "a person used the machine, so its agent was revoked in the same frame"
            );
        }
    }
    for command in commands {
        let motion_only = motion_only(&command, &last_pointer_mask);
        let permit = if motion_only {
            // Pure motion repeating the last-seen button mask: stale, safe to
            // shed under backpressure instead of blocking the invoke.
            match sender.try_reserve() {
                Ok(permit) => permit,
                Err(tokio::sync::mpsc::error::TrySendError::Full(())) => continue,
                Err(tokio::sync::mpsc::error::TrySendError::Closed(())) => {
                    return Err("session is no longer running".into());
                }
            }
        } else {
            sender
                .reserve()
                .await
                .map_err(|_| "session is no longer running")?
        };
        commit_viewer_command(
            &state,
            &session_id,
            window.label(),
            &sender,
            permit,
            command,
        )?;
    }
    Ok(())
}

/// Whether `DVV_TRACE_PROTOCOL=1` is set, read once. The same switch that
/// turns on the wire trace in `vnc_core` also turns on the webview's timing
/// marks, so one env var gives the whole keystroke-to-pixel timeline.
pub fn protocol_trace_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DVV_TRACE_PROTOCOL").as_deref() == Ok("1"))
}

#[tauri::command]
pub fn trace_enabled() -> bool {
    let on = protocol_trace_enabled() || boundary_session::perf::enabled();
    tracing::debug!(on, "trace_enabled asked");
    on
}

/// One timing mark from the webview: `at` is epoch milliseconds from
/// `performance.timeOrigin + performance.now()`, so it lines up with the
/// timestamps on the Rust side of the log.
#[derive(Debug, serde::Deserialize)]
pub struct TraceMark {
    pub label: String,
    pub at: f64,
    #[serde(default)]
    pub n: u32,
}

#[tauri::command]
pub fn trace_marks(marks: Vec<TraceMark>) {
    let perf = boundary_session::perf::enabled();
    let legacy = protocol_trace_enabled();
    if !perf && !legacy {
        return;
    }
    for m in marks.into_iter().take(1024) {
        if matches!(
            m.label.as_str(),
            "avc_rx" | "avc_submit" | "avc_decoded" | "avc_upload" | "avc_uploaded" | "avc_draw"
        ) {
            if perf && m.at.is_finite() {
                tracing::info!(stage=%m.label, cookie=m.n, monotonic_us=(m.at*1000.0) as u64, "Boundary timing");
            }
            continue;
        }
        if !legacy {
            continue;
        }
        let secs = (m.at / 1000.0).floor() as i64;
        let millis = (m.at - secs as f64 * 1000.0).round() as u32;
        let day = secs.rem_euclid(86_400);
        let t = format!(
            "{:02}:{:02}:{:02}.{:03}",
            day / 3600,
            (day % 3600) / 60,
            day % 60,
            millis
        );
        tracing::info!(label = %m.label, at = %t, n = m.n, "UI mark");
    }
}

#[tauri::command]
pub async fn set_quality(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    preset: QualityPreset,
) -> Result<(), String> {
    send_command(
        &state,
        &session_id,
        window.label(),
        ClientCommand::SetQuality(preset),
    )
    .await
}

#[tauri::command]
pub async fn request_resize(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    width: u16,
    height: u16,
) -> Result<(), String> {
    send_command(
        &state,
        &session_id,
        window.label(),
        ClientCommand::RequestResize { width, height },
    )
    .await
}

/// Force a full (non-incremental) framebuffer update.
#[tauri::command]
pub async fn refresh_session(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
) -> Result<(), String> {
    send_command(&state, &session_id, window.label(), ClientCommand::Refresh).await
}

/// Keep re-fetching the whole screen every second.
///
/// The manual override for servers whose damage tracking cannot be trusted:
/// no inference of ours decides when the picture is stale, it is simply
/// refetched. Costs real bandwidth, which is why it is a switch and not a
/// default.
#[tauri::command]
pub async fn set_always_refresh(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    enabled: bool,
) -> Result<(), String> {
    send_command(
        &state,
        &session_id,
        window.label(),
        ClientCommand::SetAlwaysRefresh(enabled),
    )
    .await
}

#[tauri::command]
pub async fn set_view_only(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    view_only: bool,
) -> Result<(), String> {
    send_command(
        &state,
        &session_id,
        window.label(),
        ClientCommand::SetViewOnly(view_only),
    )
    .await
}

#[tauri::command]
pub fn set_session_presentation(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    visible: bool,
) -> Result<(), String> {
    let sessions = state.sessions.lock();
    let entry = sessions
        .get(&session_id)
        .filter(|entry| entry.window_label == window.label())
        .ok_or_else(|| "session is no longer available".to_string())?;
    entry.facts.lock().presentation_visible = visible;
    Ok(())
}

/// Keyboard mode: `true` prefers QEMU scancodes ("match the remote layout"),
/// `false` sends layout-aware keysyms only ("match my local layout").
#[tauri::command]
pub async fn set_prefer_scancodes(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    prefer: bool,
) -> Result<(), String> {
    send_command(
        &state,
        &session_id,
        window.label(),
        ClientCommand::SetPreferScancodes(prefer),
    )
    .await
}

/// Push local clipboard text to the remote (text is user data, sent verbatim).
#[tauri::command]
pub async fn send_clipboard(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    text: String,
) -> Result<(), String> {
    // A diagnostic line at the command boundary: the only proof that a paste
    // reached the shell is this line plus the driver's `TX ClientCutText`.
    // Without it a silent paste has no trace anywhere in the log.
    let bytes = text.len();
    let outcome = send_command(
        &state,
        &session_id,
        window.label(),
        ClientCommand::ClipboardText(text),
    )
    .await;
    tracing::info!(
        session = %session_id,
        window = %window.label(),
        bytes,
        ok = outcome.is_ok(),
        "clipboard -> session"
    );
    outcome
}

/// Write text the remote copied into the OS clipboard.
///
/// This deliberately does not go through `navigator.clipboard` in the webview:
/// WebKit (macOS/Linux) only honours `writeText()` while a user gesture is
/// still active, and remote clipboard text arrives from the socket, long after
/// any click. The write has to happen natively or it silently does nothing.
#[tauri::command]
pub fn set_local_clipboard(app: AppHandle, text: String) -> Result<(), String> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    app.clipboard().write_text(text).map_err(|e| e.to_string())
}

/// Read the OS clipboard for a push to the remote. Same reasoning as
/// [`set_local_clipboard`]: `navigator.clipboard.readText()` is gesture- and
/// permission-gated in the webview.
#[tauri::command]
pub fn read_local_clipboard(app: AppHandle) -> Result<String, String> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    app.clipboard().read_text().map_err(|e| e.to_string())
}

/// Reset the reconnect backoff and retry immediately.
#[tauri::command]
pub async fn reconnect_now(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
) -> Result<(), String> {
    send_command(
        &state,
        &session_id,
        window.label(),
        ClientCommand::ReconnectNow,
    )
    .await
}

/// Release every pressed key (window blur / disconnect safety).
#[tauri::command]
pub async fn release_all_keys(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
) -> Result<(), String> {
    send_command(
        &state,
        &session_id,
        window.label(),
        ClientCommand::ReleaseAllKeys,
    )
    .await
}

/// Accept a server key at the TOFU prompt. When `permanent`, the SHA-256 SPKI
/// pin is also persisted in the (host, port, scheme)-keyed pin table so future
/// connects verify against it.
///
/// `scheme` comes straight back from the prompt that raised it, the UI echoes
/// what it was asked about. It is never inferred here: storing a fingerprint
/// under the wrong scheme would make the next connection over that path see a
/// changed identity for a server that changed nothing.
#[tauri::command]
pub async fn trust_certificate(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    fingerprint: String,
    permanent: bool,
    scheme: vnc_core::PinScheme,
) -> Result<(), String> {
    // Endpoint captured before awaiting so the registry lock isn't held.
    let endpoint = state
        .sessions
        .lock()
        .get(&session_id)
        .filter(|e| e.window_label == window.label())
        .map(|e| (e.address.clone(), e.port));

    send_command(
        &state,
        &session_id,
        window.label(),
        ClientCommand::TrustCertificate {
            fingerprint: fingerprint.clone(),
            permanent,
            scheme,
        },
    )
    .await?;

    if permanent {
        if let Some((host, port)) = endpoint {
            let store = state.store.clone();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let pin = vnc_store::CertPin {
                host,
                port,
                scheme: scheme.as_str().to_string(),
                sha256_spki: fingerprint,
                // Subject is refreshed by the transport layer on the next
                // successful verification; the pin itself is the fingerprint.
                subject: String::new(),
                first_trusted_at: now,
                last_seen_at: now,
                security_type: None,
            };
            // Never overwrite a pin already trusted for this endpoint. A
            // changed identity must be handled through the explicit forget
            // flow; echoing a new fingerprint from a webview is not consent
            // to replace it.
            super::blocking(move || store.save_cert_pin_if_absent(&pin)).await?;
        }
    }
    Ok(())
}

/// Answer a `credentials-required` prompt (PRD/10 §3.4).
///
/// The session is parked mid-handshake waiting for exactly this; the core
/// resumes authentication with what arrives here. `username` must be `None`
/// for password-only methods.
///
/// SECURITY INVARIANT: `save` does **not** write anything yet. The credential
/// is held in memory as a [`PendingCredentialSave`] and only reaches the
/// keychain when this session reports `SessionState::Connected`, a password
/// the server rejects is never persisted. Nothing is ever returned to the
/// webview; there is deliberately no `get_password` counterpart.
#[tauri::command]
pub async fn provide_credentials(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    username: Option<String>,
    // Logon domain. `None` for every VNC method, and for an RDP logon with
    // no domain (a local account, or a UPN in `username`). Being an
    // `Option`, a webview build that omits the key still invokes
    // successfully; that is the whole compatibility story for this command.
    domain: Option<String>,
    password: String,
    save: bool,
) -> Result<(), String> {
    // Resolve the sender first so an unknown session id rejects *before* the
    // secret is copied anywhere.
    let (sender, protocol, machine) = {
        let sessions = state.sessions.lock();
        let entry = sessions
            .get(&session_id)
            .filter(|e| e.window_label == window.label())
            .ok_or_else(|| format!("unknown session: {session_id}"))?;
        (
            entry.handle.commands.clone(),
            entry.protocol(),
            entry.machine_key(),
        )
    };

    // The question has been answered; a late-subscribing window must not be
    // handed a stale prompt.
    state.pending_prompts.lock().remove(&session_id);

    let domain = domain.filter(|d| !d.trim().is_empty());

    if save {
        state.pending_credentials.lock().insert(
            session_id.clone(),
            PendingCredentialSave {
                protocol,
                username: username.clone(),
                domain: domain.clone(),
                password: password.clone(),
            },
        );
    } else {
        // An explicit "don't remember" also revokes an earlier attempt's intent.
        state.pending_credentials.lock().remove(&session_id);
    }

    let username = qualified_username(protocol, username, domain.as_deref());
    // Kept whatever happens next, so a retry after this attempt fails is
    // prefilled with it (see `AppState::typed_usernames`).
    if let Some(name) = username.as_deref().filter(|n| !n.trim().is_empty()) {
        state
            .typed_usernames
            .lock()
            .insert(machine, name.to_string());
    }

    let result = sender
        .send(ClientCommand::ProvideCredentials {
            username,
            password,
            save,
        })
        .await
        .map_err(|_| "session is no longer running".to_string());
    if result.is_err() {
        state.pending_credentials.lock().remove(&session_id);
    }
    result
}

/// Fold a separate domain back into the user name for the wire.
///
/// `ClientCommand::ProvideCredentials` carries no domain field, and the RDP
/// driver already splits a down-level `DOMAIN\user` before it builds the
/// CredSSP identity, so `DOMAIN\user` is the one shape that survives the
/// existing command unchanged. The keychain still stores the two separately,
/// which is what the host editor shows and what the next connect reads.
///
/// A name that already carries a domain is left alone, and so is a UPN: an
/// RDP server accepts `alice@corp.example` with an empty domain, and pinning
/// a NetBIOS domain in front of one fails against Entra ID and against any
/// forest whose NetBIOS name is not the DNS label.
fn qualified_username(
    protocol: ProtocolKind,
    username: Option<String>,
    domain: Option<&str>,
) -> Option<String> {
    let (ProtocolKind::Rdp, Some(domain), Some(user)) = (protocol, domain, username.as_deref())
    else {
        return username;
    };
    if user.contains('\\') || user.contains('@') || user.is_empty() {
        return username;
    }
    Some(format!("{domain}\\{user}"))
}

/// Dismiss a `credentials-required` prompt: abandon the connection attempt and
/// forget anything the user had asked to remember.
#[tauri::command]
pub async fn cancel_credentials(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
) -> Result<(), String> {
    // Verify ownership before touching the pending maps, or one window could
    // clear another session's prompt.
    state.command_sender(&session_id, window.label())?;
    state.pending_credentials.lock().remove(&session_id);
    state.pending_prompts.lock().remove(&session_id);
    send_command(
        &state,
        &session_id,
        window.label(),
        ClientCommand::CancelCredentials,
    )
    .await
}

/// The credential prompt this session is currently blocked on, if any.
///
/// Tauri events are fire-and-forget, so a `credentials-required` emitted
/// before the session window finished registering its `listen()` handler is
/// gone for good, and the handshake reaches the prompt within milliseconds on
/// a LAN host. The frontend calls this immediately after subscribing so a
/// missed event still surfaces the dialog instead of hanging until something
/// else disconnects the session.
///
/// Returns only the *question* (method, kind, attempt, error), never an
/// answer, and never a secret.
#[tauri::command]
pub fn pending_credential_request(
    state: State<'_, AppState>,
    session_id: String,
) -> Option<vnc_core::CredentialRequest> {
    state.pending_prompts.lock().get(&session_id).cloned()
}

/// What the person at a Boundary computer last allowed: `{ control, tools }`,
/// or `None` before the computer has answered or for another protocol.
///
/// The window is told with a `boundary-control` event, once, when it changes.
/// A window that subscribed after that, or missed it, asks here instead of
/// staying view only for the whole session.
#[tauri::command]
pub fn boundary_permission(
    state: State<'_, AppState>,
    session_id: String,
) -> Option<serde_json::Value> {
    let sessions = state.sessions.lock();
    let facts = sessions.get(&session_id)?.facts.lock();
    let control = facts.control?;
    Some(
        serde_json::json!({ "control": control, "tools": facts.tools, "files": facts.files, "clipboard": facts.clipboard, "audio": facts.audio_allowed }),
    )
}

#[tauri::command]
pub fn set_session_audio_muted(
    state: State<'_, AppState>,
    window: tauri::WebviewWindow,
    session_id: String,
    muted: bool,
) -> Result<(), String> {
    let sessions = state.sessions.lock();
    let entry = sessions.get(&session_id).ok_or("Session ended")?;
    if entry.window_label != window.label() {
        return Err("Session belongs to a different window".into());
    }
    entry.facts.lock().audio_muted = muted;
    Ok(())
}

/// One row of [`list_active_sessions`], the same identity every
/// [`SESSIONS_EVENT`] broadcast carries.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveSession {
    pub session_id: String,
    pub profile_id: Option<String>,
    pub address: String,
    pub port: u16,
    pub protocol: ProtocolKind,
    pub state: Option<String>,
    pub elapsed_s: u64,
}

/// Every session that is currently live, for the Library to seed its
/// connected-machine map on mount, events only cover changes that happen
/// after it subscribed.
///
/// Entries whose session is already unwinding (`is_live()` false) are
/// filtered out: the registry briefly holds corpses between a session dying
/// and its forwarding task reaping the entry, and those will announce
/// themselves as `ended` shortly anyway.
#[tauri::command]
pub fn list_active_sessions(state: State<'_, AppState>) -> Result<Vec<ActiveSession>, String> {
    Ok(state
        .sessions
        .lock()
        .iter()
        .filter(|(_, entry)| entry.is_live())
        .map(|(id, entry)| ActiveSession {
            session_id: id.clone(),
            profile_id: entry.profile_id.clone(),
            address: entry.address.clone(),
            port: entry.port,
            protocol: entry.protocol(),
            state: state_tag(&entry.facts.lock().state),
            elapsed_s: entry.started_at.elapsed().as_secs(),
        })
        .collect())
}

/// Save a thumbnail for the session's host profile (PRD/03 §3).
///
/// The renderer downscales the current frame before reading it back as
/// raw RGBA. `vnc_store` encodes the PNG and also downscales wider inputs:
/// `invoke("capture_thumbnail", rgbaBuf, { headers: { "x-session-id": id,
/// "x-width": w, "x-height": h } })`.
///
/// Row order is top-down (see `WebGLRenderer.readPreviewRGBA`).
///
/// Silently does nothing (rather than erroring) when there is no host to
/// attach the image to, ad-hoc sessions, or when the capture arrives inside
/// the debounce window; see [`crate::thumbnail`]. On success every window is
/// told through `library://thumbnail` so the Library can re-read the tile
/// without an app restart.
#[tauri::command]
pub fn capture_thumbnail(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    request: tauri::ipc::Request<'_>,
) -> Result<(), String> {
    fn header(request: &tauri::ipc::Request<'_>, name: &str) -> Result<String, String> {
        request
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .ok_or_else(|| format!("missing {name} header"))
    }
    let session_id = header(&request, "x-session-id")?;
    let width: u32 = header(&request, "x-width")?
        .parse()
        .map_err(|_| "invalid x-width header".to_string())?;
    let height: u32 = header(&request, "x-height")?
        .parse()
        .map_err(|_| "invalid x-height header".to_string())?;
    // Geometry and body are both webview-supplied, bound them and require an
    // exact RGBA8888 length before handing anything to the store. Both cheap
    // checks run on the BORROWED body: a capture the policy refuses (or the
    // 500 ms debounce drops) must not pay a copy of the whole frame first.
    let body = match request.body() {
        InvokeBody::Raw(bytes) => bytes,
        InvokeBody::Json(_) => return Err("capture_thumbnail expects a raw RGBA body".into()),
    };
    crate::thumbnail::validate_frame(width, height, body.len())?;

    let Some(profile_id) = state.claim_thumbnail(&session_id, window.label(), Instant::now())
    else {
        return Ok(());
    };
    // Only a capture that is actually going to the store takes the copy; the
    // blocking task below needs a 'static buffer.
    let bytes = body.clone();
    let store = state.store.clone();
    // Resize + PNG encode is a few ms of CPU, keep it off the IPC path.
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(e) = store.save_thumbnail(&profile_id, &bytes, width, height) {
            tracing::warn!(profile = %profile_id, "failed to save thumbnail: {e}");
            return;
        }
        let captured_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        tracing::debug!(profile = %profile_id, "stored library thumbnail");
        // Broadcast: the Library lives in a different window from the session
        // that captured this, and caches the tile image by host id.
        if let Err(e) = app.emit(
            crate::thumbnail::THUMBNAIL_EVENT,
            serde_json::json!({ "hostId": profile_id, "capturedAt": captured_at }),
        ) {
            tracing::warn!("could not announce the new thumbnail: {e}");
        }
    });
    Ok(())
}

/// Subscribe this window's binary preview lane (Library window only).
///
/// One channel per window label, replaced on re-subscribe. A frame that cannot
/// land (the webview went away) removes the channel; previews are decorative,
/// so a dead subscriber is never an error to the publisher.
#[tauri::command]
pub fn subscribe_live_previews(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    on_event: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    state
        .preview_channels
        .lock()
        .insert(window.label().to_string(), on_event);
    Ok(())
}

/// Publish one live tile preview: a raw JPEG body with geometry headers.
///
/// The tile key is resolved from the live session registry, never from a
/// webview header, and only the window that owns the session may publish it.
/// Without a subscriber this returns `Ok(())` after the cheap checks — the
/// Library can be closed while sessions keep running.
#[tauri::command]
pub fn publish_live_preview(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    request: tauri::ipc::Request<'_>,
) -> Result<(), String> {
    fn header(request: &tauri::ipc::Request<'_>, name: &str) -> Result<String, String> {
        request
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .ok_or_else(|| format!("missing {name} header"))
    }
    let session_id = header(&request, "x-session-id")?;
    let width: u16 = header(&request, "x-width")?
        .parse()
        .map_err(|_| "invalid x-width header".to_string())?;
    let height: u16 = header(&request, "x-height")?
        .parse()
        .map_err(|_| "invalid x-height header".to_string())?;
    let body = match request.body() {
        InvokeBody::Raw(bytes) => bytes,
        InvokeBody::Json(_) => return Err("publish_live_preview expects a raw JPEG body".into()),
    };
    // All checks are on the BORROWED body: a frame the policy drops must not
    // pay a copy. The publisher downscales to 360 px, but the cap here is the
    // general thumbnail one so a future tile size does not need an IPC change.
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return Err("preview geometry is out of range".into());
    }
    if body.is_empty() || body.len() > framing::MAX_PREVIEW_BYTES {
        return Err("preview payload is out of range".into());
    }
    if !body.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Err("preview payload is not a JPEG".into());
    }

    let key = {
        let sessions = state.sessions.lock();
        let Some(entry) = sessions.get(&session_id) else {
            return Ok(());
        };
        if entry.window_label != window.label() {
            return Ok(());
        }
        entry
            .profile_id
            .clone()
            .unwrap_or_else(|| crate::thumbnail::discovered_key(&entry.address, entry.port))
    };
    if key.is_empty() || key.len() > framing::MAX_PREVIEW_KEY_LEN {
        return Ok(());
    }

    let bytes = framing::encode_preview(&key, width, height, body);
    let mut dead = Vec::new();
    {
        for (label, channel) in state.preview_channels.lock().iter() {
            if channel
                .send(InvokeResponseBody::Raw(bytes.clone()))
                .is_err()
            {
                dead.push(label.clone());
            }
        }
    }
    if !dead.is_empty() {
        let mut channels = state.preview_channels.lock();
        for label in dead {
            channels.remove(&label);
        }
    }
    Ok(())
}

/// Preference key: may one machine have more than one session window open at
/// a time? Default **false**, connecting to a machine that is already open
/// focuses the window it is already in.
///
/// Lives in the store's KV table rather than the webview, because the decision
/// is made here, in `open_session_window`.
pub const ALLOW_MULTIPLE_SESSIONS_KEY: &str = "allow_multiple_sessions_per_host";

/// Interpret the stored value. Anything but an explicit "on" means off, so a
/// missing, empty or corrupt setting lands on the safe default.
fn allow_multiple_sessions(raw: Option<&str>) -> bool {
    matches!(
        raw.map(str::trim),
        Some("true") | Some("1") | Some("yes") | Some("on")
    )
}

/// Should this connect gesture focus an already-open window instead of
/// starting a second session? `lookup` is only run when it could matter.
fn window_to_focus(
    allow_multiple: bool,
    force_new: bool,
    lookup: impl FnOnce() -> Option<ExistingWindow>,
) -> Option<ExistingWindow> {
    if allow_multiple || force_new {
        return None;
    }
    lookup()
}

/// Where the session the user asked for is being shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionTarget {
    /// A window of its own, label `session-<id>`, built by the shell.
    Window,
    /// A tab inside the main window. The shell resolves and claims the session
    /// but builds nothing; the library webview mounts the viewer itself.
    Tab,
}

/// Connection parameters for a session the caller has to mount itself.
///
/// Exactly what [`windows::SessionWindowParams`] puts in a session window's
/// query string, handed back as data instead, because a tab has no URL of its
/// own to read them from.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTabParams {
    pub profile_id: Option<String>,
    pub address: String,
    pub port: u16,
    pub name: String,
    /// Unconditionally present, unlike the window's query key: this is a
    /// fresh JSON payload with no legacy readers.
    pub protocol: ProtocolKind,
}

/// What [`open_session_window`] did.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionWindowOutcome {
    /// The session id of the window the user is now looking at, the new one,
    /// or the existing one when it was reused.
    pub session_id: String,
    /// True when an already-open window was brought to the front instead of a
    /// second connection being made.
    pub reused: bool,
    /// Window or tab. A reuse reports where the session it found already lives,
    /// which is not necessarily where a new one would have gone.
    pub target: SessionTarget,
    /// Present only for a NEW tab: nothing has connected yet and the caller
    /// needs these to mount the viewer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<SessionTabParams>,
}

/// Create (or focus) the viewer window for a session.
///
/// Called two ways from the library:
///   `invoke("open_session_window", { profileId })`, saved host
///   `invoke("open_session_window", { address, port })`, ad-hoc connect
///
/// For a saved host the endpoint and display name are resolved here from the
/// store, so the webview never has to fetch the profile just to connect. The
/// window loads `index.html?sessionId=…&address=…&port=…&name=…[&profileId=…]`
/// (label `session-<id>`) and connects itself; `CloseRequested` is wired
/// app-wide in `lib.rs` to disconnect the session.
///
/// ONE WINDOW PER MACHINE (default): if that machine already has a live
/// session, its window is restored and focused and no second connection is
/// made, every connect gesture in the UI (double-click, the tile's Connect,
/// the context menu, the palette, quick connect, a Nearby tile) funnels
/// through here, so they all behave the same. `allow_multiple_sessions_per_host`
/// turns that off; `force_new` is the per-call escape hatch behind it, used by
/// the explicit "Connect in new window" command.
///
/// TABBED VIEW (`as_tab`): the caller wants the session shown as a tab inside
/// the library window rather than in a window of its own. Everything above
/// still happens here, profile resolution, the machine key, the one-per-machine
/// rule, claiming the session id, so both modes obey one set of rules and a
/// machine already open in a window is still found when the preference has
/// since been switched to tabs. The only thing that changes is the last step:
/// no window is built, and the resolved parameters come back for the caller to
/// mount the viewer with.
///
/// Returns the session id the user ends up in, whether it was an existing one,
/// and where it is being shown.
#[tauri::command]
#[allow(clippy::too_many_arguments)] // the invoke surface is the contract
pub async fn open_session_window(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: Option<String>,
    profile_id: Option<String>,
    address: Option<String>,
    port: Option<u16>,
    title: Option<String>,
    // The protocol for an ad-hoc connect. A saved host resolves it from the
    // profile, exactly as it already resolves address, port and name.
    protocol: Option<String>,
    force_new: Option<bool>,
    as_tab: Option<bool>,
    // An agent's open. Nothing is raised or focused, so whatever the person
    // is doing keeps the screen and the keyboard.
    background: Option<bool>,
    boundary_password: Option<String>,
) -> Result<SessionWindowOutcome, String> {
    let quiet = background == Some(true);
    let id = match session_id {
        Some(id) => {
            validate_session_id(&id)?;
            id
        }
        None => uuid::Uuid::new_v4().to_string(),
    };

    // Saved profile: resolve endpoint + name from the store. Explicit
    // address/port arguments still win, so a profile can be dialled at an
    // override endpoint.
    let mut resolved_address = address;
    let mut resolved_port = port;
    let mut name = title;
    let mut resolved_protocol = protocol;
    if let Some(pid) = &profile_id {
        let store = state.store.clone();
        let lookup = pid.clone();
        let profile = super::blocking(move || store.get_host(&lookup))
            .await?
            .ok_or_else(|| format!("unknown host profile: {pid}"))?;
        resolved_address.get_or_insert(profile.address);
        resolved_port.get_or_insert(profile.port);
        name.get_or_insert(profile.friendly_name);
        resolved_protocol.get_or_insert(profile.protocol);
    }
    let address = resolved_address.ok_or("open_session_window needs a profileId or an address")?;
    let hinted = resolved_protocol.clone();
    let (address, resolved_port, resolved_protocol, number) =
        match registry_device_id(&state, &address, hinted.as_deref()).await? {
            Some((id, number)) => (id, Some(0), Some("boundary".to_string()), Some(number)),
            None => (address, resolved_port, resolved_protocol, None),
        };
    let kind = resolve_protocol(resolved_protocol.as_deref(), None)?;
    let boundary_password = boundary_password.filter(|password| !password.is_empty());
    if boundary_password
        .as_ref()
        .is_some_and(|password| kind != ProtocolKind::Boundary || password.len() > 4096)
    {
        return Err("Invalid session password".into());
    }

    // The registry answers "what port does this protocol default to", so 5900
    // and 3389 live on the protocol rather than as literals here.
    let port = resolved_port.unwrap_or_else(|| {
        state
            .protocols
            .get(kind)
            .map(|d| d.default_port())
            .unwrap_or_else(|| kind.default_port())
    });
    let name = name
        .filter(|n| !n.is_empty())
        .or(number)
        .unwrap_or_else(|| address.clone());

    let key = MachineKey::new(kind, profile_id.as_deref(), &address, port);

    // One window per machine, unless the user opted out (globally or for this
    // one call). Reading the setting here, not in the webview, is what makes
    // every entry point obey it.
    //
    // Off the runtime: the store is synchronous SQLite behind a lock, and
    // this is the path every connect gesture takes.
    let store = state.store.clone();
    // A failed store read must not silently override the person's preference.
    let stored = super::blocking(move || store.get_setting(ALLOW_MULTIPLE_SESSIONS_KEY)).await?;
    let allow_multiple = allow_multiple_sessions(stored.as_deref());
    let existing = window_to_focus(allow_multiple, force_new == Some(true), || {
        let app = app.clone();
        let window_exists = move |label: &str| app.get_webview_window(label).is_some();
        state.existing_window_for_machine(&key, Instant::now(), &window_exists)
    });
    if let Some(existing) = existing {
        // A session that is already a TAB has no window of its own to raise:
        // the library window is the one it lives in, and selecting the tab is
        // the caller's job. Report it and let them.
        if existing.window_label == windows::MAIN_WINDOW_LABEL {
            if !quiet {
                windows::focus_session_window(&app, windows::MAIN_WINDOW_LABEL);
            }
            tracing::info!(
                session = %existing.session_id,
                "already connected to this machine, selecting the existing tab"
            );
            return Ok(SessionWindowOutcome {
                session_id: existing.session_id,
                reused: true,
                target: SessionTarget::Tab,
                params: None,
            });
        }
        // Only report it as reused if the window really is still there;
        // `focus_session_window` says so, and anything else falls through to a
        // normal connect rather than leaving the user with nothing.
        let still_there = if quiet {
            app.get_webview_window(&existing.window_label).is_some()
        } else {
            windows::focus_session_window(&app, &existing.window_label)
        };
        if still_there {
            tracing::info!(
                session = %existing.session_id,
                "already connected to this machine, focusing the existing window"
            );
            return Ok(SessionWindowOutcome {
                session_id: existing.session_id,
                reused: true,
                target: SessionTarget::Window,
                params: None,
            });
        }
    }

    // Claim the machine before anything is built: the webview will not call
    // `connect_session` for a few hundred milliseconds, and a second connect
    // gesture inside that gap must find this one.
    if as_tab == Some(true) {
        state.note_opening_window(
            &id,
            key,
            windows::MAIN_WINDOW_LABEL.to_string(),
            boundary_password,
        );
        // Overlap the QUIC handshake with WebView2 loading the tab. Only a
        // newly requested number is eligible, never a search, preview or reuse.
        if kind == ProtocolKind::Boundary
            && !quiet
            && profile_id.is_none()
            && name.len() == 9
            && name.bytes().all(|b| b.is_ascii_digit())
        {
            if let Some(dialer) = state.protocols.boundary.outbound() {
                dialer.prepare_tab(&id, &address);
            }
        }
        return Ok(SessionWindowOutcome {
            session_id: id,
            reused: false,
            target: SessionTarget::Tab,
            params: Some(SessionTabParams {
                profile_id,
                address,
                port,
                name,
                protocol: kind,
            }),
        });
    }

    let params = windows::SessionWindowParams {
        session_id: &id,
        profile_id: profile_id.as_deref(),
        address: &address,
        port,
        name: &name,
        protocol: kind,
        focus: !quiet,
        handoff: false,
    };
    state.note_opening_window(&id, key, windows::session_label(&id), boundary_password);
    if let Err(e) = windows::open_session_window(&app, &params, &name) {
        state.opening_windows.lock().remove(&id);
        return Err(e.to_string());
    }
    Ok(SessionWindowOutcome {
        session_id: id,
        reused: false,
        target: SessionTarget::Window,
        params: None,
    })
}

/// Open a hidden viewer. The tab keeps ownership unless the new webview
/// subscribes and attaches before the deadline.
#[tauri::command]
pub async fn undock_session(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    title: String,
) -> Result<(), String> {
    validate_session_id(&session_id)?;
    let target = windows::session_label(&session_id);
    if window.label() != windows::MAIN_WINDOW_LABEL || app.get_webview_window(&target).is_some() {
        return Err("session cannot be moved from this window".into());
    }
    let (profile_id, address, port, protocol, view, ready, terminal_ready) = {
        let sessions = state.sessions.lock();
        let entry = sessions
            .get(&session_id)
            .filter(|entry| entry.window_label == window.label())
            .ok_or("session is no longer available")?;
        let protocol = entry.protocol();
        if !matches!(entry.facts.lock().state, SessionState::Connected) {
            return Err("only connected sessions can be moved".into());
        }
        let view = entry.view.as_ref().ok_or("session has no viewer")?;
        let mut guard = view.lock();
        if guard.handoff.is_some() {
            return Err("session is already being moved".into());
        }
        let terminal_ready = if protocol == vnc_core::ProtocolKind::Ssh {
            Some(
                guard
                    .begin_terminal_checkpoint()
                    .map_err(|err| err.to_string())?,
            )
        } else {
            None
        };
        let (signal, ready) = tokio::sync::oneshot::channel();
        guard.handoff = Some(signal);
        (
            entry.profile_id.clone(),
            entry.address.clone(),
            entry.port,
            protocol,
            view.clone(),
            ready,
            terminal_ready,
        )
    };
    if let Some(terminal_ready) = terminal_ready {
        if !matches!(
            tokio::time::timeout(std::time::Duration::from_secs(5), terminal_ready).await,
            Ok(Ok(()))
        ) {
            view.lock().cancel_handoff();
            return Err("terminal checkpoint was not received".into());
        }
    }
    let params = windows::SessionWindowParams {
        session_id: &session_id,
        profile_id: profile_id.as_deref(),
        address: &address,
        port,
        name: &title,
        protocol,
        focus: false,
        handoff: true,
    };
    let detached = match windows::open_session_window(&app, &params, &title) {
        Ok(detached) => detached,
        Err(error) => {
            view.lock().cancel_handoff();
            return Err(error.to_string());
        }
    };
    if !matches!(
        tokio::time::timeout(std::time::Duration::from_secs(15), ready).await,
        Ok(Ok(()))
    ) {
        // Recheck under the same lock as attach: a successful attachment at
        // the deadline wins, and therefore must not be closed by timeout.
        let mut view = view.lock();
        if view.label != target {
            view.cancel_handoff();
            drop(view);
            let _ = detached.destroy();
            return Err("the new viewer did not attach".into());
        }
    }
    windows::focus_session_window(&app, &target);
    Ok(())
}

/// The destination already has its event listener and binary channel ready.
#[tauri::command]
pub async fn attach_session_view(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    on_event: Channel<InvokeResponseBody>,
) -> Result<SessionConnectOutcome, String> {
    validate_session_id(&session_id)?;
    let target = windows::session_label(&session_id);
    if window.label() != target {
        return Err("invalid session viewer".into());
    }
    let mut sessions = state.sessions.lock();
    let entry = sessions
        .get_mut(&session_id)
        .filter(|entry| entry.window_label == windows::MAIN_WINDOW_LABEL)
        .ok_or("session is no longer available")?;
    let mut facts = entry.facts.lock();
    if !matches!(facts.state, SessionState::Connected) {
        return Err("session is no longer connected".into());
    }
    let view = entry.view.as_ref().ok_or("session has no viewer")?;
    let mut view = view.lock();
    if view.handoff.is_none() {
        return Err("no viewer handoff is pending".into());
    }
    let sender = entry.handle.commands.clone();
    if entry.protocol() == vnc_core::ProtocolKind::Ssh {
        if let Some(flow) = pty_flow(&session_id) {
            flow.reset();
        }
        if let Err(error) = view.restore_terminal(&on_event) {
            view.cancel_handoff();
            return Err(error);
        }
    } else {
        sender
            .try_reserve()
            .map_err(|_| "session is busy")?
            .send(ClientCommand::ReleaseAllKeys);
    }
    let signal = view.handoff.take().ok_or("viewer handoff expired")?;
    facts.presentation_visible = true;
    entry.last_pointer_mask = Arc::new(std::sync::atomic::AtomicI32::new(-1));
    entry.window_label.clone_from(&target);
    view.adopt(&app, target, on_event);
    let _ = signal.send(());
    Ok(SessionConnectOutcome::Started { session_id })
}

/// Complete the capture requested over the source viewer's PTY channel.
#[tauri::command]
pub fn submit_terminal_checkpoint(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: String,
    checkpoint_id: String,
    cols: u16,
    rows: u16,
    content: String,
) -> Result<(), String> {
    let sessions = state.sessions.lock();
    let view = sessions
        .get(&session_id)
        .filter(|entry| entry.window_label == window.label())
        .and_then(|entry| entry.view.as_ref())
        .ok_or("session is no longer available")?;
    let result = view
        .lock()
        .checkpoint_terminal(&checkpoint_id, cols, rows, content);
    result
}

/// Give up a session id that was claimed but never connected.
///
/// `open_session_window` claims the machine before anything is built, so a
/// second connect gesture in the gap before `connect_session` arrives finds the
/// first. A session WINDOW that goes away in that gap releases the claim by
/// ceasing to exist, which is what `find_opening_window`'s window-existence
/// check notices. A tab has no window of its own to disappear: its claim names
/// the library window, which is still very much there, so it would sit on the
/// machine for the full `OPENING_GRACE` and answer the next connect with
/// "already open". Closing a tab calls this instead.
#[tauri::command]
pub fn release_session_claim(state: State<'_, AppState>, session_id: String) {
    state.opening_windows.lock().remove(&session_id);
    state.protocols.boundary.cancel_prepared_tab(&session_id);
}

/// Enter/leave fullscreen for a session window, optionally on a specific
/// monitor (position-then-fullscreen pattern, PRD/05 §5).
#[tauri::command]
pub async fn fullscreen_session(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    fullscreen: bool,
    monitor_index: Option<usize>,
) -> Result<(), String> {
    validate_session_id(&session_id)?;
    // A session shown as a tab has no `session-<id>` window, so the window to
    // put fullscreen is whichever one the session actually registered itself
    // against. Asked which window, NOT defaulted to the library: falling back
    // to `main` unconditionally would throw the library into fullscreen with no
    // session in it whenever this raced a session window closing.
    let label = state
        .sessions
        .lock()
        .get(&session_id)
        .map(|entry| entry.window_label.clone())
        .unwrap_or_else(|| windows::session_label(&session_id));
    let window = app
        .get_webview_window(&label)
        .ok_or_else(|| format!("no window for session {session_id}"))?;
    windows::set_fullscreen_on_monitor(&window, monitor_index, fullscreen)
}

pub(crate) async fn send_command(
    state: &AppState,
    session_id: &str,
    window_label: &str,
    command: ClientCommand,
) -> Result<(), String> {
    let sender = state.command_sender(session_id, window_label)?;
    let permit = sender
        .reserve()
        .await
        .map_err(|_| "session is no longer running".to_string())?;
    commit_viewer_command(state, session_id, window_label, &sender, permit, command)
}

/// Reserving can wait for the driver. Recheck the owner when the command is
/// committed, while holding the same lock that moves the view.
fn commit_viewer_command(
    state: &AppState,
    session_id: &str,
    window_label: &str,
    sender: &mpsc::Sender<ClientCommand>,
    permit: mpsc::Permit<'_, ClientCommand>,
    command: ClientCommand,
) -> Result<(), String> {
    let sessions = state.sessions.lock();
    if !sessions.get(session_id).is_some_and(|entry| {
        entry.window_label == window_label && entry.handle.commands.same_channel(sender)
    }) {
        return Err(format!("unknown session: {session_id}"));
    }
    if matches!(command, ClientCommand::Refresh) {
        if let Some(view) = sessions
            .get(session_id)
            .and_then(|entry| entry.view.as_ref())
        {
            view.lock().boundary_frames.reset();
        }
    }
    let queued_mask = mask_after_commit(&command);
    permit.send(command);
    if let Some(mask) = queued_mask {
        sessions
            .get(session_id)
            .expect("viewer ownership was checked above")
            .last_pointer_mask
            .store(mask, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(())
}

/// Forget every trusted key pin for an endpoint.
///
/// Every scheme goes, TLS certificate and RA2 key alike. The user is saying
/// "stop trusting this machine", not "stop trusting its TLS certificate
/// specifically", and leaving one behind would keep the endpoint half-trusted
/// with no UI that explains why.
///
/// Without this a pin mismatch is unrecoverable: it is deliberately a hard stop
/// that cannot be clicked through (PRD/10 §4.3), so a server that is
/// legitimately rebuilt, new TLS cert, new RA2 key, would lock the user out
/// of that host permanently with no way back. Forgetting returns it to
/// first-contact state, where the normal trust-on-first-use prompt applies.
///
/// The next connection is therefore unverified again, which is exactly why this
/// is an explicit, deliberate action rather than an automatic recovery.
#[tauri::command]
pub async fn forget_certificate(
    state: State<'_, AppState>,
    host: String,
    port: u16,
) -> Result<(), String> {
    let store = state.store.clone();
    let host_for_log = host.clone();
    let removed = super::blocking(move || store.delete_cert_pins(&host, port)).await?;
    tracing::info!(host = %host_for_log, port, removed, "forgot the stored key pins");
    Ok(())
}

#[cfg(test)]
mod input_order_tests {
    use super::*;
    use std::time::Duration;

    /// Short enough that a deliberately missing predecessor keeps the test
    /// quick, long enough that scheduling does not beat the timer.
    const GRACE: Duration = Duration::from_millis(40);

    #[tokio::test]
    async fn the_next_number_is_admitted_at_once() {
        let order = InputOrder::new();
        assert_eq!(
            order.admit(1, false, Duration::from_millis(50)).await,
            Admission::Admitted
        );
    }

    #[tokio::test]
    async fn a_call_waits_for_the_one_before_it() {
        let order = Arc::new(InputOrder::new());
        let waiter = {
            let order = order.clone();
            tokio::spawn(async move { order.admit(2, false, Duration::from_secs(2)).await })
        };
        // Not admitted while 1 is still outstanding.
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!waiter.is_finished(), "2 must not overtake 1");
        order.done(1);
        assert_eq!(
            waiter.await.unwrap(),
            Admission::Admitted,
            "released in order, not by the timeout"
        );
    }

    #[tokio::test]
    async fn an_admitted_predecessor_waiting_for_capacity_is_not_a_gap() {
        let order = Arc::new(InputOrder::new());
        assert_eq!(order.admit(1, false, GRACE).await, Admission::Admitted);
        let waiter = {
            let order = order.clone();
            tokio::spawn(async move { order.admit(2, true, GRACE).await })
        };
        tokio::time::sleep(GRACE * 3).await;
        assert!(!waiter.is_finished(), "a blocked press is still active");
        order.done(1);
        assert_eq!(waiter.await.unwrap(), Admission::Admitted);
        order.done(2);
    }

    #[tokio::test]
    async fn gap_recovery_remains_exclusive_until_it_is_queued() {
        let order = Arc::new(InputOrder::new());
        assert_eq!(order.admit(2, false, GRACE).await, Admission::AfterGap);
        let waiter = {
            let order = order.clone();
            tokio::spawn(async move { order.admit(3, false, GRACE).await })
        };
        tokio::time::sleep(GRACE * 3).await;
        assert!(
            !waiter.is_finished(),
            "a successor cannot overtake recovery"
        );
        order.done(2);
        assert_eq!(waiter.await.unwrap(), Admission::Admitted);
        order.done(3);
    }

    #[tokio::test]
    async fn a_gap_is_released_by_the_timeout_and_reported() {
        let order = InputOrder::new();
        // 1 never arrives. 2 must not wait forever.
        assert_eq!(order.admit(2, false, GRACE).await, Admission::AfterGap);
        order.done(2);
        // And the advance past the gap lets 3 straight through.
        assert_eq!(order.admit(3, false, GRACE).await, Admission::Admitted);
    }

    #[tokio::test]
    async fn a_late_duplicate_is_not_held() {
        let order = InputOrder::new();
        assert_eq!(order.admit(1, false, GRACE).await, Admission::Admitted);
        order.done(1);
        assert_eq!(order.admit(1, false, GRACE).await, Admission::Admitted);
    }

    #[tokio::test]
    async fn the_guard_releases_on_an_early_exit() {
        let order = Arc::new(InputOrder::new());
        {
            assert_eq!(order.admit(1, false, GRACE).await, Admission::Admitted);
            let _done = InputOrderDone {
                order: &order,
                seq: 1,
            };
            // An error return would drop the guard here.
        }
        assert_eq!(order.admit(2, false, GRACE).await, Admission::Admitted);
    }

    /// The defect: a press whose release-all already went out arrives late,
    /// after the gate has moved past its number. It must be refused, or the
    /// release leaves the key held down on the remote for the session.
    #[tokio::test]
    async fn a_late_press_after_a_release_all_is_dropped() {
        let order = InputOrder::new();
        // 1 (the press) is late. 2 carries the release-all and is admitted by
        // the grace: the release ends everything numbered at or below it.
        assert_eq!(order.admit(2, true, GRACE).await, Admission::AfterGap);
        order.done(2);
        assert_eq!(
            order.admit(1, false, GRACE).await,
            Admission::Stale { barrier: 2 }
        );
    }

    /// A duplicate that was admitted once and is re-delivered after a later
    /// release is pre-barrier too: the release already let go of it.
    #[tokio::test]
    async fn a_press_behind_a_delivered_release_is_dropped_when_it_arrives_late() {
        let order = InputOrder::new();
        assert_eq!(order.admit(1, false, GRACE).await, Admission::Admitted);
        order.done(1);
        // The blur release, sequenced after the press.
        assert_eq!(order.admit(2, true, GRACE).await, Admission::Admitted);
        order.done(2);
        assert_eq!(
            order.admit(1, false, GRACE).await,
            Admission::Stale { barrier: 2 }
        );
    }

    #[tokio::test]
    async fn a_press_after_the_release_barrier_is_admitted() {
        let order = InputOrder::new();
        assert_eq!(order.admit(1, true, GRACE).await, Admission::Admitted);
        order.done(1);
        // Pressed again immediately after the release: newer than the
        // barrier, so live input.
        assert_eq!(order.admit(2, false, GRACE).await, Admission::Admitted);
    }

    #[tokio::test]
    async fn the_release_all_that_raises_the_barrier_is_admitted() {
        let order = InputOrder::new();
        // The release is not refused by the barrier it is about to raise.
        assert_eq!(order.admit(1, true, GRACE).await, Admission::Admitted);
        order.done(1);
        // A newer release is live too, and only moves the barrier forward.
        assert_eq!(order.admit(2, true, GRACE).await, Admission::Admitted);
        order.done(2);
        assert_eq!(
            order.admit(1, false, GRACE).await,
            Admission::Stale { barrier: 2 }
        );
    }

    #[tokio::test]
    async fn the_grace_path_raises_the_barrier() {
        let order = InputOrder::new();
        // 1 never arrives; 2 does not carry the release itself. The caller
        // sends one, which covers everything below 2.
        assert_eq!(order.admit(2, false, GRACE).await, Admission::AfterGap);
        order.done(2);
        assert_eq!(
            order.admit(1, false, GRACE).await,
            Admission::Stale { barrier: 1 }
        );
        // And a row of newer input still flows.
        assert_eq!(order.admit(3, false, GRACE).await, Admission::Admitted);
    }
}

#[cfg(test)]
mod device_number_tests {
    use super::*;

    #[test]
    fn a_grouped_number_is_only_a_number_with_explicit_boundary_intent() {
        assert_eq!(
            device_number_candidate("250 739 098", Some("boundary")),
            Some("250739098".into())
        );
        assert_eq!(
            device_number_candidate("250-739-098", Some("boundary")),
            Some("250739098".into())
        );
        assert_eq!(
            device_number_candidate("250.739.098", Some("boundary")),
            Some("250739098".into())
        );
        // No hint or a VNC hint means "dial this exact address": a nine-digit
        // hostname must not be silently redirected through the registry.
        assert_eq!(device_number_candidate("250739098", None), None);
        assert_eq!(device_number_candidate("250739098", Some("vnc")), None);
    }

    #[test]
    fn an_explicit_other_protocol_keeps_the_address_as_typed() {
        assert_eq!(device_number_candidate("250739098", Some("rdp")), None);
        assert_eq!(device_number_candidate("250739098", Some("ssh")), None);
        assert_eq!(device_number_candidate("office", None), None);
        assert_eq!(device_number_candidate("25073909", Some("boundary")), None);
    }
}

#[cfg(test)]
mod stored_credentials_tests {
    use super::*;
    use vnc_store::StoredCredentials;

    #[test]
    fn a_host_switched_to_vnc_password_only_uses_the_newer_vnc_password() {
        let stored = StoredCredentials {
            vencrypt_user: Some("alice".into()),
            vencrypt_pass: Some("old apple password".into()),
            vnc_password: Some("new vnc password".into()),
            ..Default::default()
        };
        let got = stored_credentials_for(ProtocolKind::Vnc, stored.clone(), None, true);
        assert_eq!(got.password.as_deref(), Some("new vnc password"));
        assert_eq!(got.username, None);
        let got = stored_credentials_for(ProtocolKind::Vnc, stored, None, false);
        assert_eq!(got.password.as_deref(), Some("old apple password"));
    }

    #[test]
    fn a_vnc_host_connects_with_the_saved_user_name_and_password() {
        // What the host editor writes for a Mac on Apple Screen Sharing.
        let stored = StoredCredentials {
            vencrypt_user: Some("godwin".into()),
            vencrypt_pass: Some("secret".into()),
            ..Default::default()
        };
        let got = stored_credentials_for(ProtocolKind::Vnc, stored, None, false);
        assert_eq!(got.username.as_deref(), Some("godwin"));
        assert_eq!(got.password.as_deref(), Some("secret"));
        assert_eq!(got.domain, None);
    }

    #[test]
    fn a_saved_user_name_pairs_with_the_plain_vnc_password_when_that_is_all_there_is() {
        // A host whose password was saved before it had a user name field:
        // the name typed later still reaches the driver beside it.
        let stored = StoredCredentials {
            vnc_password: Some("old".into()),
            vencrypt_user: Some("godwin".into()),
            ..Default::default()
        };
        let got = stored_credentials_for(ProtocolKind::Vnc, stored, None, false);
        assert_eq!(got.username.as_deref(), Some("godwin"));
        assert_eq!(got.password.as_deref(), Some("old"));
    }

    #[test]
    fn a_user_name_alone_is_passed_on_for_the_prompt_to_fill_in() {
        let stored = StoredCredentials {
            vencrypt_user: Some("godwin".into()),
            ..Default::default()
        };
        let got = stored_credentials_for(ProtocolKind::Vnc, stored, None, false);
        assert_eq!(got.username.as_deref(), Some("godwin"));
        assert_eq!(got.password, None);
    }

    #[test]
    fn a_vnc_host_never_picks_up_another_protocols_account() {
        let stored = StoredCredentials {
            vnc_password: Some("pw".into()),
            rdp_user: Some("rdp-user".into()),
            ssh_user: Some("ssh-user".into()),
            ..Default::default()
        };
        let got = stored_credentials_for(ProtocolKind::Vnc, stored, None, false);
        assert_eq!(got.username, None);
        assert_eq!(got.password.as_deref(), Some("pw"));
    }

    #[test]
    fn rdp_still_prefers_the_configured_domain() {
        let stored = StoredCredentials {
            rdp_user: Some("alice".into()),
            rdp_domain: Some("STORED".into()),
            rdp_password: Some("pw".into()),
            vencrypt_user: Some("not-me".into()),
            ..Default::default()
        };
        let got = stored_credentials_for(
            ProtocolKind::Rdp,
            stored.clone(),
            Some("CORP".into()),
            false,
        );
        assert_eq!(got.username.as_deref(), Some("alice"));
        assert_eq!(got.domain.as_deref(), Some("CORP"));
        let got = stored_credentials_for(ProtocolKind::Rdp, stored, Some(String::new()), false);
        assert_eq!(got.domain.as_deref(), Some("STORED"));
    }
}

/// Issue #9: what was typed into a prompt survives a connection that failed.
#[cfg(test)]
mod credential_keeping_tests {
    use super::*;

    fn disconnected() -> SessionState {
        SessionState::Disconnected {
            reason: "the tunnel closed".into(),
            can_retry: true,
            symbol: None,
        }
    }

    /// The reported case. A Mac accepted the Apple user name and password
    /// over the tunnel, then the connection failed before the first frame.
    /// The server had already said yes, so the save happens there and does
    /// not wait for a `Connected` that never comes.
    #[test]
    fn a_vnc_password_is_proved_by_the_security_result_not_by_the_first_frame() {
        assert!(authentication_proves_the_credential(
            ProtocolKind::Vnc,
            &SessionState::Negotiating,
            Some("AppleRemoteDesktop"),
        ));
        assert!(authentication_proves_the_credential(
            ProtocolKind::Vnc,
            &SessionState::Connected,
            None,
        ));
    }

    /// Nothing before the security result proves anything, and a failure
    /// never does.
    #[test]
    fn no_other_state_proves_a_password() {
        for state in [
            SessionState::Connecting,
            SessionState::Authenticating {
                method: "VncAuth".into(),
            },
            disconnected(),
        ] {
            for protocol in [ProtocolKind::Vnc, ProtocolKind::Rdp] {
                assert!(
                    !authentication_proves_the_credential(protocol, &state, Some("nla-ntlm")),
                    "{protocol:?} in {state:?}"
                );
            }
        }
    }

    /// RDP keeps its old rule. Its `Negotiating` also follows a fallback from
    /// failed network level authentication to plain TLS, so it cannot be the
    /// proof, whatever method was announced before the fallback.
    #[test]
    fn rdp_still_waits_for_connected_after_nla() {
        assert!(!authentication_proves_the_credential(
            ProtocolKind::Rdp,
            &SessionState::Negotiating,
            Some("nla-ntlm"),
        ));
        assert!(authentication_proves_the_credential(
            ProtocolKind::Rdp,
            &SessionState::Connected,
            Some("nla-ntlm"),
        ));
        assert!(!authentication_proves_the_credential(
            ProtocolKind::Rdp,
            &SessionState::Connected,
            Some("tls"),
        ));
    }

    fn stored() -> vnc_store::StoredCredentials {
        let mut s = vnc_store::StoredCredentials::default();
        s.set_vnc_credential(Some("mac-user"), "mac-pass");
        s.set_rdp_identity(Some("alice"), Some("CORP"), "rdp-pass");
        s.ssh_passphrase = Some("tunnel-pass".into());
        s
    }

    /// Reconnect after a rejected password used to skip the keychain
    /// entirely, so the prompt came back with the user name blank (or the
    /// local account's) as well as the password.
    #[test]
    fn a_reprompt_keeps_the_stored_user_name_and_drops_only_the_password() {
        let vnc = credentials_from_store(ProtocolKind::Vnc, stored(), None, false, false);
        assert_eq!(vnc.username.as_deref(), Some("mac-user"));
        assert_eq!(vnc.password, None);

        let rdp = credentials_from_store(ProtocolKind::Rdp, stored(), None, false, false);
        assert_eq!(rdp.username.as_deref(), Some("alice"));
        assert_eq!(rdp.domain.as_deref(), Some("CORP"));
        assert_eq!(rdp.password, None);
    }

    #[test]
    fn an_ordinary_connect_still_sends_the_whole_stored_credential() {
        let vnc = credentials_from_store(ProtocolKind::Vnc, stored(), None, true, false);
        assert_eq!(vnc.username.as_deref(), Some("mac-user"));
        assert_eq!(vnc.password.as_deref(), Some("mac-pass"));

        // The tunnel's own secret is a different slot and never leaks into
        // the inner login.
        let tunnel_only = vnc_store::StoredCredentials {
            ssh_passphrase: Some("tunnel-pass".into()),
            ..Default::default()
        };
        let inner = credentials_from_store(ProtocolKind::Vnc, tunnel_only, None, true, false);
        assert_eq!(inner.password, None);

        let rdp = credentials_from_store(
            ProtocolKind::Rdp,
            stored(),
            Some("SITE".into()),
            true,
            false,
        );
        assert_eq!(
            rdp.domain.as_deref(),
            Some("SITE"),
            "the configured domain wins"
        );
        assert_eq!(rdp.password.as_deref(), Some("rdp-pass"));
    }

    /// A user name typed at the prompt of an attempt that then failed comes
    /// back as the prefill of the next prompt, ahead of an older stored one.
    #[test]
    fn the_last_typed_user_name_prefills_the_next_prompt() {
        let mut creds = vnc_core::Credentials::default();
        prefill_typed_username(ProtocolKind::Vnc, &mut creds, Some("godwin".into()));
        assert_eq!(creds.username.as_deref(), Some("godwin"));
        assert_eq!(creds.password, None);

        let mut creds = credentials_from_store(ProtocolKind::Rdp, stored(), None, false, false);
        prefill_typed_username(ProtocolKind::Rdp, &mut creds, Some("CORP\\bob".into()));
        assert_eq!(creds.username.as_deref(), Some("CORP\\bob"));
    }

    /// Never beside a stored password: that pair was never typed together,
    /// and for RDP sending it is a bad logon against an account.
    #[test]
    fn a_typed_user_name_never_rides_with_a_stored_password() {
        let mut creds = credentials_from_store(ProtocolKind::Rdp, stored(), None, true, false);
        prefill_typed_username(ProtocolKind::Rdp, &mut creds, Some("bob".into()));
        assert_eq!(creds.username.as_deref(), Some("alice"));

        let mut ssh = vnc_core::Credentials::default();
        prefill_typed_username(ProtocolKind::Ssh, &mut ssh, Some("bob".into()));
        assert_eq!(ssh.username, None, "an SSH session is left as it was");

        let mut blank = vnc_core::Credentials::default();
        prefill_typed_username(ProtocolKind::Vnc, &mut blank, Some("  ".into()));
        assert_eq!(blank.username, None);
    }
}
