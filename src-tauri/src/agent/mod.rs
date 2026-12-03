//! The agent plane's shell half: one local socket, on unless a person switches it off.
//!
//! ## What is here
//!
//! `PRDAgentPlug/04 §1.1` rules that MCP is an adapter and that underneath it
//! there is exactly one native surface, a JSON-RPC control lane over one local
//! socket, named `dvvp.v1`. [`wire`] is its framing, [`server`] is its verbs,
//! and this file is the switch, the path and the bookkeeping the panes render.
//!
//! ## On by default, and what "off" has to mean
//!
//! It was off by default, and almost nobody found the switch, so agents on
//! Windows and elsewhere simply could not reach anything. It is now on unless
//! a person switches it off, and the app wires the installed agents to it at
//! launch. The pipe or socket admits only the user who started the app, so
//! what this opens is the user's own agents, not the network. The setting
//! lives in the store's KV table beside
//! `ALLOW_MULTIPLE_SESSIONS_KEY` and it is read the same way, and **a build
//! with the plane off creates no socket, spawns no task and opens no file.**
//! That is asserted rather than asserted about: see the tests at the bottom.
//!
//! The setting is `agent_plane_enabled` and it is read at startup and again
//! whenever it is written, so switching it on takes effect without a restart.
//! Switching it off closes the listener and unlinks the socket, which is what
//! makes "off" mean the same thing at any moment rather than only at launch.
//!
//! ## Local only, and no listener on a port
//!
//! `00 R18`. A unix socket and stdio, and nothing else in version 1. There is
//! no TCP listener here and no feature flag for one: a listener that drives
//! desktops is a different product with a different threat model, and MCP's
//! own transport guidance about DNS rebinding is a property of the browser
//! rather than of the protocol, so it does not stop being true because we
//! would rather it did.
//!
//! ## The path
//!
//! Taken from `dvv`'s own `cli::socket_path`, byte for byte, because that is
//! the path `dvv doctor` has been printing to users all along and the two must
//! not disagree. Note that it is NOT `AppHandle::app_data_dir()`: that resolves
//! to the bundle identifier (`com.deskvncviewer.desktop`) while `dvv` publishes
//! the product name (`OraxDesk`). The published path wins, and the
//! directory is created here if it is missing.

pub mod mirror;
pub mod server;
pub mod wire;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;

use crate::state::SessionEntry;

use limb_core::fence::ContentGeneration;

use parking_lot::Mutex;
use serde_json::{json, Value};

use server::{Ctx, Peer, RpcError};

/// The protocol string, which is a hard gate (`04 §2.7` rule 1).
pub const PROTOCOL: &str = "dvvp.v1";

/// The most limbs this shell will hold under attachment at once.
///
/// The same four `agent-plane` uses (`MAX_DRIVEN_LIMBS`, `00 R21`): `08 §2`'s
/// audit names the single session runtime as the binding constraint, and a
/// fifth session makes the UI hang rather than the agent slow. The shell does
/// not link `agent-plane`, so the number is repeated here rather than imported;
/// if one moves, both move.
pub const MAX_ATTACHED_LIMBS: usize = 4;

/// Preference key: is the agent plane switched on? Default **true**: an agent
/// on this computer reaches the user's machines with nothing to configure.
/// Switched off in the AI Agents panel, it stays off, and then no socket
/// exists at all.
///
/// Lives in the store's KV table rather than the webview for the same reason
/// `ALLOW_MULTIPLE_SESSIONS_KEY` does: the decision is made here, in Rust, and
/// a webview that had to be running for it to take effect would make a
/// headless build impossible to configure.
pub const AGENT_PLANE_ENABLED_KEY: &str = "agent_plane_enabled";

/// Preference key: may an agent run commands on this computer? Default
/// **unasked**, which is not a decision: `limb.exec` is refused until a person
/// answers, and the answer is remembered.
///
/// Only `allowed` and `denied` mean anything. A missing row, an empty value or
/// anything this build cannot read is [`ExecConsent::Unasked`], which refuses,
/// because an unreadable setting must never be a permission.
pub const EXEC_CONSENT_KEY: &str = "agent_exec_consent";

/// Preference key: which machines an agent may open. Default **unasked per
/// machine**, which is not a decision: `limb.open` and `limb.attach` are
/// refused for a machine nobody has answered for, and the person is asked.
///
/// Stored as a JSON object keyed by the normalised address, e.g.
/// `{"nas.local": "allowed"}`. Only `allowed` and `denied` mean anything; an
/// entry this build cannot read is dropped, which leaves that machine unasked
/// and therefore refused. The store is the durable copy and the map on
/// `AppState` is the fast one; the one command that writes keeps them in step.
pub const HOST_ACCESS_KEY: &str = "agent_host_access";

/// What a person has said about one machine.
///
/// Unlike [`ExecConsent`] there is no `Unasked` variant: "unasked" is the
/// absence of an entry, which is what makes a machine nobody answered for
/// fail closed rather than inherit a neighbouring answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    Denied,
}

impl Verdict {
    /// Interpret one stored value. Only the two words this build writes are
    /// an answer; anything else, including a word a newer build wrote, is
    /// `None`, which drops the entry.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allowed" => Some(Self::Allowed),
            "denied" => Some(Self::Denied),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Denied => "denied",
        }
    }
}

/// What a person has said about each machine, keyed by
/// [`vnc_store::normalize_address`].
///
/// The normaliser is the same one the store and the live-session identity use,
/// so `nas.local.` and `NAS.LOCAL` cannot be two answers for one machine. A
/// malformed blob reads as an empty map (every machine unasked), never as a
/// permissive default, because an unreadable setting must never be permission.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostAccess {
    answers: BTreeMap<String, Verdict>,
}

impl HostAccess {
    /// Read the store's JSON object. Unknown verdict words, non-string values
    /// and a blob that is not a JSON object are all dropped; the rest survive.
    pub fn parse(raw: Option<&str>) -> Self {
        let Some(raw) = raw else {
            return Self::default();
        };
        let Ok(Value::Object(entries)) = serde_json::from_str::<Value>(raw) else {
            return Self::default();
        };
        let mut answers = BTreeMap::new();
        for (address, value) in entries {
            let Some(value) = value.as_str() else {
                continue;
            };
            let Some(verdict) = Verdict::parse(value) else {
                continue;
            };
            answers.insert(vnc_store::normalize_address(&address), verdict);
        }
        Self { answers }
    }

    /// What this person said about `address`, or `None` when nobody has been
    /// asked. Normalises on the way in so every caller agrees about identity.
    pub fn verdict(&self, address: &str) -> Option<Verdict> {
        self.answers
            .get(&vnc_store::normalize_address(address))
            .copied()
    }

    /// Record an answer. The caller writes the store first and publishes this
    /// map second, so a failed write can never become a live permission.
    pub fn set(&mut self, address: &str, verdict: Verdict) {
        self.answers
            .insert(vnc_store::normalize_address(address), verdict);
    }

    /// The answers in address order, for the AI Agents panel.
    pub fn entries(&self) -> Vec<(String, Verdict)> {
        self.answers
            .iter()
            .map(|(address, verdict)| (address.clone(), *verdict))
            .collect()
    }

    /// The durable copy's shape: a JSON object of `address -> verdict`.
    pub fn to_json(&self) -> String {
        let mut out = serde_json::Map::new();
        for (address, verdict) in &self.answers {
            out.insert(address.clone(), Value::String(verdict.as_str().to_string()));
        }
        Value::Object(out).to_string()
    }
}

/// What a person has said about command execution on this computer.
///
/// Held in an `AtomicU8` on `AppState` and read at the moment of use, so an
/// answer in the AI Agents panel reaches connections that are already open:
/// no reconnect and no second `hello`. [`Self::parse`] fails closed, and so
/// does [`Self::from_u8`], because both are on the path to a permission.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecConsent {
    /// Nobody has been asked yet. `limb.exec` is refused with
    /// `CONSENT_REQUIRED` and the shell puts the question in front of them.
    Unasked = 0,
    /// A person said yes. The answer survives a restart.
    Allowed = 1,
    /// A person said no. Remembered too, and reversible in the panel.
    Denied = 2,
    /// A person said yes, but only one command at a time.
    ///
    /// Every `limb.exec` puts the exact command and working directory in front
    /// of the person in front of this machine, and nothing runs until they
    /// press allow for that request. Nothing is remembered: the next command
    /// asks again. An unanswered request is a refusal, which is what makes
    /// this safe to leave switched on.
    AskEveryCommand = 3,
}

impl ExecConsent {
    /// Interpret the stored value. Only the words this build writes are a
    /// decision: `"allowed"` permits standing, `"ask"` permits one command at
    /// a time, and every other string, including one a newer build wrote, is
    /// `Unasked`.
    pub fn parse(raw: Option<&str>) -> Self {
        match raw
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("allowed") => Self::Allowed,
            Some("ask") | Some("ask-every-command") => Self::AskEveryCommand,
            Some("denied") => Self::Denied,
            _ => Self::Unasked,
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    /// The inverse of [`Self::as_u8`]. An unknown byte is `Unasked`, never
    /// `Allowed`: a cell this build cannot read has to fail closed exactly as
    /// a row it cannot read does.
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Allowed,
            2 => Self::Denied,
            3 => Self::AskEveryCommand,
            _ => Self::Unasked,
        }
    }

    /// Read the shared cell, for the verbs that need the answer now.
    pub fn load(cell: &AtomicU8) -> Self {
        Self::from_u8(cell.load(Ordering::Relaxed))
    }

    /// Publish a new answer to every connection already open.
    pub fn store(self, cell: &AtomicU8) {
        cell.store(self.as_u8(), Ordering::Relaxed);
    }
}

/// App-wide agent lifecycle broadcast (`emit`, every window), so a pane can
/// show who is driving its machine without owning the socket.
///
/// Flat payloads on a `type` discriminator, exactly as `sessions://event`
/// does, and an unknown `type` must be ignored (`IPC_CONTRACT.md`). The full
/// table is in `IPC_CONTRACT.md`.
pub const AGENT_EVENT: &str = "agent://event";

/// Interpret the stored value. On unless a person switched it off, so a fresh
/// install works with OpenCode, Pi, Claude Code and Codex the moment it is
/// opened, and asking a user to find a switch first was the step most of them
/// never took. Only an explicit "off" turns it off, and that is remembered.
pub fn plane_enabled(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(|value| value.trim().to_ascii_lowercase())
            .as_deref(),
        Some("false") | Some("0") | Some("no") | Some("off")
    )
}

/// Where the plane's socket lives (`04 §2.1`).
///
/// Quoted from `crates/dvv/src/cli.rs::socket_path`. If one of them moves,
/// move the other: `dvv doctor` prints this path and a person compares it with
/// `ls`.
pub fn socket_path() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME").unwrap_or_default();
        PathBuf::from(format!(
            "{home}/Library/Application Support/OraxDesk/agent.sock"
        ))
    }
    #[cfg(target_os = "linux")]
    {
        // Empty counts as unset, exactly as `dvv` reads it.
        if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR")
            .map(|r| r.trim().to_string())
            .and_then(|r| {
                if r.is_empty() {
                    Err(std::env::VarError::NotPresent)
                } else {
                    Ok(r)
                }
            })
        {
            return PathBuf::from(format!("{runtime}/deskvncviewer/agent.sock"));
        }
        let home = std::env::var("HOME").unwrap_or_default();
        PathBuf::from(format!("{home}/.local/share/OraxDesk/agent.sock"))
    }
    #[cfg(target_os = "windows")]
    {
        let user = std::env::var("USERNAME").unwrap_or_default();
        PathBuf::from(format!("\\\\.\\pipe\\deskvncviewer-agent-{user}"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        PathBuf::from("agent.sock")
    }
}

/// The file name of the agent binary that ships beside the app.
const DVV_FILE_NAME: &str = if cfg!(target_os = "windows") {
    "dvv.exe"
} else {
    "dvv"
};

/// The name the MCP server is registered under, in `claude mcp add` and in
/// every instruction the modal prints.
///
/// One name, defined once: the modal tells a person to look for it in
/// `claude mcp list`, and a second spelling somewhere else would send them
/// looking for a server that is registered under the first.
pub const MCP_SERVER_NAME: &str = "deskvnc";

/// The absolute path of the `dvv` that shipped with this app, or `None`.
///
/// Derived from the running executable rather than composed from a guess:
/// `dvv` is copied into `Contents/MacOS` beside the main binary (see
/// `scripts/package-macos.sh`), so the app can point at it wherever a person
/// dragged the bundle to, including a second copy on an external disk.
///
/// `None` is the honest answer for a `cargo tauri dev` build, which has no
/// bundle. The webview renders a placeholder for exactly that case, and a
/// path that does not resolve on the machine reading it would be worse than
/// no path at all: the connect instructions are meant to be pasted.
pub fn bundled_dvv() -> Option<PathBuf> {
    dvv_beside(std::env::current_exe().ok()?.as_path())
}

/// [`bundled_dvv`] with the executable's location passed in, so a test can
/// build a bundle shaped directory and assert against it without installing
/// anything.
fn dvv_beside(exe: &std::path::Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    // On macOS the shape of the parent directory is the whole test. A dev
    // build has `target/debug/dvv` sitting beside `target/debug/deskvncviewer`
    // because both are workspace binaries, so "a sibling called dvv exists"
    // would answer a path for `cargo tauri dev` too, and the instructions that
    // path appears in are about an INSTALLED app. Only a real bundle counts.
    if cfg!(target_os = "macos") && !in_macos_bundle(dir) {
        return None;
    }
    let candidate = dir.join(DVV_FILE_NAME);
    candidate.is_file().then_some(candidate)
}

/// Is this directory the `Contents/MacOS` of an `.app`?
fn in_macos_bundle(dir: &std::path::Path) -> bool {
    use std::ffi::OsStr;
    let contents = match dir.file_name() {
        Some(name) if name == OsStr::new("MacOS") => match dir.parent() {
            Some(parent) => parent,
            None => return false,
        },
        _ => return false,
    };
    contents.file_name() == Some(OsStr::new("Contents"))
        && contents.parent().and_then(|app| app.extension()) == Some(OsStr::new("app"))
}

/// What `claude mcp add` did (`PRDAgentPlug/00 R41`, the one-click connect).
///
/// A tagged answer and not a boolean, because the webview renders each case
/// differently: a success is a tick, an already registered server is also a
/// tick but with different words, a missing `claude` is an install link, and a
/// failure is the tool's own stderr shown verbatim. A boolean would collapse
/// the last two into "it did not work".
///
/// The tag is kebab-case, as every other discriminator on this surface is.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum RegistrationOutcome {
    /// `claude mcp add` returned success. `argv` is exactly what was run, so
    /// the modal can show the line rather than describe it.
    Registered { claude: String, argv: Vec<String> },
    /// A server of this name was already registered for this user. Not an
    /// error: the person pressed the button twice, or had done it by hand.
    AlreadyRegistered { claude: String },
    /// Claude Code is not installed, or not anywhere this app can see it.
    /// `looked` is every path that was tried, in order.
    ClaudeNotFound { looked: Vec<String> },
    /// This build has no bundled `dvv` to register, which means it is a dev
    /// build. Nothing to offer and nothing broken.
    NoBinary,
    /// `claude` ran and refused. `stderr` is its own words, untrusted text.
    Failed {
        claude: String,
        code: Option<i32>,
        stderr: String,
    },
    /// `claude` was still running when the clock ran out and has been killed.
    TimedOut { claude: String, seconds: u64 },
}

/// How long `claude mcp add` gets. It edits one JSON file, so this is
/// generous; the point is that a hung child cannot hold the button down
/// forever.
const REGISTER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// The arguments `claude` is run with, after the program itself.
///
/// A vector and never a shell string. The bundled path can contain a space
/// (`/Volumes/My Disk/OraxDesk.app/...`) and passing it through `sh -c`
/// would both break that path and turn any character in it into something the
/// shell could act on. `argv` has neither problem.
pub fn register_argv(dvv: &std::path::Path) -> Vec<String> {
    vec![
        "mcp".to_string(),
        "add".to_string(),
        "--scope".to_string(),
        "user".to_string(),
        MCP_SERVER_NAME.to_string(),
        // Everything after this separator is the server's own command line,
        // which is why the bundled binary and its flags sit behind it.
        "--".to_string(),
        dvv.display().to_string(),
        "mcp".to_string(),
        "--stdio".to_string(),
    ]
}

