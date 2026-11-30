//! Per-file download: parallel byte ranges written straight to their offsets.
//!
//! Each segment task opens its own file handle and writes sequentially from its
//! own start offset. Nothing is shared, so there is no lock on the hot path and
//! no reassembly pass — the file is complete the moment the last segment lands.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use tokio::sync::{mpsc, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::drive::client::{DriveClient, DriveError};
use crate::drive::model::DriveId;
use crate::engine::rate::RateLimiter;
use crate::engine::segments::{self, Segment};

/// How often a segment flushes written bytes to the disk and reports them for
/// journaling. Short enough that a crash loses little, long enough that the
/// flush and SQLite are not hit constantly.
const JOURNAL_EVERY: Duration = Duration::from_secs(2);

/// The longest a partly filled write block waits. A block is written when full
/// or this old, whichever comes first: on a slow line a 16 MB block took over a
/// minute to fill, and all that time nothing reached the disk or the journal.
const BLOCK_MAX_AGE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy)]
pub struct SegmentProgress {
    pub idx: u32,
    pub done: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error(transparent)]
    Drive(#[from] DriveError),
    #[error("io error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("checksum mismatch: expected {expected}, got {actual}")]
    Checksum { expected: String, actual: String },
    #[error("server ignored the Range header; refusing to write a corrupt file")]
    RangeIgnored,
    #[error("cancelled")]
    Cancelled,
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> DownloadError + '_ {
    move |source| DownloadError::Io {
        path: path.to_path_buf(),
        source,
    }
}

pub struct FileJob {
    pub id: DriveId,
    pub resource_key: Option<String>,
    /// Where the `.part` file lives while in flight.
    pub part_path: PathBuf,
    pub size: u64,
    pub expected_md5: Option<String>,
}

pub struct DownloadConfig {
    pub segment_size: u64,
    pub split_threshold: u64,
    /// Concurrent range requests within a single file.
    pub segment_concurrency: usize,
    /// Bytes a segment gathers before writing them to disk in one go.
    pub write_block: usize,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            segment_size: segments::DEFAULT_SEGMENT_SIZE,
            split_threshold: segments::DEFAULT_SPLIT_THRESHOLD,
            segment_concurrency: 4,
            write_block: MAX_WRITE_BLOCK,
        }
    }
}

/// Memory all segment write blocks of a run may hold between them.
const WRITE_MEMORY_BUDGET: usize = 256 * 1024 * 1024;
const MIN_WRITE_BLOCK: usize = 256 * 1024;
const MAX_WRITE_BLOCK: usize = 16 * 1024 * 1024;

/// How big each segment's write block is, given how many segments run at once.
///
/// Bytes used to be written as the network delivered them, which reached the
/// disk as writes of a megabyte or two from every stream in turn. On a hard
/// drive sixteen streams doing that keep the head seeking: one USB drive sat
/// 100% busy at 20 MB/s. A block of 16 MB per seek spends far more of each
/// second writing. Shrunk when many streams run, to keep memory bounded.
pub fn write_block_for(file_concurrency: usize, segment_concurrency: usize) -> usize {
    let streams = file_concurrency.max(1) * segment_concurrency.max(1);
    (WRITE_MEMORY_BUDGET / streams).clamp(MIN_WRITE_BLOCK, MAX_WRITE_BLOCK)
}

