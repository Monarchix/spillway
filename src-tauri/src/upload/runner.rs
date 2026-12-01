//! Run one upload: compare, create folders, then send files resumably.
//!
//! Pause and Stop both cancel the same token; the difference is decided by the
//! caller afterwards. Pause leaves every session URI and confirmed offset in the
//! manifest, so the next start continues mid-file. Stop additionally discards
//! them. That keeps this module ignorant of which one the user pressed, which is
//! exactly as much as it needs to know.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::{mpsc, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::drive::client::{jittered, DriveClient, DriveError};
use crate::drive::model::DriveId;
use crate::engine::scheduler::JobHandle;
use crate::store::uploads::{self, UploadFile};
use crate::upload::plan::{self, LocalFile};
use crate::upload::protocol::{next_len, ChunkOutcome};
use crate::upload::remote;

/// Transient failures tolerated per file before it is reported. Each retry first
/// asks the server what it holds, so a retry never resends confirmed bytes.
const MAX_CHUNK_ATTEMPTS: u32 = 7;

/// Consecutive answers that moved nothing before giving up on a file. A server
/// that keeps accepting chunks without advancing would otherwise loop forever.
const MAX_STALLS: u32 = 3;

const PROGRESS_TICK: Duration = Duration::from_millis(200);

pub struct UploadContext {
    pub client: DriveClient,
    pub conn: Arc<Mutex<Connection>>,
    pub upload_id: i64,
    pub local_root: PathBuf,
    /// Only these paths (relative to `local_root`) go up. `None` means the whole
    /// folder.
    pub only_files: Option<Vec<String>>,
    pub dest: DriveId,
    pub chunk: u64,
    pub file_concurrency: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Walking the local folder and the destination.
    Comparing,
    /// Making the destination's folder structure match.
    CreatingFolders,
    Uploading,
}

#[derive(Debug, Clone, Serialize)]
pub struct UploadProgress {
    pub phase: Phase,
    pub total_files: u64,
    pub done_files: u64,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub bytes_per_sec: u64,
    pub active_files: u64,
    /// Already in the destination; nothing to send.
    pub already_there: u64,
}

#[derive(Debug, Clone)]
pub struct UploadFailure {
    pub rel_path: String,
    pub error: String,
}

/// Run a short database operation off the async workers. Every write here is
/// tiny, but a `std::sync::Mutex` held inside an async task parks the whole
/// worker thread — the mistake that once froze a running download solid.
async fn db<T, F>(conn: &Arc<Mutex<Connection>>, f: F) -> Result<T, anyhow::Error>
where
    T: Send + 'static,
    F: FnOnce(&Connection) -> Result<T, crate::store::db::DbError> + Send + 'static,
{
    let conn = Arc::clone(conn);
    tokio::task::spawn_blocking(move || {
        let guard = conn
            .lock()
            .map_err(|_| anyhow::anyhow!("manifest lock poisoned"))?;
        Ok(f(&guard)?)
    })
    .await?
}

fn local_path(root: &Path, rel: &str) -> PathBuf {
    root.join(&*crate::fsops::paths::native_rel(rel))
}