/// Every place `claude` might be, in the order they are tried.
///
/// A GUI app on macOS is launched by `launchd` and inherits a PATH of
/// `/usr/bin:/bin:/usr/sbin:/sbin`, not the one a person's shell profile
/// builds. `Command::new("claude")` therefore fails on a machine where Claude
/// Code is installed and works on the developer's, which is the worst kind of
/// bug to be told about. So PATH is tried first, when there is one, and then
/// the locations the published installers actually use.
pub fn claude_candidates(path_var: Option<&str>, home: Option<&str>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |candidate: PathBuf| {
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    };
    let exe = if cfg!(target_os = "windows") {
        "claude.exe"
    } else {
        "claude"
    };
    // `split_paths` and not `split(':')`: the separator is a semicolon on
    // Windows and a colon inside `C:\...` is not one.
    for dir in std::env::split_paths(path_var.unwrap_or_default()) {
        if dir.as_os_str().is_empty() {
            // An empty PATH entry means the current directory, and running
            // whatever `claude` happens to be in it is not something a button
            // should do.
            continue;
        }
        push(dir.join(exe));
    }
    if let Some(home) = home.filter(|home| !home.is_empty()) {
        let home = PathBuf::from(home);
        // The local installer, then the native one, then the runtimes people
        // install the npm package with.
        // Joined with `exe` rather than spelled out, because on Windows the
        // native installer puts `claude.exe` in `.local\bin` and a bare
        // `claude` there is never a file.
        for dir in [
            ".claude/local",
            ".local/bin",
            ".bun/bin",
            ".volta/bin",
            ".npm-global/bin",
            ".yarn/bin",
        ] {
            push(home.join(dir).join(exe));
        }
    }
    // npm's global shim on Windows, which is a batch file.
    if cfg!(target_os = "windows") {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            push(PathBuf::from(appdata).join("npm").join("claude.cmd"));
        }
    }
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        push(PathBuf::from(dir).join(exe));
    }
    out
}

/// Is this a file this process could execute?
fn is_executable(path: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(path) {
            Ok(meta) => meta.is_file() && meta.permissions().mode() & 0o111 != 0,
            Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Register the bundled `dvv` as an MCP server for this user.
///
/// Blocking, and called from `spawn_blocking`: it waits on a child process.
pub fn register_with_claude() -> RegistrationOutcome {
    let Some(dvv) = bundled_dvv() else {
        return RegistrationOutcome::NoBinary;
    };
    let path_var = std::env::var("PATH").ok();
    // A Windows app started from the Start menu has USERPROFILE and no HOME.
    let home = std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var("USERPROFILE").ok());
    let candidates = claude_candidates(path_var.as_deref(), home.as_deref());
    let Some(claude) = candidates.iter().find(|path| is_executable(path)) else {
        return RegistrationOutcome::ClaudeNotFound {
            looked: candidates
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
        };
    };
    let argv = register_argv(&dvv);
    let claude_display = claude.display().to_string();
    tracing::info!(claude = %claude_display, dvv = %dvv.display(), "registering the MCP server");

    let mut command = std::process::Command::new(claude);
    command.args(&argv);
    // Claude Code's npm build is a script with a `#!/usr/bin/env node`
    // shebang, so finding `claude` is not enough: the child has to be able to
    // find its own runtime, and the PATH inherited from launchd cannot. Add
    // the directory `claude` was found in and the two package manager prefixes
    // node is installed under.
    if let Some(path) = augmented_path(path_var.as_deref(), claude.parent()) {
        command.env("PATH", path);
    }
    match run_bounded(command, REGISTER_TIMEOUT) {
        Ok(finished) if finished.timed_out => RegistrationOutcome::TimedOut {
            claude: claude_display,
            seconds: REGISTER_TIMEOUT.as_secs(),
        },
        Ok(finished) if finished.code == Some(0) => RegistrationOutcome::Registered {
            claude: claude_display,
            argv,
        },
        Ok(finished) if already_registered(&finished.stdout, &finished.stderr) => {
            RegistrationOutcome::AlreadyRegistered {
                claude: claude_display,
            }
        }
        Ok(finished) => RegistrationOutcome::Failed {
            claude: claude_display,
            code: finished.code,
            // stderr first, and stdout only when stderr is empty: some
            // versions print the refusal on stdout and a message box with
            // nothing in it explains nothing.
            stderr: if finished.stderr.trim().is_empty() {
                finished.stdout
            } else {
                finished.stderr
            },
        },
        // Spawning failed, which after the executable check above is a
        // permission or an architecture mismatch. Report it as the failure it
        // is rather than as a missing tool.
        Err(e) => RegistrationOutcome::Failed {
            claude: claude_display,
            code: None,
            stderr: e.to_string(),
        },
    }
}

/// Did `claude` refuse because the server is already there?
///
/// Matched on the message because the exit code is the same generic failure
/// for every refusal. Two spellings, since the wording has changed across
/// releases and a false negative here is only a worse message.
fn already_registered(stdout: &str, stderr: &str) -> bool {
    let haystack = format!("{stdout}\n{stderr}").to_lowercase();
    haystack.contains("already exists") || haystack.contains("already configured")
}

/// PATH for the child: what this process has, plus where `claude` was found,
/// plus the usual node prefixes.
fn augmented_path(path_var: Option<&str>, claude_dir: Option<&std::path::Path>) -> Option<String> {
    // Unix only, and the colon below is why. Windows processes inherit the
    // user's PATH already, so there is nothing here to repair.
    if cfg!(target_os = "windows") {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    let mut push = |dir: String| {
        if !dir.is_empty() && !parts.contains(&dir) {
            parts.push(dir);
        }
    };
    if let Some(dir) = claude_dir {
        push(dir.display().to_string());
    }
    for dir in path_var.unwrap_or_default().split(':') {
        push(dir.to_string());
    }
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        push(dir.to_string());
    }
    Some(parts.join(":"))
}

/// What a bounded child process left behind.
struct Finished {
    code: Option<i32>,
    timed_out: bool,
    stdout: String,
    stderr: String,
}

/// Run a child with both pipes drained and a deadline.
///
/// The pipes are read on their own threads rather than after the wait: a child
/// that fills a pipe buffer blocks on the write, the parent never sees it
/// exit, and the deadline turns a chatty command into a timeout. Draining
/// concurrently means the only thing that can trip the deadline is a child
/// that really is stuck.
fn run_bounded(
    mut command: std::process::Command,
    limit: std::time::Duration,
) -> std::io::Result<Finished> {
    use std::io::Read;
    use std::process::Stdio;

    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    // Cap what is kept. The deadline above bounds TIME; without this a
    // chatty (or hostile) child could still grow the heap without bound
    // inside that window. The pipe is drained to EOF past the cap —
    // stopping the read would fill the pipe buffer and block the child,
    // which is the deadlock the reader threads exist to prevent. The same
    // 2 MiB the subprocess helper in `boundary-provision` enforces.
    const KEEP_CAP: usize = 2 * 1024 * 1024;
    let drain = |pipe: Option<&mut dyn Read>| -> String {
        let mut text = String::new();
        let mut truncated = false;
        if let Some(pipe) = pipe {
            let mut buf = [0u8; 8192];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if truncated {
                            continue;
                        }
                        if text.len() + n <= KEEP_CAP {
                            text.push_str(&String::from_utf8_lossy(&buf[..n]));
                        } else {
                            truncated = true;
                            text.push_str("\n[output truncated]");
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        text
    };
    let readers = std::thread::scope(|scope| {
        let out = scope.spawn(|| drain(out.as_mut().map(|p| p as &mut dyn Read)));
        let err = scope.spawn(|| drain(err.as_mut().map(|p| p as &mut dyn Read)));
        let deadline = std::time::Instant::now() + limit;
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        // Killing it closes both pipes, which is what lets the
                        // two reader threads finish and this scope end.
                        let _ = child.kill();
                        let _ = child.wait();
                        timed_out = true;
                        break None;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(_) => break None,
            }
        };
        (
            status.and_then(|status| status.code()),
            timed_out,
            out.join().unwrap_or_default(),
            err.join().unwrap_or_default(),
        )
    });
    Ok(Finished {
        code: readers.0,
        timed_out: readers.1,
        stdout: readers.2,
        stderr: readers.3,
    })
}

/// What one attachment holds on one session.
///
/// The lease itself is NOT here and cannot be: it lives in `agent-lease`,
/// inside the agent's own process, because that is where the plane runs. What
/// is here is what the holder reported, so a pane can render it. Keeping a
/// second opinion about who holds a lease is how the two drift.
#[derive(Debug, Clone)]
pub struct Attachment {
    pub attachment_id: String,
    pub client: String,
    /// The connection row this attachment belongs to.
    ///
    /// The only liveness signal the plane has. There is no heartbeat and no
    /// timeout here, and inventing one would refuse a slow agent's re-attach
    /// or replace a dead one's limb after a delay nobody can see. A row exists
    /// in [`AgentPlane::connections`] for exactly as long as the connection
    /// does, because [`ConnectionGuard`]'s drop removes it however the
    /// connection ends, so membership IS whether the holder is still there.
    /// A second attach for a session whose holder is connected is refused
    /// rather than silently displacing it; a row whose connection is gone is
    /// stale and may be replaced.
    pub connection: u64,
    /// True once a person has taken the wheel. Every further command from this
    /// attachment is refused with `LEASE_REVOKED` (`04 §5.4`), and the session
    /// cannot be entered again by a fresh attach until it ends: the memory of
    /// the decision lives in `revoked_sessions`, not in this row, because the
    /// agent can detach.
    pub revoked: bool,
    pub held: bool,
    pub phase: String,
    pub holder_kind: Option<String>,
    pub holder_label: Option<String>,
    pub human_took_over: bool,
    pub inflight: Vec<String>,
    /// When the holder last said where its lease was, in Unix milliseconds.
    ///
    /// A fact about the report and not about the lease: the lease lives in the
    /// agent's process and this is a cache of what it was told. `None` until
    /// the attachment's first report, which is why a pane can say "attached,
    /// nothing reported yet" rather than inventing a time.
    pub reported_at: Option<u64>,
    /// The content generation this attachment last read PIXELS at, and `None`
    /// while it has read none.
    ///
    /// The other half of the content fence. The counter itself lives on the
    /// session's mirror because repaints are a fact about the machine; how much
    /// of it any one agent has actually looked at is a fact about the
    /// attachment, and this is where that fact belongs. Keeping it here also
    /// makes the reset free: a re-attach builds a new [`Attachment`], so an
    /// agent that detached and came back has observed nothing, which is exactly
    /// true.
    ///
    /// It is set by an observation that returned pixels and by nothing else.
    /// `screen.damage` deliberately does not set it: a list of rectangles says
    /// something moved and never says what it now reads, and an agent that
    /// cleared the fence with a damage call would be typing into a screen it had
    /// still not seen.
    pub observed_content: Option<ContentGeneration>,
}

impl Attachment {
    /// Is an agent DRIVING this machine right now?
    ///
    /// Held, plus a holder that is an agent, and nothing else. Attached and
    /// idle is not driving: a bar that counted every attachment would tell
    /// somebody four machines are being operated when nobody is touching any
    /// of them, which is worse than showing no number at all.
    ///
    /// `revoked` needs no arm here because [`AgentPlane::revoke`] clears
    /// `held` in the same breath, and a revoked attachment cannot report
    /// itself back in (`04 §5.4`, D5).
    ///
    /// This is a claim about the row, not about the connection. Whether the
    /// connection that owns it is still there is [`AgentPlane::counts`]'
    /// question, and it asks it there so a crashed client's row stops being
    /// counted the moment its [`ConnectionGuard`] drops rather than staying
    /// `held` for ever.
    fn driving(&self) -> bool {
        self.held && self.holder_kind.as_deref() == Some("agent")
    }
}

/// The three numbers a status bar reads: how many agents are connected, how
/// many machines they are driving right now, and how many sessions are live
/// in total.
///
/// Only the shell knows all three, which is why they are computed here and not
/// assembled in the webview from three separate streams. One struct serves
/// both surfaces, [`crate::commands::agent::agent_status`] and the `counts`
/// payload on [`AGENT_EVENT`], so the command and the stream cannot disagree
/// about what a number means.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCounts {
    /// Distinct clients connected right now, over any transport this plane
    /// serves. A CLIENT and not an attachment: one agent holding four limbs is
    /// one agent.
    pub agents_connected: usize,
    /// Sessions an agent holds the control lease on right now.
    pub sessions_driven: usize,
    /// Every live session in the registry, agent driven or not, so a person
    /// reads "3 of 11" rather than a bare "3".
    pub sessions_live: usize,
}

impl AgentCounts {
    /// The `agent://event` payload.
    ///
    /// Its OWN `type` rather than three more fields on `plane`. The plane's
    /// own state changes when a person toggles a setting, which is roughly
    /// never; these change on every attach, detach, lease move and connection.
    /// Folding them together would wake every consumer that only wants to know
    /// whether the socket exists, on every lease report.
    pub fn event(&self) -> Value {
        json!({
            "type": "counts",
            "agentsConnected": self.agents_connected,
            "sessionsDriven": self.sessions_driven,
            "sessionsLive": self.sessions_live,
        })
    }
}

/// The listener, while it exists.
struct Running {
    path: PathBuf,
    cancel: tokio_util::sync::CancellationToken,
    /// The live session registry, held so that [`stop`] can put back every
    /// quality preset a mirror moved. Sessions outlive the plane: switching it
    /// off closes the socket and leaves every pane exactly where it was, so a
    /// person whose session was renegotiated is given it back here or nowhere.
    ///
    /// The registry and not the whole [`Ctx`], because `Ctx` holds an
    /// `Arc<AgentPlane>` and putting one here would make the plane point at
    /// itself.
    sessions: Arc<Mutex<HashMap<String, crate::state::SessionEntry>>>,
}

/// The plane's shell side state: the socket if it is on, who is attached, and
/// what they can see.
#[derive(Default)]
pub struct AgentPlane {
    running: Mutex<Option<Running>>,
    /// Keyed by the shell's session id, which is the id every window, every
    /// event and every registry entry already uses.
    attachments: Mutex<HashMap<String, Attachment>>,
    /// Sessions a person has taken the wheel on, kept after the attachment row
    /// goes.
    ///
    /// [`AgentPlane::detach`] is something the AGENT can do, so forgetting a
    /// revocation there would let the party it was aimed at undo it by letting
    /// go and attaching again. `04 §5.4` and D5 make the person's decision
    /// outrank the agent's, so the memory outlives the attachment row and is
    /// cleared only when the SESSION ends ([`AgentPlane::forget`]) or the plane
    /// is switched off.
    revoked_sessions: Mutex<HashSet<String>>,
    next_attachment: AtomicU64,
    /// One row per connected client, keyed by a per connection number, valued
    /// by the name it gave in `hello`.
    ///
    /// A CLIENT and not an attachment. `hello` mints exactly one attachment id
    /// per connection and every attachment, audit line and revocation keys on
    /// that id, so the connection is what "an agent" means on this surface: an
    /// agent holding four limbs is one row here and four in `attachments`.
    ///
    /// Keyed rather than counted because a drop has to be idempotent. [`stop`]
    /// clears the whole table when the plane goes off, and the guards still
    /// open at that moment then remove a row that is already gone instead of
    /// counting past zero.
    connections: Mutex<HashMap<u64, String>>,
    next_connection: AtomicU64,
    /// The registry the live session total is read from, and where a `counts`
    /// event goes. `None` until [`AgentPlane::wire_counts`] installs it, which
    /// is why every announce is a no op in a unit test that has not asked for
    /// one.
    counts_wiring: Mutex<Option<CountsWiring>>,
    /// The last three numbers put on the stream, so the same three are never
    /// put on it twice.
    last_announced: Mutex<Option<AgentCounts>>,
    /// The framebuffer mirrors, one per session that asked to be perceived.
    ///
    /// Public because the shell's own event pump feeds it: see
    /// [`AgentPlane::feed`], which is the seam `00 R22` puts in the plane
    /// rather than behind the webview bridge.
    pub mirrors: mirror::Mirrors,
}

/// What [`AgentPlane::announce`] needs to say anything at all.
///
/// The emitter is a closure and the registry an `Arc`, for the same reason
/// [`Ctx`] takes both that way: nothing under this file names a Tauri type, so
/// every rule in it can be proved without a running application.
struct CountsWiring {
    sessions: Arc<Mutex<HashMap<String, SessionEntry>>>,
    emit: Arc<dyn Fn(Value) + Send + Sync>,
}

/// One connected client, for exactly as long as this lives.
///
/// A guard and not a pair of calls: a connection ends at a dozen points, an
/// orderly close, a read error, a cancelled plane, a panic in a handler, and a
/// count that leaked on any one of them would tell a person two agents are
/// connected to an idle machine, forever, with nothing to press to fix it.
#[derive(Clone)]
pub struct ConnectionGuard {
    /// Shared rather than owned, because every request after `hello` runs on
    /// its own task and carries a copy of the [`Peer`] it was dispatched with.
    /// A connection is one agent, so those copies must not each open a row;
    /// they share this one and the row goes when the LAST copy does. That is
    /// the same liveness rule `Attachment::connection` already relies on: a
    /// client that vanished is counted out when nothing holds it any more.
    inner: Arc<ConnectionGuardInner>,
}

struct ConnectionGuardInner {
    plane: Arc<AgentPlane>,
    id: u64,
}

impl Drop for ConnectionGuardInner {
    fn drop(&mut self) {
        if self.plane.connections.lock().remove(&self.id).is_none() {
            // [`stop`] already cleared the table and announced. Saying it
            // twice would be a second wakeup for no change.
            return;
        }
        self.plane.announce();
    }
}

