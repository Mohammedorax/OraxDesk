//! File-panel operations over the authenticated Boundary session.
use super::Job;
use anyhow::{bail, ensure, Context, Result};
use boundary_session::tools::{Client, Reply, Request};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;
use vnc_files::{
    path,
    transfer::{Direction, ProgressThrottle, PROGRESS_EVENTS_PER_SEC},
    RemoteEntry, TransferEvent,
};
#[path = "boundary/journal.rs"]
mod journal;
use journal::{DownloadJournal, JournalEntry};

const CHUNK: usize = 512 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(25);
const DIGEST_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const CHECKPOINT_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_CHECKPOINTS: usize = 16;
const MAX_CHECKPOINT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Default)]
pub(super) struct DownloadCheckpoints {
    records: Arc<parking_lot::Mutex<HashMap<String, SavedDownload>>>,
    journal: Option<Arc<DownloadJournal>>,
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct DownloadScope {
    window: String,
    peer: String,
    remote: String,
    directory: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    destination_name: Option<String>,
}

struct SavedDownload {
    scope: DownloadScope,
    partial: PartialDownload,
    saved_at: Instant,
}

struct PartialDownload {
    output: tokio::fs::File,
    staging: Staging,
    offset: u64,
    source: Option<SourceVersion>,
    digest: Option<String>,
}

enum Staging {
    Temporary(tempfile::TempPath),
    Durable(JournalEntry),
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct SourceVersion {
    size: u64,
    version: Option<String>,
}

pub(super) struct DownloadResume {
    store: DownloadCheckpoints,
    scope: DownloadScope,
    partial: Option<PartialDownload>,
    retry: Option<String>,
}

impl DownloadCheckpoints {
    pub(super) fn with_directory(directory: PathBuf) -> Self {
        Self {
            records: Default::default(),
            journal: Some(Arc::new(DownloadJournal::new(directory))),
        }
    }

    pub(super) fn prepare(
        &self,
        client: &Client,
        window: &str,
        remote: &str,
        directory: &Path,
        retry: Option<&str>,
        destination_name: Option<&str>,
    ) -> Result<DownloadResume, String> {
        if !client.is_connected() || !client.files_allowed() {
            return Err("The remote computer must be connected and allow file transfers".into());
        }
        if let Some(name) = destination_name {
            path::component(name)
                .and_then(|name| path::safe_local_join(directory, name))
                .map_err(|error| error.to_string())?;
        }
        let scope = DownloadScope {
            window: window.into(),
            peer: client.peer_id(),
            remote: remote.into(),
            directory: directory.into(),
            destination_name: destination_name.map(str::to_owned),
        };
        let partial = self.take(&scope, retry)?;
        Ok(DownloadResume {
            store: self.clone(),
            scope,
            partial,
            retry: retry.map(str::to_owned),
        })
    }

    fn take(
        &self,
        scope: &DownloadScope,
        retry: Option<&str>,
    ) -> Result<Option<PartialDownload>, String> {
        let Some(id) = retry else { return Ok(None) };
        let mut records = self.records.lock();
        records.retain(|_, saved| saved.saved_at.elapsed() < CHECKPOINT_TTL);
        if records.get(id).is_some_and(|saved| &saved.scope != scope) {
            return Err(
                "This download belongs to a different destination or support session".into(),
            );
        }
        Ok(records.remove(id).map(|saved| saved.partial))
    }

    fn save(&self, id: &str, scope: DownloadScope, partial: PartialDownload) {
        if partial.offset == 0
            || partial.offset > MAX_CHECKPOINT_BYTES
            || !partial
                .source
                .as_ref()
                .is_some_and(|source| source.version.is_some())
        {
            return;
        }
        let mut records = self.records.lock();
        records.retain(|_, saved| saved.saved_at.elapsed() < CHECKPOINT_TTL);
        if records.len() >= MAX_CHECKPOINTS
            || records
                .values()
                .map(|saved| saved.partial.offset)
                .sum::<u64>()
                + partial.offset
                > MAX_CHECKPOINT_BYTES
        {
            return;
        }
        let saved_at = Instant::now();
        records.insert(
            id.into(),
            SavedDownload {
                scope,
                partial,
                saved_at,
            },
        );
        let records = Arc::downgrade(&self.records);
        let id = id.to_owned();
        tokio::spawn(async move {
            tokio::time::sleep(CHECKPOINT_TTL).await;
            if let Some(records) = records.upgrade() {
                let mut records = records.lock();
                if records
                    .get(&id)
                    .is_some_and(|saved| saved.saved_at == saved_at)
                {
                    records.remove(&id);
                }
            }
        });
    }

    pub(super) fn clear_window(&self, window: &str) {
        self.records
            .lock()
            .retain(|_, saved| saved.scope.window != window);
    }

    pub(super) fn clear(&self) {
        self.records.lock().clear();
    }
}

#[derive(Debug)]
struct TransferInterrupted;

impl std::fmt::Display for TransferInterrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The connection was interrupted during file transfer")
    }
}