/// Download one file, resuming from whatever `segments` already records.
///
/// `total_progress` is a shared counter the UI samples on a timer — segments bump
/// it as bytes land rather than emitting an event per chunk.
#[allow(clippy::too_many_arguments)]
pub async fn download_file(
    client: &DriveClient,
    job: &FileJob,
    plan: &mut Vec<Segment>,
    config: &DownloadConfig,
    total_progress: Arc<AtomicU64>,
    journal: mpsc::Sender<SegmentProgress>,
    cancel: CancellationToken,
    limiter: Arc<RateLimiter>,
) -> Result<(), DownloadError> {
    if plan.is_empty() {
        *plan = segments::plan(job.size, config.segment_size, config.split_threshold);
    }

    if let Some(parent) = job.part_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(io(parent))?;
    }

    // Create the file, but do not reserve its full length.
    //
    // Preallocating helps fragmentation, but with eight ~50 GB files in flight it
    // reserves ~400 GB before a single byte arrives — enough to fill the volume
    // and fail every transfer at once. Seeking past the end and writing extends
    // the file on demand, which NTFS handles natively.
    {
        let file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&job.part_path)
            .await
            .map_err(io(&job.part_path))?;
        // A part longer than the file is left over from something else, such as
        // an older, bigger version of it. Bytes past the end would fail the
        // checksum on every attempt, so they go.
        let len = file.metadata().await.map_err(io(&job.part_path))?.len();
        if len > job.size {
            file.set_len(job.size).await.map_err(io(&job.part_path))?;
        }
    }

    // A zero-byte file is complete the moment it exists.
    if job.size == 0 {
        return verify(job, &cancel).await;
    }

    // Trust the file over the journal. The journal flushes on a timer, so a hard
    // kill can leave it claiming bytes that were never written; resuming past the
    // real end would leave a hole and produce a file that fails its checksum only
    // after the whole thing has come down again.
    if let Ok(meta) = tokio::fs::metadata(&job.part_path).await {
        let before = segments::total_done(plan);
        segments::clamp_to_file_len(plan, meta.len());
        let after = segments::total_done(plan);
        if after < before {
            tracing::warn!(
                lost = before - after,
                file_len = meta.len(),
                "journal claimed more than the file holds; trimmed"
            );
        }
    }

    // Stopping sibling segments after one fails goes through a token of our own.
    //
    // `cancel` belongs to the caller and means "the user paused or cancelled".
    // Cancelling it here made a plain network error look like a hand-cancel: the
    // scheduler marked the file skipped and erased its progress, so a burst of
    // errors emptied the whole queue and a retry restarted every file at zero.
    let siblings = cancel.child_token();

    let pending: Vec<Segment> = plan.iter().copied().filter(|s| !s.is_complete()).collect();
    let permits = Arc::new(Semaphore::new(config.segment_concurrency.max(1)));
    let single = plan.len() == 1;

    let mut tasks = futures::stream::FuturesUnordered::new();
    for seg in pending {
        let client = client.clone();
        let permits = Arc::clone(&permits);
        let progress = Arc::clone(&total_progress);
        let journal = journal.clone();
        let cancel = siblings.clone();
        let limiter = Arc::clone(&limiter);
        let id = job.id.clone();
        let key = job.resource_key.clone();
        let path = job.part_path.clone();
        let write_block = config.write_block;

        tasks.push(async move {
            let Ok(_permit) = permits.acquire_owned().await else {
                return SegmentOutcome {
                    progress: SegmentProgress {
                        idx: seg.idx,
                        done: seg.done,
                    },
                    error: Some(DownloadError::Cancelled),
                };
            };
            run_segment(
                &client,
                &id,
                key.as_deref(),
                &path,
                seg,
                single,
                progress,
                journal,
                cancel,
                limiter,
                write_block,
            )
            .await
        });
    }

    // Every task is drained, even after one fails. Returning early would leave
    // `plan` holding the zeroes it started with, and the caller writes `plan`
    // back to the journal — which silently destroyed the resume state of an
    // entire 50 GB file the first time this ran for real.
    let mut first_error: Option<DownloadError> = None;
    while let Some(outcome) = tasks.next().await {
        if let Some(s) = plan.iter_mut().find(|s| s.idx == outcome.progress.idx) {
            s.done = outcome.progress.done;
        }
        if let Some(e) = outcome.error {
            if first_error.is_none() {
                first_error = Some(e);
                // Stop the siblings, but keep draining them so their partial
                // progress lands in `plan` too.
                siblings.cancel();
            }
        }
    }

    if let Some(e) = first_error {
        return Err(e);
    }
    if cancel.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }

    verify(job, &cancel).await
}

/// What a segment task reports back. It always carries progress — a segment that
/// failed after moving 3 GB must still say so, or those 3 GB are re-downloaded.
struct SegmentOutcome {
    progress: SegmentProgress,
    error: Option<DownloadError>,
}