impl ConnectionGuard {
    /// Which connection row this guard owns.
    ///
    /// Public because the transport records it on every attachment it creates:
    /// see [`Attachment::connection`] for why that number is the plane's only
    /// way to tell a live holder from a dead one.
    pub fn id(&self) -> u64 {
        self.inner.id
    }
}

/// The connection value on an attachment no connection owns.
///
/// Only a hand built [`Attachment`] has one: every attachment the socket
/// records carries the guard that greeted it, and the counter behind
/// [`ConnectionGuard`] starts at zero and never reaches this value. An
/// attachment with it is therefore always stale, which is the right reading
/// for a row nothing is holding.
pub(crate) const NO_CONNECTION: u64 = u64::MAX;

/// Why a revoked session cannot be entered again by attaching.
///
/// The refusal is the one a revoked attachment already gets, because it is the
/// same decision: a person took the machine, and the agent's answer is to
/// report back rather than look for another way in.
fn revoked_reattach(session_id: &str) -> RpcError {
    RpcError {
        code: -32000,
        message: format!(
            "a person took the wheel on {session_id} in OraxDesk, and a revoked attachment is not reinstated by attaching again. Nothing was attached and nothing will be sent: report back to the user instead"
        ),
        tag: Some("LEASE_REVOKED"),
    }
}

/// The four-limb ceiling, as this surface spells it.
fn too_many_limbs(attached: usize) -> RpcError {
    RpcError {
        code: -32000,
        message: format!(
            "this build drives at most {MAX_ATTACHED_LIMBS} limbs at once and {attached} are attached; call limb.detach on one before attaching another. The ceiling is {MAX_ATTACHED_LIMBS} because 08 §2's audit names the single session runtime as the binding constraint (00 R21), and it is refused rather than degraded"
        ),
        tag: Some("RATE_LIMITED"),
    }
}

/// Why a session cannot take a second attachment while the first is live.
///
/// The refusal names the holder's ATTACHMENT id and never its client name: an
/// agent is entitled to know that the limb is spoken for and which attachment
/// to use, and not who the other party is. `RATE_LIMITED` and not
/// `NOT_ATTACHED`, because the loser's connection is fine and its other limbs
/// must survive: a `NOT_ATTACHED` here reads as "this socket is not that
/// attachment" and a client that reconnects on it would trade a refusal for a
/// new identity and every limb it held.
fn session_already_attached(session_id: &str, holder: &str) -> RpcError {
    RpcError {
        code: -32000,
        message: format!(
            "{session_id} already has a live attachment, {holder}, and a second attach does not displace it. Use {holder}, or have it call limb.detach before attaching here. Nothing was attached and nothing was sent"
        ),
        tag: Some("RATE_LIMITED"),
    }
}

/// May this session take one more attachment?
///
/// Pure so the decisions can be tested without a plane, and in this order:
/// a person's revocation outranks everything ([`revoked_reattach`]); a LIVE
/// holder is not displaced by a different attachment; a stale one is, because
/// the connection that owned it is gone and the row would otherwise hold the
/// limb forever. The same attachment arriving again is an update rather than a
/// second claim: it is how an agent re-asks for a mirror, and refusing that
/// would refuse the agent its own limb.
///
/// The ceiling applies to the number of SESSIONS, so re-attaching a session
/// that already has a row is never the fifth limb.
fn admit_attach(
    session_id: &str,
    existing: Option<&Attachment>,
    incoming: &str,
    revoked_session: bool,
    holder_live: bool,
    attached: usize,
) -> Result<(), RpcError> {
    if revoked_session || existing.is_some_and(|held| held.revoked) {
        return Err(revoked_reattach(session_id));
    }
    match existing {
        Some(held) if held.attachment_id != incoming && holder_live => {
            Err(session_already_attached(session_id, &held.attachment_id))
        }
        Some(_) => Ok(()),
        None if attached >= MAX_ATTACHED_LIMBS => Err(too_many_limbs(attached)),
        None => Ok(()),
    }
}

/// May this attachment let go of this session?
///
/// Pure, for the same reason [`admit_attach`] is. `Ok` when the session holds
/// nothing, because a cleanup path has to be safe to call twice, and when it
/// holds exactly this attachment. Nothing else may remove a row: a detach that
/// keyed on the session alone was a peer able to tear down another agent's
/// limb, which is the same decision [`AgentPlane::check_allowed`] refuses one
/// layer up.
fn may_detach(
    session_id: &str,
    existing: Option<&Attachment>,
    incoming: &str,
) -> Result<(), RpcError> {
    match existing {
        Some(held) if held.attachment_id != incoming => Err(RpcError {
            code: -32000,
            message: format!(
                "{session_id} is attached by {} and not by this connection, so this connection cannot detach it. Nothing was detached and the other attachment still holds it",
                held.attachment_id
            ),
            tag: Some("NOT_ATTACHED"),
        }),
        _ => Ok(()),
    }
}

impl AgentPlane {
    /// A fresh attachment id, unique within this process run.
    ///
    /// `att_` prefixed so a log line tells one from a session id at a glance,
    /// which is the same courtesy `LimbId::PREFIX` pays.
    pub fn mint_attachment_id(&self) -> String {
        format!(
            "att_{:x}",
            self.next_attachment.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// Is the socket up?
    pub fn is_running(&self) -> bool {
        self.running.lock().is_some()
    }

    /// The socket's path, while there is one.
    pub fn socket(&self) -> Option<PathBuf> {
        self.running.lock().as_ref().map(|r| r.path.clone())
    }

    /// Is this session attachable right now?
    ///
    /// The same decision [`AgentPlane::attach`] makes, without inserting
    /// anything, so `limb.attach` can refuse a revoked session, a fifth limb,
    /// or a limb another live attachment holds BEFORE it allocates a mirror and
    /// moves the person's quality preset. `attach` repeats the check under the
    /// lock, because a second connection can get there between the two.
    ///
    /// The connections are locked before the attachments, which is the order
    /// [`AgentPlane::counts`] takes them in and the only order anything here
    /// may take them in.
    ///
    /// # Errors
    ///
    /// `LEASE_REVOKED` for a session a person has taken the wheel on,
    /// `RATE_LIMITED` when four limbs are already attached or when a live
    /// attachment already holds this session.
    pub fn check_attach(&self, session_id: &str, attachment_id: &str) -> Result<(), RpcError> {
        let connections = self.connections.lock();
        let attachments = self.attachments.lock();
        let revoked = self.revoked_sessions.lock().contains(session_id);
        let existing = attachments.get(session_id);
        let holder_live = existing.is_some_and(|held| connections.contains_key(&held.connection));
        admit_attach(
            session_id,
            existing,
            attachment_id,
            revoked,
            holder_live,
            attachments.len(),
        )
    }

    /// Record one attachment, or say why this session cannot take one.
    ///
    /// # Errors
    ///
    /// [`check_attach`](AgentPlane::check_attach)'s three refusals, and for the
    /// same reasons. A refusal leaves the table exactly as it was.
    pub fn attach(&self, session_id: &str, attachment: Attachment) -> Result<(), RpcError> {
        {
            let connections = self.connections.lock();
            let mut attachments = self.attachments.lock();
            let revoked = self.revoked_sessions.lock().contains(session_id);
            let existing = attachments.get(session_id);
            let holder_live =
                existing.is_some_and(|held| connections.contains_key(&held.connection));
            admit_attach(
                session_id,
                existing,
                &attachment.attachment_id,
                revoked,
                holder_live,
                attachments.len(),
            )?;
            attachments.insert(session_id.to_string(), attachment);
        }
        // After the lock is back, never while it is held: `announce` takes the
        // session registry.
        self.announce();
        Ok(())
    }

    /// Let go of one session's attachment, if this connection holds it.
    ///
    /// Returns whether a row was removed, so the caller emits a `detached`
    /// event only for a detach that happened.
    ///
    /// The revocation is NOT forgotten here, and the `revoked_sessions` memory
    /// is why: detaching is something the AGENT can do, and a person's "take
    /// the wheel" that the agent could cancel by letting go and attaching again
    /// would not be a revocation at all. Only the session ending clears it (see
    /// [`AgentPlane::forget`]).
    ///
    /// # Errors
    ///
    /// `NOT_ATTACHED` when a DIFFERENT attachment holds the session. Detaching
    /// keyed on the session alone let any peer tear down another agent's limb,
    /// and the person's own shell does not need that power here: taking the
    /// wheel is a revocation ([`AgentPlane::revoke`]), and closing the session
    /// is the registry's job.
    pub fn detach(&self, session_id: &str, attachment_id: &str) -> Result<bool, RpcError> {
        let removed = {
            let mut attachments = self.attachments.lock();
            may_detach(session_id, attachments.get(session_id), attachment_id)?;
            attachments.remove(session_id).is_some()
        };
        if removed {
            self.announce();
        }
        Ok(removed)
    }

    /// Give the plane the registry it counts and the channel it counts onto.
    ///
    /// Installed once at startup, whether or not the plane is switched on,
    /// because the live session total is truthful with the plane off and a
    /// person watching the bar switch the plane off has to see the other two
    /// numbers go to zero as it happens.
    pub fn wire_counts(
        &self,
        sessions: Arc<Mutex<HashMap<String, SessionEntry>>>,
        emit: Arc<dyn Fn(Value) + Send + Sync>,
    ) {
        *self.counts_wiring.lock() = Some(CountsWiring { sessions, emit });
    }

    /// Register one connected client. Drop the guard when the connection ends.
    ///
    /// Called from `hello` rather than from the accept loop: a connection that
    /// has not said hello can do nothing at all (`04 §2.3`), so counting it
    /// would put a port scanner in somebody's status bar.
    pub fn client_connected(self: &Arc<Self>, client: &str) -> ConnectionGuard {
        let id = self.next_connection.fetch_add(1, Ordering::Relaxed);
        self.connections.lock().insert(id, client.to_string());
        self.announce();
        ConnectionGuard {
            inner: Arc::new(ConnectionGuardInner {
                plane: self.clone(),
                id,
            }),
        }
    }

    /// The three numbers, against a session registry the caller has already
    /// locked.
    ///
    /// The caller holds the registry lock, so the order after it is
    /// connections and then attachments, the same order
    /// [`AgentPlane::check_attach`] takes them in and the only order anything
    /// here may take them in.
    ///
    /// **Cheap, because it is read on every attach, detach and lease change.**
    /// Two of the three are a lock and a `len` over maps that hold one row per
    /// connection and one per attached limb, a handful at most. The third is a
    /// pass over the session registry, and it stays cheap because `is_live` is
    /// two atomic loads: no session's own `facts` mutex is taken, so counting
    /// never contends with a session's event pump. A maintained tally would
    /// need a hook where a session is REGISTERED and the plane is not on that
    /// path: it is told when a session ends ([`AgentPlane::forget`]) and never
    /// when one starts, so a tally would drift the first time somebody opened
    /// a machine and there would be nothing to correct it.
    ///
    /// A driven limb needs BOTH a report that it is driving and a live
    /// connection row. The row is the only liveness signal the plane has (see
    /// [`Attachment::connection`]), so a client that crashed after reporting
    /// `held` stops being counted as soon as its [`ConnectionGuard`] drops:
    /// [`ConnectionGuard::drop`] cannot rewrite the attachment itself, because
    /// a Drop that did would be a second writer racing [`AgentPlane::report`].
    pub fn counts(&self, sessions: &HashMap<String, SessionEntry>) -> AgentCounts {
        let connections = self.connections.lock();
        let attachments = self.attachments.lock();
        AgentCounts {
            agents_connected: connections.len(),
            sessions_driven: attachments
                .values()
                .filter(|attachment| {
                    attachment.driving() && connections.contains_key(&attachment.connection)
                })
                .count(),
            sessions_live: sessions.values().filter(|entry| entry.is_live()).count(),
        }
    }

    /// Emit the counts, once, because something changed.
    ///
    /// **On change and never on a timer.** A bar that repaints once a second
    /// when nothing happened is a wakeup on a machine that should be idle, and
    /// `00 R40` says an ordinary install is unchanged by this feature existing.
    ///
    /// It is also silent when the three numbers have not moved. An attach that
    /// leaves every count where it was is a real event and the pane hears
    /// about it on the `attached` payload; repeating three unchanged numbers
    /// after it would be exactly the pointless repaint above, one step slower.
    ///
    /// Callers must hold NO lock. This takes the session registry and then the
    /// attachments, and `parking_lot`'s mutex is not reentrant.
    fn announce(&self) {
        let wiring = self
            .counts_wiring
            .lock()
            .as_ref()
            .map(|wiring| (wiring.sessions.clone(), wiring.emit.clone()));
        let Some((sessions, emit)) = wiring else {
            return;
        };
        // Held across the read and the emit, so two connections ending at the
        // same moment cannot put their payloads on the stream in the wrong
        // order and leave the bar showing the older pair of numbers.
        let mut last = self.last_announced.lock();
        let counts = {
            let sessions = sessions.lock();
            self.counts(&sessions)
        };
        if *last == Some(counts) {
            return;
        }
        *last = Some(counts);
        emit(counts.event());
    }

    /// Which sessions an agent holds, as session id to attachment id.
    pub fn attached_ids(&self) -> HashMap<String, String> {
        self.attachments
            .lock()
            .iter()
            .map(|(session, held)| (session.clone(), held.attachment_id.clone()))
            .collect()
    }

    /// Record that this attachment has just looked at this session's screen.
    ///
    /// Called from the one place an observation hands back pixels,
    /// [`crate::agent::server::screen_read`]. Nothing else may call it, and the
    /// reason is the incident: an attachment whose "I have looked" flag can be
    /// set by a call that returned no pixels has a fence that clears itself.
    ///
    /// A no op when the asking connection is not the one holding the session.
    /// It cannot have been served pixels either, so there is nothing to record,
    /// and recording it against somebody else's attachment would clear THEIR
    /// fence with an observation they never saw.
    pub fn note_observed(&self, session_id: &str, attachment_id: &str, at: ContentGeneration) {
        let mut attachments = self.attachments.lock();
        let Some(held) = attachments.get_mut(session_id) else {
            return;
        };
        if held.attachment_id != attachment_id {
            return;
        }
        held.observed_content = Some(at);
    }

    /// The content generation this attachment last read pixels at.
    ///
    /// `None` when it has never read any, which the fence treats as the refusal
    /// it is rather than as a missing value to default.
    pub fn observed_content(
        &self,
        session_id: &str,
        attachment_id: &str,
    ) -> Option<ContentGeneration> {
        let attachments = self.attachments.lock();
        let held = attachments.get(session_id)?;
        if held.attachment_id != attachment_id {
            return None;
        }
        held.observed_content
    }

    /// May this attachment still act on this session?
    ///
    /// # Errors
    ///
    /// An [`RpcError`] tagged `NOT_ATTACHED` or `LEASE_REVOKED`. The tag is
    /// what an agent branches on, because `04 §4.4`'s stand down trailer says
    /// the model has to get one decision right and only one: a person took the
    /// machine, so stop, rather than retry.
    pub fn check_allowed(&self, session_id: &str, attachment_id: &str) -> Result<(), RpcError> {
        let attachments = self.attachments.lock();
        let held = attachments.get(session_id).ok_or_else(|| RpcError {
            code: -32000,
            message: format!(
                "this attachment is not attached to {session_id}; call limb.attach first"
            ),
            tag: Some("NOT_ATTACHED"),
        })?;
        if held.attachment_id != attachment_id {
            return Err(RpcError {
                code: -32000,
                message: format!(
                    "{session_id} is attached by {} and not by this connection",
                    held.attachment_id
                ),
                tag: Some("NOT_ATTACHED"),
            });
        }
        if held.revoked {
            return Err(RpcError {
                code: -32000,
                message: format!(
                    "a person took the wheel on {session_id} in OraxDesk. Nothing was sent. Do not act on this machine and do not try to acquire control: report back to the user instead"
                ),
                tag: Some("LEASE_REVOKED"),
            });
        }
        Ok(())
    }

    /// A person took the wheel (`04 §5.4`, D5).
    ///
    /// A revocation, not a request. The attachment is refused from this
    /// instant, before any grace window, because BrowserGlass's own demo
    /// measures two seconds for a polite handover and two seconds of a button
    /// labelled stop doing nothing is the failure.
    ///
    /// The session itself is untouched: a revoked agent that had a build
    /// running should not take the build with it.
    pub fn revoke(&self, session_id: &str) -> Option<Value> {
        let event = {
            let mut attachments = self.attachments.lock();
            let held = attachments.get_mut(session_id)?;
            held.revoked = true;
            held.held = false;
            held.phase = "revoked".to_string();
            held.holder_kind = Some("human".to_string());
            held.human_took_over = true;
            held.inflight.clear();
            // Remembered past the attachment row. See the field's own comment:
            // the agent can detach, and a detach that forgot this would be an
            // undo of the person's decision.
            self.revoked_sessions.lock().insert(session_id.to_string());
            lease_event(session_id, held)
        };
        // The machine just stopped being agent driven, and the agent is still
        // connected. Announced after the lock is back, never while it is held.
        self.announce();
        Some(event)
    }

    /// Record what a holder reported, and produce the event a pane renders.
    ///
    /// `None` when nothing is attached to that session, which is a client
    /// talking about a limb it let go of rather than an error worth failing a
    /// control call over.
    ///
    /// **The report is a hint, not a claim about who holds the limb.** Two of
    /// its fields are decided here and not read from the body: the holder kind
    /// and whether a person took over. A non-revoked attachment can only be
    /// held by the agent that owns it, and [`AgentPlane::revoke`] is the one
    /// path a person reaches this row through. Letting a report say
    /// `holderKind: "human"` would let the agent hide its own badge, and
    /// letting it say `humanTookOver: true` would let it claim a takeover that
    /// never happened. `phase` and `inflight` are genuinely the holder's to
    /// report, so they stay as given.
    #[allow(clippy::too_many_arguments)] // one report, one row, not an API
    pub fn report(
        &self,
        session_id: &str,
        attachment_id: &str,
        held: bool,
        phase: String,
        holder_label: Option<String>,
        inflight: Vec<String>,
    ) -> Option<Value> {
        let event = {
            let mut attachments = self.attachments.lock();
            let entry = attachments.get_mut(session_id)?;
            if entry.attachment_id != attachment_id {
                return None;
            }
            // A revoked attachment cannot report itself back into the wheel.
            // The person's decision outranks the agent's opinion of it, which
            // is D5 one layer down from `agent-lease`.
            if entry.revoked {
                return None;
            }
            entry.held = held;
            entry.phase = phase;
            entry.holder_kind = held.then(|| "agent".to_string());
            entry.holder_label = holder_label;
            entry.human_took_over = false;
            entry.inflight = inflight;
            entry.reported_at = Some(now().0);
            lease_event(session_id, entry)
        };
        // A lease moving is the commonest reason the driven count changes, and
        // it is the one the bar exists to show.
        self.announce();
        Some(event)
    }

    /// Every attachment, for a pane that has just mounted.
    ///
    /// Tauri events are fire and forget: anything emitted before a window's
    /// `listen()` registration completes is dropped. The same reasoning that
    /// put `pending_credential_request` on the command surface puts this one
    /// there, and for the same failure: a pane that subscribed a moment late
    /// would show no agent badge for a machine an agent is driving.
    pub fn snapshot(&self) -> Vec<Value> {
        self.attachments
            .lock()
            .iter()
            .map(|(session, held)| lease_event(session, held))
            .collect()
    }

    /// Forget a session that has ended, so its attachment does not outlive it.
    ///
    /// The mirror goes with it, and no quality preset is restored: the session
    /// is over, so there is no wire to put one on and nobody left to see it.
    pub fn forget(&self, session_id: &str) {
        self.attachments.lock().remove(session_id);
        // The session is over, so the person's revocation of it has nothing
        // left to protect. A reopened machine is a new session and a new
        // decision.
        self.revoked_sessions.lock().remove(session_id);
        self.mirrors.forget(session_id);
        // The live total just fell, and the driven one may have with it. This
        // is the only session lifecycle edge the plane is told about: a
        // session being OPENED reaches nothing here, so a bar seeds from
        // `agent_status` when `sessions://event` says one started.
        self.announce();
    }

    /// **The seam.** One coalesced `SessionEvent::FramebufferUpdate`, on its
    /// way to the mirror.
    ///
    /// `00 R22` puts the mirror in the plane rather than behind the webview
    /// bridge: in tabbed mode every session shares one bridge and it is not a
    /// fair queue, so eight limbs' frames through it is a starvation bug with
    /// our name on it. The plane is therefore the SECOND consumer of a stream
    /// the webview already consumes, and this is where the shell's event pump
    /// hands it over, beside the binary frame it already sends to the window.
    ///
    /// A session nobody asked to perceive is not in the map and pays a hash
    /// lookup and nothing else, which is the whole of `03 §9 A5`.
    ///
    /// Called from `commands::session::forward_events` for every
    /// `SessionEvent::FramebufferUpdate`, before the frame goes to the
    /// webview. This is also where the content fence is fed, so it is the
    /// place to start when an agent is refused with SCREEN_CHANGED.
    pub fn feed(&self, session_id: &str, rects: &[vnc_core::DecodedRect]) {
        self.mirrors.feed(session_id, rects, now());
    }

    pub fn tracks_frames(&self, session_id: &str) -> bool {
        self.mirrors.is_tracking(session_id)
    }

    /// The remote desktop resized. Bumps the geometry generation a read is
    /// fenced against (`00 R10`) and resizes the mirror under it.
    ///
    /// Called from the `DesktopResize` arm of
    /// `commands::session::forward_events`.
    pub fn note_resize(&self, session_id: &str, width: u16, height: u16) {
        self.mirrors.resize(session_id, width, height);
    }
}

/// Unix milliseconds, for the one place the plane's shell half needs a clock.
///
/// `agent-perception` reads none: every rule in it, including the idle
/// timeout, is a pure function of the time it was handed, which is what makes
/// it testable without a runtime. Owning the clock is the runtime's job and
/// this is the runtime.
pub fn now() -> limb_core::observation::Timestamp {
    limb_core::observation::Timestamp(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or_default(),
    )
}

fn lease_event(session_id: &str, attachment: &Attachment) -> Value {
    json!({
        "type": "lease",
        "sessionId": session_id,
        "attachmentId": attachment.attachment_id,
        "client": attachment.client,
        "held": attachment.held,
        "phase": attachment.phase,
        "holderKind": attachment.holder_kind,
        "holderLabel": attachment.holder_label,
        "humanTookOver": attachment.human_took_over,
        "revoked": attachment.revoked,
        "inflight": attachment.inflight,
        "reportedAt": attachment.reported_at,
    })
}

/// How many failed accepts in a row before the plane stops claiming to listen.
///
/// A listening socket fails `accept` for reasons that resolve themselves:
/// `EMFILE` and `ENFILE` clear when another handle closes, `ECONNABORTED`
/// when the peer that vanished is reaped, `EINTR` because a signal arrived.
/// Ending the loop on the first of those left the socket file and
/// `is_running()` both saying the plane was up while nothing accepted, which
/// is the one state an agent cannot diagnose and a person cannot see. A
/// listener that is genuinely broken fails for ever instead, so the retries
/// are bounded and the loop then STOPS the plane rather than spinning behind
/// a socket nobody can use.
#[cfg(any(unix, windows))]
const ACCEPT_RETRIES: u32 = 8;

/// How long to wait before the next accept after `failed` consecutive
/// failures.
///
/// 25ms doubling to 800ms: a client knocking during an `EMFILE` burst waits a
/// moment, and a persistent failure costs about one log line a second rather
/// than a spin.
#[cfg(any(unix, windows))]
async fn accept_backoff(failed: u32) {
    let millis = 25u64.saturating_mul(1u64 << failed.min(5));
    tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
}

/// Bind the socket and start accepting, or say why not.
///
/// Binding happens synchronously, before this returns, so a caller that has
/// been told the plane is on can look at the filesystem and find it there.
/// The accept loop is the only thing that is spawned.
///
/// # Errors
///
/// An [`std::io::Error`] when the directory cannot be made, the socket cannot
/// be bound, or its mode cannot be set. A plane that could not be secured is
/// not started: `04 §2.1` says mode 0600 and this is where that is true.
#[cfg(unix)]
pub fn start(plane: &Arc<AgentPlane>, ctx: Arc<Ctx>, path: PathBuf) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mut running = plane.running.lock();
    if running.is_some() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // A socket left behind by a process that died holds the address without
    // answering, so a bind over it fails and the plane would never come back
    // up. Connecting to it first is what tells a corpse from a live listener,
    // and a live one means another instance of this application owns the
    // plane, which is reported rather than stolen.
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(&path).is_ok() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                format!(
                    "another OraxDesk is already serving the agent plane on {}",
                    path.display()
                ),
            ));
        }
        std::fs::remove_file(&path)?;
    }
    let listener = std::os::unix::net::UnixListener::bind(&path)?;
    // Mode 0600 in a directory the user owns, which with peer identity is the
    // whole of `04 §2.6`'s first gate.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    // INSIDE the runtime, explicitly. `from_std` registers the socket with the
    // reactor and PANICS when there is no reactor in context, and the caller
    // that matters is the Tauri `setup` hook, which runs on the main thread
    // outside it. A panic there is not a failed feature: `setup` cannot unwind,
    // so it aborts, and the application dies before its first window with the
    // setting still stored as on, which means it dies again on every launch
    // after that.
    //
    // The guard rather than `block_on`, because `apply` is also called from a
    // command handler when the setting is written, and that already runs on a
    // runtime thread where `block_on` would panic in its own right. Entering a
    // context is safe from either, and nothing here awaits.
    let listener = {
        let handle = tauri::async_runtime::handle();
        let _guard = handle.inner().enter();
        tokio::net::UnixListener::from_std(listener)?
    };

    let cancel = tokio_util::sync::CancellationToken::new();
    *running = Some(Running {
        path: path.clone(),
        cancel: cancel.clone(),
        sessions: ctx.sessions.clone(),
    });
    drop(running);

    tracing::info!(socket = %path.display(), "agent plane listening (dvvp.v1)");
    tauri::async_runtime::spawn(reaper(plane.clone(), cancel.clone()));
    tauri::async_runtime::spawn(accept_loop(plane.clone(), listener, ctx, cancel));
    Ok(())
}