/// Execute an upload. Returns the files that failed for reasons other than
/// being paused or stopped.
pub async fn run(
    ctx: Arc<UploadContext>,
    handle: JobHandle,
    progress: mpsc::Sender<UploadProgress>,
) -> Result<Vec<UploadFailure>, anyhow::Error> {
    let cancel = handle.cancel.clone();
    let report = |phase: Phase| UploadProgress {
        phase,
        total_files: 0,
        done_files: 0,
        total_bytes: 0,
        done_bytes: 0,
        bytes_per_sec: 0,
        active_files: 0,
        already_there: 0,
    };
    let _ = progress.send(report(Phase::Comparing)).await;

    let root = ctx.local_root.clone();
    let only = ctx.only_files.clone();
    let picked = only.clone().unwrap_or_default();
    let local: Vec<LocalFile> = tokio::task::spawn_blocking(move || match only {
        Some(picked) => Ok(crate::fsops::local_scan::stat_files(&root, &picked)),
        None => crate::fsops::local_scan::scan_folder(&root),
    })
    .await??
    .into_iter()
    .map(|e| LocalFile {
        rel_path: e.rel,
        size: e.size,
    })
    .collect();

    let Some(remote) = remote::index(&ctx.client, &ctx.dest, &cancel).await? else {
        return Ok(Vec::new());
    };
    let plan = plan::build(&local, &remote);
    let already_there = plan.already_there.len() as u64;

    let (upload_id, todo_list, done_list) = (
        ctx.upload_id,
        plan.to_upload.clone(),
        plan.already_there.clone(),
    );
    let todo = db(&ctx.conn, move |c| {
        uploads::reconcile(c, upload_id, &todo_list, &done_list)
    })
    .await?;

    let folders = create_folders(&ctx, &remote.folders, &plan.folders_to_create, &cancel).await?;
    let Some(folders) = folders else {
        return Ok(Vec::new());
    };
    let folders = Arc::new(folders);

    let total_bytes: u64 = todo.iter().map(|f| f.size).sum();
    // The bar starts where the last run left off, not at zero — the bytes a
    // session already holds are genuinely uploaded.
    handle
        .done_bytes
        .store(todo.iter().map(resumable_from).sum(), Ordering::Relaxed);
    let done_files = Arc::new(AtomicU64::new(0));
    let reporter = spawn_reporter(
        progress,
        handle.clone(),
        Arc::clone(&done_files),
        todo.len() as u64,
        total_bytes,
        already_there,
    );

    let permits = Arc::new(Semaphore::new(ctx.file_concurrency.max(1)));
    // A picked file that vanished after selection is reported, not dropped: an
    // upload of files that are all gone would otherwise end as a clean success.
    let found: std::collections::HashSet<&str> =
        local.iter().map(|f| f.rel_path.as_str()).collect();
    let missing: Vec<UploadFailure> = picked
        .iter()
        .filter(|rel| !found.contains(rel.as_str()))
        .map(|rel| UploadFailure {
            rel_path: rel.clone(),
            error: "this file is no longer on this computer".into(),
        })
        .collect();
    let failures = Arc::new(Mutex::new(missing));
    let mut tasks = Vec::with_capacity(todo.len());

    for file in todo {
        let ctx = Arc::clone(&ctx);
        let handle = handle.clone();
        let folders = Arc::clone(&folders);
        let permits = Arc::clone(&permits);
        let failures = Arc::clone(&failures);
        let done_files = Arc::clone(&done_files);

        tasks.push(tokio::spawn(async move {
            let Ok(_permit) = permits.acquire_owned().await else {
                return;
            };
            if handle.cancel.is_cancelled() {
                return;
            }
            handle.active.fetch_add(1, Ordering::Relaxed);
            let token = handle.begin_file(&file.rel_path);

            let result = upload_one(&ctx, &file, &folders, &handle.done_bytes, &token).await;
            let (file_id, rel) = (file.id, file.rel_path.clone());
            match result {
                Ok(()) => {}
                Err(_) if token.is_cancelled() => {
                    // Paused or stopped. The session and confirmed offset are
                    // already saved; putting the row back to pending is all the
                    // resume needs.
                    let _ = db(&ctx.conn, move |c| {
                        uploads::set_state(c, file_id, "pending")
                    })
                    .await;
                }
                Err(e) => {
                    tracing::error!(path = %rel, error = ?e, "upload failed");
                    let msg = format!("{e:#}");
                    let stored = msg.clone();
                    let _ = db(&ctx.conn, move |c| {
                        uploads::mark_failed(c, file_id, &stored)
                    })
                    .await;
                    if let Ok(mut f) = failures.lock() {
                        f.push(UploadFailure {
                            rel_path: rel.clone(),
                            error: msg,
                        });
                    }
                }
            }

            handle.end_file(&rel);
            handle.active.fetch_sub(1, Ordering::Relaxed);
            done_files.fetch_add(1, Ordering::Relaxed);
        }));
    }

    for t in tasks {
        let _ = t.await;
    }
    reporter.abort();

    let upload_id = ctx.upload_id;
    let _ = db(&ctx.conn, move |c| uploads::mark_run(c, upload_id)).await;
    Ok(failures.lock().map(|f| f.clone()).unwrap_or_default())
}

