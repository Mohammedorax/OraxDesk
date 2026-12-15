//! OraxDesk Tauri shell.
//!
//! Thin adapter over the UI-agnostic crates (PRD/01 §1): `vnc-core` does the
//! protocol work, `vnc-store` persistence/keychain, `vnc-discovery` LAN
//! discovery. This crate wires them to windows, commands, channels, menu,
//! tray, and the capability-scoped IPC surface.

mod agent;
mod audio;
mod commands;
pub mod framing;
mod logging;
mod menu;
mod proxy;
mod session_view;
mod state;
mod thumbnail;
mod tray;
mod tunnel;
mod windows;

use std::sync::Arc;

use parking_lot::Mutex;
use tauri::{Emitter, Manager, RunEvent, State};
use tauri_plugin_deep_link::DeepLinkExt;

use state::AppState;

/// A code delivered by `oraxdesk://join/<code>` before the webview was ready.
///
/// The URL can arrive at process start, when no frontend listener exists yet.
/// Holding it here lets the helper dialog ask for it once it mounts instead of
/// losing the link.
struct PendingHelpCode(Mutex<Option<String>>);

/// The code inside the deep links this app understands.
///
/// Both forms are accepted because the copy button and older shares can differ:
/// `oraxdesk://join/<code>` and `oraxdesk://help?code=<code>`. A full
/// invitation is never parsed here; it is pasted into the dialog itself.
fn help_code_from_url(value: &str) -> Option<String> {
    let value = value.trim();
    let rest = value
        .strip_prefix("oraxdesk://join/")
        .or_else(|| value.strip_prefix("oraxdesk://help/"))
        .or_else(|| value.strip_prefix("oraxdesk://help?code="))?;
    let code = rest
        .split(['?', '#', '&'])
        .next()
        .unwrap_or("")
        .trim()
        .trim_end_matches('/');
    (!code.is_empty()).then(|| code.to_string())
}