/// How often the idle sweep runs.
///
/// A quarter of the default idle timeout, so a mirror is freed within about
/// fifteen seconds of earning it. The sweep itself is a lock and a subtraction
/// per mirrored session, and there are at most a handful.
const REAP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

/// Free mirrors nothing has read for the idle timeout (`00 R5`).
///
/// The clock lives here rather than in `agent-perception`, which starts none:
/// every rule in that crate, the idle timeout included, is a pure function of
/// the time it was handed, which is what makes it testable without a runtime.
/// Owning the clock is the runtime's job and this is the runtime.
///
/// It is tied to the socket's cancellation token, so a plane that is switched
/// off stops sweeping along with everything else it owns.
async fn reaper(plane: Arc<AgentPlane>, cancel: tokio_util::sync::CancellationToken) {
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(REAP_INTERVAL) => {
                let freed = plane.mirrors.reap(now());
                if freed > 0 {
                    tracing::debug!(
                        freed,
                        held = plane.mirrors.bytes_in_use(),
                        "freed idle framebuffer mirrors"
                    );
                }
            }
        }
    }
}

/// Create the named pipe and start accepting, or say why not.
///
/// `04 §2.1`'s Windows transport: a pipe named for the user, with an ACL
/// granting that user and nobody else and remote clients refused, which is
/// the pipe's reading of a socket at mode 0600 in a directory the user owns.
/// The first instance is created here, synchronously, so a caller told the
/// plane is on finds the pipe listed, and creating it as the FIRST instance is
/// what makes a second copy of the application report the plane as taken
/// rather than share its clients.
///
/// # Errors
///
/// An [`std::io::Error`] when the pipe cannot be created, including when
/// another OraxDesk already serves it.
#[cfg(windows)]
pub fn start(plane: &Arc<AgentPlane>, ctx: Arc<Ctx>, path: PathBuf) -> std::io::Result<()> {
    let mut running = plane.running.lock();
    if running.is_some() {
        return Ok(());
    }
    let name = path.to_string_lossy().into_owned();
    // Inside the runtime for the same reason the unix listener is: creating
    // an instance registers it with the reactor, and `setup` runs outside it.
    let first = {
        let handle = tauri::async_runtime::handle();
        let _guard = handle.inner().enter();
        local_pipe::create(&name, true)
    }
    .map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                format!("another OraxDesk is already serving the agent plane on {name}"),
            )
        } else {
            e
        }
    })?;

    let cancel = tokio_util::sync::CancellationToken::new();
    *running = Some(Running {
        path: path.clone(),
        cancel: cancel.clone(),
        sessions: ctx.sessions.clone(),
    });
    drop(running);

    tracing::info!(pipe = %name, "agent plane listening (dvvp.v1)");
    tauri::async_runtime::spawn(reaper(plane.clone(), cancel.clone()));
    tauri::async_runtime::spawn(accept_pipe(plane.clone(), first, name, ctx, cancel));
    Ok(())
}

/// Serve one pipe instance at a time, making the next as each is taken.
///
/// A pipe instance is one connection, so there is no accept: the listener
/// waits for a client on the instance it has, hands that instance to
/// [`serve`] and creates a fresh one for the next client before waiting again.
#[cfg(windows)]
async fn accept_pipe(
    plane: Arc<AgentPlane>,
    mut listening: tokio::net::windows::named_pipe::NamedPipeServer,
    name: String,
    ctx: Arc<Ctx>,
    cancel: tokio_util::sync::CancellationToken,
) {
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return,
            connected = listening.connect() => {
                if let Err(e) = connected {
                    // A client that arrived and left before it was served is
                    // ordinary, and the instance is still listening.
                    tracing::debug!("an agent left the pipe before it was served: {e}");
                    continue;
                }
                // The instance that was taken cannot accept again, so the
                // next one has to exist before this loop can wait. A failure
                // here used to end the loop for good while `is_running()` and
                // the pipe both said the plane was up; see [`ACCEPT_RETRIES`].
                let Some(next) = next_pipe(&plane, &name, &cancel).await else {
                    return;
                };
                let stream = std::mem::replace(&mut listening, next);
                tracing::info!("agent attached over dvvp.v1");
                let ctx = ctx.clone();
                let cancel = cancel.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = serve(stream, ctx, cancel).await {
                        tracing::debug!("agent connection ended: {e}");
                    }
                });
            }
        }
    }
}

/// Create the pipe instance for the next client, riding out a transient
/// failure.
///
/// Only a failure of `create` reaches here. The instance just taken has
/// already connected, so retrying `connect` on it is not an option: the next
/// instance has to be made first. `None` means the plane stopped listening -
/// cancelled, or the same failure [`ACCEPT_RETRIES`] times in a row - and in
/// the latter case [`stop`] is what makes `is_running()` and the pipe agree
/// with what actually happened.
#[cfg(windows)]
async fn next_pipe(
    plane: &Arc<AgentPlane>,
    name: &str,
    cancel: &tokio_util::sync::CancellationToken,
) -> Option<tokio::net::windows::named_pipe::NamedPipeServer> {
    let mut failed = 0u32;
    loop {
        match local_pipe::create(name, false) {
            Ok(next) => return Some(next),
            Err(e) => {
                failed = failed.saturating_add(1);
                if failed > ACCEPT_RETRIES {
                    tracing::warn!(
                        "the agent pipe stopped accepting after {failed} failures in a row: {e}"
                    );
                    stop(plane);
                    return None;
                }
                tracing::debug!("could not create the next agent pipe instance, retrying: {e}");
                tokio::select! {
                    _ = cancel.cancelled() => return None,
                    _ = accept_backoff(failed) => {}
                }
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
pub fn start(_plane: &Arc<AgentPlane>, _ctx: Arc<Ctx>, path: PathBuf) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!(
            "the agent plane has no local transport on this platform, so nothing is bound at {}",
            path.display()
        ),
    ))
}

/// Close the socket and unlink it.
///
/// Unlinking matters as much as closing: `dvv doctor` reports the plane by
/// looking for the file, so a path left behind would tell every agent the
/// plane is up when it is not.
pub fn stop(plane: &Arc<AgentPlane>) {
    let Some(running) = plane.running.lock().take() else {
        return;
    };
    running.cancel.cancel();
    // A pipe has no file to unlink: it goes when its last instance closes,
    // which cancelling the accept loop and the connections does.
    #[cfg(not(windows))]
    if let Err(e) = std::fs::remove_file(&running.path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(socket = %running.path.display(), "could not unlink the agent socket: {e}");
        }
    }
    plane.attachments.lock().clear();
    // A person switching the plane off is a person decision, and the plane
    // coming back on is a fresh start: the sessions it reattaches are the ones
    // it is allowed to ask for after that, not the revoked rows of the run
    // before.
    plane.revoked_sessions.lock().clear();
    // The socket is gone, so every client on it is gone with it. Cleared here
    // rather than left to each [`ConnectionGuard`] because those drop when the
    // cancelled connection tasks next wake, and a bar that said "1 agent" for
    // a scheduler tick after a person switched the plane off would be read as
    // the switch not having worked.
    plane.connections.lock().clear();
    // Every person whose session was renegotiated for a mirror gets their
    // quality preset back, because the session does not end when the plane
    // does. `AGENT_BRIEF` D2: the interactive product must not be left
    // degraded by a feature somebody switched off.
    for (session_id, preset) in plane.mirrors.detach_all() {
        let handle = running
            .sessions
            .lock()
            .get(&session_id)
            .filter(|entry| entry.is_live())
            .map(|entry| entry.handle.clone());
        let Some(handle) = handle else { continue };
        let _ = handle.try_send(vnc_core::ClientCommand::SetQuality(preset));
        let _ = handle.try_send(vnc_core::ClientCommand::Refresh);
        tracing::info!(
            session = %session_id,
            preset = wire::quality_name(preset),
            "the agent plane stopped: putting the session's quality preset back"
        );
    }
    // After the preset restoring loop, because that loop takes the session
    // registry lock and `announce` takes it too.
    plane.announce();
    tracing::info!(socket = %running.path.display(), "agent plane stopped");
}

