//! Build and system fingerprint for the About dialog (PRD/11 §3.4).
//!
//! Two audiences share this one struct: a user pasting "what exactly am I
//! running" into a bug report, and whoever reads that report needing to check
//! out the precise commit. The git fields are stamped into the binary at
//! compile time by `build.rs` (never read at runtime, an installed app has no
//! repository), so they identify the build even when the version number
//! hasn't moved, including local `-dirty` builds that match no commit at all.

use semver::Version;
use serde::{Deserialize, Serialize};

/// Bumped whenever the JS ↔ Rust command contract changes shape.
///
/// The webview carries its own copy (see `ui/src/lib/tauri.ts`) and warns up
/// front when the two disagree, because a stale webview against a new shell
/// fails at runtime with raw "invalid args" strings and no other hint
/// (`IPC_CONTRACT.md`, "Mismatched builds").
pub const IPC_CONTRACT_VERSION: u32 = 5;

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

const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/Mohammedorax/OraxDesk/releases/latest";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<ReleaseAsset>,
}

#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
}

impl Release {
    fn update_for(&self, installed: &Version, os: &str, arch: &str) -> Option<String> {
        let tag = self.tag_name.trim();
        let version = Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()?;
        if self.draft
            || self.prerelease
            || !version.pre.is_empty()
            || !version.cmp_precedence(installed).is_gt()
        {
            return None;
        }
        self.assets
            .iter()
            .any(|asset| is_desktop_package(&asset.name, os, arch))
            .then(|| version.to_string())
    }
}

fn is_desktop_package(name: &str, os: &str, arch: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if !name.starts_with("oraxdesk") || name.starts_with("oraxdesk-support") {
        return false;
    }
    let Some((_, extension)) = name.rsplit_once('.') else {
        return false;
    };
    if !matches!(
        (os, extension),
        ("windows", "exe" | "msi") | ("macos", "dmg") | ("linux", "appimage" | "deb" | "rpm")
    ) {
        return false;
    }
    if os == "macos" && name.contains("universal") {
        return matches!(arch, "x86_64" | "aarch64");
    }
    let markers: &[&str] = match arch {
        "x86_64" => &["x64", "x86_64", "amd64"],
        "aarch64" => &["arm64", "aarch64"],
        _ => return false,
    };
    markers.iter().any(|marker| name.contains(marker))
}

/// Notify from the stable release listing, including platforms that provide
/// packages without updater artifacts. This command only reads release metadata.
#[tauri::command]
pub async fn check_latest_release() -> Result<Option<String>, String> {
    let installed = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|error| error.to_string())?;
    let client = reqwest::Client::builder()
        .user_agent(concat!("OraxDesk/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .get(LATEST_RELEASE_API)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| error.to_string())?;
    let release: Release = response.json().await.map_err(|error| error.to_string())?;
    Ok(release.update_for(&installed, std::env::consts::OS, std::env::consts::ARCH))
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
    fn announces_only_newer_stable_releases_with_a_matching_desktop_package() {
        let mut release: Release = serde_json::from_value(serde_json::json!({
            "tag_name": "1.3.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {"name": "OraxDesk_1.3.0_x64-setup.exe"},
                {"name": "OraxDesk_1.3.0_universal.dmg"},
                {"name": "OraxDesk-1.3.0-1.x86_64.rpm"},
                {"name": "OraxDesk-Support-Linux-aarch64.deb"}
            ]
        }))
        .unwrap();
        let installed = Version::parse("0.31.18").unwrap();
        for (os, arch) in [
            ("windows", "x86_64"),
            ("macos", "x86_64"),
            ("macos", "aarch64"),
            ("linux", "x86_64"),
        ] {
            assert_eq!(
                release.update_for(&installed, os, arch).as_deref(),
                Some("1.3.0")
            );
        }
        assert_eq!(release.update_for(&installed, "linux", "aarch64"), None);
        assert_eq!(
            release.update_for(&Version::parse("1.3.0").unwrap(), "macos", "aarch64"),
            None
        );
        release.tag_name = "1.3".into();
        assert_eq!(release.update_for(&installed, "windows", "x86_64"), None);
        release.tag_name = "v1.3.0".into();
        assert_eq!(
            release
                .update_for(&installed, "windows", "x86_64")
                .as_deref(),
            Some("1.3.0")
        );
        release.prerelease = true;
        assert_eq!(release.update_for(&installed, "macos", "aarch64"), None);
    }

    #[tokio::test]
    #[ignore = "requires access to the public GitHub release endpoint"]
    async fn checks_the_public_release_listing() {
        if let Some(version) = check_latest_release().await.unwrap() {
            let installed = Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
            assert!(Version::parse(&version)
                .unwrap()
                .cmp_precedence(&installed)
                .is_gt());
        }
    }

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
        let clean_description = a.git_describe.trim_end_matches("-dirty");
        assert!(
            clean_description == a.app_version
                || clean_description.contains(&a.git_hash_short)
                || clean_description.starts_with('v')
        );
    }
}