/// Create the missing folders, parents first, and return the full path → id map.
/// `Ok(None)` means cancelled partway.
async fn create_folders(
    ctx: &UploadContext,
    existing: &HashMap<String, String>,
    to_create: &[String],
    cancel: &CancellationToken,
) -> Result<Option<HashMap<String, String>>, anyhow::Error> {
    let mut ids = existing.clone();
    for dir in to_create {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let parent = ids
            .get(plan::parent_dir(dir))
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no parent folder for {dir}"))?;
        let id = ctx
            .client
            .create_folder(plan::leaf(dir), &DriveId::new(parent))
            .await
            .map_err(|e| anyhow::anyhow!("could not create folder {dir}: {e}"))?;
        ids.insert(dir.clone(), id.as_str().to_string());
    }
    Ok(Some(ids))
}

/// Where a file resumes from. An offset only means something alongside the
/// session it was confirmed under: a recorded count with no session — left by a
/// Stop that raced a chunk landing — belongs to nothing, and a new session
/// must begin at byte zero or Drive rejects every chunk.
fn resumable_from(file: &UploadFile) -> u64 {
    if file.session_uri.is_some() {
        file.sent.min(file.size)
    } else {
        0
    }
}

/// Move `counter` by the difference between two confirmed offsets. Signed,
/// because a server can report holding *less* than we last recorded — after a
/// session expires, for one.
fn shift(counter: &AtomicU64, from: u64, to: u64) {
    if to >= from {
        counter.fetch_add(to - from, Ordering::Relaxed);
    } else {
        let back = from - to;
        // A compare-exchange loop rather than `fetch_update`, which newer Rust
        // deprecates under a name older toolchains don't have.
        let mut cur = counter.load(Ordering::Relaxed);
        while let Err(seen) = counter.compare_exchange_weak(
            cur,
            cur.saturating_sub(back),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            cur = seen;
        }
    }
}