/// Run one segment, always reporting how far it got.
///
/// `done` is threaded through by reference so that however the body exits —
/// success, cancellation, a dropped connection, a disk error — the bytes already
/// written are reported. Returning progress only on success is what made a failed
/// 50 GB file restart from zero.
#[allow(clippy::too_many_arguments)]
async fn run_segment(
    client: &DriveClient,
    id: &DriveId,
    resource_key: Option<&str>,
    path: &Path,
    seg: Segment,
    single_segment: bool,
    total_progress: Arc<AtomicU64>,
    journal: mpsc::Sender<SegmentProgress>,
    cancel: CancellationToken,
    limiter: Arc<RateLimiter>,
    write_block: usize,
) -> SegmentOutcome {
    let mut done = seg.done;
    let error = segment_body(
        client,
        id,
        resource_key,
        path,
        seg,
        single_segment,
        total_progress,
        &journal,
        cancel,
        limiter,
        write_block,
        &mut done,
    )
    .await
    .err();

    let progress = SegmentProgress { idx: seg.idx, done };
    let _ = journal.send(progress).await;
    SegmentOutcome { progress, error }
}

#[allow(clippy::too_many_arguments)]
async fn segment_body(
    client: &DriveClient,
    id: &DriveId,
    resource_key: Option<&str>,
    path: &Path,
    seg: Segment,
    single_segment: bool,
    total_progress: Arc<AtomicU64>,
    journal: &mpsc::Sender<SegmentProgress>,
    cancel: CancellationToken,
    limiter: Arc<RateLimiter>,
    write_block: usize,
    done: &mut u64,
) -> Result<(), DownloadError> {
    let Some((start, end)) = seg.remaining_range() else {
        return Ok(());
    };
    if cancel.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }

    // A whole small file is fetched without a Range header at all: some servers
    // handle a full-span range less efficiently, and it keeps the common case simple.
    let range = if single_segment && seg.start == 0 && seg.done == 0 {
        None
    } else {
        Some((start, end))
    };

    let resp = client.download(id, range, resource_key).await?;

    // If we asked for a range and got 200 instead of 206, the server sent the
    // whole file. Writing that at a segment offset would silently corrupt it.
    if range.is_some() && resp.status() == reqwest::StatusCode::OK {
        return Err(DownloadError::RangeIgnored);
    }

    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .await
        .map_err(io(path))?
        .into_std()
        .await;
    let block = usize::try_from(end - start + 1)
        .unwrap_or(usize::MAX)
        .min(write_block.max(MIN_WRITE_BLOCK));
    let mut writer = BlockWriter {
        file: Some(file),
        // Sized once and never grown: `fill` stops at `block`, so the memory a
        // stream holds is exactly what the budget says.
        buf: Vec::with_capacity(block),
        offset: start,
        path,
        dirty: false,
    };

    let mut block_started = Instant::now();
    let mut last_journal = Instant::now();
    let mut stream = resp.bytes_stream();

    let ended: Result<(), DownloadError> = 'recv: loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => break 'recv Err(DownloadError::Cancelled),
            next = stream.next() => next,
        };

        let Some(chunk) = chunk else {
            break 'recv Ok(());
        };
        let bytes = match chunk {
            Ok(b) => b,
            Err(e) => break 'recv Err(DriveError::from(e).into()),
        };
        if bytes.is_empty() {
            continue;
        }
        let n = bytes.len() as u64;
        total_progress.fetch_add(n, Ordering::Relaxed);

        // Paced after the bytes arrive, not before: they are already on the
        // wire by the time we see them, so the only honest thing to do is slow
        // down the *next* read. Cancellation wins the race so Pause stays
        // instant even when the limiter would otherwise have us asleep for 250 ms.
        if limiter.is_limited() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break 'recv Err(DownloadError::Cancelled),
                _ = limiter.take(n) => {}
            }
        }

        let mut rest = &bytes[..];
        while !rest.is_empty() {
            if writer.buf.is_empty() {
                block_started = Instant::now();
            }
            rest = &rest[fill(&mut writer.buf, block, rest)..];
            if writer.buf.len() < block && block_started.elapsed() < BLOCK_MAX_AGE {
                continue;
            }
            match writer.write().await {
                Ok(written) => *done += written,
                Err(e) => break 'recv Err(e),
            }
            // Flushed to the disk first, so the journal never claims bytes a
            // power cut could still take back.
            if last_journal.elapsed() >= JOURNAL_EVERY {
                last_journal = Instant::now();
                if let Err(e) = writer.sync().await {
                    break 'recv Err(e);
                }
                let _ = journal
                    .send(SegmentProgress {
                        idx: seg.idx,
                        done: *done,
                    })
                    .await;
            }
        }
    };

    // Whatever arrived is good data for this offset, however the loop ended:
    // a pause or a dropped connection keeps it rather than fetching it again.
    // Only bytes actually written count as done — the journal must never claim
    // bytes that were still in memory — and they are flushed before the
    // caller journals the final figure.
    let flushed = writer.write().await.map(|written| *done += written);
    let synced = writer.sync().await;
    ended.and(flushed).and(synced)
}

