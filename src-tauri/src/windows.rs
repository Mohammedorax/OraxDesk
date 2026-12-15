//! Session-window creation and monitor/fullscreen helpers (PRD/05 §5).

use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};

/// Label of the library window, which is also the window that hosts session
/// tabs in tabbed view.
pub const MAIN_WINDOW_LABEL: &str = "main";

/// Window label for a session id.
pub fn session_label(session_id: &str) -> String {
    format!("session-{session_id}")
}

/// Session ids are shell/UI-generated identifiers (uuids). Reject anything
/// else so they can be embedded in window labels and URLs safely.
pub fn validate_session_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 64 {
        return Err("invalid session id".into());
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("invalid session id".into());
    }
    Ok(())
}

/// Connection parameters handed to a new session window through its URL.
///
/// The session webview reads these back with `readSessionParams()` (see
/// `ui/src/hooks/useSession.ts`) and passes them straight to `connect_session`,
/// so the key names here are part of the IPC contract.
pub struct SessionWindowParams<'a> {
    pub session_id: &'a str,
    pub profile_id: Option<&'a str>,
    pub address: &'a str,
    pub port: u16,
    pub name: &'a str,
    /// Which protocol the session speaks. Written into the query string only
    /// when it is not VNC, so every URL an older build produces still parses
    /// and every URL a newer build produces for a VNC session is byte
    /// identical to today's.
    pub protocol: vnc_core::ProtocolKind,
    /// Take focus when the window appears. False for a machine an agent
    /// opened, so the window the person is typing into keeps the keyboard.
    pub focus: bool,
    /// A handoff window attaches to the existing connection before it is shown.
    pub handoff: bool,
}

/// Percent-encode a query-string value, keeping only the RFC 3986 unreserved
/// set. Host names and desktop titles are user/server supplied, so they must
/// never be spliced into the URL raw.
fn encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Create (or focus) the viewer window for a session.
///
/// The window loads the same frontend with the connection parameters in the
/// query string so the session view mounts and can connect itself (PRD/01 §6:
/// one `WebviewWindow` per session, label `session-<id>`). `title` is set
/// through the native window API only, server-derived names are untrusted but
/// harmless there (never interpolated into HTML).
pub fn open_session_window(
    app: &AppHandle,
    params: &SessionWindowParams<'_>,
    title: &str,
) -> tauri::Result<WebviewWindow> {
    let label = session_label(params.session_id);
    if let Some(existing) = app.get_webview_window(&label) {
        focus_session_window(app, &label);
        return Ok(existing);
    }

    // `validate_session_id` guarantees the id itself is URL-safe; everything
    // else is percent-encoded.
    let mut query = format!(
        "sessionId={}&address={}&port={}&name={}",
        params.session_id,
        encode_component(params.address),
        params.port,
        encode_component(params.name),
    );
    if let Some(profile_id) = params.profile_id {
        query.push_str("&profileId=");
        query.push_str(&encode_component(profile_id));
    }
    if params.protocol != vnc_core::ProtocolKind::Vnc {
        query.push_str("&protocol=");
        query.push_str(&encode_component(params.protocol.as_str()));
    }
    if params.handoff {
        query.push_str("&handoff=1");
    }

    let url = WebviewUrl::App(format!("index.html?{query}").into());
    let builder = WebviewWindowBuilder::new(app, &label, url);
    #[cfg(windows)]
    let builder = match app.try_state::<AlternateProfile>() {
        Some(dir) => builder
            .data_directory(dir.inner().0.clone())
            .incognito(dir.inner().1),
        None => builder,
    };
    let window = builder
        .title(title)
        .inner_size(1280.0, 800.0)
        .min_inner_size(640.0, 480.0)
        .center()
        .visible(!params.handoff)
        .focused(params.focus)
        .build()?;
    apply_brand_icon(&window);
    Ok(window)
}

pub fn apply_brand_icon(window: &WebviewWindow) {
    if let Some(icon) = window.app_handle().default_window_icon() {
        if let Err(error) = window.set_icon(icon.clone()) {
            tracing::debug!(%error, "could not apply the application window icon");
        }
    }
}

