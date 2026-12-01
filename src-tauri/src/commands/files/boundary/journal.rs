use super::{DownloadScope, SourceVersion, CHECKPOINT_TTL, MAX_CHECKPOINTS, MAX_CHECKPOINT_BYTES};
use anyhow::{ensure, Context, Result};
use parking_lot::Mutex;
use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

pub(super) struct DownloadJournal {
    root: PathBuf,
    leased: Mutex<HashSet<String>>,
    cleaner_started: AtomicBool,
}

/// Only filenames derived from this validated ID are used for IO. The journal
/// never supplies a filesystem path to open or to remove.
pub(super) struct JournalLease {
    journal: Arc<DownloadJournal>,
    id: String,
}

impl Drop for JournalLease {
    fn drop(&mut self) {
        self.journal.leased.lock().remove(&self.id);
    }
}

pub(super) struct JournalEntry {
    data: PathBuf,
    metadata: PathBuf,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Manifest {
    scope: DownloadScope,
    source: SourceVersion,
    digest: String,
}

pub(super) struct RestoredDownload {
    pub entry: JournalEntry,
    pub file: fs::File,
    pub offset: u64,
    pub source: SourceVersion,
    pub digest: String,
}

impl DownloadJournal {
    pub fn new(root: PathBuf) -> Self {
        let journal = Self {
            root,
            leased: Mutex::default(),
            cleaner_started: AtomicBool::new(false),
        };
        journal.prune(&HashSet::new());
        journal
    }

    pub fn lease(self: &Arc<Self>, id: &str) -> Result<JournalLease> {
        let parsed = uuid::Uuid::parse_str(id).context("Invalid download checkpoint ID")?;
        let id = parsed.to_string();
        let mut leased = self.leased.lock();
        ensure!(
            leased.insert(id.clone()),
            "This download is already in progress"
        );
        if let Some(runtime) = tokio::runtime::Handle::try_current()
            .ok()
            .filter(|_| !self.cleaner_started.swap(true, Ordering::Relaxed))
        {
            let journal = Arc::downgrade(self);
            runtime.spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    let Some(journal) = journal.upgrade() else {
                        break;
                    };
                    let _ = tokio::task::spawn_blocking(move || {
                        let leased = journal.leased.lock();
                        journal.prune(&leased);
                    })
                    .await;
                }
            });
        }
        Ok(JournalLease {
            journal: Arc::clone(self),
            id,
        })
    }

    fn entry(&self, id: &str) -> JournalEntry {
        JournalEntry {
            data: self.root.join(format!("{id}.part")),
            metadata: self.root.join(format!("{id}.json")),
        }
    }

    /// Expiry is based on the last write to the partial bytes. An active
    /// transfer remains leased even if it is waiting for the network.
    fn prune(&self, leased: &HashSet<String>) {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(id) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            if leased.contains(id)
                || uuid::Uuid::parse_str(id).is_err()
                || !matches!(
                    path.extension().and_then(|ext| ext.to_str()),
                    Some("json" | "part")
                )
            {
                continue;
            }
            let record = self.entry(id);
            if record.expired() {
                record.remove();
            }
        }
    }
}

impl JournalLease {
    pub fn restore(&self, scope: &DownloadScope) -> Result<Option<RestoredDownload>> {
        let record = self.journal.entry(&self.id);
        let manifest = match record.read() {
            Ok(manifest) => manifest,
            Err(_) => return Ok(None),
        };
        ensure!(
            manifest.digest.len() == 64 && manifest.digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid saved download fingerprint"
        );
        ensure!(
            manifest.scope.peer == scope.peer
                && manifest.scope.remote == scope.remote
                && manifest.scope.directory == scope.directory
                && manifest.scope.destination_name == scope.destination_name,
            "This download checkpoint belongs to a different computer or destination"
        );
        if record.expired() {
            record.remove();
            return Ok(None);
        }
        let metadata = fs::symlink_metadata(&record.data)?;
        ensure!(
            metadata.is_file(),
            "The saved download is not a regular file"
        );
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&record.data)?;
        let offset = file.metadata()?.len();
        ensure!(
            offset <= manifest.source.size,
            "Invalid saved download length"
        );
        Ok(Some(RestoredDownload {
            entry: record,
            file,
            offset,
            source: manifest.source,
            digest: manifest.digest,
        }))
    }

    pub fn create(
        &self,
        scope: &DownloadScope,
        source: &SourceVersion,
        digest: &str,
    ) -> Result<Option<(JournalEntry, fs::File)>> {
        if source.size > MAX_CHECKPOINT_BYTES {
            return Ok(None);
        }
        let leased = self.journal.leased.lock();
        self.journal.prune(&leased);
        fs::create_dir_all(&self.journal.root)?;
        let mut count = 0;
        let mut reserved = 0u64;
        for path in fs::read_dir(&self.journal.root)?
            .flatten()
            .map(|entry| entry.path())
        {
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            if uuid::Uuid::parse_str(id).is_err() {
                continue;
            }
            if let Ok(manifest) = self.journal.entry(id).read() {
                count += 1;
                reserved = reserved.saturating_add(manifest.source.size);
            }
        }
        if count >= MAX_CHECKPOINTS || reserved.saturating_add(source.size) > MAX_CHECKPOINT_BYTES {
            return Ok(None);
        }
        let record = self.journal.entry(&self.id);
        if record.expired() {
            record.remove();
        }
        // Publish metadata before writing any payload. A crash between these
        // operations leaves an empty or orphaned checkpoint, both safe to ignore.
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&record.data)?;
        let result = (|| -> Result<()> {
            let mut metadata = tempfile::NamedTempFile::new_in(&self.journal.root)?;
            serde_json::to_writer(
                &mut metadata,
                &Manifest {
                    scope: scope.clone(),
                    source: source.clone(),
                    digest: digest.into(),
                },
            )?;
            metadata.flush()?;
            metadata.as_file().sync_all()?;
            metadata.persist_noclobber(&record.metadata)?;
            Ok(())
        })();
        if let Err(error) = result {
            drop(file);
            let _ = fs::remove_file(&record.data);
            return Err(error);
        }
        Ok(Some((record, file)))
    }
}

impl JournalEntry {
    fn read(&self) -> Result<Manifest> {
        let metadata = fs::symlink_metadata(&self.metadata)?;
        ensure!(
            metadata.is_file() && metadata.len() <= 64 * 1024,
            "Invalid download checkpoint"
        );
        Ok(serde_json::from_reader(fs::File::open(&self.metadata)?)?)
    }

    fn expired(&self) -> bool {
        fs::symlink_metadata(&self.data)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_none_or(|elapsed| elapsed >= CHECKPOINT_TTL)
    }

    pub fn remove(&self) {
        let _ = fs::remove_file(&self.metadata);
        let _ = fs::remove_file(&self.data);
    }
}