/// Move as much of `bytes` into `buf` as fits below `block`, and say how much.
/// Never grows `buf` past `block`, which a plain `extend` would double.
fn fill(buf: &mut Vec<u8>, block: usize, bytes: &[u8]) -> usize {
    let take = block.saturating_sub(buf.len()).min(bytes.len());
    buf.extend_from_slice(&bytes[..take]);
    take
}

/// A segment's open file and the block it is gathering.
struct BlockWriter<'a> {
    /// Taken while a write runs on a blocking thread.
    file: Option<std::fs::File>,
    buf: Vec<u8>,
    /// Where the next block goes.
    offset: u64,
    path: &'a Path,
    /// Written since the last flush to disk.
    dirty: bool,
}

impl BlockWriter<'_> {
    /// Write the gathered block at `offset` in one call, on a blocking thread.
    /// Returns how many bytes were written; the buffer comes back empty.
    async fn write(&mut self) -> Result<u64, DownloadError> {
        if self.buf.is_empty() {
            return Ok(0);
        }
        let Some(mut file) = self.file.take() else {
            return Err(io(self.path)(std::io::Error::other(
                "the file was lost by an earlier write",
            )));
        };
        let (data, at) = (std::mem::take(&mut self.buf), self.offset);
        let (file, mut data, result) = tokio::task::spawn_blocking(move || {
            use std::io::{Seek, Write};
            let result = file
                .seek(std::io::SeekFrom::Start(at))
                .and_then(|_| file.write_all(&data));
            (file, data, result)
        })
        .await
        .map_err(|e| io(self.path)(std::io::Error::other(e)))?;
        self.file = Some(file);
        result.map_err(io(self.path))?;
        let written = data.len() as u64;
        self.offset += written;
        self.dirty = true;
        data.clear();
        self.buf = data;
        Ok(written)
    }

    /// Flush what was written to the disk itself, if anything was.
    async fn sync(&mut self) -> Result<(), DownloadError> {
        if !self.dirty {
            return Ok(());
        }
        let Some(file) = self.file.take() else {
            return Err(io(self.path)(std::io::Error::other(
                "the file was lost by an earlier write",
            )));
        };
        let (file, result) = tokio::task::spawn_blocking(move || {
            let result = file.sync_data();
            (file, result)
        })
        .await
        .map_err(|e| io(self.path)(std::io::Error::other(e)))?;
        self.file = Some(file);
        result.map_err(io(self.path))?;
        self.dirty = false;
        Ok(())
    }
}

async fn verify(job: &FileJob, cancel: &CancellationToken) -> Result<(), DownloadError> {
    let Some(expected) = job.expected_md5.as_deref() else {
        return Ok(());
    };
    let actual = crate::engine::verify::md5_file_cancellable(&job.part_path, cancel)
        .await
        .map_err(io(&job.part_path))?
        .ok_or(DownloadError::Cancelled)?;
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(DownloadError::Checksum {
            expected: expected.to_string(),
            actual,
        })
    }
}

/// Where a copy accumulates before it is renamed into place.
///
/// Appended to the whole file name rather than swapped into the extension:
/// `with_extension` mangles `archive.tar.gz` and produces a double dot on a file
/// that has no extension at all. Sits next to the destination so the rename is
/// same-volume and therefore atomic.
pub fn staging_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".spillway-part");
    dest.with_file_name(name)
}

/// Buffer for moving a finished file across drives. Large, so a hard drive sees
/// long sequential writes instead of the scattered ones the temp folder avoids.
const MOVE_CHUNK: usize = 8 * 1024 * 1024;

/// Move a verified `.part` into its final place by renaming it, creating parent
/// folders. Returns false, having changed nothing, when the two are on
/// different drives and the file has to be copied with `copy_into_place`.
pub async fn rename_into_place(part: &Path, dest: &Path) -> Result<bool, DownloadError> {
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(io(parent))?;
    }
    match tokio::fs::rename(part, dest).await {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => Ok(false),
        Err(e) => Err(io(dest)(e)),
    }
}