/// Bring an existing session window to the front.
///
/// Returns `false` when there is no window with that label, the caller then
/// treats the machine as not-open and connects normally, so a stale registry
/// entry can never become a lockout.
///
/// All three steps matter, in this order: a minimised window will not take
/// focus until it is restored, and a hidden one cannot be raised at all. The
/// calls are individually fault-tolerant because platforms disagree about
/// which of them are no-ops, on macOS `unminimize` on a normal window and
/// `show` on a visible one both do nothing, which is exactly what we want.
///
/// Not handled: a window on another macOS Space (the OS decides whether to
/// switch Spaces or bounce the Dock icon, there is no Tauri API for it), and
/// a window on a monitor that has since been unplugged.
pub fn focus_session_window(app: &AppHandle, label: &str) -> bool {
    let Some(window) = app.get_webview_window(label) else {
        return false;
    };
    if let Err(e) = window.unminimize() {
        tracing::debug!(window = %label, "unminimize failed: {e}");
    }
    if let Err(e) = window.show() {
        tracing::debug!(window = %label, "show failed: {e}");
    }
    if let Err(e) = window.set_focus() {
        // Focus can be refused (another app holds it, or the window is on a
        // Space the compositor won't switch to). The window is at least
        // restored and visible by now.
        tracing::warn!(window = %label, "could not focus the existing session window: {e}");
    }
    true
}

/// Enter/leave fullscreen, optionally on a specific monitor.
///
/// PRD/05 §5 gotcha: `fullscreen(true)` at window-build time only works on the
/// primary monitor. The correct pattern, implemented here, is to *position*
/// the window onto the target monitor first, **then** call
/// `set_fullscreen(true)`.
pub fn set_fullscreen_on_monitor(
    window: &WebviewWindow,
    monitor_index: Option<usize>,
    fullscreen: bool,
) -> Result<(), String> {
    if !fullscreen {
        window.set_fullscreen(false).map_err(|e| e.to_string())?;
        set_menu_visible(window, true);
        let _ = window.emit("menu://visibility", ());
        return Ok(());
    }

    let target = match monitor_index {
        Some(index) => {
            let monitors = window.available_monitors().map_err(|e| e.to_string())?;
            Some(
                monitors
                    .into_iter()
                    .nth(index)
                    .ok_or_else(|| format!("no monitor at index {index}"))?,
            )
        }
        // No explicit monitor: fullscreen wherever the window currently is.
        None => window.current_monitor().map_err(|e| e.to_string())?,
    };

    if let Some(monitor) = target {
        // Leave any current fullscreen before moving, or the reposition is
        // ignored on some platforms.
        let _ = window.set_fullscreen(false);
        let pos = monitor.position();
        window
            .set_position(PhysicalPosition::new(pos.x, pos.y))
            .map_err(|e| e.to_string())?;
    }
    window.set_fullscreen(true).map_err(|e| e.to_string())?;
    set_menu_visible(window, false);
    Ok(())
}

