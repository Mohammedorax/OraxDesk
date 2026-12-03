//! Importing Microsoft `.rdp` files (PRDRDP/08 §5.4).
//!
//! The parser (`vnc_store::parse_rdp_file`) is pure and takes bytes, so the
//! split of work is: the webview sends a PATH, the shell reads the file, and
//! the draft comes back for the host editor to show. Content never travels
//! webview to shell.
//!
//! That direction matters. A `.rdp` file may carry a `password 51:b:` line,
//! which is a DPAPI blob rather than a plaintext password but is still a
//! secret; keeping the bytes on the Rust side means one fewer place it can be
//! logged, and it means the size cap is enforced before anything is allocated
//! rather than after the webview has already read a gigabyte off disk.
//!
//! Nothing here writes. The draft goes to the editor and the user saves it
//! through the ordinary `save_host`, so an import is reviewable before it
//! becomes a profile, and an imported profile's password is still only stored
//! after a server has accepted it.

use std::path::Path;

use vnc_store::{RdpImport, MAX_RDP_FILE_BYTES};

/// One file's result in a multi-file import.
///
/// A batch never fails as a whole: one refused file among ten must not lose
/// the other nine, so each row carries either a draft or the reason there is
/// none, and the UI lists both.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RdpFileImport {
    /// The path as given, so the UI can name the row it is reporting on.
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub import: Option<RdpImport>,
    /// Why there is no draft. A sentence for the user, never a debug dump.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Read one file, with the size cap applied before the read.
///
/// `metadata` first rather than reading and measuring afterwards: the cap
/// exists so a hostile or mistaken path cannot make the shell allocate an
/// arbitrary amount, and checking after the read would defeat it.
fn read_capped(path: &Path) -> Result<Vec<u8>, String> {
    let meta =
        std::fs::metadata(path).map_err(|e| format!("could not open {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    if meta.len() > MAX_RDP_FILE_BYTES as u64 {
        return Err(format!(
            "{} is too large to be a Remote Desktop file ({} bytes).",
            path.display(),
            meta.len()
        ));
    }
    std::fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))
}

/// Parse one `.rdp` file into a draft host profile.
fn import_one(path: &Path) -> Result<RdpImport, String> {
    let bytes = read_capped(path)?;
    let file_name = path.file_name().and_then(|n| n.to_str());
    vnc_store::parse_rdp_file(&bytes, file_name).map_err(|e| e.to_string())
}

/// Read one `.rdp` file — chosen in OUR dialog — and return the draft profile
/// it describes. `None` when the person cancels.
///
/// Errors only for a file that must not become a profile at all: one that is
/// unreadable, one over the size cap, and one that launches a RemoteApp,
/// which does something materially different from opening a desktop. Anything
/// else that could not be carried across comes back as a warning on an
/// otherwise usable draft, because a file the user chose to import should not
/// be refused over one setting this app does not have.
///
/// The path comes from the native picker and nothing else. A webview-named
/// path would turn a compromised webview into an arbitrary-file reader (the
/// Files root model's own rule, `commands/files.rs`), so the webview never
/// names a path here at all.
#[tauri::command]
pub async fn import_rdp_file(app: tauri::AppHandle) -> Result<Option<RdpImport>, String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = std::sync::mpsc::channel();
    app.dialog()
        .file()
        .set_title("Choose a Remote Desktop file")
        .add_filter("Remote Desktop", &["rdp"])
        .pick_file(move |chosen| {
            let _ = tx.send(chosen);
        });
    let chosen = tokio::task::spawn_blocking(move || rx.recv())
        .await
        .map_err(|e| e.to_string())?;
    let path = match chosen {
        Ok(Some(file)) => file
            .into_path()
            .map_err(|e| format!("that choice is not a path on this machine: {e}"))?,
        Ok(None) | Err(_) => return Ok(None),
    };
    tokio::task::spawn_blocking(move || import_one(&path))
        .await
        .map_err(|e| e.to_string())?
        .map(Some)
}

/// The same for a multi-selection in OUR dialog, one row per path, in the
/// order given. A batch never fails as a whole: one refused file among ten
/// must not lose the other nine.
#[tauri::command]
pub async fn import_rdp_files(app: tauri::AppHandle) -> Result<Vec<RdpFileImport>, String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = std::sync::mpsc::channel();
    app.dialog()
        .file()
        .set_title("Choose Remote Desktop files")
        .add_filter("Remote Desktop", &["rdp"])
        .pick_files(move |chosen| {
            let _ = tx.send(chosen);
        });
    let chosen = tokio::task::spawn_blocking(move || rx.recv())
        .await
        .map_err(|e| e.to_string())?;
    let chosen = match chosen {
        Ok(Some(chosen)) => chosen,
        Ok(None) | Err(_) => return Ok(Vec::new()),
    };
    tokio::task::spawn_blocking(move || {
        chosen
            .into_iter()
            .map(|file| {
                let path = file
                    .into_path()
                    .map_err(|e| format!("that choice is not a path on this machine: {e}"));
                match path {
                    Ok(path) => {
                        let shown = path.to_string_lossy().to_string();
                        match import_one(&path) {
                            Ok(import) => RdpFileImport {
                                path: shown,
                                import: Some(import),
                                error: None,
                            },
                            Err(error) => RdpFileImport {
                                path: shown,
                                import: None,
                                error: Some(error),
                            },
                        }
                    }
                    Err(error) => RdpFileImport {
                        path: String::new(),
                        import: None,
                        error: Some(error),
                    },
                }
            })
            .collect()
    })
    .await
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;

    fn write(dir: &Path, name: &str, body: &[u8]) -> PathBuf {
        let path = dir.join(name);
        let mut f = std::fs::File::create(&path).expect("create");
        f.write_all(body).expect("write");
        path
    }

    #[test]
    fn a_file_becomes_a_draft_named_after_itself() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write(
            dir.path(),
            "Office PC.rdp",
            b"full address:s:office.corp.example\nusername:s:CORP\\alice\n",
        );
        let import = import_one(&path).expect("a plain file imports");
        assert_eq!(import.profile.address, "office.corp.example");
        assert_eq!(import.profile.protocol, "rdp");
        assert_eq!(import.profile.friendly_name, "Office PC");
    }

    /// The cap is enforced from the file's metadata, before the read, so an
    /// oversized file is never allocated.
    #[test]
    fn an_oversized_file_is_refused_before_it_is_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write(dir.path(), "huge.rdp", &vec![b'x'; MAX_RDP_FILE_BYTES + 1]);
        let err = import_one(&path).expect_err("over the cap");
        assert!(err.contains("too large"), "{err}");
    }

    #[test]
    fn a_missing_file_is_a_sentence_not_a_panic() {
        let err = import_one(Path::new("/no/such/file.rdp")).expect_err("missing");
        assert!(err.contains("could not open"), "{err}");
    }
}