/// Send one file, resuming from whatever its session already holds.
async fn upload_one(
    ctx: &UploadContext,
    file: &UploadFile,
    folders: &HashMap<String, String>,
    done_bytes: &AtomicU64,
    cancel: &CancellationToken,
) -> Result<(), anyhow::Error> {
    let path = local_path(&ctx.local_root, &file.rel_path);
    let size = file.size;
    let file_id = file.id;

    // The planner measured this file moments ago; if it has changed since, the
    // session describes a different file. Better to say so than to upload a
    // mixture of both versions.
    let on_disk = tokio::fs::metadata(&path).await?.len();
    if on_disk != size {
        anyhow::bail!(
            "the file changed size while waiting to upload; it will go up on the next run"
        );
    }

    let parent = folders
        .get(plan::parent_dir(&file.rel_path))
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("destination folder missing"))?;
    let parent = DriveId::new(parent);
    let name = plan::leaf(&file.rel_path).to_string();

    db(&ctx.conn, move |c| {
        uploads::set_state(c, file_id, "uploading")
    })
    .await?;

    let mut offset = resumable_from(file);
    let mut session = file.session_uri.clone();

    // Our recorded offset can trail the server's by up to one chunk — a chunk can
    // land after the last time we wrote the number down. Ask rather than assume.
    if let Some(uri) = session.clone() {
        match ctx.client.query_upload(&uri, size).await {
            Ok(ChunkOutcome::Incomplete { next }) => {
                shift(done_bytes, offset, next);
                offset = next;
            }
            Ok(ChunkOutcome::Done { id, .. }) => {
                shift(done_bytes, offset, size);
                db(&ctx.conn, move |c| uploads::mark_complete(c, file_id, &id)).await?;
                return Ok(());
            }
            Err(DriveError::SessionExpired) => {
                shift(done_bytes, offset, 0);
                offset = 0;
                session = None;
            }
            // A network blip here is handled by the send loop's own retry,
            // which re-queries before resending anything.
            Err(e) => tracing::warn!(error = %e, "could not confirm upload offset; will retry"),
        }
    }

    let mut uri = match session {
        Some(u) => u,
        None => open_session(ctx, &name, &parent, size, file_id).await?,
    };

    let mut reader = tokio::fs::File::open(&path).await?;
    let mut attempts = 0u32;
    let mut stalls = 0u32;

    loop {
        if cancel.is_cancelled() {
            anyhow::bail!("cancelled");
        }

        let len = next_len(offset, size, ctx.chunk);
        let mut buf = vec![0u8; len as usize];
        if len > 0 {
            reader.seek(std::io::SeekFrom::Start(offset)).await?;
            reader.read_exact(&mut buf).await?;
        }

        let sent = tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("cancelled"),
            r = ctx.client.put_chunk(&uri, offset, buf, size) => r,
        };

        match sent {
            Ok(ChunkOutcome::Incomplete { next }) => {
                attempts = 0;
                stalls = if next <= offset { stalls + 1 } else { 0 };
                if stalls >= MAX_STALLS {
                    anyhow::bail!("Drive stopped accepting data for this file");
                }
                shift(done_bytes, offset, next);
                offset = next;
                db(&ctx.conn, move |c| uploads::set_sent(c, file_id, next)).await?;
            }
            Ok(ChunkOutcome::Done { id, size: stored }) => {
                // Drive reports the size it stored. A mismatch means a file that
                // looks uploaded but is not the one on disk — worth failing
                // loudly rather than leaving a truncated copy behind.
                if let Some(stored) = stored {
                    if stored != size {
                        anyhow::bail!("Drive stored {stored} bytes but the file has {size}");
                    }
                }
                shift(done_bytes, offset, size);
                db(&ctx.conn, move |c| uploads::mark_complete(c, file_id, &id)).await?;
                return Ok(());
            }
            Err(DriveError::SessionExpired) => {
                tracing::info!(path = %file.rel_path, "upload session expired; restarting file");
                shift(done_bytes, offset, 0);
                offset = 0;
                uri = open_session(ctx, &name, &parent, size, file_id).await?;
            }
            Err(e) if is_permanent_for_chunk(&e) => return Err(e.into()),
            Err(e) => {
                attempts += 1;
                if attempts >= MAX_CHUNK_ATTEMPTS {
                    return Err(anyhow::anyhow!("gave up after {attempts} attempts: {e}"));
                }
                tracing::warn!(attempt = attempts, error = %e, "chunk failed; checking what arrived");
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => anyhow::bail!("cancelled"),
                    _ = tokio::time::sleep(jittered(attempts)) => {}
                }
                // Resume from the server's count, not ours: part of the failed
                // chunk may well have arrived — or all of it. Every answer is
                // acted on; ignoring "done" here once meant resending the last
                // chunk of a file Drive had already finished, which either
                // failed a file that was safely uploaded or started a second copy.
                match ctx.client.query_upload(&uri, size).await {
                    Ok(ChunkOutcome::Incomplete { next }) => {
                        shift(done_bytes, offset, next);
                        offset = next;
                    }
                    Ok(ChunkOutcome::Done { id, .. }) => {
                        shift(done_bytes, offset, size);
                        db(&ctx.conn, move |c| uploads::mark_complete(c, file_id, &id)).await?;
                        return Ok(());
                    }
                    Err(DriveError::SessionExpired) => {
                        shift(done_bytes, offset, 0);
                        offset = 0;
                        uri = open_session(ctx, &name, &parent, size, file_id).await?;
                    }
                    // Still unreachable; the next pass through the loop retries.
                    Err(_) => {}
                }
            }
        }
    }
}

async fn open_session(
    ctx: &UploadContext,
    name: &str,
    parent: &DriveId,
    size: u64,
    file_id: i64,
) -> Result<String, anyhow::Error> {
    let uri = ctx.client.start_upload(name, parent, size).await?;
    let stored = uri.clone();
    db(&ctx.conn, move |c| {
        uploads::set_session(c, file_id, Some(&stored), 0)
    })
    .await?;
    Ok(uri)
}

/// As `is_permanent`, but for a chunk send. A `400` there usually means our
/// offset disagreed with the server's — after a stale journal entry, say — and
/// the retry path fixes exactly that by asking where the server is. Any other
/// 400 still fails, just after the bounded retries rather than instantly.
fn is_permanent_for_chunk(e: &DriveError) -> bool {
    !matches!(e, DriveError::Api { status: 400, .. }) && is_permanent(e)
}