impl std::error::Error for TransferInterrupted {}

#[derive(Debug)]
struct DownloadConflict(String);

impl std::fmt::Display for DownloadConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "The download destination already exists: {}", self.0)
    }
}

impl std::error::Error for DownloadConflict {}

#[derive(Debug)]
struct UploadConflict;

impl std::fmt::Display for UploadConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(boundary_session::tools::UPLOAD_DESTINATION_EXISTS)
    }
}

impl std::error::Error for UploadConflict {}

async fn request(client: &Client, request: Request, bytes: &[u8]) -> Result<(Reply, Vec<u8>)> {
    let timeout = match request {
        Request::FileDigest { .. }
        | Request::UploadDigest { .. }
        | Request::FinishUploadResume { .. } => DIGEST_TIMEOUT,
        _ => REQUEST_TIMEOUT,
    };
    ensure!(
        client.files_allowed(),
        "The remote computer must allow file transfers"
    );
    let upload_destination_request = matches!(
        &request,
        Request::BeginUploadResume { .. }
            | Request::FinishUploadResume { .. }
            | Request::PublishUpload { .. }
    );
    match client
        .call(&request, bytes, timeout)
        .await
        .context(TransferInterrupted)?
    {
        (Reply::Failed(reason), _)
            if upload_destination_request
                && reason == boundary_session::tools::UPLOAD_DESTINATION_EXISTS =>
        {
            Err(UploadConflict.into())
        }
        (Reply::Refused(reason) | Reply::Failed(reason), _) => bail!("{reason}"),
        reply => Ok(reply),
    }
}

async fn hash_local(
    file: &mut tokio::fs::File,
    length: u64,
    progress: &Progress<'_>,
) -> Result<String> {
    file.seek(std::io::SeekFrom::Start(0)).await?;
    let mut hash = Sha256::new();
    let mut remaining = length;
    let mut buffer = vec![0; CHUNK];
    while remaining > 0 {
        progress.check()?;
        let len = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..len]).await?;
        hash.update(&buffer[..len]);
        remaining -= len as u64;
    }
    Ok(format!("{:x}", hash.finalize()))
}

async fn remote_digest(
    client: &Client,
    path: &str,
    length: Option<u64>,
) -> Result<(SourceVersion, String)> {
    let (reply, _) = request(
        client,
        Request::FileDigest {
            path: path.into(),
            length,
        },
        &[],
    )
    .await?;
    let Reply::FileDigest {
        size,
        version,
        sha256,
    } = reply
    else {
        bail!("The remote computer returned an invalid file fingerprint");
    };
    ensure!(
        sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid SHA-256 fingerprint"
    );
    Ok((SourceVersion { size, version }, sha256))
}

fn remote_path(path: String) -> String {
    // Windows paths returned by Boundary use backslashes. The shared file
    // pane and its traversal checks use slashes on either client platform.
    if path.as_bytes().get(1) == Some(&b':') || path.starts_with(r"\\") {
        path.replace('\\', "/")
    } else {
        path
    }
}

pub(super) async fn home(client: &Client) -> Result<String, String> {
    match request(client, Request::Home, &[]).await {
        Ok((Reply::Path(path), _)) => Ok(remote_path(path)),
        Ok(_) => Err("The remote computer returned an invalid home folder".into()),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) async fn list(client: &Client, path: String) -> Result<Vec<RemoteEntry>, String> {
    match request(client, Request::List { path }, &[]).await {
        Ok((Reply::Listing { entries, .. }, _)) => Ok(entries
            .into_iter()
            .map(|entry| RemoteEntry {
                name: entry.name,
                path: remote_path(entry.path),
                is_dir: entry.is_dir,
                size: entry.size,
                modified: entry.modified,
                mode: entry.mode,
                is_symlink: entry.is_symlink,
            })
            .collect()),
        Ok(_) => Err("The remote computer returned an invalid directory listing".into()),
        Err(error) => Err(error.to_string()),
    }
}

async fn path_request(client: &Client, req: Request) -> Result<()> {
    ensure!(
        matches!(request(client, req, &[]).await?, (Reply::Path(_), _)),
        "The remote computer returned an invalid file response"
    );
    Ok(())
}

pub(super) async fn change(client: &Client, req: Request) -> Result<(), String> {
    path_request(client, req)
        .await
        .map_err(|error| error.to_string())
}

struct Progress<'a> {
    tx: &'a mpsc::Sender<TransferEvent>,
    cancel: &'a CancellationToken,
    id: &'a str,
    throttle: ProgressThrottle,
    keep_checkpoints: &'a AtomicBool,
}