fn record_help_code(app: &tauri::AppHandle, code: String) {
    if let Some(pending) = app.try_state::<PendingHelpCode>() {
        *pending.0.lock() = Some(code.clone());
    }
    let _ = app.emit("oraxdesk://help-code", code);
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

#[tauri::command]
fn take_pending_help_code(pending: State<'_, PendingHelpCode>) -> Option<String> {
    pending.0.lock().take()
}

/// Size the client area to leave room for native window borders and the taskbar.
fn startup_window_size(inner: (u32, u32), outer: (u32, u32), work: (u32, u32)) -> (u32, u32) {
    let fit_axis = |inner: u32, outer: u32, available: u32| {
        let frame = outer.saturating_sub(inner);
        inner.min(available.saturating_sub(frame).max(1))
    };
    (
        fit_axis(inner.0, outer.0, work.0),
        fit_axis(inner.1, outer.1, work.1),
    )
}

fn center_main_window(window: &tauri::WebviewWindow) -> tauri::Result<()> {
    let monitor = match window.current_monitor()? {
        Some(monitor) => Some(monitor),
        None => window.primary_monitor()?,
    };
    let Some(monitor) = monitor else {
        return window.center();
    };
    let work = monitor.work_area();
    if work.size.width == 0 || work.size.height == 0 {
        return window.center();
    }

    let inner = window.inner_size()?;
    let outer = window.outer_size()?;
    let (width, height) = startup_window_size(
        (inner.width, inner.height),
        (outer.width, outer.height),
        (work.size.width, work.size.height),
    );
    if (width, height) != (inner.width, inner.height) {
        // If the display is smaller than the configured minimum, Windows
        // will otherwise refuse the resize. Relax only the constrained axes.
        let scale = monitor.scale_factor();
        let minimum = tauri::LogicalSize::new(
            640.0_f64.min(f64::from(width) / scale),
            440.0_f64.min(f64::from(height) / scale),
        );
        window.set_min_size(Some(minimum))?;
        window.set_size(tauri::PhysicalSize::new(width, height))?;
    }

    let fitted_width = width.saturating_add(outer.width.saturating_sub(inner.width));
    let fitted_height = height.saturating_add(outer.height.saturating_sub(inner.height));
    let x = work.position.x + (work.size.width.saturating_sub(fitted_width) / 2) as i32;
    let y = work.position.y + (work.size.height.saturating_sub(fitted_height) / 2) as i32;
    window.set_position(tauri::PhysicalPosition::new(x, y))
}

#[cfg(test)]
mod window_fit_tests {
    use super::startup_window_size;

    #[test]
    fn a_window_within_the_work_area_keeps_its_client_size() {
        assert_eq!(
            startup_window_size((1200, 800), (1216, 839), (1440, 900)),
            (1200, 800)
        );
    }

    #[test]
    fn an_oversized_window_leaves_room_for_the_native_frame() {
        assert_eq!(
            startup_window_size((1200, 800), (1216, 839), (1024, 720)),
            (1008, 681)
        );
    }

    #[test]
    fn a_short_display_only_shrinks_the_height() {
        assert_eq!(
            startup_window_size((1200, 800), (1216, 839), (1366, 728)),
            (1200, 689)
        );
    }
}

/// Tear down the sessions, file transfers and shells owned by a closing window.
/// The main window can own sessions when they run in tabs.
///
/// Called on both `CloseRequested` and `Destroyed`: a window can be destroyed
/// without ever asking to close, and `CloseRequested` never fires for one
/// that was destroyed outright.
fn shutdown_window(window: &tauri::Window) {
    if let Some(state) = window.try_state::<AppState>() {
        state.shutdown_sessions_for_window(window.label());
        // A channel whose webview is gone can never receive another frame.
        state.preview_channels.lock().remove(window.label());
    }
    if let Some(files) = window.try_state::<commands::files::FilesState>() {
        files.shutdown_for_window(window.label());
    }
    if let Some(ssh) = window.try_state::<commands::ssh::SshState>() {
        ssh.shutdown_for_window(window.label());
    }
}

pub fn run() {
    // Install the file sink BEFORE Tauri creates the config-declared main
    // window. On Windows that window is a WebView2: if it fails with
    // 0x800700AA (user-data folder in use) Tauri panics before setup runs,
    // which used to leave no log line and no visible message. The diagnostics
    // below are deliberately free of argv contents and secrets: a deep link
    // can carry a help code, so only the argument COUNT is recorded.
    logging::init_once(logging::early_data_dir_hint().as_deref());
    tracing::info!(
        pid = std::process::id(),
        exe = ?std::env::current_exe().ok(),
        version = env!("CARGO_PKG_VERSION"),
        argv_count = std::env::args().count(),
        "OraxDesk starting"
    );
    let context = tauri::generate_context!();
    #[cfg(windows)]
    let context = {
        let mut context = context;
        for window in &mut context.config_mut().app.windows {
            if window.label == "main" {
                window.create = false;
            }
        }
        context
    };
    let mut builder = tauri::Builder::default();

    #[cfg(desktop)]
    {
        builder = builder
            // Must be registered first so a second launch is forwarded before
            // any other plugin runs.
            .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
                // A second launch from a link carries the URL as an argument.
                // It must be handled before the window is merely focused, or
                // the person sees the app come forward with an empty dialog.
                for arg in argv {
                    if let Some(code) = help_code_from_url(&arg) {
                        record_help_code(app, code);
                    }
                }
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.unminimize();
                    let _ = window.set_focus();
                }
            }))
            // The ONLY thing the global-shortcut plugin is used for is the
            // capture escape hatch. It is the wrong tool for capture itself
            // (PRD/06 §3: it is `RegisterHotKey`-based and system shortcuts
            // always win) but exactly right for a panic button that must work
            // even while a native hook is swallowing keys.
            .plugin(
                tauri_plugin_global_shortcut::Builder::new()
                    .with_handler(|app, _shortcut, event| {
                        if event.state == tauri_plugin_global_shortcut::ShortcutState::Pressed {
                            commands::capture::force_release(app);
                        }
                    })
                    .build(),
            )
            .plugin(
                tauri_plugin_window_state::Builder::new()
                    .with_denylist(&["main"])
                    .build(),
            );
    }

    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_deep_link::init())
        .setup(|app| {
            // Logging first: it needs the same data directory the store uses,
            // and everything below it is something a person may later have to
            // send us a log about. The console sink has nowhere to go in a
            // packaged build, so the file is the copy that survives.
            // The file sink was already installed at the top of `run()`; this
            // is a no-op. Keep the call so a future reordering cannot silently
            // drop logging altogether.
            logging::init_once(app.path().app_data_dir().ok().as_deref());
            // WebView2 uses this folder on Windows. Knowing the exact path and
            // whether another copy left it in a strange state turns the
            // otherwise silent 0x800700AA into a reportable fact. We only
            // inspect it: nothing is deleted and no foreign process is touched.
            #[cfg(windows)]
            if let Ok(dir) = app.path().app_local_data_dir() {
                let udf = dir.join("EBWebView");
                tracing::info!(
                    user_data_folder = %udf.display(),
                    exists = udf.exists(),
                    "WebView2 profile"
                );
            }
            #[cfg(desktop)]
            app.handle()
                .plugin(tauri_plugin_updater::Builder::new().build())?;
            // Storage lives under the per-user Tauri app data dir.
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;

            let store = Arc::new(vnc_store::Store::open(Some(data_dir.clone()))?);
            if let Some(version) = store.failed_migration() {
                use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

                app.dialog()
                    .message(format!(
                        "تعذّر ترحيل مكتبة الأجهزة إلى الإصدار {version}. فُتحت المكتبة للقراءة فقط لحماية البيانات.\n\nLibrary migration {version} failed. The library has opened read-only to protect your data."
                    ))
                    .title("OraxDesk")
                    .kind(MessageDialogKind::Warning)
                    .show(|_| {});
            }
            if let Some(backup) = store.recovery_backup() {
                use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

                app.dialog()
                    .message(format!(
                        "تلفت قاعدة بيانات المكتبة، ففتح أوراكس ديسك مكتبة جديدة. حُفظ الملف السابق في:\n\n{}\n\nThe library database was damaged. OraxDesk opened a new library and kept the previous file at the path above.",
                        backup.display()
                    ))
                    .title("OraxDesk")
                    .kind(MessageDialogKind::Warning)
                    .show(|_| {});
            }
            let credentials = Arc::new(vnc_store::CredentialStore::new(data_dir.clone()));
            // The pin store is built first and shared, because three
            // features verify against it: the Files panel, the RFB tunnel and
            // the SSH protocol driver. One store is the invariant, so it is
            // constructed once here rather than by whichever of them happens
            // to start first.
            let boundary_dir = data_dir.clone();
            let files_state = commands::files::FilesState::new(data_dir);
            let host_keys = files_state.host_key_verifier();
            app.manage(AppState::new(store, credentials, host_keys));
            app.manage(PendingHelpCode(Mutex::new(None)));

            // A link can arrive while the app is already running, or in the
            // arguments of the process that was just started. Both paths go
            // through the same pending slot, so a webview that has not mounted
            // yet can still take the code when it is ready.
            let deep_link_app = app.handle().clone();
            let _ = deep_link_app.clone().deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    if let Some(code) = help_code_from_url(url.as_str()) {
                        record_help_code(&deep_link_app, code);
                    }
                }
            });
            for arg in std::env::args().skip(1) {
                if let Some(code) = help_code_from_url(&arg) {
                    record_help_code(app.handle(), code);
                }
            }
            // Make the association work even when the app was started from a
            // portable copy or an installer that could not write it. The
            // installer still registers it for the normal case.
            let _ = app.handle().deep_link().register_all();

            // Initialize Boundary's helper identity and directory before the user can connect.
            commands::boundary::install(app.handle(), &boundary_dir);
            // Let the outbound endpoint start selecting its relay during
            // WebView2 creation. Neither window visibility nor input waits on it.
            #[cfg(windows)]
            windows::create_main(app)?;
            if let Some(window) = app.get_webview_window("main") {
                if let Err(error) = center_main_window(&window) {
                    tracing::warn!(%error, "could not position the main window");
                }
                window.show()?;
            }
            // Registration is state-driven, not a heartbeat: on startup it
            // runs once (three seconds in, so a cold launch is not competing
            // with window creation), and then only as a keep-alive. The
            // registry sweeps a device that has not been seen for seven days,
            // so a refresh every two days keeps the number discoverable with
            // days of margin, and costs a quarter of the writes the old
            // six-hour loop did — which is the binding free-plan limit.
            let registry_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut delay = 3u64;
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                    let state = registry_app.state::<AppState>();
                    // A launch is a state event, but not always a reason to
                    // talk to the registry: a registration from this install
                    // that is still fresh means the record is already there.
                    // That is what keeps a person who reopens the app twenty
                    // times a day from paying twenty registrations.
                    if commands::registry::registered_recently(&state).await {
                        delay = commands::registry::REGISTRATION_FRESH_SECONDS;
                        continue;
                    }
                    match commands::registry::register_this_device(&state).await {
                        Ok(Some(record)) => {
                            tracing::info!(number = ?record.number, "registered this computer with the registry");
                            // Keep-alive, well inside the registry's seven-day
                            // sweep. Sleep/suspend can stretch it; the next
                            // launch registers immediately anyway.
                            delay = commands::registry::REGISTRATION_FRESH_SECONDS;
                        }
                        Ok(None) => {
                            // Auto-registration is off. No network request was
                            // made; this only re-reads the local setting, so a
                            // short delay is cheap and switching it on takes
                            // effect without a restart.
                            delay = 60 * 60;
                        }
                        Err(error) => {
                            tracing::warn!(%error, "the registry did not register this computer; retrying");
                            delay = (delay * 2).min(300);
                        }
                    }
                }
            });
            // Get help: sharing this computer, and unattended access when
            // the person switched it on.
            if commands::support::owns_autostart(app.handle()) {
                commands::support::migrate_autostart();
                #[cfg(all(windows, not(debug_assertions)))]
                commands::support::initialize_windows_autostart(&app.state::<AppState>().store);
            }
            commands::support::install(app.handle());
            // Started at sign in for unattended access: out of the way until
            // a helper connects, when the window comes forward to say so.
            if std::env::args().any(|a| a == boundary_provision::autostart::BACKGROUND) {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.minimize();
                }
            }
            // File-transfer sidecars live in their own managed state so the
            // SFTP registry stays independent of the session registry
            // (PRD/08 §2.1).
            app.manage(files_state);
            // Remote shells. Separate registry again, but deliberately no
            // separate host-key store: `SshState` borrows `FilesState`'s, so
            // trusting a machine once covers its terminal, its Files panel
            // and its RFB tunnel alike.
            app.manage(commands::ssh::SshState::new());
            // Native shortcut capture (PRD/06 §3 Tier 2). Constructing the
            // backend installs nothing and prompts for nothing, capture is
            // strictly opt-in, per session, from the toolbar toggle.
            app.manage(Arc::new(commands::capture::CaptureState::new(app.handle())));

            menu::install(app.handle())?;
            if let Some(window) = app.get_webview_window("main") {
                windows::apply_brand_icon(&window);
            }
            // The tray is a convenience, not a requirement. A Linux desktop
            // with no StatusNotifier, or a build with no icon, used to take
            // the whole application down with it, because the failure was
            // fatal. The app without a tray is still a perfectly good app.
            if let Err(error) = tray::install(app.handle()) {
                tracing::warn!(error = %error, "the tray could not be built; the app runs without one");
            }

            // The agent plane, if a person has switched it on. With the
            // setting off this binds nothing, spawns nothing and creates no
            // file, which is what `AGENT_BRIEF` D2 and `00 R40` require of an
            // ordinary install.
            commands::agent::install(app.handle());

            // Escape hatch (PRD/06 §3): force-release capture from anywhere.
            // A stuck grab that swallows the keyboard is unforgivable, so this
            // is registered up front and never unregistered.
            #[cfg(desktop)]
            {
                use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut};
                let release = Shortcut::new(
                    Some(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT),
                    Code::Escape,
                );
                if let Err(e) = app.global_shortcut().register(release) {
                    // Non-fatal: another app may already own the combo. Capture
                    // still auto-releases on blur/close/exit, and the toolbar
                    // toggle still works.
                    tracing::warn!("could not register the capture release hotkey: {e}");
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            match event {
                // Closing a session window cancels its session(s) so the socket
                // sends a clean RFB close (PRD/01 §6).
                // Every hook here is keyed on what the window actually OWNS,
                // not on its label. A session used to imply a window called
                // `session-<id>`, but in tabbed view sessions live in `main`
                // alongside the library, so `main` closing has to tear its
                // sessions down exactly the way a session window does. Each
                // call is a no-op for a window that owns nothing, which is what
                // `main` is in the one-window-per-session mode.
                tauri::WindowEvent::CloseRequested { .. } => {
                    // Release the keyboard FIRST: whatever else fails, the user
                    // must not be left with a grab held by a window that is
                    // going away.
                    //
                    // The SESSIONS are not torn down here. `CloseRequested`
                    // fires BEFORE the webview can refuse the close, and the
                    // session view refuses it: it holds the close so it can
                    // take an exit thumbnail first, and the thumbnail needs
                    // the session to still be there. Tearing the session
                    // down at this point made the capture a race it always
                    // lost, and the thumbnail was silently dropped.
                    //
                    // The teardown happens on `Destroyed`, which is the moment
                    // the window is genuinely gone.
                    commands::capture::release_for_window(window.app_handle(), window.label());
                }
                // Capture is only ever held while the window that asked for it
                // is focused (PRD/06 §3). Blur disarms; focus re-arms if the
                // user still has pass-through switched on for that session.
                //
                // There is deliberately no "focus moved elsewhere, force
                // release" branch any more: the owning window's own blur event
                // already disarms, and with tabs the library and the session
                // share one window, so focusing it would have released the grab
                // the user had just asked for.
                tauri::WindowEvent::Focused(focused) => {
                    if *focused {
                        commands::capture::rearm_for_window(window.app_handle(), window.label());
                    } else {
                        commands::capture::disarm_for_window(window.app_handle(), window.label());
                    }
                }
                // A destroyed window can never re-arm, so drop the intent too.
                //
                // The teardown runs HERE and not on `CloseRequested`, because
                // this is the moment the window is genuinely gone: a window
                // can be destroyed without ever asking to close (the session
                // view calls `destroy()` when `close()` fails), and
                // `CloseRequested` never fires for a window that was destroyed
                // outright. Without this, the file-transfer queue and the
                // remote shell of a destroyed window stayed alive with no
                // window left to show them.
                tauri::WindowEvent::Destroyed => {
                    commands::capture::release_for_window(window.app_handle(), window.label());
                    shutdown_window(window);
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            take_pending_help_code,
            // hosts / library
            commands::inbox::inbox_add,
            commands::inbox::inbox_list,
            commands::inbox::inbox_remove,
            commands::inbox::inbox_refresh,
            commands::hosts::list_hosts,
            commands::hosts::get_host,
            commands::hosts::save_host,
            commands::hosts::delete_host,
            commands::hosts::touch_connected,
            commands::hosts::list_groups,
            commands::hosts::save_group,
            commands::hosts::delete_group,
            commands::hosts::list_tags,
            commands::hosts::save_tag,
            commands::hosts::delete_tag,
            commands::hosts::set_host_tags,
            commands::hosts::set_hosts_group,
            commands::hosts::add_tag_to_hosts,
            commands::hosts::remove_tag_from_hosts,
            commands::hosts::list_history,
            commands::hosts::get_thumbnail,
            commands::about::about_info,
            commands::about::check_latest_release,
            commands::about::open_about_link,
            commands::hosts::get_app_setting,
            commands::hosts::set_app_setting,
            // native menu
            commands::menu::sync_session_menu,
            commands::menu::set_session_menu_visible,
            commands::menu::set_ui_language,
            // .rdp file import
            commands::rdpfile::import_rdp_file,
            commands::rdpfile::import_rdp_files,
            // credentials
            commands::credentials::save_password,
            commands::credentials::has_password,
            commands::credentials::set_has_password,
            commands::credentials::saved_user_names,
            commands::credentials::delete_password,
            commands::credentials::credential_backend,
            commands::credentials::unlock_credentials,
            // discovery
            commands::discovery::start_discovery,
            commands::discovery::stop_discovery,
            commands::discovery::scan_network,
            commands::discovery::deep_probe,
            commands::discovery::local_subnets,
            commands::discovery::wake_host,
            // sessions
            commands::session::connect_session,
            commands::boundary::connect_boundary,
            commands::boundary::boundary_provider_start,
            commands::boundary::boundary_provider_status,
            commands::boundary::boundary_provider_cancel,
            // device registry (optional; the app works without it)
            commands::registry::registry_health,
            commands::registry::registry_origin,
            commands::registry::registry_auto_register,
            commands::registry::registry_set_auto_register,
            commands::registry::registry_register_device,
            commands::registry::registry_change_number,
            commands::registry::registry_register_helper,
            commands::registry::registry_create_code,
            commands::registry::registry_resolve_code,
            commands::registry::registry_lookup_number,
            commands::registry::machine_identity,
            commands::registry::registry_set_origin,
            commands::registry::registry_revoke_code,
            // get help (this computer shared over Boundary)
            commands::support::support_state,
            commands::support::support_refresh_displays,
            commands::support::support_set_display,
            commands::support::support_set_code_service,
            commands::support::support_share,
            commands::support::support_stop,
            commands::support::support_full_invitation,
            commands::support::support_answer,
            commands::support::support_answer_ask,
            commands::support::support_set_control,
            commands::support::support_set_tools,
            commands::support::support_pair,
            commands::support::support_set_unattended,
            commands::support::support_set_helper,
            commands::support::support_remove_helper,
            commands::support::support_set_password,
            commands::support::support_set_autostart,
            commands::support::support_end_unattended,
            commands::support::support_stop_unattended_tools,
            commands::support::support_request_screen_permission,
            commands::support::support_open_input_settings,
            commands::support::support_open_time_settings,
            commands::support::support_save_network,
            commands::session::disconnect_session,
            commands::session::send_input,
            commands::session::ack_boundary_video,
            commands::session::ack_session_pty,
            commands::session::trace_enabled,
            commands::session::trace_marks,
            commands::session::set_quality,
            commands::session::request_resize,
            commands::session::refresh_session,
            commands::session::set_view_only,
            commands::session::set_session_presentation,
            commands::session::set_prefer_scancodes,
            commands::session::set_always_refresh,
            commands::session::send_clipboard,
            commands::session::set_local_clipboard,
            commands::session::read_local_clipboard,
            commands::session::reconnect_now,
            commands::session::release_all_keys,
            commands::session::capture_thumbnail,
            commands::session::publish_live_preview,
            commands::session::subscribe_live_previews,
            commands::session::trust_certificate,
            commands::session::forget_certificate,
            commands::session::provide_credentials,
            commands::session::cancel_credentials,
            commands::session::pending_credential_request,
            commands::session::boundary_permission,
            commands::session::set_session_audio_muted,
            commands::session::open_session_window,
            commands::session::undock_session,
            commands::session::attach_session_view,
            commands::session::submit_terminal_checkpoint,
            commands::session::release_session_claim,
            commands::session::fullscreen_session,
            commands::session::list_active_sessions,
            // agent plane (dvvp.v1)
            commands::agent::agent_status,
            commands::agent::agent_take_the_wheel,
            commands::agent::agent_host_access,
            commands::agent::agent_set_host_access,
            commands::agent::answer_agent_exec_request,
            commands::agent::agent_register_with_claude,
            commands::agent::agent_setup_agents,
            // file transfer (SFTP sidecar)
            commands::files::files_probe,
            commands::files::files_connect,
            commands::files::files_disconnect,
            commands::files::files_status,
            commands::files::files_home,
            commands::files::files_list,
            commands::files::files_mkdir,
            commands::files::files_remove,
            commands::files::files_rename,
            commands::files::files_upload,
            commands::files::files_download,
            commands::files::files_cancel,
            commands::files::files_local_home,
            commands::files::files_local_list,
            commands::files::files_local_grant_root,
            commands::files::files_pick_upload,
            commands::files::files_clipboard_paths,
            commands::files::files_pick_download_dir,
            commands::files::files_local_mkdir,
            commands::files::files_local_rename,
            commands::files::files_local_remove,
            // remote shell (pty over the same ssh carrier)
            proxy::test_socks5_proxy,
            commands::ssh::ssh_probe,
            commands::ssh::ssh_list_local_keys,
            commands::ssh::ssh_list_wsl_distros,
            commands::ssh::ssh_connect,
            commands::ssh::ssh_send,
            commands::ssh::ssh_resize,
            commands::ssh::ssh_reconnect_now,
            commands::ssh::ssh_disconnect,
            // native keyboard capture (shortcut pass-through)
            commands::capture::capture_start,
            commands::capture::capture_stop,
            commands::capture::capture_status,
            commands::capture::capture_permission_granted,
            commands::capture::capture_request_permission,
        ])
        .build(context)
        .expect("failed to build tauri application")
        .run(|app, event| {
            #[cfg(windows)]
            if matches!(&event, RunEvent::Exit) {
                windows::finish_temporary_browser(app);
            }
            if let RunEvent::ExitRequested { .. } = event {
                // Release the keyboard before anything else can fail: the app
                // must never exit leaving a native hook installed.
                commands::capture::force_release(app);
                // Graceful shutdown: cancel every session, then give the
                // per-session tasks a beat to close their sockets cleanly.
                if let Some(state) = app.try_state::<AppState>() {
                    // The socket goes first: an agent that reconnects to a
                    // path the application no longer serves gets a refusal,
                    // and an agent that finds the file still there while the
                    // sessions are being torn down gets a limb that dies under
                    // it.
                    agent::stop(&state.agent);
                    state.shutdown_all_sessions();
                    state.discovery.cancel_all();
                }
                if let Some(files) = app.try_state::<commands::files::FilesState>() {
                    files.shutdown_all();
                }
                if let Some(ssh) = app.try_state::<commands::ssh::SshState>() {
                    ssh.shutdown_all();
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::help_code_from_url;

    #[test]
    fn reads_the_help_links_the_app_shares() {
        assert_eq!(
            help_code_from_url("oraxdesk://join/123456789012").as_deref(),
            Some("123456789012")
        );
        assert_eq!(
            help_code_from_url("oraxdesk://help?code=123456789012").as_deref(),
            Some("123456789012")
        );
        assert_eq!(
            help_code_from_url("oraxdesk://help/123456789012").as_deref(),
            Some("123456789012")
        );
    }

    #[test]
    fn ignores_links_that_are_not_help_links() {
        assert_eq!(help_code_from_url("https://example.com/join/123"), None);
        assert_eq!(help_code_from_url("oraxdesk://settings"), None);
        assert_eq!(help_code_from_url("oraxdesk://join/"), None);
    }
}