/// Show or hide the window's menu bar.
///
/// On Windows and Linux the menu is part of the window, so in fullscreen it
/// keeps a strip of the screen that the remote desktop should have had: the
/// point of fullscreen is that the remote fills the display. macOS puts the
/// menu in the system bar, which it hides for fullscreen windows itself, so
/// there is nothing to do and asking would be wrong.
///
/// The toolbar's fullscreen button and its shortcut both remain, which is
/// what gets you back out with the menu gone.
pub fn set_menu_visible(window: &WebviewWindow, visible: bool) {
    #[cfg(not(target_os = "macos"))]
    {
        if window
            .is_menu_visible()
            .is_ok_and(|current| current == visible)
        {
            return;
        }
        let r = if visible {
            window.show_menu()
        } else {
            window.hide_menu()
        };
        if let Err(e) = r {
            tracing::debug!(visible, "could not change menu visibility: {e}");
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (window, visible);
    }
}

#[cfg(windows)]
struct AlternateProfile(std::path::PathBuf, bool);

// The Tauri event loop can retain managed state until the process exits.
// Close only the lease created by this launch; never scan shared profiles.
#[cfg(windows)]
struct TemporaryBrowser(std::sync::Mutex<Option<tempfile::TempDir>>);

#[cfg(windows)]
pub(crate) fn finish_temporary_browser(app: &AppHandle) {
    let Some(owner) = app.try_state::<TemporaryBrowser>() else {
        return;
    };
    let lease = owner.0.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(dir) = lease {
        if let Err(error) = dir.close() {
            tracing::warn!(kind = ?error.kind(), "temporary WebView2 profile still in use");
        }
    }
}

#[cfg(windows)]
fn recovery_directory(app: &tauri::App) -> tauri::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("OraxDesk-browser-");
    match builder.tempdir() {
        Ok(dir) => return Ok(dir),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {}
        Err(error) => return Err(error.into()),
    }
    let result = builder.tempdir_in(app.path().app_data_dir()?);
    // A developer running a local test build may have access only to the
    // build directory. Never put a shipping user's profile next to the app.
    #[cfg(debug_assertions)]
    if result
        .as_ref()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
        && std::env::var_os("ORAXDESK_QA_COLD").is_some()
    {
        if let Some(parent) = std::env::current_exe()?.parent() {
            return Ok(builder.tempdir_in(parent)?);
        }
    }
    Ok(result?)
}

#[cfg(windows)]
fn denied_profile(error: &tauri::Error) -> bool {
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(current) = cause {
        if let Some(io) = current.downcast_ref::<std::io::Error>() {
            return io.kind() == std::io::ErrorKind::PermissionDenied;
        }
        cause = current.source();
    }
    format!("{error:?}")
        .to_ascii_lowercase()
        .contains("80070005")
}

#[cfg(windows)]
fn temporary_browser(
    app: &tauri::App,
    config: &tauri::utils::config::WindowConfig,
) -> tauri::Result<()> {
    // Do not move or edit a profile we could not open. The TempDir lease
    // must outlive every window, including detached viewers.
    let lease = recovery_directory(app)?;
    let dir = lease.path().to_path_buf();
    tracing::warn!("WebView2 profile unavailable, opening an isolated temporary profile");
    WebviewWindowBuilder::from_config(app, config)?
        .data_directory(dir.clone())
        .incognito(true)
        .initialization_script("window.__ORAX_TEMPORARY_PROFILE__ = true;")
        .build()?;
    app.manage(AlternateProfile(dir, true));
    app.manage(TemporaryBrowser(std::sync::Mutex::new(Some(lease))));
    Ok(())
}

#[cfg(windows)]
pub fn create_main(app: &tauri::App) -> tauri::Result<()> {
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "main")
        .expect("main window configuration");
    for delay in [0, 200, 600, 1200] {
        if delay > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay));
        }
        match WebviewWindowBuilder::from_config(app, config)?.build() {
            Ok(_) => return Ok(()),
            Err(error) if denied_profile(&error) => return temporary_browser(app, config),
            Err(error)
                if format!("{error:?}")
                    .to_ascii_lowercase()
                    .contains("800700aa") =>
            {
                tracing::warn!(delay, "WebView2 profile busy, waiting for previous browser");
            }
            Err(error) => return Err(error),
        }
    }
    // A second installation may still own the browser profile. Keep its
    // settings intact and share the alternate folder across detached tabs.
    let dir = app.path().app_local_data_dir()?.join("WebViewRecovery");
    if let Err(error) = std::fs::create_dir_all(&dir) {
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            return temporary_browser(app, config);
        }
        return Err(error.into());
    }
    tracing::warn!("WebView2 still busy, opening a separate browser profile");
    if let Err(error) = WebviewWindowBuilder::from_config(app, config)?
        .data_directory(dir.clone())
        .build()
    {
        if denied_profile(&error) {
            return temporary_browser(app, config);
        }
        return Err(error);
    }
    app.manage(AlternateProfile(dir, false));
    Ok(())
}