impl Progress<'_> {
    fn check(&self) -> Result<()> {
        ensure!(!self.cancel.is_cancelled(), "Transfer cancelled");
        Ok(())
    }

    async fn start(&self, name: String, total: u64, direction: Direction) {
        let _ = self
            .tx
            .send(TransferEvent::Started {
                id: self.id.into(),
                name,
                total,
                direction,
            })
            .await;
    }

    fn report(&mut self, transferred: u64, total: u64) {
        if let Some(bytes_per_sec) =
            self.throttle
                .tick(Instant::now(), transferred, transferred == total)
        {
            let _ = self.tx.try_send(TransferEvent::Progress {
                id: self.id.into(),
                transferred,
                total,
                bytes_per_sec,
            });
        }
    }

    async fn resume(&mut self, offset: u64, total: u64) {
        if offset > 0 {
            let bytes_per_sec = self
                .throttle
                .tick(Instant::now(), offset, true)
                .unwrap_or(0.0);
            let _ = self
                .tx
                .send(TransferEvent::Progress {
                    id: self.id.into(),
                    transferred: offset,
                    total,
                    bytes_per_sec,
                })
                .await;
        }
    }

    async fn restarted(&self) {
        let _ = self
            .tx
            .send(TransferEvent::Restarted { id: self.id.into() })
            .await;
    }

    async fn checkpoint(&self, available: bool) {
        let _ = self
            .tx
            .send(TransferEvent::Checkpoint {
                id: self.id.into(),
                available,
            })
            .await;
    }
}

pub(super) async fn transfer(
    client: &Client,
    job: Job,
    id: String,
    tx: mpsc::Sender<TransferEvent>,
    cancel: CancellationToken,
    keep_checkpoints: &AtomicBool,
) {
    let mut progress = Progress {
        tx: &tx,
        id: &id,
        cancel: &cancel,
        throttle: ProgressThrottle::new(PROGRESS_EVENTS_PER_SEC),
        keep_checkpoints,
    };
    let upload_name = match &job {
        Job::Upload {
            local,
            destination_name,
            ..
        } => destination_name.clone().or_else(|| {
            local
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
        }),
        Job::Download { .. } => None,
    };
    let result = if cancel.is_cancelled() {
        Err(anyhow::anyhow!("Transfer cancelled"))
    } else {
        match job {
            Job::Upload {
                local,
                remote_dir,
                resume_transfer_id,
                destination_name,
            } => {
                upload(
                    client,
                    &local,
                    &remote_dir,
                    destination_name.as_deref(),
                    resume_transfer_id.as_deref().unwrap_or(&id),
                    &mut progress,
                )
                .await
            }
            Job::Download {
                remote,
                local_dir,
                resume,
            } => match resume {
                Some(resume) => download(client, &remote, &local_dir, resume, &mut progress).await,
                None => Err(anyhow::anyhow!("Download state is unavailable")),
            },
        }
    };
    let event = match result {
        Ok(()) => TransferEvent::Completed { id },
        Err(_) if cancel.is_cancelled() => TransferEvent::Cancelled { id },
        Err(error) if error.is::<TransferInterrupted>() => TransferEvent::Interrupted {
            id,
            error: format!("{error:#}"),
        },
        Err(error) => {
            let destination = if error.is::<UploadConflict>() {
                upload_name.map(|name| (name, Direction::Upload))
            } else {
                error
                    .downcast_ref::<DownloadConflict>()
                    .map(|conflict| (conflict.0.clone(), Direction::Download))
            };
            match destination {
                Some((name, direction)) => TransferEvent::DestinationConflict {
                    id,
                    name,
                    direction,
                },
                None => TransferEvent::Failed {
                    id,
                    error: format!("{error:#}"),
                },
            }
        }
    };
    let _ = tx.send(event).await;
}