/// Copy a verified `.part` from a temp folder on another drive into place.
///
/// A sequential copy beside the destination, renamed into place once whole, so
/// a killed process never leaves a half-written file under the real name. The
/// `.part` itself is left for the caller to delete once the file is recorded as
/// complete: deleting it first opens a window where a crash loses track of both.
pub async fn copy_into_place(
    part: &Path,
    dest: &Path,
    cancel: &CancellationToken,
) -> Result<(), DownloadError> {
    let staging = staging_path(dest);
    let started = std::time::Instant::now();
    let copied = tokio::task::spawn_blocking({
        let (part, staging, cancel) = (part.to_path_buf(), staging.clone(), cancel.clone());
        move || copy_cancellable(&part, &staging, &cancel)
    })
    .await
    .unwrap_or_else(|e| Err(std::io::Error::other(e)));

    let bytes = match copied {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            let _ = tokio::fs::remove_file(&staging).await;
            return Err(DownloadError::Cancelled);
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&staging).await;
            return Err(io(&staging)(e));
        }
    };
    if let Err(e) = tokio::fs::rename(&staging, dest).await {
        let _ = tokio::fs::remove_file(&staging).await;
        return Err(io(dest)(e));
    }

    let secs = started.elapsed().as_secs_f64().max(0.001);
    tracing::info!(
        dest = %dest.display(),
        mb = bytes / 1_000_000,
        mb_per_sec = (bytes as f64 / 1_000_000.0 / secs).round(),
        "moved from temp folder"
    );
    Ok(())
}

/// Copy `from` to `to` in large sequential chunks, flushed to disk before
/// returning. `None` means it was cancelled part-way.
fn copy_cancellable(
    from: &Path,
    to: &Path,
    cancel: &CancellationToken,
) -> std::io::Result<Option<u64>> {
    use std::io::{Read, Write};

    let mut src = std::fs::File::open(from)?;
    let mut dst = std::fs::File::create(to)?;
    let mut buf = vec![0u8; MOVE_CHUNK];
    let mut total = 0u64;
    loop {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])?;
        total += n as u64;
    }
    // The temp copy is deleted next, so this one has to be really on disk.
    dst.sync_all()?;
    Ok(Some(total))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rename_into_place_renames_on_the_same_volume() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("tmp").join("x.part");
        tokio::fs::create_dir_all(part.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(&part, b"done").await.unwrap();
        let dest = dir.path().join("out").join("x.mp4");

        assert!(rename_into_place(&part, &dest).await.unwrap());

        assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"done");
        assert!(!part.exists());
    }

    #[test]
    fn a_write_block_never_grows_past_its_size() {
        let block = 1000;
        let mut buf = Vec::with_capacity(block);
        let mut written = Vec::new();
        // Odd chunk sizes, one bigger than the block itself.
        for chunk in [
            vec![1u8; 300],
            vec![2u8; 999],
            vec![3u8; 2500],
            vec![4u8; 7],
        ] {
            let mut rest = &chunk[..];
            while !rest.is_empty() {
                rest = &rest[fill(&mut buf, block, rest)..];
                assert!(buf.capacity() <= block, "grew to {}", buf.capacity());
                if buf.len() == block {
                    written.extend_from_slice(&buf);
                    buf.clear();
                }
            }
        }
        written.extend_from_slice(&buf);
        let expected: Vec<u8> = [
            vec![1u8; 300],
            vec![2u8; 999],
            vec![3u8; 2500],
            vec![4u8; 7],
        ]
        .concat();
        assert_eq!(written, expected, "every byte, in order");
    }

    #[test]
    fn a_cancelled_copy_reports_none() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("a");
        std::fs::write(&from, b"abc").unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(copy_cancellable(&from, &dir.path().join("b"), &cancel)
            .unwrap()
            .is_none());
    }

    #[test]
    fn copy_writes_every_byte() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("a");
        let data: Vec<u8> = (0..(MOVE_CHUNK * 2 + 17)).map(|i| i as u8).collect();
        std::fs::write(&from, &data).unwrap();
        let to = dir.path().join("b");
        let n = copy_cancellable(&from, &to, &CancellationToken::new())
            .unwrap()
            .unwrap();
        assert_eq!(n, data.len() as u64);
        assert_eq!(std::fs::read(&to).unwrap(), data);
    }
}
