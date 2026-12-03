use super::{MAX_WINDOW, Reply, Request, hash_prefix, home, resolve, shown};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashMap,
    io::{Seek, SeekFrom, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub const MAX_RESUMABLE_UPLOAD_SIZE: u64 = 16 * 1024 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(30 * 60);
const MAX_RECORDS: usize = 32;
const MAX_COMPLETED_RECORDS: usize = 512;

/// Owned by the listening endpoint. A fresh authorized connection from the
/// same helper may reattach to staging, while stopping the listener drops it.
#[derive(Default)]
pub(crate) struct ResumableUploads(Mutex<HashMap<(iroh::EndpointId, String), Arc<Upload>>>);

struct Upload {
    target: PathBuf,
    size: u64,
    version: String,
    state: Mutex<UploadState>,
}

struct UploadState {
    staged: Option<tempfile::NamedTempFile>,
    written: u64,
    touched: Instant,
    cancelled: bool,
}

impl ResumableUploads {
    pub(crate) fn expire(&self) {
        if let Ok(mut uploads) = self.0.try_lock() {
            uploads.retain(|_, upload| {
                upload
                    .state
                    .try_lock()
                    .map_or(true, |state| state.touched.elapsed() < TTL)
            });
        }
    }

    pub(crate) fn answer(
        &self,
        peer: iroh::EndpointId,
        request: Request,
        body: &[u8],
    ) -> Result<Reply> {
        let id = match &request {
            Request::BeginUploadResume { id, .. }
            | Request::WriteUploadResume { id, .. }
            | Request::UploadDigest { id }
            | Request::FinishUploadResume { id }
            | Request::CancelUploadResume { id } => id,
            _ => bail!("Invalid resumable upload request"),
        };
        ensure!(
            id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'),
            "Invalid upload identifier"
        );
        let key = (peer, id.clone());
        let mut uploads = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Upload state is unavailable"))?;
        uploads.retain(|_, upload| {
            upload
                .state
                .try_lock()
                .map_or(true, |state| state.touched.elapsed() < TTL)
        });
        if let Request::BeginUploadResume {
            target,
            size,
            version,
            ..
        } = request
        {
            ensure!(
                size <= MAX_RESUMABLE_UPLOAD_SIZE && !version.is_empty() && version.len() <= 128,
                "Invalid resumable upload source"
            );
            if let Some(hash) = version.strip_prefix("sha256:") {
                ensure!(
                    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                    "Invalid upload fingerprint"
                );
            }
            let target = resolve(&home()?, &target);
            let name = target.file_name().context("Invalid upload destination")?;
            let directory = target
                .parent()
                .context("Invalid upload folder")?
                .canonicalize()?;
            let target = directory.join(name);
            if let Some(upload) = uploads.get(&key).cloned() {
                drop(uploads);
                ensure!(
                    upload.target == target && upload.size == size && upload.version == version,
                    "The local file or its destination changed. Start a new upload."
                );
                let mut state = upload
                    .state
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Upload state is unavailable"))?;
                state.touched = Instant::now();
                return Ok(Reply::UploadOffset(state.written));
            }
            // An acknowledged publish is cached, so a lost final response does
            // not create a second file. Completed records consume no quota bytes.
            let (pending, reserved) = uploads
                .values()
                .filter(|upload| {
                    upload
                        .state
                        .try_lock()
                        .map_or(true, |state| state.staged.is_some())
                })
                .fold((0, 0u64), |(n, bytes), upload| (n + 1, bytes + upload.size));
            if pending >= MAX_RECORDS || reserved + size > MAX_RESUMABLE_UPLOAD_SIZE {
                return Ok(Reply::UploadResumeUnavailable);
            }
            match std::fs::symlink_metadata(&target) {
                Ok(_) => anyhow::bail!(super::UPLOAD_DESTINATION_EXISTS),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            let staged = tempfile::Builder::new()
                .prefix(".oraxdesk-")
                .suffix(".part")
                .tempfile_in(directory)?;
            uploads.insert(
                key,
                Arc::new(Upload {
                    target,
                    size,
                    version,
                    state: Mutex::new(UploadState {
                        staged: Some(staged),
                        written: 0,
                        touched: Instant::now(),
                        cancelled: false,
                    }),
                }),
            );
            return Ok(Reply::UploadOffset(0));
        }

        let upload = uploads
            .get(&key)
            .cloned()
            .context("The upload checkpoint is unavailable")?;
        if matches!(&request, Request::CancelUploadResume { .. }) {
            uploads.remove(&key);
            drop(uploads);
            let mut state = upload
                .state
                .lock()
                .map_err(|_| anyhow::anyhow!("Upload state is unavailable"))?;
            let target = shown(&upload.target);
            state.cancelled = true;
            state.staged.take();
            drop(state);
            return Ok(Reply::Path(target));
        }
        drop(uploads);
        let mut state = upload
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("Upload state is unavailable"))?;
        ensure!(!state.cancelled, "The upload was cancelled");
        state.touched = Instant::now();
        match request {
            Request::WriteUploadResume { offset, .. } => {
                ensure!(
                    !body.is_empty()
                        && body.len() as u64 <= MAX_WINDOW
                        && offset == state.written
                        && body.len() as u64 <= upload.size.saturating_sub(offset),
                    "Invalid upload window"
                );
                let file = state
                    .staged
                    .as_mut()
                    .context("The upload is already complete")?
                    .as_file_mut();
                file.seek(SeekFrom::Start(offset))?;
                file.write_all(body)?;
                state.written += body.len() as u64;
                Ok(Reply::UploadOffset(state.written))
            }
            Request::UploadDigest { .. } => {
                let offset = state.written;
                let sha256 = if let Some(staged) = state.staged.as_mut() {
                    ensure!(
                        staged.as_file().metadata()?.len() == offset,
                        "Staged upload length changed"
                    );
                    hash_prefix(staged.as_file_mut(), offset)?
                } else {
                    upload
                        .version
                        .strip_prefix("sha256:")
                        .context("No verified upload fingerprint")?
                        .into()
                };
                Ok(Reply::UploadDigest { offset, sha256 })
            }
            Request::FinishUploadResume { .. } => {
                ensure!(state.written == upload.size, "The upload is incomplete");
                if let Some(staged) = state.staged.as_mut() {
                    if let Some(expected) = upload.version.strip_prefix("sha256:") {
                        ensure!(
                            staged.as_file().metadata()?.len() == upload.size
                                && hash_prefix(staged.as_file_mut(), upload.size)? == expected,
                            "The uploaded file failed its SHA-256 verification"
                        );
                    }
                    staged.as_file().sync_all()?;
                }
                if let Some(staged) = state.staged.take() {
                    if let Err(error) = staged.persist_noclobber(&upload.target) {
                        state.staged = Some(error.file);
                        return Err(super::upload_publish_error(error.error, &upload.target));
                    }
                }
                let target = shown(&upload.target);
                drop(state);
                let mut uploads = self
                    .0
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Upload state is unavailable"))?;
                if uploads.len() > MAX_COMPLETED_RECORDS {
                    let oldest = uploads
                        .iter()
                        .filter(|(candidate, _)| **candidate != key)
                        .filter_map(|(key, upload)| {
                            let state = upload.state.try_lock().ok()?;
                            state.staged.is_none().then_some((key, state.touched))
                        })
                        .min_by_key(|(_, time)| *time)
                        .map(|(key, _)| key.clone());
                    if let Some(oldest) = oldest {
                        uploads.remove(&oldest);
                    }
                }
                Ok(Reply::Path(target))
            }
            _ => bail!("Invalid resumable upload request"),
        }
    }
}