#[cfg(unix)]
async fn accept_loop(
    plane: Arc<AgentPlane>,
    listener: tokio::net::UnixListener,
    ctx: Arc<Ctx>,
    cancel: tokio_util::sync::CancellationToken,
) {
    // Consecutive failures, reset by a successful accept. See
    // [`ACCEPT_RETRIES`] for why a failure is not the end of the loop.
    let mut failed = 0u32;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    failed = 0;
                    // `04 §2.6`: peer identity answers "is this the same
                    // human" and nothing more, on a single user desktop. It is
                    // recorded because the audit trail `10` owns needs to name
                    // who attached, and it is not an authorization decision.
                    match stream.peer_cred() {
                        Ok(cred) => tracing::info!(uid = cred.uid(), "agent attached over dvvp.v1"),
                        Err(e) => tracing::warn!("could not read the peer's credentials: {e}"),
                    }
                    let ctx = ctx.clone();
                    let cancel = cancel.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(e) = serve(stream, ctx, cancel).await {
                            tracing::debug!("agent connection ended: {e}");
                        }
                    });
                }
                Err(e) => {
                    failed = failed.saturating_add(1);
                    if failed > ACCEPT_RETRIES {
                        // Stopping is what keeps `is_running()` and the
                        // socket file honest: the listener has failed for
                        // long enough that it is not a transient burst, so
                        // the plane is not listening and must say so.
                        tracing::warn!(
                            "the agent socket stopped accepting after {failed} failures in a row: {e}"
                        );
                        stop(&plane);
                        return;
                    }
                    tracing::debug!("an accept on the agent socket failed, retrying: {e}");
                    accept_backoff(failed).await;
                }
            },
        }
    }
}

/// How many requests one connection may have running at once.
///
/// A bounded number of tasks rather than one per frame: a client that polls
/// `limb.status` every millisecond would otherwise build thousands of tasks
/// while one `exec` sat in front of them, and the ceiling is high enough that
/// no honest client, which has a handful of calls in flight, ever meets it.
const MAX_IN_FLIGHT: usize = 32;

/// One connection, until it closes.
///
/// Three pieces, and the split is the whole of what makes a long `exec` not
/// block everything else on the socket:
///
/// * the READER loop below, which is the only thing calling [`wire::read_message`];
/// * one WRITER task, which is the only thing touching the write half, so two
///   replies can never interleave bytes even though their handlers raced;
/// * one spawned task per request after `hello`, because a handler that waits
///   for a driver's answer must not stop the next frame from being read.
///
/// Before `hello` the loop stays inline and ordered. `hello` is the only
/// handler that mutates the [`Peer`], and `04 §2.3` makes the refusal that
/// precedes it part of the greeting: a client that skipped it is told so, in
/// the order it asked.
async fn serve<S>(
    stream: S,
    ctx: Arc<Ctx>,
    cancel: tokio_util::sync::CancellationToken,
) -> std::io::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
{
    use tokio::io::AsyncWriteExt;

    let (mut reader, writer) = tokio::io::split(stream);
    // Room for a burst of replies without making every handler wait on the
    // previous one; the writer drains this in order.
    let (frames, mut outbox) = tokio::sync::mpsc::channel::<Vec<u8>>(MAX_IN_FLIGHT);
    let writer_cancel = cancel.clone();
    let writer_task = tauri::async_runtime::spawn(async move {
        let mut writer = writer;
        loop {
            let frame = tokio::select! {
                _ = writer_cancel.cancelled() => return,
                frame = outbox.recv() => frame,
            };
            let Some(frame) = frame else {
                return;
            };
            if let Err(e) = writer.write_all(&frame).await {
                tracing::debug!("an agent connection stopped writing: {e}");
                return;
            }
            if let Err(e) = writer.flush().await {
                tracing::debug!("an agent connection stopped flushing: {e}");
                return;
            }
        }
    });
    let limit = Arc::new(tokio::sync::Semaphore::new(MAX_IN_FLIGHT));
    let mut peer = Peer::default();
    loop {
        let message = tokio::select! {
            _ = cancel.cancelled() => break,
            message = wire::read_message(&mut reader) => message?,
        };
        let Some((msg_type, payload)) = message else {
            break;
        };
        // An unknown `msg_type` is IGNORED, which is the rule `FRAME_FORMAT.md`
        // already states and what lets a newer client and an older plane ship
        // in separate commits.
        if msg_type != wire::MSG_JSONRPC {
            continue;
        }
        // A frame that is not JSON has no method to route on, so it is answered
        // here, in order, whether or not the connection has greeted.
        let request = match parse_request(&payload) {
            Ok(request) => request,
            Err(response) => {
                let encoded = serde_json::to_vec(&response).unwrap_or_default();
                if frames
                    .send(wire::encode(wire::MSG_JSONRPC, &encoded))
                    .await
                    .is_err()
                {
                    break;
                }
                continue;
            }
        };
        // `hello` after the greeting is still inline: it is the only handler
        // that writes the `Peer`, and a second one is still one agent (see
        // `server::hello`). Everything else has already fixed what it may do.
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if peer.attachment_id.is_some() && method != "hello" {
            // Correlation is the CLIENT's id and nothing else: it is echoed
            // and never trusted for authority. A notification gets `null`,
            // which is what an id-less JSON-RPC error looks like anyway.
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            // Acquired BEFORE the spawn, so a poll loop applies backpressure to
            // the reader rather than growing an unbounded pile of tasks.
            let permit = match limit.clone().acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => break,
            };
            let ctx = ctx.clone();
            let mut peer = peer.clone();
            let frames = frames.clone();
            tauri::async_runtime::spawn(async move {
                let _permit = permit;
                // The handler runs on a second task so its panic is a
                // `JoinError` this task can answer, rather than a call that
                // never gets a reply and strands the client for ever.
                let answer = tauri::async_runtime::spawn(async move {
                    handle_message(&ctx, &mut peer, request).await
                })
                .await;
                let response = match answer {
                    Ok(response) => response,
                    Err(e) => {
                        tracing::warn!("an agent request handler panicked: {e}");
                        Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {
                                "code": -32603,
                                "message": "that handler panicked; nothing was decided",
                            },
                        }))
                    }
                };
                if let Some(response) = response {
                    let encoded = serde_json::to_vec(&response).unwrap_or_default();
                    let _ = frames.send(wire::encode(wire::MSG_JSONRPC, &encoded)).await;
                }
            });
            continue;
        }
        let Some(response) = handle_message(&ctx, &mut peer, request).await else {
            continue;
        };
        let encoded = serde_json::to_vec(&response).unwrap_or_default();
        if frames
            .send(wire::encode(wire::MSG_JSONRPC, &encoded))
            .await
            .is_err()
        {
            break;
        }
    }
    // Drop the reader's own sender and let the writer put out whatever the
    // in-flight handlers already produced. They hold their own clones, so it
    // closes when the last of them is done, and the connection row goes with
    // the last [`Peer`] clone.
    drop(frames);
    let _ = writer_task.await;
    Ok(())
}

/// A frame as a request, or the `-32700` answer a malformed one is owed.
fn parse_request(payload: &[u8]) -> Result<Value, Value> {
    serde_json::from_slice(payload).map_err(|e| {
        json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": { "code": -32700, "message": format!("that was not JSON: {e}") },
        })
    })
}