async fn upload(
    client: &Client,
    local: &Path,
    remote_dir: &str,
    destination_name: Option<&str>,
    resume_id: &str,
    progress: &mut Progress<'_>,
) -> Result<()> {
    let mut source = tokio::fs::File::open(local).await?;
    let metadata = source.metadata().await?;
    ensure!(
        metadata.is_file(),
        "Boundary uploads accept files. Select files inside the folder."
    );
    let size = metadata.len();
    let name = destination_name
        .or_else(|| local.file_name().and_then(|name| name.to_str()))
        .context("Invalid file name")?;
    let target = path::join_remote(remote_dir, name)?;
    progress
        .start(name.to_string(), size, Direction::Upload)
        .await;
    let digest = if client.supports_file_integrity() {
        let digest = hash_local(&mut source, size, progress).await?;
        source.seek(std::io::SeekFrom::Start(0)).await?;
        Some(digest)
    } else {
        None
    };
    if client.supports_upload_resume() && size <= boundary_session::tools::MAX_RESUMABLE_UPLOAD_SIZE
    {
        if let Some(version) = boundary_session::tools::file_version(&metadata) {
            if upload_resumable(
                client,
                resume_id,
                &target,
                &mut source,
                SourceVersion {
                    size,
                    version: Some(version),
                },
                digest.as_deref(),
                progress,
            )
            .await?
            {
                return Ok(());
            }
        }
    }
    let staging = path::join_remote(remote_dir, &format!(".oraxdesk-{}.part", progress.id))?;
    progress.checkpoint(false).await;
    if resume_id != progress.id {
        progress.restarted().await;
    }
    progress.check()?;
    path_request(
        client,
        Request::CreateUpload {
            path: staging.clone(),
        },
    )
    .await?;
    let result: Result<()> = async {
        let mut offset = 0;
        let mut bytes = vec![0; CHUNK];
        while offset < size {
            progress.check()?;
            let length = (size - offset).min(CHUNK as u64) as usize;
            source.read_exact(&mut bytes[..length]).await?;
            let put = Request::Put {
                path: staging.clone(),
                offset,
                mode: None,
            };
            let (
                Reply::Wrote {
                    offset: written_at,
                    written,
                    ..
                },
                _,
            ) = request(client, put, &bytes[..length]).await?
            else {
                bail!("Invalid upload response")
            };
            ensure!(
                written_at == offset && written == length as u64,
                "Incomplete upload response"
            );
            offset += written;
            progress.report(offset, size);
        }
        let finished = source.metadata().await?;
        ensure!(
            finished.len() == size && finished.modified().ok() == metadata.modified().ok(),
            "The local file changed during upload"
        );
        if let Some(expected) = &digest {
            let (staged, actual) = remote_digest(client, &staging, None).await?;
            ensure!(
                staged.size == size && &actual == expected,
                "The uploaded file failed its SHA-256 verification"
            );
        }
        progress.check()?;
        path_request(
            client,
            Request::PublishUpload {
                from: staging.clone(),
                to: target,
            },
        )
        .await
    }
    .await;
    if result.is_err() {
        // A dropped link or revoked grant can prevent cleanup. The staging
        // name is unique, and the requested destination was never truncated.
        let _ = client
            .call(
                &Request::Remove {
                    path: staging,
                    recursive: false,
                },
                &[],
                Duration::from_secs(3),
            )
            .await;
    }
    result
}

async fn upload_resumable(
    client: &Client,
    id: &str,
    target: &str,
    source: &mut tokio::fs::File,
    original: SourceVersion,
    digest: Option<&str>,
    progress: &mut Progress<'_>,
) -> Result<bool> {
    let result: Result<bool> = async {
        progress.check()?;
        let response = request(
            client,
            Request::BeginUploadResume {
                id: id.into(),
                target: target.into(),
                size: original.size,
                version: match digest {
                    Some(value) => format!("sha256:{value}"),
                    None => original
                        .version
                        .clone()
                        .context("Local file version is unavailable")?,
                },
            },
            &[],
        )
        .await?
        .0;
        let mut offset = match response {
            Reply::UploadOffset(offset) => offset,
            Reply::UploadResumeUnavailable => return Ok(false),
            _ => bail!("Invalid upload checkpoint response"),
        };
        ensure!(offset <= original.size, "Invalid upload checkpoint");
        if digest.is_some() && offset > 0 {
            let (reply, _) = request(client, Request::UploadDigest { id: id.into() }, &[]).await?;
            let Reply::UploadDigest {
                offset: verified,
                sha256,
            } = reply
            else {
                bail!("Invalid upload checkpoint fingerprint");
            };
            ensure!(
                verified == offset && hash_local(source, offset, progress).await? == sha256,
                "The saved upload differs from its source. Start a new upload."
            );
        }
        progress.checkpoint(true).await;
        if offset == 0 && id != progress.id {
            progress.restarted().await;
        }
        source.seek(std::io::SeekFrom::Start(offset)).await?;
        progress.resume(offset, original.size).await;
        let mut bytes = vec![0; CHUNK];
        while offset < original.size {
            progress.check()?;
            let length = (original.size - offset).min(CHUNK as u64) as usize;
            source.read_exact(&mut bytes[..length]).await?;
            let Reply::UploadOffset(written) = request(
                client,
                Request::WriteUploadResume {
                    id: id.into(),
                    offset,
                },
                &bytes[..length],
            )
            .await?
            .0
            else {
                bail!("Invalid upload response")
            };
            ensure!(
                written == offset + length as u64,
                "Incomplete upload response"
            );
            offset = written;
            progress.report(offset, original.size);
        }
        let metadata = source.metadata().await?;
        ensure!(
            metadata.len() == original.size
                && boundary_session::tools::file_version(&metadata) == original.version,
            "The local file changed during upload. Start a new upload."
        );
        progress.check()?;
        path_request(client, Request::FinishUploadResume { id: id.into() }).await?;
        Ok(true)
    }
    .await;
    if client.is_connected()
        && result.as_ref().is_err_and(|error| {
            error.is::<UploadConflict>()
                || (progress.cancel.is_cancelled()
                    && !progress.keep_checkpoints.load(Ordering::Acquire))
        })
    {
        let _ = client
            .call(
                &Request::CancelUploadResume { id: id.into() },
                &[],
                Duration::from_secs(3),
            )
            .await;
    }
    result
}