/// Failures that another attempt cannot fix. Retrying a permission refusal or a
/// full Drive only burns the upload quota and delays the report.
fn is_permanent(e: &DriveError) -> bool {
    match e {
        DriveError::Api { status, reason, .. } => {
            let r = reason.as_deref().unwrap_or_default();
            matches!(*status, 400 | 401 | 403)
                && !matches!(r, "rateLimitExceeded" | "userRateLimitExceeded")
        }
        DriveError::Decode(_) => true,
        _ => false,
    }
}

fn spawn_reporter(
    tx: mpsc::Sender<UploadProgress>,
    handle: JobHandle,
    done_files: Arc<AtomicU64>,
    total_files: u64,
    total_bytes: u64,
    already_there: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_bytes = handle.done_bytes.load(Ordering::Relaxed);
        let mut last_at = Instant::now();
        let mut smoothed = 0f64;
        loop {
            tokio::time::sleep(PROGRESS_TICK).await;
            let now = Instant::now();
            let bytes = handle.done_bytes.load(Ordering::Relaxed);
            let secs = now.duration_since(last_at).as_secs_f64().max(0.001);
            let instant = bytes.saturating_sub(last_bytes) as f64 / secs;
            // Uploads advance in whole chunks, so the raw rate is a sawtooth of
            // zeros and spikes. Heavier smoothing than the download side reads
            // as a steady speed instead.
            smoothed = if smoothed == 0.0 {
                instant
            } else {
                smoothed * 0.85 + instant * 0.15
            };
            last_bytes = bytes;
            last_at = now;

            let snapshot = UploadProgress {
                phase: Phase::Uploading,
                total_files,
                done_files: done_files.load(Ordering::Relaxed),
                total_bytes,
                done_bytes: bytes.min(total_bytes),
                bytes_per_sec: smoothed as u64,
                active_files: handle.active.load(Ordering::Relaxed),
                already_there,
            };
            if tx.send(snapshot).await.is_err() {
                break;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_moves_the_counter_both_ways_without_underflow() {
        let c = AtomicU64::new(100);
        shift(&c, 10, 50);
        assert_eq!(c.load(Ordering::Relaxed), 140);
        shift(&c, 50, 0);
        assert_eq!(c.load(Ordering::Relaxed), 90);
        shift(&c, 1_000, 0);
        assert_eq!(c.load(Ordering::Relaxed), 0, "must saturate, not wrap");
    }

    fn file(session: Option<&str>, sent: u64, size: u64) -> UploadFile {
        UploadFile {
            id: 1,
            rel_path: "a".into(),
            size,
            state: "pending".into(),
            session_uri: session.map(str::to_string),
            sent,
            error: None,
        }
    }

    #[test]
    fn an_offset_without_its_session_resumes_from_zero() {
        assert_eq!(resumable_from(&file(Some("s"), 400, 1000)), 400);
        assert_eq!(resumable_from(&file(None, 400, 1000)), 0);
        // Never beyond the end, whatever was recorded.
        assert_eq!(resumable_from(&file(Some("s"), 5000, 1000)), 1000);
    }

    #[test]
    fn permissions_are_permanent_but_rate_limits_are_not() {
        let api = |status, reason: &str| DriveError::Api {
            status,
            message: String::new(),
            reason: Some(reason.to_string()),
        };
        assert!(is_permanent(&api(403, "insufficientPermissions")));
        assert!(is_permanent(&api(403, "storageQuotaExceeded")));
        assert!(!is_permanent(&api(403, "userRateLimitExceeded")));
        assert!(!is_permanent(&api(503, "backendError")));
        assert!(!is_permanent(&DriveError::SessionExpired));
    }

    #[test]
    fn a_chunk_rejected_as_bad_request_is_retried_after_a_requery() {
        let bad = DriveError::Api {
            status: 400,
            message: String::new(),
            reason: None,
        };
        assert!(
            is_permanent(&bad),
            "a 400 elsewhere is still a real failure"
        );
        assert!(!is_permanent_for_chunk(&bad));
        let denied = DriveError::Api {
            status: 403,
            message: String::new(),
            reason: Some("insufficientPermissions".into()),
        };
        assert!(is_permanent_for_chunk(&denied));
    }
}