/// One JSON-RPC message in, at most one out.
///
/// `None` for a notification, which by JSON-RPC's own rule is a message with
/// no `id` and gets no reply. Kept separate from [`serve`] so the framing and
/// the semantics can be read one at a time.
async fn handle_message(ctx: &Arc<Ctx>, peer: &mut Peer, request: Value) -> Option<Value> {
    let id = request.get("id").cloned();
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
    let answer = server::dispatch(ctx, peer, &method, &params).await;
    let id = id?;
    Some(match answer {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error.to_json() }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU8;

    /// One live session, plus the receiver that keeps it looking alive:
    /// `SessionEntry::is_live` reads the command channel, so a dropped
    /// receiver is a session that has ended.
    fn live_session(
        id: &str,
    ) -> (
        SessionEntry,
        tokio::sync::mpsc::Receiver<vnc_core::ClientCommand>,
    ) {
        use std::sync::atomic::AtomicI32;
        use std::time::Instant;
        use vnc_core::{ProtocolKind, SessionHandle, SessionState};

        let (commands, receiver) = tokio::sync::mpsc::channel(4);
        let entry = SessionEntry {
            handle: SessionHandle {
                id: id.into(),
                kind: ProtocolKind::Vnc,
                commands,
                cancel: Default::default(),
            },
            window_label: format!("session-{id}"),
            profile_id: None,
            dedup_key: None,
            address: "10.0.0.5".into(),
            port: 5900,
            started_at: Instant::now(),
            thumbnails: Default::default(),
            last_pointer_mask: Arc::new(AtomicI32::new(-1)),
            facts: Default::default(),
            view: None,
        };
        entry.facts.lock().state = SessionState::Connected;
        (entry, receiver)
    }

    /// A file operation reaching a build with no sidecar behind it.
    ///
    /// Every test in this file is about the listener, the switch and the
    /// counts, and none of them touches a file. The refusal is real rather
    /// than a panic so that a test which grew a file call by accident would
    /// read a sentence instead of losing the socket task.
    ///
    /// Unix only, because every test that uses it is unix only: the plane's
    /// socket is a unix socket, so the tests that exercise it do not exist
    /// on Windows, and without this the helper is dead code there.
    #[cfg(unix)]
    fn no_sidecar() -> server::Filer {
        Arc::new(|_session, _ask, tell| {
            let _ = tell.send(Err(server::FileRefusal::unavailable(
                "this fixture has no SFTP sidecar behind it",
            )));
        })
    }

    /// A registered session with an address of its own, so two of them are two
    /// machines at slot 0 rather than one machine at two slots.
    fn live_session_at(
        id: &str,
        address: &str,
    ) -> (
        SessionEntry,
        tokio::sync::mpsc::Receiver<vnc_core::ClientCommand>,
    ) {
        let (mut entry, receiver) = live_session(id);
        entry.address = address.into();
        (entry, receiver)
    }

    /// Host access already answered for these machines, which is the state
    /// most of these tests are about: the wire, not the per-machine gate. A
    /// test that is about the gate writes the map itself, in `server.rs`.
    fn host_access_allowing(addresses: &[&str]) -> Arc<Mutex<HostAccess>> {
        let mut access = HostAccess::default();
        for address in addresses {
            access.set(address, Verdict::Allowed);
        }
        Arc::new(Mutex::new(access))
    }

    /// One frame, as `serve` reads it.
    async fn write_frame<W>(writer: &mut W, message: Value)
    where
        W: tokio::io::AsyncWrite + Unpin,
    {
        use tokio::io::AsyncWriteExt;

        let body = serde_json::to_vec(&message).expect("a request encodes");
        let mut framed = vec![wire::MSG_JSONRPC, 0, 0, 0];
        framed.extend_from_slice(&(body.len() as u32).to_le_bytes());
        framed.extend_from_slice(&body);
        writer.write_all(&framed).await.expect("the plane is there");
        writer.flush().await.expect("flushed");
    }

    /// One frame, as `serve` writes it.
    async fn read_frame<R>(reader: &mut R) -> Value
    where
        R: tokio::io::AsyncRead + Unpin,
    {
        use tokio::io::AsyncReadExt;

        let mut header = [0u8; 8];
        reader.read_exact(&mut header).await.expect("a reply");
        assert_eq!(header[0], wire::MSG_JSONRPC, "this build sends one lane");
        let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let mut payload = vec![0u8; len];
        reader
            .read_exact(&mut payload)
            .await
            .expect("a whole reply");
        serde_json::from_slice(&payload).expect("a reply is JSON")
    }

    /// A long `exec` must not hold the socket against every other call.
    ///
    /// `limb.exec` waits for a driver's answer, which can be minutes. Before
    /// the reader loop and the per-request handlers were split, that wait also
    /// stopped the next frame from being READ, so a `limb.status` for another,
    /// untouched limb sat behind the install. Here the two go on the wire back
    /// to back with nothing read between them, and the status has to come back
    /// while the exec is still outstanding.
    ///
    /// Each reply is also checked against the id of its own request, which is
    /// the only correlation the wire has.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_exec_does_not_hold_the_socket_for_another_limbs_status() {
        use remote_core::events::SessionEvent;
        use remote_core::intent::{
            CommandExit, CommandRun, ExitTier, IntentName, IntentServed, ServedAnswer, Truncation,
        };
        use serde_json::json;
        use std::time::Duration;

        let dir = tempfile::tempdir().expect("a temporary directory");
        let store =
            Arc::new(vnc_store::Store::open(Some(dir.path().to_path_buf())).expect("a store"));
        let (first, mut keep_s1) = live_session_at("s1", "10.0.0.5");
        let (second, keep_s2) = live_session_at("s2", "10.0.0.6");
        let mut sessions = HashMap::new();
        sessions.insert("s1".to_string(), first);
        sessions.insert("s2".to_string(), second);
        let ctx = Arc::new(Ctx {
            sessions: Arc::new(Mutex::new(sessions)),
            store,
            plane: Arc::new(AgentPlane::default()),
            emit: Arc::new(|_| {}),
            files: Arc::new(|_session, _ask, tell| {
                let _ = tell.send(Err(server::FileRefusal::unavailable(
                    "this fixture has no SFTP sidecar behind it",
                )));
            }),
            // These tests are about the listener and the wire, not about the
            // consent gate, so exec is allowed the way it was before the gate
            // existed. The gate has its own tests in `server.rs`.
            exec_consent: Arc::new(AtomicU8::new(ExecConsent::Allowed.as_u8())),
            ask: Arc::new(|| {}),
            host_access: host_access_allowing(&["10.0.0.5", "10.0.0.6"]),
            ask_host: Arc::new(|_| {}),
            ask_exec: Arc::new(|_| {}),
            exec_approvals: Arc::new(crate::agent::server::ExecApprovals::default()),
        });

        let (client, server) = tokio::io::duplex(64 * 1024);
        let cancel = tokio_util::sync::CancellationToken::new();
        let serving = tauri::async_runtime::spawn(serve(server, ctx, cancel.clone()));
        let (mut reader, mut writer) = tokio::io::split(client);

        write_frame(
            &mut writer,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "hello",
                "params": {
                    "protocol": PROTOCOL,
                    "client": { "name": "the concurrency test" },
                    "capabilities": ["view", "open", "exec"],
                },
            }),
        )
        .await;
        assert_eq!(read_frame(&mut reader).await["id"], json!(1));

        for (id, address) in [(2, "10.0.0.5"), (3, "10.0.0.6")] {
            write_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0", "id": id, "method": "limb.attach",
                    "params": { "address": address, "protocol": "vnc", "slot": 0 },
                }),
            )
            .await;
            let reply = read_frame(&mut reader).await;
            assert_eq!(reply["id"], json!(id));
            assert!(
                reply.get("result").is_some(),
                "the attach was refused: {reply}"
            );
        }

        // Back to back, with no read between: the exec first, so an inline
        // loop would answer the exec before it ever looked at the status.
        write_frame(
            &mut writer,
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "limb.exec",
                "params": {
                    "sessionId": "s1",
                    "command": "apt-get install -y a-very-long-build",
                    "timeoutMs": 60_000,
                },
            }),
        )
        .await;
        write_frame(
            &mut writer,
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "limb.status",
                "params": { "sessionId": "s2" },
            }),
        )
        .await;

        // The first frame out must be the STATUS, while the exec is still
        // outstanding. Its id is what proves it is that request's answer.
        let first_out = tokio::time::timeout(Duration::from_millis(500), read_frame(&mut reader))
            .await
            .expect("a status answered inside 500 ms while an exec was outstanding");
        assert_eq!(
            first_out["id"],
            json!(5),
            "the status reply came back on its own id, not the exec's"
        );
        assert!(
            first_out.get("result").is_some(),
            "the status was refused: {first_out}"
        );

        // The exec's intent reached s1's own wire and is still waiting for a
        // driver. Answer it the way `forward_events` does.
        let intent = tokio::time::timeout(Duration::from_secs(1), keep_s1.recv())
            .await
            .expect("the exec reached the session")
            .expect("the session is still live");
        let vnc_core::ClientCommand::Agent(intent) = intent else {
            panic!("an exec travels as ClientCommand::Agent and nothing else");
        };
        let served = SessionEvent::AgentServed(IntentServed {
            id: intent.id,
            name: IntentName::Exec,
            answer: ServedAnswer::Ran(CommandRun {
                status: CommandExit {
                    code: Some(0),
                    signal: None,
                    source: ExitTier::Exec,
                    unanswered: None,
                },
                stdout: bytes::Bytes::from_static(b"installed\n"),
                stderr: bytes::Bytes::new(),
                dropped: Truncation::default(),
                duration: Duration::from_millis(7),
            }),
        });
        // Held so the second session stays live for the length of the test.
        let _keep_s2 = keep_s2;
        assert!(
            server::note_agent_event("s1", &served),
            "the exec was still waiting, so the answer found it"
        );

        let exec_out = tokio::time::timeout(Duration::from_secs(1), read_frame(&mut reader))
            .await
            .expect("the exec answered once its driver did");
        assert_eq!(
            exec_out["id"],
            json!(4),
            "the exec reply came back on its own id"
        );
        assert_eq!(exec_out["result"]["served"], json!(true));
        assert_eq!(exec_out["result"]["sessionId"], json!("s1"));

        cancel.cancel();
        let _ = serving.await;
    }

    /// The connection row is one per connection, and it goes when the LAST
    /// clone does.
    ///
    /// Every request after `hello` runs on its own task carrying a [`Peer`]
    /// clone. If each clone were its own guard, a busy agent would show as
    /// several agents; if the row went with the first clone, a person's bar
    /// would say nobody is connected while four calls are in flight.
    #[test]
    fn a_connection_row_lives_until_the_last_peer_clone_goes() {
        let plane = Arc::new(AgentPlane::default());
        let guard = plane.client_connected("dvv");
        let clone = guard.clone();
        let id = guard.id();
        drop(guard);
        assert!(
            plane.connections.lock().contains_key(&id),
            "a clone still holds the connection open"
        );
        drop(clone);
        assert!(
            !plane.connections.lock().contains_key(&id),
            "the row goes with the last clone"
        );
        assert_eq!(plane.next_connection.load(Ordering::Relaxed), 1);
    }

    /// A registry of live sessions. The receivers come back with it and have
    /// to be held for the length of the test.
    #[allow(clippy::type_complexity)] // a map and the receivers that keep it alive
    fn registry(
        ids: &[&str],
    ) -> (
        Arc<Mutex<HashMap<String, SessionEntry>>>,
        Vec<tokio::sync::mpsc::Receiver<vnc_core::ClientCommand>>,
    ) {
        let mut sessions = HashMap::new();
        let mut alive = Vec::new();
        for id in ids {
            let (entry, receiver) = live_session(id);
            sessions.insert((*id).to_string(), entry);
            alive.push(receiver);
        }
        (Arc::new(Mutex::new(sessions)), alive)
    }

    /// What one agent's attachment looks like, driving or merely watching.
    ///
    /// [`NO_CONNECTION`] on purpose: these rows belong to no connection, so
    /// they are stale by the plane's own rule and a later attach may replace
    /// them. The arbitration tests that need a LIVE holder build one from a
    /// real [`ConnectionGuard`] instead.
    fn attachment_of(attachment_id: &str, driving: bool) -> Attachment {
        Attachment {
            attachment_id: attachment_id.into(),
            client: "dvv".into(),
            connection: NO_CONNECTION,
            revoked: false,
            held: driving,
            phase: if driving { "held" } else { "free" }.into(),
            holder_kind: driving.then(|| "agent".to_string()),
            holder_label: None,
            human_took_over: false,
            inflight: Vec::new(),
            reported_at: None,
            observed_content: None,
        }
    }

    /// The same row, owned by a live connection.
    ///
    /// [`attachment_of`] builds a stale row on purpose ([`NO_CONNECTION`]);
    /// anything asserting on the driven count needs a row whose connection is
    /// actually in the table, because that is now half of what "driving" means.
    fn attachment_on(connection: u64, attachment_id: &str, driving: bool) -> Attachment {
        Attachment {
            connection,
            ..attachment_of(attachment_id, driving)
        }
    }

    /// Wire a plane to a sink, the way `commands::agent::install` wires it to
    /// a window.
    fn wire_to_sink(
        plane: &AgentPlane,
        sessions: &Arc<Mutex<HashMap<String, SessionEntry>>>,
    ) -> Arc<Mutex<Vec<Value>>> {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        plane.wire_counts(
            sessions.clone(),
            Arc::new(move |value| sink.lock().push(value)),
        );
        events
    }

    fn counts_of(
        plane: &AgentPlane,
        sessions: &Mutex<HashMap<String, SessionEntry>>,
    ) -> AgentCounts {
        let sessions = sessions.lock();
        plane.counts(&sessions)
    }

    /// One agent holding four limbs is ONE agent.
    ///
    /// The number a person reads is how many things are talking to their
    /// machine, and an agent that attached four windows has not become four
    /// agents by doing so.
    #[test]
    fn one_agent_holding_several_limbs_is_one_agent() {
        let (sessions, _alive) = registry(&["s1", "s2", "s3", "s4"]);
        let plane = Arc::new(AgentPlane::default());
        let _connected = plane.client_connected("dvv");
        for session in ["s1", "s2", "s3", "s4"] {
            plane
                .attach(session, attachment_on(_connected.id(), "att_0", true))
                .expect("inside the four-limb ceiling");
        }

        let counts = counts_of(&plane, &sessions);
        assert_eq!(counts.agents_connected, 1, "four limbs, one client");
        assert_eq!(counts.sessions_driven, 4);
        assert_eq!(counts.sessions_live, 4);

        // A SECOND connection is a second agent, and it stops being one the
        // moment its connection ends however it ends.
        {
            let _second = plane.client_connected("claude");
            assert_eq!(counts_of(&plane, &sessions).agents_connected, 2);
        }
        assert_eq!(counts_of(&plane, &sessions).agents_connected, 1);
    }

    /// Attached and idle is NOT driving.
    ///
    /// Conflating the two would tell somebody four machines are being operated
    /// when nobody is touching any of them, which is the failure this number
    /// exists to avoid.
    #[test]
    fn an_attached_but_idle_agent_is_not_driving_anything() {
        let (sessions, _alive) = registry(&["s1", "s2"]);
        let plane = Arc::new(AgentPlane::default());
        let _connected = plane.client_connected("dvv");
        plane
            .attach("s1", attachment_on(_connected.id(), "att_0", false))
            .expect("a free session takes an attachment");
        plane
            .attach("s2", attachment_on(_connected.id(), "att_0", false))
            .expect("a second free session takes one too");

        let counts = counts_of(&plane, &sessions);
        assert_eq!(counts.agents_connected, 1);
        assert_eq!(counts.sessions_driven, 0, "watching is not driving");
        assert_eq!(counts.sessions_live, 2);

        // A report that it now holds the wheel turns the badge on for this
        // live row. What the report SAYS about the holder is not trusted:
        // `AgentPlane::report` decides that itself, and a report cannot claim
        // a person took over.
        let reported = plane
            .report(
                "s1",
                "att_0",
                true,
                "held".into(),
                Some("dvv".into()),
                Vec::new(),
            )
            .expect("the row is attached and not revoked");
        assert_eq!(reported["holderKind"], "agent");
        assert_eq!(reported["humanTookOver"], false);
        assert_eq!(counts_of(&plane, &sessions).sessions_driven, 1);
    }

    /// A crashed client stops driving at once, though its row stays behind.
    ///
    /// `held` is the last thing the agent said, and a client that died never
    /// gets to say `held:false`. Counting the attachment alone kept it on the
    /// bar for ever; the connection row is the one liveness signal the plane
    /// has, so it is half of what "driving" means.
    #[test]
    fn a_crashed_connection_stops_driving_its_limb() {
        let (sessions, _alive) = registry(&["s1"]);
        let plane = Arc::new(AgentPlane::default());
        let connected = plane.client_connected("dvv");
        plane
            .attach("s1", attachment_on(connected.id(), "att_0", false))
            .expect("the first attachment");
        plane.report("s1", "att_0", true, "held".into(), None, Vec::new());
        assert_eq!(counts_of(&plane, &sessions).sessions_driven, 1);

        drop(connected);
        assert_eq!(
            counts_of(&plane, &sessions).sessions_driven,
            0,
            "a connection that ended cannot be driving anything"
        );
        // The row itself is left for `admit_attach` to replace, which is why
        // no `Drop` writes to the attachment table.
        assert_eq!(plane.snapshot().len(), 1);
    }

    /// A person takes the wheel: the driven count falls and the connected
    /// count does not.
    ///
    /// The agent is still there and still attached (`04 §5.4` revokes the
    /// lease and leaves the session alone), so a bar that dropped it from
    /// "agents connected" would be telling a person the thing had gone away.
    #[test]
    fn a_lease_moving_to_a_human_drops_the_driven_count_only() {
        let (sessions, _alive) = registry(&["s1"]);
        let plane = Arc::new(AgentPlane::default());
        let _connected = plane.client_connected("dvv");
        plane
            .attach("s1", attachment_on(_connected.id(), "att_0", true))
            .expect("the first attachment");
        assert_eq!(counts_of(&plane, &sessions).sessions_driven, 1);

        plane.revoke("s1").expect("something was attached");
        let counts = counts_of(&plane, &sessions);
        assert_eq!(counts.sessions_driven, 0, "a person has the machine now");
        assert_eq!(counts.agents_connected, 1, "the agent is still connected");
        assert_eq!(counts.sessions_live, 1, "and the session is still live");
    }

    /// With the plane off: two zeroes and one truthful number.
    ///
    /// The live session total is not a fact about the agent plane, so it stays
    /// right when the plane is off, which is what lets one bar serve an
    /// install that never switches this feature on.
    #[test]
    fn with_the_plane_off_the_agent_numbers_are_zero_and_the_session_total_is_not() {
        let (sessions, _alive) = registry(&["s1", "s2", "s3"]);
        let plane = Arc::new(AgentPlane::default());
        assert!(!plane.is_running());

        let counts = counts_of(&plane, &sessions);
        assert_eq!(counts.agents_connected, 0);
        assert_eq!(counts.sessions_driven, 0);
        assert_eq!(counts.sessions_live, 3, "sessions outlive the plane");

        // An agent could not have connected, but say it had: the numbers are
        // still a fact about what is attached and connected right now, not
        // about the setting.
        let _connected = plane.client_connected("dvv");
        plane
            .attach("s1", attachment_on(_connected.id(), "att_0", true))
            .expect("the first attachment");
        assert_eq!(
            counts_of(&plane, &sessions),
            AgentCounts {
                agents_connected: 1,
                sessions_driven: 1,
                sessions_live: 3
            }
        );
    }

    /// Switching a running plane off zeroes the two agent numbers at once, and
    /// leaves the third alone.
    ///
    /// At once, and not when the cancelled connection tasks next wake: a bar
    /// that still said "1 agent" a scheduler tick after a person switched the
    /// plane off would be read as the switch not having worked. The session
    /// total does not move, because sessions outlive the plane (`AGENT_BRIEF`
    /// D2).
    #[cfg(unix)]
    #[tokio::test]
    async fn switching_the_plane_off_zeroes_the_agent_numbers_and_leaves_the_sessions() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let store =
            Arc::new(vnc_store::Store::open(Some(dir.path().to_path_buf())).expect("a store"));
        let (sessions, _alive) = registry(&["s1", "s2", "s3"]);
        let plane = Arc::new(AgentPlane::default());
        let events = wire_to_sink(&plane, &sessions);
        let ctx = Arc::new(Ctx {
            sessions: sessions.clone(),
            store,
            plane: plane.clone(),
            emit: Arc::new(|_| {}),
            files: no_sidecar(),
            exec_consent: Arc::new(AtomicU8::new(ExecConsent::Allowed.as_u8())),
            ask: Arc::new(|| {}),
            host_access: host_access_allowing(&[]),
            ask_host: Arc::new(|_| {}),
            ask_exec: Arc::new(|_| {}),
            exec_approvals: Arc::new(crate::agent::server::ExecApprovals::default()),
        });
        start(&plane, ctx, dir.path().join("agent.sock")).expect("the plane starts");

        let _connected = plane.client_connected("dvv");
        plane
            .attach("s1", attachment_on(_connected.id(), "att_0", true))
            .expect("the first attachment");
        assert_eq!(
            counts_of(&plane, &sessions),
            AgentCounts {
                agents_connected: 1,
                sessions_driven: 1,
                sessions_live: 3
            }
        );

        stop(&plane);
        let off = json!({
            "type": "counts",
            "agentsConnected": 0,
            "sessionsDriven": 0,
            "sessionsLive": 3,
        });
        assert_eq!(events.lock().last().cloned().expect("a counts event"), off);
        assert_eq!(counts_of(&plane, &sessions).event(), off);
    }

    /// The event and the command carry the same three numbers, and the event
    /// is emitted on CHANGE.
    ///
    /// `agent_status` answers with `plane.counts(...)` and the stream carries
    /// `plane.counts(...).event()`, so this holds the one to the other at
    /// every edge that moves a number.
    #[test]
    fn the_counts_event_matches_the_command_and_fires_once_per_change() {
        let (sessions, mut alive) = registry(&["s1", "s2"]);
        let plane = Arc::new(AgentPlane::default());
        let events = wire_to_sink(&plane, &sessions);

        let mut expected = Vec::new();
        let connected = plane.client_connected("dvv");
        expected.push(json!({ "type": "counts", "agentsConnected": 1, "sessionsDriven": 0, "sessionsLive": 2 }));
        // Attaching moves no number: the agent was already connected and it is
        // not driving anything yet. The pane hears about the attach on the
        // `attached` payload, and nothing repaints here.
        plane
            .attach("s1", attachment_on(connected.id(), "att_0", false))
            .expect("an attach within the ceiling");
        plane.report(
            "s1",
            "att_0",
            true,
            "held".into(),
            None,
            vec!["type".into()],
        );
        expected.push(json!({ "type": "counts", "agentsConnected": 1, "sessionsDriven": 1, "sessionsLive": 2 }));
        // A session ends. `forget` is called after the registry entry is gone,
        // which is the order `commands::session` ends a session in.
        sessions.lock().remove("s2");
        alive.pop();
        plane.forget("s2");
        expected.push(json!({ "type": "counts", "agentsConnected": 1, "sessionsDriven": 1, "sessionsLive": 1 }));
        // The connection ends. A limb an agent opened but no longer has a
        // connection for is not driving it: the row's `held` is the last thing
        // the client said, and a crashed client never gets to say `held:false`.
        // The connection row is the liveness signal, so both numbers fall
        // together and the pane's badge goes with them.
        drop(connected);
        expected.push(json!({ "type": "counts", "agentsConnected": 0, "sessionsDriven": 0, "sessionsLive": 1 }));

        assert_eq!(
            *events.lock(),
            expected,
            "one event per change, and no others"
        );
        // …and the last one is what `agent_status` would answer right now.
        assert_eq!(
            events.lock().last().cloned().unwrap(),
            counts_of(&plane, &sessions).event()
        );
    }

    /// Only the two words this build writes are a decision, and an unknown
    /// word is never a yes.
    ///
    /// `exec` hands an agent a shell on somebody's machine, so the failure
    /// direction is the whole test: a missing row, an empty value and a typo
    /// all have to land on `Unasked` (refused, prompt due) rather than on
    /// `Allowed`.
    #[test]
    fn exec_consent_reads_only_allowed_and_denied_and_defaults_to_unasked() {
        assert_eq!(ExecConsent::parse(None), ExecConsent::Unasked);
        assert_eq!(ExecConsent::parse(Some("")), ExecConsent::Unasked);
        assert_eq!(ExecConsent::parse(Some("allowed")), ExecConsent::Allowed);
        assert_eq!(
            ExecConsent::parse(Some(" ALLOWED ")),
            ExecConsent::Allowed,
            "the write trims and lowercases, so the read has to agree"
        );
        assert_eq!(ExecConsent::parse(Some("denied")), ExecConsent::Denied);
        assert_eq!(
            ExecConsent::parse(Some("ask")),
            ExecConsent::AskEveryCommand,
            "the third answer is a permission too, one command at a time"
        );
        for unknown in ["true", "yes", "on", "1", "allow", "deny", "unasked"] {
            assert_eq!(
                ExecConsent::parse(Some(unknown)),
                ExecConsent::Unasked,
                "{unknown} must never be read as permission"
            );
        }
        assert_eq!(ExecConsent::from_u8(3), ExecConsent::AskEveryCommand);
        assert_eq!(ExecConsent::from_u8(9), ExecConsent::Unasked);
    }

    #[test]
    fn host_access_reads_only_allowed_and_denied_and_normalises_the_address() {
        let access = HostAccess::parse(Some(
            r#"{"nas.local.": "allowed", "10.0.0.5": " ALLOWED ", "nope": "yes", "bad": 7}"#,
        ));
        assert_eq!(
            access.verdict("NAS.LOCAL"),
            Some(Verdict::Allowed),
            "a trailing dot and case are one machine, and the word is trimmed"
        );
        assert_eq!(access.verdict("10.0.0.5"), Some(Verdict::Allowed));
        assert_eq!(
            access.verdict("nope"),
            None,
            "an unknown word is dropped, which leaves the machine unasked"
        );
        assert_eq!(
            access.verdict("bad"),
            None,
            "a non-string is dropped, not read as a yes"
        );
        // Two spellings of one machine are one answer, never two rows.
        assert_eq!(
            HostAccess::parse(Some(r#"{"nas.local": "allowed", "NAS.LOCAL.": "denied"}"#))
                .entries()
                .len(),
            1
        );
    }

    #[test]
    fn host_access_fails_closed_on_a_blob_it_cannot_read() {
        for raw in [None, Some(""), Some("not json"), Some("[]"), Some("42")] {
            assert_eq!(
                HostAccess::parse(raw),
                HostAccess::default(),
                "{raw:?} must leave every machine unasked, never allowed"
            );
        }
    }

    #[test]
    fn host_access_round_trips_its_store_copy() {
        let mut access = HostAccess::default();
        access.set(" Studio.Local. ", Verdict::Denied);
        assert_eq!(
            access.verdict("studio.local"),
            Some(Verdict::Denied),
            "a denial is an answer, just not a permission"
        );
        assert_eq!(access.to_json(), r#"{"studio.local":"denied"}"#);
        assert_eq!(HostAccess::parse(Some(&access.to_json())), access);
    }

    #[test]
    fn only_an_explicit_off_switches_the_plane_off() {
        assert!(plane_enabled(None), "the default is on");
        assert!(plane_enabled(Some("")));
        for on in ["true", "1", "yes", "on", " on "] {
            assert!(plane_enabled(Some(on)), "{on}");
        }
        for off in ["false", "0", "no", "off", " OFF "] {
            assert!(!plane_enabled(Some(off)), "{off}");
        }
    }

    /// The path `dvv doctor` prints. If this test fails, one of the two moved
    /// and a person is being told to look somewhere the socket is not.
    #[test]
    fn the_socket_path_is_the_one_dvv_publishes() {
        let path = socket_path();
        assert!(
            path.to_string_lossy().ends_with("agent.sock")
                || path.to_string_lossy().contains("pipe"),
            "{}",
            path.display()
        );
        #[cfg(target_os = "macos")]
        assert!(
            path.to_string_lossy()
                .contains("Library/Application Support/OraxDesk"),
            "not the bundle identifier directory: dvv publishes the product name path ({})",
            path.display()
        );
    }

    /// An attachment id is minted once per connection and never reused, so an
    /// audit line names one attachment and one only.
    #[test]
    fn attachment_ids_are_unique_within_a_run() {
        let plane = AgentPlane::default();
        let first = plane.mint_attachment_id();
        let second = plane.mint_attachment_id();
        assert_ne!(first, second);
        assert!(first.starts_with("att_"));
    }

    /// A revoked attachment cannot report itself back into the wheel: the
    /// person's decision outranks the agent's opinion of it (D5).
    #[test]
    fn a_revoked_attachment_cannot_report_itself_back_in() {
        let plane = AgentPlane::default();
        plane
            .attach(
                "s1",
                Attachment {
                    attachment_id: "att_0".into(),
                    client: "test".into(),
                    connection: NO_CONNECTION,
                    revoked: false,
                    held: true,
                    phase: "held".into(),
                    holder_kind: Some("agent".into()),
                    holder_label: None,
                    human_took_over: false,
                    inflight: vec!["type".into()],
                    reported_at: None,
                    observed_content: None,
                },
            )
            .expect("the first attachment");
        let revoked = plane.revoke("s1").expect("something was attached");
        assert_eq!(revoked["humanTookOver"], true);
        assert_eq!(revoked["holderKind"], "human");
        assert_eq!(revoked["held"], false);

        assert!(
            plane
                .report("s1", "att_0", true, "held".into(), None, Vec::new(),)
                .is_none(),
            "a revocation is not a request"
        );
        let snapshot = plane.snapshot();
        assert_eq!(snapshot[0]["revoked"], true);
    }

    /// A re-attach is not a way around the person's decision.
    ///
    /// `server::limb_attach` used to build a fresh `Attachment` with
    /// `revoked: false` on every call, so an agent that received
    /// `LEASE_REVOKED` only had to attach again. The person took the wheel;
    /// the agent gets the same refusal it already had.
    #[test]
    fn a_revoked_session_is_not_reinstated_by_attaching_again() {
        let plane = AgentPlane::default();
        plane
            .attach("s1", attachment_of("att_0", true))
            .expect("the first attachment");
        plane.revoke("s1").expect("something was attached");

        let refused = plane
            .attach("s1", attachment_of("att_1", true))
            .expect_err("a person is driving this machine");
        assert_eq!(refused.tag, Some("LEASE_REVOKED"));
        assert_eq!(
            plane.snapshot()[0]["attachmentId"],
            "att_0",
            "the refused attach must not replace who holds the (revoked) row"
        );
        assert_eq!(plane.snapshot()[0]["revoked"], true);
    }

    /// Detaching is the agent's own action, so it cannot be the undo.
    ///
    /// Without this, the fix above would only move the bypass one call away:
    /// `limb.detach` removes the attachment row, and the next `limb.attach`
    /// would find nothing revoked.
    #[test]
    fn a_revocation_survives_a_detach_until_the_session_ends() {
        let plane = AgentPlane::default();
        plane
            .attach("s1", attachment_of("att_0", true))
            .expect("the first attachment");
        plane.revoke("s1").expect("something was attached");
        plane
            .detach("s1", "att_0")
            .expect("the holder may let go of its own attachment");

        let refused = plane
            .attach("s1", attachment_of("att_0", true))
            .expect_err("detaching does not take the wheel back from the person");
        assert_eq!(refused.tag, Some("LEASE_REVOKED"));

        // The session ending is the one edge that clears it: a reopened machine
        // is a new session and a new decision.
        plane.forget("s1");
        plane
            .attach("s1", attachment_of("att_1", true))
            .expect("a new session may take an agent");
    }

    /// Four limbs is the ceiling, the same number `agent-plane` enforces, and
    /// the refusal says which number it is.
    #[test]
    fn the_fifth_attached_limb_is_refused_by_name() {
        let plane = AgentPlane::default();
        for session in ["s1", "s2", "s3", "s4"] {
            plane
                .attach(session, attachment_of("att_0", false))
                .expect("inside the ceiling");
        }

        let refused = plane
            .attach("s5", attachment_of("att_0", false))
            .expect_err("four is the ceiling");
        assert_eq!(refused.tag, Some("RATE_LIMITED"));
        assert!(
            refused.message.contains(&MAX_ATTACHED_LIMBS.to_string()),
            "the refusal has to name the ceiling: {}",
            refused.message
        );
        assert_eq!(plane.snapshot().len(), 4);

        // Re-attaching a session already held is not a fifth limb: the ceiling
        // is a number of sessions, not a number of calls.
        plane
            .attach("s1", attachment_of("att_1", false))
            .expect("the same session is still the same one limb");
    }

    /// A live attachment is not displaced by a second one.
    ///
    /// The failure this guards: `attach` inserted over the row unconditionally,
    /// so a second agent silently took a limb from the first, the loser's next
    /// call was refused with `NOT_ATTACHED`, and nothing told either side that
    /// arbitration had happened. The rule now is the honest one: a LIVE holder
    /// keeps its limb, and only a row whose connection is gone may be replaced.
    #[test]
    fn a_live_attachment_is_not_displaced_by_a_second_one() {
        let plane = Arc::new(AgentPlane::default());
        let first = plane.client_connected("dvv");
        let mut held = attachment_of("att_0", true);
        held.connection = first.id();
        plane.attach("s1", held).expect("the first attachment");

        let second = plane.client_connected("claude");
        let mut challenger = attachment_of("att_1", false);
        challenger.connection = second.id();
        let refused = plane
            .attach("s1", challenger)
            .expect_err("a live attachment is not displaced");
        assert_eq!(refused.tag, Some("RATE_LIMITED"));
        assert!(
            refused.message.contains("att_0"),
            "the refusal names the holder: {}",
            refused.message
        );
        assert!(
            !refused.message.contains("claude"),
            "an attachment id is all the loser is told, and never the other party's identity: {}",
            refused.message
        );
        assert_eq!(
            plane.snapshot()[0]["attachmentId"],
            "att_0",
            "the first holder still has the limb"
        );

        // The same attachment asking again is its own limb, not a challenge.
        let mut again = attachment_of("att_0", true);
        again.connection = first.id();
        plane
            .attach("s1", again)
            .expect("a holder may re-attach to what it already holds");

        // The holder's connection ending is what makes the row stale, and a
        // stale row may be replaced: the alternative is a limb nobody can ever
        // attach to, which is the same bug with the sign flipped.
        drop(first);
        let mut taker = attachment_of("att_1", false);
        taker.connection = second.id();
        plane
            .attach("s1", taker)
            .expect("the holder's connection is gone, so the row is stale");
        assert_eq!(plane.snapshot()[0]["attachmentId"], "att_1");
    }

    /// Only the attachment that holds a session may detach it.
    ///
    /// Detach used to key on the session id alone, so any peer holding any
    /// attachment could tear down another agent's limb. The person's own shell
    /// does not need that power: taking the wheel is `revoke`, which is a
    /// different decision and a different event.
    #[test]
    fn only_the_holder_can_detach_a_session() {
        let plane = AgentPlane::default();
        plane
            .attach("s1", attachment_of("att_0", true))
            .expect("the first attachment");

        let refused = plane
            .detach("s1", "att_1")
            .expect_err("a peer cannot tear down another agent's limb");
        assert_eq!(refused.tag, Some("NOT_ATTACHED"));
        assert!(
            refused.message.contains("att_0"),
            "the refusal names who holds it: {}",
            refused.message
        );
        assert_eq!(plane.snapshot().len(), 1, "nothing was removed");

        assert!(
            plane
                .detach("s1", "att_0")
                .expect("the holder may let go of its own limb"),
            "the row was there and is gone"
        );
        assert!(plane.snapshot().is_empty());

        // A cleanup path has to be safe to call twice.
        assert!(
            !plane
                .detach("s1", "att_0")
                .expect("nothing to detach is an ordinary success"),
            "there was nothing left to remove"
        );
    }

    /// The whole of "off", and the whole of "on", over a real socket.
    ///
    /// `AGENT_BRIEF` D2 and `00 R40` want an ordinary install unchanged by
    /// this feature existing, and "unchanged" is a claim about the
    /// filesystem, so it is checked against the filesystem. The same test
    /// then drives one full round trip through the accept loop, the framing
    /// and the dispatcher, because a socket that exists and answers nothing
    /// would pass the first half.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_socket_exists_only_while_the_plane_is_on_and_answers_while_it_is() {
        use serde_json::json;
        use std::collections::HashMap;
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::AtomicI32;
        use std::time::Instant;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use vnc_core::{ClientCommand, ProtocolKind, SessionHandle, SessionState};

        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("agent.sock");
        let store =
            Arc::new(vnc_store::Store::open(Some(dir.path().to_path_buf())).expect("a store"));
        let (commands_tx, mut commands) = tokio::sync::mpsc::channel(16);
        let entry = crate::state::SessionEntry {
            handle: SessionHandle {
                id: "s1".into(),
                kind: ProtocolKind::Vnc,
                commands: commands_tx,
                cancel: Default::default(),
            },
            window_label: "session-s1".into(),
            profile_id: None,
            dedup_key: None,
            address: "10.0.0.5".into(),
            port: 5900,
            started_at: Instant::now(),
            thumbnails: Default::default(),
            last_pointer_mask: Arc::new(AtomicI32::new(-1)),
            facts: Default::default(),
            view: None,
        };
        entry.facts.lock().state = SessionState::Connected;
        let mut sessions = HashMap::new();
        sessions.insert("s1".to_string(), entry);

        let plane = Arc::new(AgentPlane::default());
        let ctx = Arc::new(Ctx {
            sessions: Arc::new(Mutex::new(sessions)),
            store,
            plane: plane.clone(),
            emit: Arc::new(|_| {}),
            files: no_sidecar(),
            exec_consent: Arc::new(AtomicU8::new(ExecConsent::Allowed.as_u8())),
            ask: Arc::new(|| {}),
            // This fixture is about the socket and the switch, not about the
            // per-machine gate, and it attaches to 10.0.0.5: a person who has
            // already allowed that machine is the state the rest of the test
            // assumes. The gate has its own tests in `server.rs`, and this file
            // has its own for the map.
            host_access: host_access_allowing(&["10.0.0.5"]),
            ask_host: Arc::new(|_| {}),
            ask_exec: Arc::new(|_| {}),
            exec_approvals: Arc::new(crate::agent::server::ExecApprovals::default()),
        });

        // Off. Nothing exists, and that is the default every install gets.
        assert!(
            !path.exists(),
            "a plane that was never started opens no file"
        );
        assert!(!plane.is_running());

        start(&plane, ctx, path.clone()).expect("the plane starts");
        assert!(path.exists(), "the socket is bound before start() returns");
        assert!(plane.is_running());
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600,
            "04 §2.1: mode 0600, or the plane is not started at all"
        );

        // …and it answers. One hello, one attach, one command, and the command
        // comes out on a real session's channel.
        let mut client = tokio::net::UnixStream::connect(&path)
            .await
            .expect("connect");
        let request = |method: &str, params: serde_json::Value| {
            serde_json::to_vec(&json!({
                "jsonrpc": "2.0", "id": 1, "method": method, "params": params
            }))
            .unwrap()
        };
        for (method, params) in [
            (
                "hello",
                json!({
                    "protocol": PROTOCOL,
                    "client": { "name": "the test" },
                    // A hello that names nothing gets only `view`, so this
                    // manual proof asks for the powers it is about to use.
                    "capabilities": ["view", "control", "open"],
                }),
            ),
            (
                "limb.attach",
                json!({ "address": "10.0.0.5", "protocol": "vnc", "slot": 0 }),
            ),
            (
                "limb.command",
                json!({
                    "sessionId": "s1",
                    "command": { "kind": "pointer", "x": 3, "y": 4, "buttonMask": 0 },
                }),
            ),
        ] {
            let body = request(method, params);
            client
                .write_all(&wire::encode(wire::MSG_JSONRPC, &body))
                .await
                .unwrap();
            let mut header = [0u8; wire::HEADER];
            client.read_exact(&mut header).await.unwrap();
            let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
            let mut payload = vec![0u8; len];
            client.read_exact(&mut payload).await.unwrap();
            let answer: Value = serde_json::from_slice(&payload).unwrap();
            assert!(answer.get("error").is_none(), "{method} answered {answer}",);
        }
        let landed = commands.try_recv().expect("the session was sent to");
        assert!(matches!(landed, ClientCommand::Pointer { x: 3, y: 4, .. }));

        // Off again, and off means gone: `dvv doctor` reports the plane by
        // looking for this file, so leaving it would tell every agent the
        // plane is up when it is not.
        stop(&plane);
        assert!(!path.exists());
        assert!(!plane.is_running());
    }

    /// The manual proof, kept in the tree so it can be run again rather than
    /// pasted into a report and forgotten.
    ///
    /// `#[ignore]` because it binds the REAL socket path, the one
    /// [`socket_path`] publishes and `dvv doctor` prints, and shells out to
    /// the `dvv` binary beside it. Both of those are side effects a test suite
    /// should not have: run it deliberately, with the application closed, as
    ///
    /// ```text
    /// cargo build -p dvv
    /// cargo test -p deskvncviewer -- --ignored --nocapture the_doctor
    /// ```
    #[cfg(unix)]
    #[ignore = "binds the real socket path and runs the dvv binary; run it deliberately"]
    // Multi threaded on purpose. The body blocks a thread waiting for a child
    // process, and on a current thread runtime that would starve the accept
    // loop, so the `dvv` it is waiting for would hang against a socket that
    // exists and never answers.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_doctor_stops_saying_not_wired_yet() {
        use std::collections::HashMap;
        use std::sync::atomic::AtomicI32;
        use std::time::Instant;
        use vnc_core::{ProtocolKind, SessionHandle, SessionState};

        let dir = tempfile::tempdir().expect("a temporary directory");
        let store =
            Arc::new(vnc_store::Store::open(Some(dir.path().to_path_buf())).expect("a store"));
        // One live session, so `dvv hosts` and `dvv open` have something real
        // to reach. The receiver is held for the length of the test, which is
        // what `SessionEntry::is_live` reads.
        let (commands, _receiver) = tokio::sync::mpsc::channel(16);
        let entry = crate::state::SessionEntry {
            handle: SessionHandle {
                id: "manual-proof".into(),
                kind: ProtocolKind::Vnc,
                commands,
                cancel: Default::default(),
            },
            window_label: "session-manual-proof".into(),
            profile_id: None,
            dedup_key: None,
            address: "10.0.0.5".into(),
            port: 5900,
            started_at: Instant::now(),
            thumbnails: Default::default(),
            last_pointer_mask: Arc::new(AtomicI32::new(-1)),
            facts: Default::default(),
            view: None,
        };
        entry.facts.lock().state = SessionState::Connected;
        entry.facts.lock().size = Some((1920, 1080));
        let mut sessions = HashMap::new();
        sessions.insert("manual-proof".to_string(), entry);

        let plane = Arc::new(AgentPlane::default());
        let ctx = Arc::new(Ctx {
            sessions: Arc::new(Mutex::new(sessions)),
            store,
            plane: plane.clone(),
            emit: Arc::new(|_| {}),
            files: no_sidecar(),
            exec_consent: Arc::new(AtomicU8::new(ExecConsent::Allowed.as_u8())),
            ask: Arc::new(|| {}),
            host_access: host_access_allowing(&["10.0.0.5"]),
            ask_host: Arc::new(|_| {}),
            ask_exec: Arc::new(|_| {}),
            exec_approvals: Arc::new(crate::agent::server::ExecApprovals::default()),
        });
        let path = socket_path();
        start(&plane, ctx, path.clone()).expect("the plane starts at its published path");

        let dvv = std::env::current_dir()
            .unwrap()
            .join("../target/debug/dvv")
            .canonicalize()
            .expect("build dvv first: cargo build -p dvv");
        let run = |args: &[&str]| {
            let out = std::process::Command::new(&dvv)
                .args(args)
                .output()
                .expect("dvv runs");
            println!(
                "--- dvv {} ---\n{}{}",
                args.join(" "),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            (
                out.status.code(),
                String::from_utf8_lossy(&out.stdout).to_string(),
            )
        };

        let (code, doctor) = run(&["doctor"]);
        let (_, hosts) = run(&["hosts"]);
        let (_, opened) = run(&["open", "10.0.0.5:5900", "--protocol", "vnc", "--perceive"]);

        // Paint the mirror `dvv open --perceive` just attached.
        //
        // There is no server behind this session: the handle is a channel with
        // nobody decoding on the other end, so the `Refresh` the attach put on
        // the wire is never answered and the mirror stays priming forever.
        // This stands in for that answer, and it stands in for the ONE line
        // this feature is still missing in the running application: see
        // [`AgentPlane::feed`], which is exactly what a real
        // `SessionEvent::FramebufferUpdate` would reach.
        let mut screen = Vec::with_capacity(1920 * 1080 * 4);
        for y in 0..1080u32 {
            for x in 0..1920u32 {
                // A coarse checkerboard, so a person looking at the decoded
                // PNG can see it is a picture of something rather than a
                // uniform fill that any bug would also produce.
                let on = ((x / 120) + (y / 120)) % 2 == 0;
                screen.extend_from_slice(if on {
                    &[32u8, 48, 96, 255]
                } else {
                    &[216u8, 216, 208, 255]
                });
            }
        }
        plane.feed(
            "manual-proof",
            &[vnc_core::DecodedRect {
                rect: vnc_core::Rect::new(0, 0, 1920, 1080),
                payload: vnc_core::RectPayload::Rgba(screen.into()),
            }],
        );

        // …and read it, over the same socket `dvv` uses, so the transcript is
        // of the wire and not of an internal call.
        let frame = read_one_frame(&path).await;
        let observation = &frame["observation"];
        let space = &observation["image"]["space"];
        println!(
            "--- screen.read on manual-proof ---\n\
             rung             {}\n\
             framebuffer      {}x{}\n\
             coverage         {}\n\
             geometry         generation {}\n\
             image            {} {}x{}, {} bytes encoded\n\
             ImageSpace       region ({}, {}) {}x{}, scale {}\n\
             00 R43 check     a click at image (728, 410) is framebuffer pixel ({}, {})\n",
            observation["rung"],
            observation["space"]["width"],
            observation["space"]["height"],
            observation["coverage"],
            observation["geometry_generation"],
            observation["image"]["format"],
            space["width"],
            space["height"],
            observation["image"]["encoded_bytes"],
            space["region"]["x"],
            space["region"]["y"],
            space["region"]["width"],
            space["region"]["height"],
            space["scale"],
            space["region"]["x"].as_u64().unwrap()
                + ((728.0 + 0.5) / space["scale"].as_f64().unwrap()).floor() as u64,
            space["region"]["y"].as_u64().unwrap()
                + ((410.0 + 0.5) / space["scale"].as_f64().unwrap()).floor() as u64,
        );

        // The whole chain, through `dvv mcp` in ONE process, so `dvv_open` and
        // `dvv_screen` share a limb registry the way a real client does.
        let (_, through_mcp) = run_mcp(&dvv);
        stop(&plane);

        assert!(
            doctor.contains("present"),
            "the socket has to read as present: {doctor}"
        );
        assert!(
            !doctor.contains("not wired yet"),
            "that sentence is what this whole change removes: {doctor}"
        );
        assert_eq!(
            code,
            Some(0),
            "04 §9 acceptance 1: non zero only when the plane is not there"
        );
        assert!(
            hosts.contains("10.0.0.5"),
            "a machine the application has open reaches the CLI: {hosts}"
        );
        assert!(
            opened.contains("lmb_vnc"),
            "an attach over the socket produces a real limb id: {opened}"
        );
        assert_eq!(frame["unchanged"], false, "{frame}");
        assert_eq!(
            observation["coverage"], "complete",
            "a fully painted mirror with no H.264 over it vouches for every pixel"
        );
        assert!(
            observation["image"]["encoded_bytes"].as_u64().unwrap_or(0) > 0,
            "a frame with no bytes in it is a picture that was never taken"
        );
        assert!(
            through_mcp.contains("\"has_mirror\":true"),
            "dvv_limbs has to say the limb can be looked at: {through_mcp}"
        );
    }

    /// One `screen.read` over the real socket, framed the way `dvv` frames it.
    #[cfg(unix)]
    async fn read_one_frame(path: &std::path::Path) -> Value {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut client = tokio::net::UnixStream::connect(path)
            .await
            .expect("the plane is listening");
        let mut answer = Value::Null;
        for (id, method, params) in [
            (
                1,
                "hello",
                json!({
                    "protocol": PROTOCOL,
                    "client": { "name": "the manual proof" },
                    // Explicit, because the default is `view` only and this
                    // proof attaches and reads a frame.
                    "capabilities": ["view", "capture", "open"],
                }),
            ),
            (
                2,
                "limb.attach",
                json!({
                    "address": "10.0.0.5", "protocol": "vnc", "slot": 0, "perceive": true,
                }),
            ),
            (
                3,
                "screen.read",
                json!({ "sessionId": "manual-proof", "kind": "frame" }),
            ),
        ] {
            let body = serde_json::to_vec(
                &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
            )
            .unwrap();
            client
                .write_all(&wire::encode(wire::MSG_JSONRPC, &body))
                .await
                .unwrap();
            let mut header = [0u8; wire::HEADER];
            client.read_exact(&mut header).await.unwrap();
            let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
            let mut payload = vec![0u8; len];
            client.read_exact(&mut payload).await.unwrap();
            let message: Value = serde_json::from_slice(&payload).unwrap();
            assert!(
                message.get("error").is_none(),
                "{method} answered {message}"
            );
            answer = message["result"].clone();
        }
        answer
    }

    /// `dvv mcp --stdio`, driven by hand, one process for both calls.
    ///
    /// One process matters: `LimbRegistry` is per plane and a plane is per
    /// process, so a `dvv_screen` in its own invocation would resolve no limb.
    /// This is what an MCP client does, and it is the path an agent actually
    /// takes.
    #[cfg(unix)]
    fn run_mcp(dvv: &std::path::Path) -> (Option<i32>, String) {
        use std::io::Write;

        let conversation = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "dvv_open", "arguments": { "address": "10.0.0.5", "port": 5900, "protocol": "vnc", "perceive": true } } }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "dvv_limbs", "arguments": {} } }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "dvv_screen", "arguments": {} } }),
        ];
        let mut child = std::process::Command::new(dvv)
            .args(["mcp", "--stdio"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("dvv mcp runs");
        {
            let stdin = child.stdin.as_mut().expect("a pipe");
            for message in &conversation {
                writeln!(stdin, "{message}").expect("wrote");
            }
        }
        let out = child.wait_with_output().expect("dvv mcp ends");
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        println!(
            "--- dvv mcp --stdio (dvv_open --perceive, dvv_limbs, dvv_screen) ---\n{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code(), stdout)
    }

    /// A bundle shaped tree with a `dvv` in it, and the main binary's path.
    fn fake_bundle(root: &std::path::Path, with_dvv: bool) -> PathBuf {
        let macos = root.join("OraxDesk.app/Contents/MacOS");
        std::fs::create_dir_all(&macos).expect("the bundle directory");
        let exe = macos.join("deskvncviewer");
        std::fs::write(&exe, b"main").expect("the main binary");
        if with_dvv {
            std::fs::write(macos.join(DVV_FILE_NAME), b"sidecar").expect("the sidecar");
        }
        exe
    }

    /// An installed app answers an absolute path that is really there.
    ///
    /// Absolute because the modal's instructions are pasted into a shell with
    /// a working directory nobody controls, and really there because the whole
    /// point of the change is that the path it prints can be run.
    #[test]
    fn a_bundled_app_answers_the_path_of_the_dvv_beside_it() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let exe = fake_bundle(dir.path(), true);
        let found = dvv_beside(&exe).expect("the bundled dvv");
        assert!(found.is_absolute(), "{} is not absolute", found.display());
        assert!(found.is_file(), "{} is not there", found.display());
        assert_eq!(
            found.file_name().and_then(|n| n.to_str()),
            Some(DVV_FILE_NAME)
        );
        assert_eq!(found.parent(), exe.parent(), "beside the main binary");
    }

    /// A bundle that somehow shipped without the sidecar says so.
    #[test]
    fn a_bundle_without_the_sidecar_answers_nothing() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let exe = fake_bundle(dir.path(), false);
        assert_eq!(dvv_beside(&exe), None);
    }

    /// `cargo tauri dev` answers `null`, even though `target/debug/dvv` is
    /// sitting right there.
    ///
    /// It is there because both are workspace binaries, and it is NOT the
    /// answer: the path appears in instructions about an installed app, and a
    /// developer's target directory is not one. The webview renders a
    /// placeholder for this case.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_development_build_answers_nothing_even_with_a_dvv_beside_it() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let target = dir.path().join("target/debug");
        std::fs::create_dir_all(&target).expect("the target directory");
        let exe = target.join("deskvncviewer");
        std::fs::write(&exe, b"main").expect("the main binary");
        std::fs::write(target.join("dvv"), b"sidecar").expect("the dev dvv");
        assert_eq!(dvv_beside(&exe), None, "a dev build has no bundle");
    }

    /// The registration runs exactly this, and a path with a space in it
    /// survives it.
    ///
    /// Asserted as a vector rather than by running `claude`: the shape of the
    /// command line is the contract, and a test that needed Claude Code
    /// installed would pass on one machine and be skipped on every other.
    #[test]
    fn the_registration_builds_the_argv_claude_expects() {
        let dvv = PathBuf::from("/Volumes/My Disk/OraxDesk.app/Contents/MacOS/dvv");
        assert_eq!(
            register_argv(&dvv),
            vec![
                "mcp",
                "add",
                "--scope",
                "user",
                "deskvnc",
                "--",
                "/Volumes/My Disk/OraxDesk.app/Contents/MacOS/dvv",
                "mcp",
                "--stdio",
            ]
        );
        assert_eq!(register_argv(&dvv)[4], MCP_SERVER_NAME);
    }

    /// On Windows the native installer's `claude.exe` in `.local\bin` is
    /// looked for under that name, never as a bare `claude`.
    #[cfg(windows)]
    #[test]
    fn claude_exe_is_looked_for_where_the_windows_installer_puts_it() {
        let looked = claude_candidates(Some(r"C:\tools;"), Some(r"C:\Users\x"));
        assert_eq!(looked.first(), Some(&PathBuf::from(r"C:\tools\claude.exe")));
        assert!(looked.contains(
            &PathBuf::from(r"C:\Users\x")
                .join(".local/bin")
                .join("claude.exe")
        ));
        assert!(!looked
            .iter()
            .any(|p| p.file_name() == Some(std::ffi::OsStr::new("claude"))));
    }

    /// PATH is searched first and the installers' own locations after it, and
    /// nothing appears twice.
    #[cfg(unix)]
    #[test]
    fn claude_is_looked_for_on_path_and_then_where_the_installers_put_it() {
        let looked = claude_candidates(Some("/opt/homebrew/bin:/usr/bin:"), Some("/Users/x"));
        assert_eq!(
            looked.first(),
            Some(&PathBuf::from("/opt/homebrew/bin/claude"))
        );
        assert!(looked.contains(&PathBuf::from("/Users/x/.claude/local/claude")));
        assert!(looked.contains(&PathBuf::from("/usr/local/bin/claude")));
        let mut unique = looked.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), looked.len(), "a path was searched twice");
        // An empty PATH segment is not the current directory here.
        assert!(!looked.contains(&PathBuf::from("claude")));
        assert!(!claude_candidates(None, None).is_empty());
    }

    /// A machine with no Claude Code reports that, rather than panicking or
    /// blaming the exec. Unix only: it rests on a missing execute bit.
    #[cfg(unix)]
    #[test]
    fn a_missing_claude_is_a_reported_outcome_and_not_a_panic() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let missing = dir.path().join("claude");
        assert!(!is_executable(&missing), "nothing is installed here");
        std::fs::write(&missing, b"#!/bin/sh\n").expect("a file");
        assert!(!is_executable(&missing), "a file with no execute bit");

        let outcome = RegistrationOutcome::ClaudeNotFound {
            looked: vec![missing.display().to_string()],
        };
        let json = serde_json::to_value(&outcome).expect("it serializes");
        assert_eq!(json["status"], "claude-not-found");
        assert_eq!(json["looked"][0], missing.display().to_string());

        // And the whole command, in a test process that is not a bundle: no
        // binary to register, said plainly.
        assert_eq!(register_with_claude(), RegistrationOutcome::NoBinary);
    }

    /// Every outcome carries a tag the webview can switch on.
    #[test]
    fn each_registration_outcome_has_its_own_tag() {
        for (outcome, tag) in [
            (
                RegistrationOutcome::Registered {
                    claude: "/usr/local/bin/claude".into(),
                    argv: register_argv(std::path::Path::new("/x/dvv")),
                },
                "registered",
            ),
            (
                RegistrationOutcome::AlreadyRegistered {
                    claude: "/usr/local/bin/claude".into(),
                },
                "already-registered",
            ),
            (RegistrationOutcome::NoBinary, "no-binary"),
            (
                RegistrationOutcome::Failed {
                    claude: "/usr/local/bin/claude".into(),
                    code: Some(1),
                    stderr: "no".into(),
                },
                "failed",
            ),
            (
                RegistrationOutcome::TimedOut {
                    claude: "/usr/local/bin/claude".into(),
                    seconds: 20,
                },
                "timed-out",
            ),
        ] {
            let json = serde_json::to_value(&outcome).expect("it serializes");
            assert_eq!(json["status"], tag);
        }
    }

    /// "It already exists" is read out of the tool's own words.
    #[test]
    fn an_existing_server_is_recognised_from_what_claude_said() {
        assert!(already_registered(
            "",
            "Error: MCP server deskvnc already exists in user config"
        ));
        assert!(already_registered(
            "A server named deskvnc is already configured",
            ""
        ));
        assert!(!already_registered(
            "",
            "Error: could not write the config file"
        ));
    }

    /// A child that never ends is killed and reported as a timeout.
    ///
    /// The button cannot be left held down by a hung process, which is the
    /// only reason the deadline exists.
    #[cfg(unix)]
    #[test]
    fn a_child_that_hangs_is_killed_and_reported_as_a_timeout() {
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "sleep 30"]);
        let finished =
            run_bounded(command, std::time::Duration::from_millis(200)).expect("the child spawns");
        assert!(finished.timed_out, "the deadline was not enforced");
        assert_eq!(finished.code, None);
    }

    /// A chatty child is drained to EOF without keeping an unbounded heap.
    #[test]
    fn a_child_that_exceeds_the_output_cap_is_truncated_not_blocked() {
        let command = if cfg!(windows) {
            let mut command = std::process::Command::new("powershell.exe");
            command.args([
                "-NoProfile",
                "-Command",
                "[Console]::Out.Write('x' * 3145728)",
            ]);
            command
        } else {
            let mut command = std::process::Command::new("/bin/sh");
            command.args(["-c", "head -c 3145728 /dev/zero | tr '\\0' x"]);
            command
        };
        let finished =
            run_bounded(command, std::time::Duration::from_secs(10)).expect("the child spawns");
        assert!(!finished.timed_out);
        assert!(finished.stdout.contains("[output truncated]"));
        assert!(finished.stdout.len() <= 2 * 1024 * 1024 + 32);
    }

    /// Both pipes are read, and the exit code comes back.
    #[cfg(unix)]
    #[test]
    fn a_child_that_fails_hands_back_its_words_and_its_code() {
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "echo out; echo err >&2; exit 3"]);
        let finished =
            run_bounded(command, std::time::Duration::from_secs(10)).expect("the child spawns");
        assert!(!finished.timed_out);
        assert_eq!(finished.code, Some(3));
        assert_eq!(finished.stdout.trim(), "out");
        assert_eq!(finished.stderr.trim(), "err");
    }
}
