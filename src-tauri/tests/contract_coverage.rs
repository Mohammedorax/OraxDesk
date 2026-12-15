//! `IPC_CONTRACT.md` is the contract of record (see its "Rules that bite"
//! section): every signature change lands with a doc change. This test is the
//! mechanism, so the rule stops being a promise and becomes a gate. A whole
//! command family once went undocumented (66 of 149) because nothing checked.

use std::path::{Path, PathBuf};

#[test]
fn every_tauri_command_is_named_in_the_ipc_contract() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let contract = std::fs::read_to_string(manifest.join("IPC_CONTRACT.md"))
        .expect("IPC_CONTRACT.md must exist beside the shell crate");
    let mut missing = Vec::new();
    let mut total = 0usize;

    for path in rust_sources(&manifest.join("src")) {
        let text = std::fs::read_to_string(&path).expect("source file must be readable");
        for name in tauri_commands(&text) {
            total += 1;
            if !contract.contains(name) {
                missing.push(format!("{} ({})", name, path.display()));
            }
        }
    }

    assert!(
        total > 0,
        "the scan found no #[tauri::command] at all; the parser broke"
    );
    assert!(
        missing.is_empty(),
        "these commands are exported but undocumented in IPC_CONTRACT.md:\n{}",
        missing.join("\n")
    );
}

fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(rust_sources(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    out
}

/// The function name each `#[tauri::command]` decorates: scan forward from the
/// attribute to the next `fn <ident>` and take the identifier.
fn tauri_commands(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for (idx, _) in text.match_indices("#[tauri::command]") {
        let rest = &text[idx..];
        if let Some(fn_at) = rest.find("fn ") {
            let after = &rest[fn_at + 3..];
            let len = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .count();
            if len > 0 {
                out.push(&after[..len]);
            }
        }
    }
    out
}
