//! Build and system fingerprint for the About dialog (PRD/11 §3.4).
//!
//! Two audiences share this one struct: a user pasting "what exactly am I
//! running" into a bug report, and whoever reads that report needing to check
//! out the precise commit. The git fields are stamped into the binary at
//! compile time by `build.rs` (never read at runtime, an installed app has no
//! repository), so they identify the build even when the version number
//! hasn't moved, including local `-dirty` builds that match no commit at all.

use serde::Serialize;

/// Bumped whenever the JS ↔ Rust command contract changes shape.
///
/// The webview carries its own copy (see `ui/src/lib/tauri.ts`) and warns up
/// front when the two disagree, because a stale webview against a new shell
/// fails at runtime with raw "invalid args" strings and no other hint
/// (`IPC_CONTRACT.md`, "Mismatched builds").
pub const IPC_CONTRACT_VERSION: u32 = 4;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AboutInfo {
    // identity
    pub app_version: String,
    /// The shell's copy of [`IPC_CONTRACT_VERSION`]; the webview compares it
    /// against its own.
    pub ipc_contract_version: u32,
    /// `git describe --tags --always --dirty`: the one-line fingerprint.
    pub git_describe: String,
    pub git_hash: String,
    pub git_hash_short: String,
    pub git_branch: String,
    pub git_commit_date: String,
    /// "clean" | "dirty" | "unknown"
    pub git_dirty: String,
    // toolchain
    pub build_profile: String,
    pub rustc_version: String,
    pub tauri_version: String,
    // host system
    pub os: String,
    pub os_version: String,
    pub arch: String,
    pub webview_version: String,
}

#[tauri::command]
pub fn about_info() -> AboutInfo {
    let info = os_info::get();
    AboutInfo {
        app_version: env!("CARGO_PKG_VERSION").into(),
        ipc_contract_version: IPC_CONTRACT_VERSION,
        git_describe: env!("DESKVNC_GIT_DESCRIBE").into(),
        git_hash: env!("DESKVNC_GIT_HASH").into(),
        git_hash_short: env!("DESKVNC_GIT_HASH_SHORT").into(),
        git_branch: env!("DESKVNC_GIT_BRANCH").into(),
        git_commit_date: env!("DESKVNC_GIT_COMMIT_DATE").into(),
        git_dirty: env!("DESKVNC_GIT_DIRTY").into(),
        build_profile: env!("DESKVNC_BUILD_PROFILE").into(),
        rustc_version: env!("DESKVNC_RUSTC_VERSION").into(),
        tauri_version: tauri::VERSION.into(),
        os: info.os_type().to_string(),
        os_version: info.version().to_string(),
        arch: std::env::consts::ARCH.into(),
        webview_version: tauri::webview_version().unwrap_or_else(|_| "unknown".into()),
    }
}

/// Open one of the About dialog's links in the operating system's browser.
///
/// Deliberately NOT a general "open this URL" command. The window capability
/// scopes the opener plugin to the macOS Accessibility pane, and that scope is
/// worth keeping: a webview that can ask the shell to open any URL is a hole
/// that the ACL was written to close. The two links the dialog shows are
/// constants on this side, and the caller names WHICH one, never where it
/// points.
#[tauri::command]
pub fn open_about_link(app: tauri::AppHandle, target: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let url = match target.as_str() {
        "project" => crate::menu::PROJECT_URL,
        "releases" => "https://github.com/Mohammedorax/OraxDesk/releases/latest",
        "contact" => crate::menu::CONTACT_URL,
        other => return Err(format!("no such About link: {other}")),
    };
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| format!("could not open {url}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stamp_is_never_empty() {
        // build.rs degrades every field to "unknown" rather than "", so an
        // empty string here means the stamping pipeline itself broke.
        let a = about_info();
        for (name, v) in [
            ("app_version", &a.app_version),
            ("git_describe", &a.git_describe),
            ("git_hash", &a.git_hash),
            ("git_branch", &a.git_branch),
            ("git_dirty", &a.git_dirty),
            ("build_profile", &a.build_profile),
            ("rustc_version", &a.rustc_version),
            ("tauri_version", &a.tauri_version),
            ("os", &a.os),
            ("arch", &a.arch),
        ] {
            assert!(!v.is_empty(), "{name} is empty");
        }
    }

    #[test]
    fn a_repo_build_carries_a_real_commit() {
        // In a checkout build.rs stamps a full hash and a decided dirty flag.
        // A source export has no .git and degrades to "unknown" by design, so
        // assert that documented fallback there instead of demanding a hash
        // a tarball cannot have.
        let a = about_info();
        if a.git_hash == "unknown" {
            assert_eq!(a.git_hash_short, "unknown");
            assert_eq!(a.git_dirty, "unknown");
            assert_eq!(a.git_describe, "unknown");
            return;
        }
        assert_eq!(a.git_hash.len(), 40, "full hash expected: {}", a.git_hash);
        assert!(matches!(a.git_dirty.as_str(), "clean" | "dirty"));
        assert!(a.git_describe.contains(&a.git_hash_short) || a.git_describe.starts_with('v'));
    }
}