async fn download(
    client: &Client,
    remote: &str,
    local_dir: &Path,
    resume: DownloadResume,
    progress: &mut Progress<'_>,
) -> Result<()> {
    let DownloadResume {
        store,
        scope,
        partial,
        retry,
    } = resume;
    let name = match &scope.destination_name {
        Some(name) => name.clone(),
        None => path::remote_file_name(remote)?,
    };
    let target = path::safe_local_join(local_dir, &name)?;
    let checkpoint_id = retry.as_deref().unwrap_or(progress.id);
    let lease = if client.supports_file_integrity() {
        store
            .journal
            .as_ref()
            .map(|journal| journal.lease(checkpoint_id))
            .transpose()?
    } else {
        None
    };
    let restored = match &lease {
        Some(lease) => lease.restore(&scope)?,
        None => None,
    };
    let partial = restored
        .map(|saved| PartialDownload {
            output: tokio::fs::File::from_std(saved.file),
            staging: Staging::Durable(saved.entry),
            offset: saved.offset,
            source: Some(saved.source),
            digest: Some(saved.digest),
        })
        .or(partial);
    // A crash can occur after publishing the file but before the queue sees
    // its completion. A retry can acknowledge the exact file already there.
    match tokio::fs::symlink_metadata(&target).await {
        Ok(metadata) => {
            if retry.is_none() || !client.supports_file_integrity() || !metadata.is_file() {
                return Err(DownloadConflict(name).into());
            }
            let (source, expected) = match partial.as_ref() {
                Some(PartialDownload {
                    source: Some(source),
                    digest: Some(sha256),
                    ..
                }) => (source.clone(), sha256.clone()),
                _ => remote_digest(client, remote, None).await?,
            };
            let mut existing = tokio::fs::File::open(&target).await?;
            if existing.metadata().await?.len() != source.size
                || hash_local(&mut existing, source.size, progress).await? != expected
                || existing.metadata().await?.len() != source.size
            {
                return Err(DownloadConflict(name).into());
            }
            progress.start(name, source.size, Direction::Download).await;
            if let Some(PartialDownload {
                output,
                staging: Staging::Durable(entry),
                ..
            }) = partial
            {
                drop(output);
                entry.remove();
            }
            return Ok(());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let mut partial = match partial {
        Some(partial) => partial,
        None => {
            let (file, staging) = tempfile::Builder::new()
                .prefix(".oraxdesk-")
                .suffix(".part")
                .tempfile_in(local_dir)?
                .into_parts();
            PartialDownload {
                output: tokio::fs::File::from_std(file),
                staging: Staging::Temporary(staging),
                offset: 0,
                source: None,
                digest: None,
            }
        }
    };
    ensure!(
        partial.output.metadata().await?.len() == partial.offset,
        "The local partial download was changed"
    );
    let result = async {
        if client.supports_file_integrity() {
            if partial.digest.is_none() {
                let (source, digest) = remote_digest(client, remote, None).await?;
                ensure!(
                    partial.source.as_ref().is_none_or(|old| old == &source),
                    "The remote file changed. Start a new download."
                );
                partial.source = Some(source);
                partial.digest = Some(digest);
            }
            if partial.offset == 0 && matches!(&partial.staging, Staging::Temporary(_)) {
                if let (Some(lease), Some(source), Some(digest)) =
                    (&lease, &partial.source, &partial.digest)
                {
                    match lease.create(&scope, source, digest) {
                        Ok(Some((entry, file))) => {
                            partial.output = tokio::fs::File::from_std(file);
                            partial.staging = Staging::Durable(entry);
                        }
                        Ok(None) => {}
                        Err(error) => {
                            tracing::warn!("Could not retain download checkpoint: {error:#}")
                        }
                    }
                }
            }
            if partial.offset > 0 {
                let (source, expected) =
                    remote_digest(client, remote, Some(partial.offset)).await?;
                ensure!(
                    partial.source.as_ref() == Some(&source)
                        && hash_local(&mut partial.output, partial.offset, progress).await?
                            == expected,
                    "The saved download differs from its source. Start a new download."
                );
            }
        }
        progress
            .checkpoint(matches!(&partial.staging, Staging::Durable(_)))
            .await;
        receive_download(
            client,
            remote,
            name.clone(),
            &mut partial,
            progress,
            retry.is_some(),
        )
        .await?;
        if let (Staging::Temporary(_), Some(expected)) = (&partial.staging, &partial.digest) {
            ensure!(
                hash_local(&mut partial.output, partial.offset, progress).await? == *expected,
                "The downloaded file failed its SHA-256 verification"
            );
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;
    if let Err(error) = result {
        let interrupted = error.is::<TransferInterrupted>();
        if matches!(&partial.staging, Staging::Durable(_)) {
            let preserve = interrupted
                || (progress.cancel.is_cancelled()
                    && progress.keep_checkpoints.load(Ordering::Acquire));
            if !preserve {
                drop(partial.output);
                if let Staging::Durable(entry) = partial.staging {
                    entry.remove();
                }
            }
        } else if interrupted
            && !progress.cancel.is_cancelled()
            && partial.output.flush().await.is_ok()
        {
            store.save(checkpoint_id, scope, partial);
        }
        return Err(error);
    }
    partial.output.sync_all().await?;
    progress.check()?;
    let temporary = match partial.staging {
        Staging::Temporary(path) => {
            drop(partial.output);
            path
        }
        Staging::Durable(entry) => {
            let (file, path) = tempfile::Builder::new()
                .prefix(".oraxdesk-")
                .suffix(".part")
                .tempfile_in(local_dir)?
                .into_parts();
            let mut output = tokio::fs::File::from_std(file);
            partial.output.seek(std::io::SeekFrom::Start(0)).await?;
            let mut remaining = partial.offset;
            let mut hash = Sha256::new();
            let mut buffer = vec![0; CHUNK];
            while remaining > 0 {
                progress.check()?;
                let count = remaining.min(buffer.len() as u64) as usize;
                partial.output.read_exact(&mut buffer[..count]).await?;
                hash.update(&buffer[..count]);
                output.write_all(&buffer[..count]).await?;
                remaining -= count as u64;
            }
            let actual = format!("{:x}", hash.finalize());
            if partial.digest.as_deref() != Some(actual.as_str()) {
                drop(partial.output);
                entry.remove();
                bail!("The downloaded file failed its SHA-256 verification");
            }
            output.sync_all().await?;
            drop(output);
            drop(partial.output);
            progress.check()?;
            let result = publish_download(path, &target, name);
            if result.is_ok()
                || result
                    .as_ref()
                    .is_err_and(|error| error.is::<DownloadConflict>())
            {
                entry.remove();
            }
            return result;
        }
    };
    publish_download(temporary, &target, name)
}

fn publish_download(path: tempfile::TempPath, target: &Path, name: String) -> Result<()> {
    match path.persist_noclobber(target) {
        Ok(()) => Ok(()),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(DownloadConflict(name).into())
        }
        Err(error) => Err(error).context("Could not save the download"),
    }
}

async fn receive_download(
    client: &Client,
    remote: &str,
    name: String,
    partial: &mut PartialDownload,
    progress: &mut Progress<'_>,
    retried: bool,
) -> Result<()> {
    let mut started = false;
    loop {
        progress.check()?;
        ensure!(
            client.files_allowed(),
            "The remote computer must allow file transfers"
        );
        let offset = partial.offset;
        let get = Request::Get {
            path: remote.to_string(),
            offset,
            length: CHUNK as u64,
        };
        let (
            Reply::Window {
                offset: read_at,
                size: reported,
                version,
                ..
            },
            bytes,
        ) = request(client, get, &[]).await?
        else {
            bail!("Invalid download response")
        };
        let source = SourceVersion {
            size: reported,
            version,
        };
        let expected = reported.saturating_sub(offset).min(CHUNK as u64) as usize;
        ensure!(
            partial
                .source
                .as_ref()
                .is_none_or(|previous| previous == &source)
                && read_at == offset
                && offset <= reported
                && bytes.len() == expected,
            "The remote file changed or returned an incomplete download"
        );
        partial.source = Some(source);
        if !started {
            progress
                .start(name.clone(), reported, Direction::Download)
                .await;
            if retried && offset == 0 {
                progress.restarted().await;
            }
            progress.resume(offset, reported).await;
            started = true;
        }
        progress.check()?;
        partial.output.write_all(&bytes).await?;
        partial.offset += bytes.len() as u64;
        progress.report(partial.offset, reported);
        if partial.offset == reported {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_download_checkpoint_is_scoped_and_consumed_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (file, staging) = tempfile::NamedTempFile::new_in(dir.path())?.into_parts();
        let path = staging.to_path_buf();
        let scope = |window: &str, peer: &str| DownloadScope {
            window: window.into(),
            peer: peer.into(),
            remote: "/source".into(),
            directory: dir.path().into(),
            destination_name: None,
        };
        let store = DownloadCheckpoints::default();
        store.save(
            "retry",
            scope("one", "peer"),
            PartialDownload {
                output: tokio::fs::File::from_std(file),
                staging: Staging::Temporary(staging),
                offset: 20,
                source: Some(SourceVersion {
                    size: 30,
                    version: Some("v1".into()),
                }),
                digest: None,
            },
        );
        assert!(store.take(&scope("two", "peer"), Some("retry")).is_err());
        assert!(store.take(&scope("one", "other"), Some("retry")).is_err());
        let retained = store
            .take(&scope("one", "peer"), Some("retry"))
            .unwrap()
            .unwrap();
        assert_eq!(retained.offset, 20);
        assert!(store
            .take(&scope("one", "peer"), Some("retry"))
            .unwrap()
            .is_none());
        drop(retained);
        assert!(!path.exists());
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_partial_download_resumes_and_rejects_a_changed_source() -> Result<()> {
        use boundary_session::{unattended, Desktop, Event, Frame, HostOptions, Input};
        async fn connected(viewer: &mut boundary_session::Session) -> Result<Client> {
            loop {
                match viewer.events.recv().await {
                    Some(Event::Connected { .. }) => {
                        return viewer.tools().context("Missing file client");
                    }
                    Some(Event::Finished(result)) => bail!("Test session ended: {result:?}"),
                    None => bail!("Test session ended"),
                    _ => {}
                }
            }
        }
        struct Screen;
        impl Desktop for Screen {
            fn capture(&mut self) -> Result<Frame> {
                Ok(Frame {
                    captured_ms: None,
                    width: 1,
                    height: 1,
                    rgba: vec![0; 4],
                })
            }
            fn input(&mut self, _: Input) -> Result<()> {
                Ok(())
            }
            fn release(&mut self) {}
        }
        tokio::time::timeout(Duration::from_secs(60), async {
            let source_dir = tempfile::tempdir()?;
            let destination = tempfile::tempdir()?;
            let path = source_dir.path().join("source.bin");
            let content = [vec![17; CHUNK], vec![41; CHUNK * 31], vec![93; 19]].concat();
            std::fs::write(&path, &content)?;
            let source = remote_path(path.to_string_lossy().into_owned());
            let key = unattended::SecretKey::generate();
            let access_path = source_dir.path().join("access.json");
            let mut access = unattended::Access::default();
            access.enabled = true;
            let peer = key.public().to_string();
            access.trust(&peer, "Helper", false)?;
            assert!(access.allow_tools(&peer, true));
            access.save(&access_path)?;
            let options = HostOptions { relay: false, ..Default::default() };
            let mut listener = unattended::listen(options.clone(), unattended::SecretKey::generate(), access_path, || Ok(Box::new(Screen)));
            let Some(unattended::Notice::Ready { address, .. }) = listener.notices.recv().await else {
                bail!("Test listener did not start");
            };
            let connect = || unattended::connect_to_with_tools(
                Ok(address.clone()), "Helper".into(), None, key.clone(), options.clone(),
            );
            let mut viewer = connect();
            let client = connected(&mut viewer).await?;
            let journal_dir = tempfile::tempdir()?;
            let store = DownloadCheckpoints::with_directory(journal_dir.path().to_path_buf());
            let original_modified = std::fs::metadata(&path)?.modified()?;
            let seed = async |id: &'static str, corrupt_prefix: bool, destination_name: Option<&str>| {
                let (_, mut bytes) = request(&client, Request::Get { path: source.clone(), offset: 0, length: CHUNK as u64 }, &[]).await?;
                let (stamp, digest) = remote_digest(&client, &source, None).await?;
                let resume = store.prepare(&client, "window", &source, destination.path(), None, destination_name).map_err(anyhow::Error::msg)?;
                let lease = store.journal.as_ref().unwrap().lease(id)?;
                let (_, file) = lease.create(&resume.scope, &stamp, &digest)?.context("Missing journal")?;
                if corrupt_prefix { bytes[0] ^= 0xff; }
                let mut output = tokio::fs::File::from_std(file);
                output.write_all(&bytes).await?;
                output.sync_all().await?;
                Ok::<_, anyhow::Error>(())
            };
            const READY: &str = "00000000-0000-4000-8000-000000000001";
            const CHANGED: &str = "00000000-0000-4000-8000-000000000002";
            const TAMPERED: &str = "00000000-0000-4000-8000-000000000003";
            const RENAMED: &str = "00000000-0000-4000-8000-000000000004";
            seed(READY, false, None).await?;
            seed(CHANGED, false, None).await?;
            seed(TAMPERED, true, None).await?;
            seed(RENAMED, false, Some("source (1).bin")).await?;
            drop(store);
            let upload_source = destination.path().join("upload.bin");
            let upload_data = content.as_slice();
            std::fs::write(&upload_source, upload_data)?;
            let upload_target = source_dir.path().join("upload.bin");
            let alternate_name = "upload (1).bin";
            let alternate_target = source_dir.path().join(alternate_name);
            std::fs::write(&upload_target, b"existing remote file")?;
            let upload_id = "76e81340-9fa9-4853-8116-c7b58d34aefa";
            let version = format!("sha256:{:x}", Sha256::digest(upload_data));
            let (reply, _) = request(&client, Request::BeginUploadResume {
                id: upload_id.into(), target: remote_path(alternate_target.to_string_lossy().into_owned()),
                size: upload_data.len() as u64, version,
            }, &[]).await?;
            assert!(matches!(reply, Reply::UploadOffset(0)));
            let (reply, _) = request(&client, Request::WriteUploadResume { id: upload_id.into(), offset: 0 }, &upload_data[..3]).await?;
            assert!(matches!(reply, Reply::UploadOffset(3)));
            drop(client);
            viewer.stop();
            drop(viewer);
            let mut viewer = connect();
            let client = connected(&mut viewer).await?;
            let store = DownloadCheckpoints::with_directory(journal_dir.path().to_path_buf());
            let (upload_events, mut events) = mpsc::channel(16);
            let upload_cancel = CancellationToken::new();
            let keep_checkpoints = AtomicBool::new(false);
            let mut upload_progress = Progress {
                tx: &upload_events, cancel: &upload_cancel, id: "upload retry", throttle: ProgressThrottle::new(8),
                keep_checkpoints: &keep_checkpoints,
            };
            let upload_dir = remote_path(source_dir.path().to_string_lossy().into_owned());
            upload(&client, &upload_source, &upload_dir, Some(alternate_name), upload_id, &mut upload_progress).await?;
            assert_eq!(std::fs::read(&alternate_target)?, upload_data);
            assert!(matches!(events.try_recv(), Ok(TransferEvent::Started { .. })));
            assert!(matches!(
                events.try_recv(),
                Ok(TransferEvent::Checkpoint { available: true, .. })
            ));
            assert!(matches!(events.try_recv(), Ok(TransferEvent::Progress { transferred: 3, .. })));
            let conflict_id = "76e81340-9fa9-4853-8116-c7b58d34aeba";
            let conflict = upload(&client, &upload_source, &upload_dir, None, conflict_id, &mut upload_progress)
                .await.unwrap_err();
            assert!(conflict.is::<UploadConflict>(), "{conflict:#}");
            assert_eq!(std::fs::read(&upload_target)?, b"existing remote file");
            let checkpoint = |id| store.prepare(&client, "new-window", &source, destination.path(), Some(id), None)
                .map_err(anyhow::Error::msg);
            let resume = checkpoint(READY)?;
            let changed = checkpoint(CHANGED)?;
            let (tx, mut rx) = mpsc::channel(256);
            let cancel = CancellationToken::new();
            let mut progress = Progress { tx: &tx, cancel: &cancel, id: "00000000-0000-4000-8000-000000000005", throttle: ProgressThrottle::new(8), keep_checkpoints: &keep_checkpoints };
            let damaged = download(&client, &source, destination.path(), checkpoint(TAMPERED)?, &mut progress)
                .await.unwrap_err();
            assert!(damaged.to_string().contains("saved download differs"));
            download(&client, &source, destination.path(), resume, &mut progress).await?;
            let target = destination.path().join("source.bin");
            assert_eq!(std::fs::read(&target)?, content);
            assert!(matches!(
                rx.try_recv(),
                Ok(TransferEvent::Checkpoint { available: true, .. })
            ));
            assert!(matches!(rx.try_recv(), Ok(TransferEvent::Started { .. })));
            assert!(matches!(rx.try_recv(), Ok(TransferEvent::Progress { transferred, .. }) if transferred == CHUNK as u64));
            assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|event| matches!(
                event, TransferEvent::Progress { transferred, total, .. }
                    if transferred == content.len() as u64 && total == transferred
            )));
            download(&client, &source, destination.path(), checkpoint(READY)?, &mut progress).await?;
            assert_eq!(std::fs::read(&target)?, content);
            let alternate = store.prepare(&client, "new-window", &source, destination.path(), Some(RENAMED), Some("source (1).bin"))
                .map_err(anyhow::Error::msg)?;
            std::fs::write(&target, b"existing local file")?;
            let initial = store.prepare(&client, "new-window", &source, destination.path(), None, None)
                .map_err(anyhow::Error::msg)?;
            let conflict = download(&client, &source, destination.path(), initial, &mut progress)
                .await.unwrap_err();
            assert!(conflict.is::<DownloadConflict>(), "{conflict:#}");
            let (_, staging) = tempfile::NamedTempFile::new_in(destination.path())?.into_parts();
            let conflict = publish_download(staging, &target, "source.bin".into()).unwrap_err();
            assert!(conflict.is::<DownloadConflict>(), "{conflict:#}");
            download(&client, &source, destination.path(), alternate, &mut progress).await?;
            assert_eq!(std::fs::read(&target)?, b"existing local file");
            assert_eq!(std::fs::read(destination.path().join("source (1).bin"))?, content);
            std::fs::remove_file(&target)?;
            let mut edited = content;
            *edited.last_mut().unwrap() ^= 0xff;
            std::fs::write(&path, edited)?;
            std::fs::OpenOptions::new().write(true).open(&path)?
                .set_times(std::fs::FileTimes::new().set_modified(original_modified))?;
            let mismatch = download(&client, &source, destination.path(), changed, &mut progress).await.unwrap_err();
            assert!(mismatch.to_string().contains("failed its SHA-256 verification"), "{mismatch:#}");
            assert!(!target.exists());
            Ok(())
        }).await?
    }
}
