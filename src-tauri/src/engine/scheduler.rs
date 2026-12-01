//! Job orchestration: turn a scan and a manifest into transfers.
//!
//! Two levels of concurrency stack here — this schedules whole files, while
//! `downloader` splits each file into parallel ranges. Together they fill a fast
//! link; separately neither does.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::drive::client::DriveClient;
use crate::drive::export;
use crate::drive::list::{Scan, ScannedFile};
use crate::drive::model::DriveId;
use crate::engine::downloader::{self, staging_path, DownloadConfig, FileJob};
use crate::engine::rate::RateLimiter;
use crate::engine::schedule::Window;
use crate::engine::segments;
use crate::store::manifest::{self, FileState};
use crate::store::plan::{self, ManifestEntry, RemoteFile, SyncAction};
use crate::store::selection::Exclusions;

/// Sampled by the UI on a timer rather than pushed per chunk — one event per
/// chunk at 125 MB/s would drown the IPC channel.
pub const PROGRESS_TICK: Duration = Duration::from_millis(100);

/// The order files are taken off the queue.
///
/// Without an explicit order the queue followed whichever Drive folder finished
/// listing first, which looks random: the same job started in a different order
/// every run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadOrder {
    /// By path, A to Z, so a folder is finished before the next begins.
    #[default]
    Name,
    /// Biggest files first: the long transfers start early instead of one
    /// straggler holding the job open at the end.
    LargestFirst,
    /// Quick wins first: many files finish (and become usable) sooner.
    SmallestFirst,
}

impl DownloadOrder {
    /// Parse the CLI's spelling.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "name" | "az" => Some(Self::Name),
            "largest" | "largest_first" | "size_desc" => Some(Self::LargestFirst),
            "smallest" | "smallest_first" | "size_asc" => Some(Self::SmallestFirst),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Idle,
    Scanning,
    Downloading,
    Paused,
    Complete,
    Failed,
}

#[derive(Debug, Clone, Default)]
pub struct JobProgress {
    pub total_files: u64,
    pub done_files: u64,
    pub total_bytes: u64,
    pub done_bytes: u64,
    /// Bytes this run will satisfy from a copy already in the library rather
    /// than from Drive, and how many of them have landed.
    ///
    /// Reported separately from `total_bytes` because they are a different kind
    /// of work — but they must be reported, or a run that is entirely dedup
    /// shows 0 B moving while it copies hundreds of gigabytes.
    pub local_total: u64,
    pub local_done: u64,
    pub bytes_per_sec: u64,
    pub active_files: u64,
    /// Of `active_files`, how many are downloaded and being copied out of the
    /// temp folder right now, and how many are waiting for their turn to be.
    pub moving_files: u64,
    pub waiting_files: u64,
    /// Bytes that never had to move because the file was already correct.
    pub skipped_bytes: u64,
    pub moved_files: u64,
    pub deduped_files: u64,
}

#[derive(Debug, Clone)]
pub struct FileFailure {
    pub rel_path: String,
    pub error: String,
}

#[derive(Debug, Clone)]
pub struct JobConfig {
    /// Concurrent whole files.
    pub file_concurrency: usize,
    pub download: DownloadConfigOwned,
    /// Which files go first.
    pub order: DownloadOrder,
    /// Export Google-native docs as PDF rather than Office formats.
    pub export_pdf: bool,
    /// Aggregate cap across every connection, in bytes per second. Zero is
    /// uncapped, which is the default — the point of this app is to go fast.
    pub rate_limit_bytes: u64,
    /// Hours during which transfers may run.
    pub window: Window,
    /// Hold off system sleep while a job is active.
    pub keep_awake: bool,
    /// Raise a desktop notification when a job finishes.
    pub notify_on_finish: bool,
    /// How to reach Google. The password is not held here; it lives in the
    /// credential store and is joined in only when the route is applied.
    pub proxy: crate::net::ProxyConfig,
    /// Where files download before being moved into the destination. `None`
    /// keeps them in a hidden folder inside the destination itself. Pointing it
    /// at an SSD spares a hard drive the scattered writes of parallel chunks:
    /// the drive then only sees one long sequential copy per finished file.
    pub temp_dir: Option<PathBuf>,
    /// How many finished files may be copied out of the temp folder at once,
    /// across every job.
    pub moves_at_once: usize,
}

/// Owned mirror of `DownloadConfig` so a job's settings can be cloned around.
#[derive(Debug, Clone)]
pub struct DownloadConfigOwned {
    pub segment_size: u64,
    pub split_threshold: u64,
    pub segment_concurrency: usize,
}

impl Default for JobConfig {
    fn default() -> Self {
        Self {
            // 4 × 2 = 8 simultaneous connections.
            //
            // The previous default of 8 × 4 opened 32, which Google's abuse
            // frontend answers with an HTML "Sorry" page rather than data —
            // every large file failed at once on the first real run. Eight is
            // still enough to keep a fast line busy, because throughput here is
            // limited by Drive's per-connection rate rather than by how many
            // sockets are open. Both are raisable in Settings.
            file_concurrency: 4,
            download: DownloadConfigOwned {
                segment_size: segments::DEFAULT_SEGMENT_SIZE,
                split_threshold: segments::DEFAULT_SPLIT_THRESHOLD,
                segment_concurrency: 2,
            },
            order: DownloadOrder::default(),
            export_pdf: false,
            rate_limit_bytes: 0,
            window: Window::default(),
            keep_awake: true,
            notify_on_finish: true,
            proxy: crate::net::ProxyConfig::default(),
            temp_dir: None,
            // One at a time: two copies onto one hard drive at once is the
            // seek thrashing the temp folder exists to avoid.
            moves_at_once: 1,
        }
    }
}

impl DownloadConfigOwned {
    fn as_config(&self) -> DownloadConfig {
        DownloadConfig {
            segment_size: self.segment_size,
            split_threshold: self.split_threshold,
            segment_concurrency: self.segment_concurrency,
            ..DownloadConfig::default()
        }
    }
}

/// One decided unit of work.
#[derive(Debug, Clone)]
pub struct PlannedItem {
    pub scanned: ScannedFile,
    pub action: SyncAction,
}

/// The full plan for a sync, ready to show the user before anything transfers.
#[derive(Debug, Clone, Default)]
pub struct SyncPlan {
    pub items: Vec<PlannedItem>,
    pub download_bytes: u64,
    /// Bytes that will be hardlinked, copied or renamed from a copy this
    /// library already holds. Real work with a real duration — counted apart
    /// from `download_bytes` so the two can be labelled honestly.
    pub local_bytes: u64,
    pub skip_count: u64,
    pub move_count: u64,
    pub download_count: u64,
    pub redownload_count: u64,
    pub dedup_count: u64,
    /// Skipped because the user deselected them.
    pub excluded_count: u64,
    pub excluded_bytes: u64,
    /// Cancelled individually rather than deselected as a folder.
    pub skipped_by_hand: u64,
    /// Tracked locally but no longer present on Drive. Reported, never deleted.
    pub gone: Vec<String>,
}

/// Order a plan so the paths the user asked for first actually go first.
///
/// Stable, so within each group the original order survives — a priority is a
/// promotion, not a reshuffle. Folders match by ancestry, which is what makes
/// "download this folder next" one row instead of one per file.
pub fn order_items(items: Vec<PlannedItem>, priorities: &Exclusions) -> Vec<PlannedItem> {
    if priorities.is_empty() {
        return items;
    }
    let (first, rest): (Vec<_>, Vec<_>) = items
        .into_iter()
        .partition(|i| priorities.excludes(&i.scanned.rel_path));
    first.into_iter().chain(rest).collect()
}

/// Sort a plan into the requested download order.
///
/// Stable and fully tie-broken by path, so equal sizes still come out in the
/// same order every run. Names compare case-insensitively: "clip" and "Clip"
/// are neighbours, not one at each end of the alphabet.
pub fn sort_items(items: &mut [PlannedItem], order: DownloadOrder) {
    let size = |i: &PlannedItem| i.scanned.file.size.unwrap_or(0);
    let name = |i: &PlannedItem| i.scanned.rel_path.to_lowercase();
    match order {
        DownloadOrder::Name => items.sort_by_key(|i| (name(i), i.scanned.rel_path.clone())),
        DownloadOrder::LargestFirst => items.sort_by_key(|i| {
            (
                std::cmp::Reverse(size(i)),
                name(i),
                i.scanned.rel_path.clone(),
            )
        }),
        DownloadOrder::SmallestFirst => {
            items.sort_by_key(|i| (size(i), name(i), i.scanned.rel_path.clone()))
        }
    }
}

/// Decide what to do with every scanned file.
pub fn build_plan(
    conn: &Connection,
    job_id: i64,
    scan: &Scan,
    order: DownloadOrder,
) -> Result<SyncPlan, anyhow::Error> {
    let entries = manifest::entries_for_job(conn, job_id)?;
    let excluded = manifest::exclusions_for_job(conn, job_id)?;
    let skipped = manifest::skipped_paths(conn, job_id)?;
    let priorities = manifest::priorities_for_job(conn, job_id)?;
    let mut out = SyncPlan::default();
    let mut seen: std::collections::HashSet<DriveId> = std::collections::HashSet::new();

    for sf in &scan.files {
        // Deselected paths are dropped before any decision is made, so they are
        // never downloaded and never reported as "gone" from a later sync.
        if excluded.excludes(&sf.rel_path) {
            out.excluded_count += 1;
            out.excluded_bytes += sf.file.size.unwrap_or(0);
            continue;
        }

        // Cancelling one file has to survive the next sync, or the very next run
        // starts downloading exactly the thing you just stopped.
        if skipped.contains(&sf.rel_path) {
            out.skipped_by_hand += 1;
            continue;
        }

        let id = sf.file.drive_id();
        seen.insert(id.clone());

        let remote = RemoteFile {
            id: id.clone(),
            rel_path: sf.rel_path.clone(),
            size: sf.file.size,
            md5: sf.file.md5_checksum.clone(),
            modified: sf.file.modified_time.clone().unwrap_or_default(),
        };

        let entry: Option<&ManifestEntry> = entries.get(&id);
        // Only consult the dedup index for files we have never tracked, and only
        // when Drive gave us a checksum to match on.
        let dedup_source = match (entry, &remote.md5) {
            (None, Some(md5)) => {
                manifest::find_by_md5(conn, md5)?.map(|p| p.to_string_lossy().into_owned())
            }
            _ => None,
        };

        let action = plan::decide(&remote, entry, dedup_source.as_deref());
        let size = sf.file.size.unwrap_or(0);

        match &action {
            SyncAction::Skip => {
                out.skip_count += 1;
                out.items.push(PlannedItem {
                    scanned: sf.clone(),
                    action,
                });
                continue;
            }
            SyncAction::Move { .. } => {
                out.move_count += 1;
                out.local_bytes += size;
            }
            SyncAction::Download => {
                out.download_count += 1;
                out.download_bytes += size;
            }
            SyncAction::Redownload { .. } => {
                out.redownload_count += 1;
                out.download_bytes += size;
            }
            SyncAction::Dedup { .. } => {
                out.dedup_count += 1;
                out.local_bytes += size;
            }
        }
        out.items.push(PlannedItem {
            scanned: sf.clone(),
            action,
        });
    }

    // "Gone" means tracked here and absent from Drive — an inference that is only
    // sound if the scan actually saw all of Drive. A folder that failed to list is
    // dropped from the scan with its error kept aside, which makes every file
    // under it look deleted. Reporting that is worse than reporting nothing: it is
    // wrong, and in any flow that acted on `gone` it would be destructive.
    if scan.errors.is_empty() {
        for (id, entry) in &entries {
            if !seen.contains(id) {
                out.gone.push(entry.rel_path.clone());
            }
        }
    } else {
        tracing::warn!(
            failed_folders = scan.errors.len(),
            tracked = entries.len(),
            "scan was incomplete; not reporting tracked files as missing from Drive"
        );
    }

    // The chosen order first, then the user's "this folder next" promotions on
    // top: a priority is a promotion, so it must see the finished order.
    sort_items(&mut out.items, order);
    out.items = order_items(std::mem::take(&mut out.items), &priorities);

    // The single most useful line in the log. Without it there is no way to tell
    // a run that will pull 200 GB off Drive from one that will copy the same
    // 200 GB off another disk — and the two look identical in the UI.
    tracing::info!(
        job_id,
        items = out.items.len(),
        download = out.download_count,
        redownload = out.redownload_count,
        dedup = out.dedup_count,
        moved = out.move_count,
        skip = out.skip_count,
        excluded = out.excluded_count,
        gone = out.gone.len(),
        download_bytes = out.download_bytes,
        local_bytes = out.local_bytes,
        "plan built"
    );
    Ok(out)
}

/// Shared, cheaply-cloneable handle to a running job.
#[derive(Clone)]
pub struct JobHandle {
    pub cancel: CancellationToken,
    pub done_bytes: Arc<AtomicU64>,
    /// Bytes satisfied locally — hardlinked, copied or renamed. Kept apart from
    /// `done_bytes` so "Downloaded" never claims credit for a disk-to-disk copy.
    pub local_bytes: Arc<AtomicU64>,
    /// Bytes the plan expected to satisfy locally that ended up downloaded after
    /// all, because the source went missing or the copy failed. Subtracted from
    /// the local target so it stays reachable.
    local_forfeited: Arc<AtomicU64>,
    pub active: Arc<AtomicU64>,
    /// One child token per in-flight file, so a single transfer can be stopped
    /// without touching the other seven. Keyed by relative path because that is
    /// what the UI has in hand when you click a row.
    files: Arc<Mutex<std::collections::HashMap<String, CancellationToken>>>,
    /// Downloaded files being moved out of the temp folder, or waiting to be.
    /// Without this they sat at 100% with no speed for minutes, looking stuck.
    moving: Arc<Mutex<std::collections::HashSet<String>>>,
    /// Of those, how many are copying now rather than waiting their turn.
    copying: Arc<AtomicU64>,
}

impl JobHandle {
    pub fn new() -> Self {
        Self {
            cancel: CancellationToken::new(),
            done_bytes: Arc::new(AtomicU64::new(0)),
            local_bytes: Arc::new(AtomicU64::new(0)),
            local_forfeited: Arc::new(AtomicU64::new(0)),
            active: Arc::new(AtomicU64::new(0)),
            files: Arc::new(Mutex::new(std::collections::HashMap::new())),
            moving: Arc::new(Mutex::new(std::collections::HashSet::new())),
            copying: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Pause drops in-flight sockets immediately rather than draining the current
    /// file — on a 4 GB video that is the difference between instant and minutes.
    pub fn pause(&self) {
        self.cancel.cancel();
    }

    /// Give back bytes the plan booked as local work that had to be downloaded.
    ///
    /// Without this the copy target is a figure the run can never reach: a
    /// finished job sat on "190 GB of 200 GB copied" forever, and a run where
    /// every dedup source had vanished still called itself a copy while pulling
    /// every byte from Drive.
    pub fn forfeit_local(&self, bytes: u64) {
        self.local_forfeited.fetch_add(bytes, Ordering::Relaxed);
    }

    fn forfeited_local(&self) -> u64 {
        self.local_forfeited.load(Ordering::Relaxed)
    }

    /// A token that dies when either this file or the whole job is cancelled.
    ///
    /// Derived from the job token rather than standing alone, so Pause still
    /// reaches every file without the caller having to walk the registry.
    pub(crate) fn begin_file(&self, rel_path: &str) -> CancellationToken {
        let token = self.cancel.child_token();
        if let Ok(mut map) = self.files.lock() {
            map.insert(rel_path.to_string(), token.clone());
        }
        token
    }

    pub(crate) fn end_file(&self, rel_path: &str) {
        if let Ok(mut map) = self.files.lock() {
            map.remove(rel_path);
        }
    }

    /// Stop one file. Returns false when it was not in flight — the caller can
    /// then treat it as a queued item to drop rather than a transfer to abort.
    pub fn cancel_file(&self, rel_path: &str) -> bool {
        let Ok(map) = self.files.lock() else {
            return false;
        };
        match map.get(rel_path) {
            Some(token) => {
                token.cancel();
                true
            }
            None => false,
        }
    }

    fn begin_move(&self, rel_path: &str) {
        if let Ok(mut set) = self.moving.lock() {
            set.insert(rel_path.to_string());
        }
    }

    fn end_move(&self, rel_path: &str) {
        if let Ok(mut set) = self.moving.lock() {
            set.remove(rel_path);
        }
    }

    /// Paths that are downloaded and being moved into place, or queued to be.
    pub fn moving_paths(&self) -> Vec<String> {
        self.moving
            .lock()
            .map(|m| m.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Paths currently moving bytes. The UI pins these to the top of the list,
    /// because on a 20,000-file job the four that matter are otherwise invisible.
    pub fn active_paths(&self) -> Vec<String> {
        self.files
            .lock()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }
}

impl Default for JobHandle {
    fn default() -> Self {
        Self::new()
    }
}

/// The ambient state every unit of work needs. Bundled because these five values
/// travel together through the whole execution path — passing them individually
/// made each function signature a wall of parameters.
pub struct JobContext {
    pub client: DriveClient,
    pub conn: Arc<Mutex<Connection>>,
    pub job_id: i64,
    pub root: PathBuf,
    pub config: JobConfig,
    /// Shared by every connection in the job, so the cap means what it says.
    pub limiter: Arc<RateLimiter>,
    /// Shared by every job: how many finished files copy out of the temp
    /// folder at the same time.
    pub moves: Arc<Semaphore>,
}

/// Where an in-flight file's bytes accumulate before being moved into place.
///
/// Inside the destination unless a temp folder is set. There each job gets its
/// own folder, because the same Drive file can be in two jobs at once.
fn part_path(root: &Path, temp_dir: Option<&Path>, job_id: i64, id: &DriveId) -> PathBuf {
    let dir = match temp_dir {
        Some(t) => t.join(format!("spillway-job-{job_id}")),
        None => root.join(".spillway").join("tmp"),
    };
    dir.join(format!("{}.part", id.as_str()))
}

/// Recorded instead of a path for a part inside the destination. A marker
/// rather than a path, so "Change folder" and "Move output folder", which carry
/// the hidden folder along, leave it pointing at the copy in the new place.
pub const PART_IN_DESTINATION: &str = "@dest";

/// Where a new part goes under the current settings, and how to record it.
fn part_location(
    root: &Path,
    temp_dir: Option<&Path>,
    job_id: i64,
    id: &DriveId,
) -> (PathBuf, String) {
    let path = part_path(root, temp_dir, job_id, id);
    let record = match temp_dir {
        Some(_) => path.display().to_string(),
        None => PART_IN_DESTINATION.to_string(),
    };
    (path, record)
}

fn recorded_part(root: &Path, record: &str, id: &DriveId) -> PathBuf {
    if record == PART_IN_DESTINATION {
        part_path(root, None, 0, id)
    } else {
        PathBuf::from(record)
    }
}

/// The part file to write into this run, and whether it holds earlier progress.
///
/// The journal describes the copy it was written against, so a file keeps the
/// location recorded when its download started, whatever the temp folder
/// setting says now: changing or clearing it must not restart a 50 GB file from
/// zero, nor resume from a stale copy somewhere else. Only files with no usable
/// partial start in the current location.
async fn claim_part(
    ctx: &JobContext,
    file_id: i64,
    id: &DriveId,
) -> Result<(PathBuf, bool), anyhow::Error> {
    let exists = |p: &Path| std::fs::metadata(p).is_ok();
    let temp = ctx.config.temp_dir.as_deref();
    match with_conn(&ctx.conn, |c| manifest::get_part_path(c, file_id))? {
        Some(record) => {
            let p = recorded_part(&ctx.root, &record, id);
            if exists(&p) {
                return Ok((p, true));
            }
        }
        // A row from before locations were recorded.
        None => {
            for (p, record) in [
                part_location(&ctx.root, temp, ctx.job_id, id),
                part_location(&ctx.root, None, ctx.job_id, id),
            ] {
                if exists(&p) {
                    with_conn(&ctx.conn, |c| {
                        manifest::set_part_path(c, file_id, Some(&record))
                    })?;
                    return Ok((p, true));
                }
            }
        }
    }
    let (p, record) = part_location(&ctx.root, temp, ctx.job_id, id);
    with_conn(&ctx.conn, |c| {
        manifest::set_part_path(c, file_id, Some(&record))
    })?;
    Ok((p, false))
}

/// Delete a file's partial bytes wherever they may be. For a file whose journal
/// is gone, so they can never be resumed.
pub fn discard_parts(
    root: &Path,
    temp_dir: Option<&Path>,
    job_id: i64,
    drive_id: &str,
    recorded: Option<&str>,
) {
    let id = DriveId::new(drive_id);
    let mut paths = vec![part_path(root, None, job_id, &id)];
    if let Some(t) = temp_dir {
        paths.push(part_path(root, Some(t), job_id, &id));
    }
    if let Some(r) = recorded {
        paths.push(recorded_part(root, r, &id));
    }
    for p in paths {
        let _ = std::fs::remove_file(p);
    }
}

/// Marks a `spillway-job-N` folder as belonging to one library. Holds that
/// library's `manifest::library_id`.
const OWNER_FILE: &str = ".spillway-owner";

fn owned_by(dir: &Path, library: &str) -> bool {
    std::fs::read_to_string(dir.join(OWNER_FILE)).is_ok_and(|s| s.trim() == library)
}

/// Taken shared by every run and exclusively by the startup cleanup, so the
/// cleanup can never see a starting run's brand-new part, missing from the
/// list it read a moment earlier, and delete it.
fn sweep_gate() -> &'static tokio::sync::RwLock<()> {
    static GATE: std::sync::OnceLock<tokio::sync::RwLock<()>> = std::sync::OnceLock::new();
    GATE.get_or_init(|| tokio::sync::RwLock::new(()))
}

/// Make a job's folder in the temp folder, mark it as this library's, and
/// remember the temp folder for later cleanups.
fn claim_temp_dir(conn: &Mutex<Connection>, temp: &Path, job_id: i64) -> std::io::Result<()> {
    let dir = temp.join(format!("spillway-job-{job_id}"));
    std::fs::create_dir_all(&dir)?;
    let library = conn
        .lock()
        .ok()
        .and_then(|c| {
            let _ = manifest::remember_temp_dir(&c, temp);
            manifest::library_id(&c).ok()
        })
        .ok_or_else(|| std::io::Error::other("could not read the library id"))?;
    let owner = dir.join(OWNER_FILE);
    if !owner.exists() {
        std::fs::write(owner, library)?;
    }
    Ok(())
}

/// Two spellings of one path compared the way Windows reads them: case,
/// slash direction and a `\\?\` prefix make no difference.
fn same_spelling(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('/', "\\").to_lowercase();
        s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s)
    };
    norm(a) == norm(b)
}

/// Whether a part found in a temp folder may go: only when the file's record
/// clearly points at a different copy. When that can't be told for sure, it
/// stays — a wrongly kept file costs space, a wrongly deleted one a download.
fn part_is_stray(found: &Path, record: Option<&str>) -> bool {
    let Some(record) = record else {
        // A row from before locations were recorded resumes from here.
        return false;
    };
    if record == PART_IN_DESTINATION {
        // The journal describes the copy inside the destination.
        return true;
    }
    let recorded = Path::new(record);
    if same_spelling(recorded, found) {
        return false;
    }
    if std::fs::metadata(recorded).is_err() {
        // The recorded copy is gone. The next run starts the file fresh and
        // would delete this one itself.
        return true;
    }
    match (
        std::fs::canonicalize(recorded),
        std::fs::canonicalize(found),
    ) {
        (Ok(a), Ok(b)) => a != b,
        // Some RAM disks and network drives can't canonicalize: unsure.
        _ => false,
    }
}

/// Clean every temp folder this library has used. For startup, off the main
/// thread: a temp folder on a network share that has gone away can hang.
pub fn sweep_all_temp(conn: &Mutex<Connection>, current: Option<&Path>) {
    let _gate = sweep_gate().blocking_write();
    let mut dirs = conn
        .lock()
        .ok()
        .and_then(|c| manifest::known_temp_dirs(&c).ok())
        .unwrap_or_default();
    if let Some(c) = current {
        if !dirs.iter().any(|d| same_spelling(d, c)) {
            dirs.push(c.to_path_buf());
        }
    }
    for dir in dirs {
        sweep_temp(conn, &dir, None);
    }
}

/// Remove a deleted job's folder from every temp folder this library used.
pub fn remove_job_temp(conn: &Mutex<Connection>, current: Option<&Path>, job_id: i64) {
    let Some((library, mut dirs)) = conn.lock().ok().and_then(|c| {
        Some((
            manifest::library_id(&c).ok()?,
            manifest::known_temp_dirs(&c).unwrap_or_default(),
        ))
    }) else {
        return;
    };
    dirs.extend(current.map(Path::to_path_buf));
    for temp in dirs {
        let dir = temp.join(format!("spillway-job-{job_id}"));
        if owned_by(&dir, &library) {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// Tidy one temp folder: a job's folder goes when the job does, and inside a
/// job's folder only the parts some unfinished file can still resume stay.
/// Only folders marked as this library's are touched.
///
/// `only_job` limits it to one job, for the end of that job's run. Never run
/// it on a job that is running: its parts in flight look like strays here.
pub fn sweep_temp(conn: &Mutex<Connection>, temp_dir: &Path, only_job: Option<i64>) {
    let Ok(entries) = std::fs::read_dir(temp_dir) else {
        return;
    };
    // Unreadable database: do nothing rather than guess what is still needed.
    let Some((jobs, library)) = conn.lock().ok().and_then(|c| {
        let jobs = manifest::list_jobs(&c).ok()?;
        let library = manifest::library_id(&c).ok()?;
        Some((
            jobs.into_iter()
                .map(|j| j.id)
                .collect::<std::collections::HashSet<_>>(),
            library,
        ))
    }) else {
        return;
    };

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(job_id) = name
            .strip_prefix("spillway-job-")
            .and_then(|n| n.parse::<i64>().ok())
        else {
            continue;
        };
        if only_job.is_some_and(|j| j != job_id) {
            continue;
        }
        let dir = entry.path();
        if !owned_by(&dir, &library) {
            continue;
        }
        if !jobs.contains(&job_id) {
            tracing::info!(dir = %dir.display(), "removing temp folder of a deleted job");
            let _ = std::fs::remove_dir_all(&dir);
            continue;
        }
        let Some(keep) = conn
            .lock()
            .ok()
            .and_then(|c| manifest::resumable_parts(&c, job_id).ok())
        else {
            continue;
        };
        let Ok(files) = std::fs::read_dir(&dir) else {
            continue;
        };
        for f in files.flatten() {
            let path = f.path();
            let Some(stem) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".part"))
            else {
                continue;
            };
            let wanted = keep.iter().any(|(drive_id, record)| {
                drive_id == stem && !part_is_stray(&path, record.as_deref())
            });
            if !wanted {
                tracing::info!(part = %path.display(), "removing a stray temp file");
                let _ = std::fs::remove_file(&path);
            }
        }
        // Gone once nothing but the owner mark is left in it.
        let only_mark = std::fs::read_dir(&dir)
            .map(|d| d.flatten().all(|e| e.file_name() == OWNER_FILE))
            .unwrap_or(false);
        if only_mark {
            let _ = std::fs::remove_file(dir.join(OWNER_FILE));
            let _ = std::fs::remove_dir(&dir);
        }
    }
}

/// Whether two paths are on the same drive, judged by their drive letter or
/// network share. A temp folder there is renamed into place, not copied, and so
/// does nothing for the destination drive.
fn same_volume(a: &Path, b: &Path) -> bool {
    match (a.components().next(), b.components().next()) {
        (Some(std::path::Component::Prefix(x)), Some(std::path::Component::Prefix(y))) => {
            x.as_os_str().eq_ignore_ascii_case(y.as_os_str())
        }
        _ => false,
    }
}

fn abs_path(root: &Path, rel: &str) -> PathBuf {
    root.join(&*crate::fsops::paths::native_rel(rel))
}

/// Execute a plan. Returns the failures that survived retry; the caller decides
/// whether to surface them as a partial success or a failed job.
pub async fn run_plan(
    ctx: Arc<JobContext>,
    plan: &SyncPlan,
    handle: JobHandle,
    progress_tx: mpsc::Sender<JobProgress>,
    permits: Arc<Semaphore>,
) -> Result<Vec<FileFailure>, anyhow::Error> {
    // Checked once, here, rather than discovered as "path not found" on every
    // file of the run, which is what an unplugged USB drive used to look like.
    let _gate = sweep_gate().read().await;
    if let Some(temp) = ctx.config.temp_dir.clone() {
        let (conn, job_id) = (Arc::clone(&ctx.conn), ctx.job_id);
        let claimed = tokio::task::spawn_blocking({
            let temp = temp.clone();
            move || claim_temp_dir(&conn, &temp, job_id)
        })
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e)));
        let temp = temp.as_path();
        if let Err(e) = claimed {
            anyhow::bail!(
                "The temp folder {} isn't available ({e}). Is its drive connected? \
                 Change or clear it in Settings.",
                temp.display()
            );
        }
        if same_volume(temp, &ctx.root) {
            tracing::info!(
                temp = %temp.display(),
                root = %ctx.root.display(),
                "temp folder is on the destination's drive; files are renamed, not copied"
            );
        }
    } else {
        // Said in the log too, so a slow run can be explained after the fact.
        let root = ctx.root.clone();
        let kind = tokio::task::spawn_blocking(move || crate::fsops::disk::drive_kind(&root))
            .await
            .unwrap_or(crate::fsops::disk::DriveKind::Unknown);
        if kind.is_slow_for_parallel_writes() {
            tracing::warn!(
                root = %ctx.root.display(),
                ?kind,
                "downloading straight to a hard or USB drive; a temp folder on an SSD is much faster"
            );
        }
    }

    let total_bytes = plan.download_bytes;
    let local_total = plan.local_bytes;
    let total_files = plan.items.len() as u64;
    let done_files = Arc::new(AtomicU64::new(0));
    let failures = Arc::new(Mutex::new(Vec::<FileFailure>::new()));

    // The budget is owned by the application, not by this job. Two jobs each
    // opening their own eight connections is sixteen, which is what Google's
    // abuse frontend answers with an HTML "Sorry" page instead of data.
    // Reduced further on sustained throttling — see the watchdog below.

    // Start the bar where the last run left off, as uploads already do. The
    // bytes a resumed file already holds are real progress, and without them the
    // header showed the full size of every queued file as still to come.
    let resumed = {
        let ids: Vec<&str> = plan
            .items
            .iter()
            .filter(|i| matches!(i.action, SyncAction::Download))
            .map(|i| i.scanned.file.id.as_str())
            .collect();
        with_conn(&ctx.conn, |c| {
            manifest::journaled_bytes(c, ctx.job_id, &ids)
        })
        .unwrap_or(0)
    };
    handle
        .done_bytes
        .store(resumed.min(total_bytes), Ordering::Relaxed);

    let reporter = spawn_reporter(
        progress_tx,
        handle.clone(),
        Arc::clone(&done_files),
        total_files,
        total_bytes,
        local_total,
    );
    let watchdog =
        spawn_throttle_watchdog(ctx.client.clone(), Arc::clone(&permits), handle.clone());

    let mut tasks = Vec::new();
    for item in &plan.items {
        let ctx = Arc::clone(&ctx);
        let permits = Arc::clone(&permits);
        let handle = handle.clone();
        let done_files = Arc::clone(&done_files);
        let failures = Arc::clone(&failures);
        let item = item.clone();

        tasks.push(tokio::spawn(async move {
            // Held as an Option so a finished download can hand its slot to
            // the next file while it is still being moved out of the temp folder.
            let Ok(permit) = permits.acquire_owned().await else {
                return;
            };
            let mut slot = Some(permit);
            if handle.cancel.is_cancelled() {
                return;
            }
            handle.active.fetch_add(1, Ordering::Relaxed);

            let rel = item.scanned.rel_path.clone();
            // Registered for the duration, so Cancel on this row reaches this
            // transfer and no other. Removed on every exit path below.
            let file_cancel = handle.begin_file(&rel);
            match apply_item(&ctx, &item, &handle, &file_cancel, &mut slot).await {
                Ok(()) => tracing::debug!(path = %rel, "item done"),
                Err(e) => {
                    // Neither kind of cancellation is a failure, and recording
                    // them as one is actively harmful: `set_failures` replaces
                    // the whole list, so pausing a job used to discard the real
                    // issues and leave a pile of "cancelled" entries marked
                    // permanently blocked in their place.
                    // Only a transfer that actually stopped for the Cancel is
                    // skipped. A Cancel clicked during the final checksum is
                    // ignored by the move that follows, and if that move then
                    // fails for its own reason, skipping would delete a file
                    // that was downloaded and checked.
                    let stopped = e
                        .downcast_ref::<downloader::DownloadError>()
                        .is_some_and(|d| matches!(d, downloader::DownloadError::Cancelled));
                    if handle.cancel.is_cancelled() {
                        tracing::debug!(path = %rel, "item stopped by pause");
                    } else if file_cancel.is_cancelled() && stopped {
                        tracing::info!(path = %rel, "item cancelled by hand");
                        let conn = Arc::clone(&ctx.conn);
                        let (job_id, path) = (ctx.job_id, rel.clone());
                        let (root, temp) = (ctx.root.clone(), ctx.config.temp_dir.clone());
                        let _ = tokio::task::spawn_blocking(move || {
                            let skipped = conn
                                .lock()
                                .ok()
                                .and_then(|c| manifest::skip_file(&c, job_id, &path).ok())
                                .flatten();
                            if let Some((drive_id, record)) = skipped {
                                discard_parts(
                                    &root,
                                    temp.as_deref(),
                                    job_id,
                                    &drive_id,
                                    record.as_deref(),
                                );
                            }
                        })
                        .await;
                    } else {
                        // The full chain, not just the outermost message — a bare
                        // "Bad Request" told us nothing the first time this failed.
                        tracing::error!(path = %rel, error = ?e, "item failed");
                        if let Ok(mut f) = failures.lock() {
                            f.push(FileFailure {
                                rel_path: rel.clone(),
                                error: format!("{e:#}"),
                            });
                        }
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
    watchdog.abort();

    // Every file of this run has stopped, so whatever is left in its temp
    // folder that no unfinished file can resume is a stray.
    if let Some(temp) = ctx.config.temp_dir.clone() {
        let (conn, job_id) = (Arc::clone(&ctx.conn), ctx.job_id);
        let _ = tokio::task::spawn_blocking(move || sweep_temp(&conn, &temp, Some(job_id))).await;
    }

    if let Ok(c) = ctx.conn.lock() {
        manifest::mark_synced(&c, ctx.job_id)?;
    }

    let out = failures.lock().map(|f| f.clone()).unwrap_or_default();
    Ok(out)
}

/// Short label for a planned action, for the log.
fn action_name(action: &SyncAction) -> &'static str {
    match action {
        SyncAction::Skip => "skip",
        SyncAction::Move { .. } => "move",
        SyncAction::Download => "download",
        SyncAction::Redownload { .. } => "redownload",
        SyncAction::Dedup { .. } => "dedup",
    }
}

/// Claim a manifest row before doing work that takes time.
///
/// `download_and_record` has always done this; the local paths did not, so a
/// multi-gigabyte cross-volume copy was invisible in the Transfers list for its
/// whole duration and then appeared, already finished. The row also marks the
/// file as *not* complete, so an interrupted copy re-plans next run instead of
/// being mistaken for a good file.
fn mark_in_progress(ctx: &JobContext, sf: &ScannedFile, size: u64) -> Result<(), anyhow::Error> {
    with_conn(&ctx.conn, |c| {
        manifest::upsert_file(
            c,
            ctx.job_id,
            &sf.file.drive_id(),
            &sf.rel_path,
            size,
            sf.file.md5_checksum.as_deref(),
            sf.file.modified_time.as_deref(),
            FileState::Downloading,
        )
        .map(|_| ())
    })
}

/// Record a finished file, whatever route it arrived by.
fn record_complete(ctx: &JobContext, sf: &ScannedFile, size: u64) -> Result<(), anyhow::Error> {
    with_conn(&ctx.conn, |c| {
        manifest::upsert_file(
            c,
            ctx.job_id,
            &sf.file.drive_id(),
            &sf.rel_path,
            size,
            sf.file.md5_checksum.as_deref(),
            sf.file.modified_time.as_deref(),
            FileState::Complete,
        )
        .map(|_| ())
    })
}

/// Carry out one planned action.
async fn apply_item(
    ctx: &JobContext,
    item: &PlannedItem,
    handle: &JobHandle,
    cancel: &CancellationToken,
    slot: &mut Option<OwnedSemaphorePermit>,
) -> Result<(), anyhow::Error> {
    let sf = &item.scanned;
    let root = ctx.root.as_path();
    let dest = abs_path(root, &sf.rel_path);
    let size = sf.file.size.unwrap_or(0);

    tracing::debug!(
        path = %sf.rel_path,
        action = action_name(&item.action),
        size,
        "item start"
    );

    match &item.action {
        SyncAction::Skip => Ok(()),

        SyncAction::Move { from } => {
            // Deliberately does NOT claim the row first, unlike every other arm.
            //
            // A Move only happens when this job already holds the file, complete,
            // at another path — that is the whole precondition. Its manifest row
            // is keyed on (job_id, drive_id), so writing "downloading at the new
            // path" before the rename repoints the only record we have at a file
            // that is not there yet. Lose the process in that window and the next
            // run sees no complete entry, re-downloads the whole thing from Drive,
            // and orphans the perfectly good copy still sitting at the old path —
            // which this app never deletes.
            //
            // Nothing is given up by waiting: the rename is a same-volume
            // metadata operation, so there is no progress to watch.
            let src = abs_path(root, from);
            if let Some(parent) = dest.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            // If the source vanished under us, fall through to a real download
            // rather than reporting a move that did not happen.
            if tokio::fs::rename(&src, &dest).await.is_err() {
                tracing::info!(path = %sf.rel_path, %from, "move source gone; downloading instead");
                handle.forfeit_local(size);
                return download_and_record(ctx, sf, handle, cancel, slot).await;
            }
            handle.local_bytes.fetch_add(size, Ordering::Relaxed);
            record_complete(ctx, sf, size)
        }

        SyncAction::Dedup { source } => {
            mark_in_progress(ctx, sf, size)?;
            if let Some(parent) = dest.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let src = PathBuf::from(source);
            // A hardlink costs no space and no transfer. Across volumes it is not
            // possible, so fall back to a copy — still cheaper than re-downloading.
            let linked = tokio::task::spawn_blocking({
                let src = src.clone();
                let dest = dest.clone();
                move || std::fs::hard_link(&src, &dest).is_ok()
            })
            .await
            .unwrap_or(false);

            if !linked {
                tracing::info!(
                    path = %sf.rel_path,
                    source = %src.display(),
                    size,
                    "hardlink unavailable (different volume); copying"
                );
                // Copy beside the destination and rename into place.
                //
                // Writing straight to `dest` meant a killed process left a
                // full-size, half-written file that looks complete in Explorer
                // and has no manifest row to mark it suspect. The download path
                // has used a .part file for exactly this reason from the start;
                // this one never did.
                let staging = staging_path(&dest);
                let _ = tokio::fs::remove_file(&staging).await;
                if tokio::fs::copy(&src, &staging).await.is_err()
                    || tokio::fs::rename(&staging, &dest).await.is_err()
                {
                    let _ = tokio::fs::remove_file(&staging).await;
                    tracing::warn!(
                        path = %sf.rel_path,
                        source = %src.display(),
                        "local copy failed; downloading instead"
                    );
                    handle.forfeit_local(size);
                    return download_and_record(ctx, sf, handle, cancel, slot).await;
                }
            }
            handle.local_bytes.fetch_add(size, Ordering::Relaxed);
            record_complete(ctx, sf, size)
        }

        SyncAction::Redownload { supersede } => {
            let old = abs_path(root, supersede);
            if tokio::fs::try_exists(&old).await.unwrap_or(false) {
                let stamp = superseded_name(supersede);
                let _ = tokio::fs::rename(&old, abs_path(root, &stamp)).await;
            }
            download_and_record(ctx, sf, handle, cancel, slot).await
        }

        SyncAction::Download => download_and_record(ctx, sf, handle, cancel, slot).await,
    }
}

/// Append a dated marker before the extension so the superseded copy sorts next
/// to its replacement instead of being buried.
fn superseded_name(rel_path: &str) -> String {
    let stamp = "superseded";
    match rel_path.rsplit_once('.') {
        Some((stem, ext)) => format!("{stem} ({stamp}).{ext}"),
        None => format!("{rel_path} ({stamp})"),
    }
}

async fn download_and_record(
    ctx: &JobContext,
    sf: &ScannedFile,
    handle: &JobHandle,
    cancel: &CancellationToken,
    slot: &mut Option<OwnedSemaphorePermit>,
) -> Result<(), anyhow::Error> {
    let id = sf.file.drive_id();
    let root = ctx.root.as_path();
    let dest = abs_path(root, &sf.rel_path);
    let config = &ctx.config;

    let file_id = with_conn(&ctx.conn, |c| {
        manifest::upsert_file(
            c,
            ctx.job_id,
            &id,
            &sf.rel_path,
            sf.file.size.unwrap_or(0),
            sf.file.md5_checksum.as_deref(),
            sf.file.modified_time.as_deref(),
            FileState::Downloading,
        )
    })?;

    // Google-native docs are exported, which cannot be ranged or checksummed.
    if export::is_google_native(&sf.file.mime_type) {
        let target = if config.export_pdf {
            export::pdf_target()
        } else {
            export::export_target(&sf.file.mime_type)
                .ok_or_else(|| anyhow::anyhow!("no export format for {}", sf.file.mime_type))?
        };

        // The scan named this file for the *default* export format; the PDF
        // setting is only known here. Rename to match what is actually written,
        // or the bytes land inside a .docx that opens as a corrupt document.
        let rel = export::swap_extension(&sf.rel_path, target.extension);
        let dest = abs_path(root, &rel);

        let resp = ctx
            .client
            .export(&id, target.mime, sf.resource_key.as_deref())
            .await?;
        let bytes = resp.bytes().await?;
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&dest, &bytes).await?;
        handle
            .done_bytes
            .fetch_add(bytes.len() as u64, Ordering::Relaxed);

        // Record the path actually written, so a re-sync recognises it.
        with_conn(&ctx.conn, |c| {
            manifest::upsert_file(
                c,
                ctx.job_id,
                &id,
                &rel,
                bytes.len() as u64,
                None,
                sf.file.modified_time.as_deref(),
                FileState::Complete,
            )
            .map(|_| ())
        })?;
        return Ok(());
    }

    let mut plan = with_conn(&ctx.conn, |c| manifest::load_segments(c, file_id))?;
    let size = sf.file.size.unwrap_or(0);

    let (part, resuming) = claim_part(ctx, file_id, &id).await?;
    if !resuming {
        // The journal, if any, describes bytes that are no longer there.
        if !plan.is_empty() && segments::total_done(&plan) >= size {
            // A crash between moving the file into place and recording it left
            // a journal that says "all done" and no part. The file is very
            // likely already in place; check it rather than fetch it again.
            if already_in_place(&dest, size, sf.file.md5_checksum.as_deref(), &handle.cancel).await
            {
                tracing::info!(path = %sf.rel_path, "found already in place after an interrupted move");
                with_conn(&ctx.conn, |c| {
                    manifest::finish_file(c, file_id, FileState::Complete)
                })?;
                return Ok(());
            }
        }
        if !plan.is_empty() {
            with_conn(&ctx.conn, |c| manifest::clear_segments(c, file_id))?;
            plan.clear();
        }
        // Whatever sits at the new location is not what any journal describes.
        let _ = tokio::fs::remove_file(&part).await;
    }

    let job = FileJob {
        id: id.clone(),
        resource_key: sf.resource_key.clone(),
        part_path: part.clone(),
        size: sf.file.size.unwrap_or(0),
        expected_md5: sf.file.md5_checksum.clone(),
    };

    // Segment progress is coalesced in memory and flushed on a timer.
    //
    // The previous version took the SQLite mutex per message. With eight files in
    // flight, each emitting an update every 4 MB, worker threads spent their time
    // blocked on a std::sync::Mutex inside async tasks — which parks the whole
    // runtime thread, not just the task. That is what made a running download
    // stop dead with no error.
    let (tx, mut rx) = mpsc::channel::<downloader::SegmentProgress>(1024);
    let journal_conn = Arc::clone(&ctx.conn);
    let journal = tokio::spawn(async move {
        let mut latest: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
        let mut flush = tokio::time::interval(JOURNAL_FLUSH);
        flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                msg = rx.recv() => match msg {
                    Some(p) => { latest.insert(p.idx, p.done); }
                    // Sender gone: write the final state and stop.
                    None => { flush_segments(&journal_conn, file_id, &latest).await; break; }
                },
                _ = flush.tick() => {
                    if !latest.is_empty() {
                        let snapshot = std::mem::take(&mut latest);
                        flush_segments(&journal_conn, file_id, &snapshot).await;
                    }
                }
            }
        }
    });

    // A journalled plan is only reused if it still describes this file under the
    // current segmentation rules. When it does not, the *plan* is rebuilt but the
    // progress is carried over — otherwise updating the app mid-transfer would
    // silently restart every in-flight file from zero.
    if !segments::is_valid_plan(&plan, job.size) {
        let carried = std::mem::take(&mut plan);
        let mut fresh = segments::plan(
            job.size,
            config.download.segment_size,
            config.download.split_threshold,
        );
        if !carried.is_empty() {
            segments::remap_progress(&carried, &mut fresh);
            tracing::info!(
                file_id,
                old_segments = carried.len(),
                new_segments = fresh.len(),
                carried_bytes = segments::total_done(&fresh),
                "re-planned segments and carried progress across"
            );
            with_conn(&ctx.conn, |c| manifest::clear_segments(c, file_id))?;
        }
        plan = fresh;
        let to_save = plan.clone();
        let conn = Arc::clone(&ctx.conn);
        // A 50 GB file still writes dozens of rows in one transaction; doing that
        // on a blocking thread keeps it off the async workers entirely.
        tokio::task::spawn_blocking(move || {
            if let Ok(c) = conn.lock() {
                let _ = manifest::save_segments(&c, file_id, &to_save);
            }
        })
        .await
        .ok();
    }

    let mut download_config = config.download.as_config();
    download_config.write_block =
        downloader::write_block_for(config.file_concurrency, config.download.segment_concurrency);
    let result = downloader::download_file(
        &ctx.client,
        &job,
        &mut plan,
        &download_config,
        Arc::clone(&handle.done_bytes),
        tx,
        cancel.clone(),
        Arc::clone(&ctx.limiter),
    )
    .await;

    let _ = journal.await;

    match result {
        Ok(()) => {
            if let Err(e) = move_into_place(ctx, handle, &sf.rel_path, &part, &dest, slot).await {
                // The segments still say "all done", so the next run verifies
                // the temp copy and tries the move again without re-downloading.
                let state = if matches!(e, downloader::DownloadError::Cancelled) {
                    FileState::Pending
                } else {
                    FileState::Failed
                };
                with_conn(&ctx.conn, |c| manifest::set_file_state(c, file_id, state))?;
                return Err(e.into());
            }
            with_conn(&ctx.conn, |c| {
                manifest::finish_file(c, file_id, FileState::Complete)
            })?;
            // Only now. Until the row says complete, this copy is what a resume
            // would use; deleting it first left a window where a crash meant
            // downloading the whole file again.
            let _ = tokio::fs::remove_file(&part).await;
            Ok(())
        }
        Err(e @ downloader::DownloadError::Checksum { .. }) => {
            // Resuming would verify the same bad bytes again and fail again, on
            // every run, forever. Start the file clean next time instead.
            with_conn(&ctx.conn, |c| {
                manifest::finish_file(c, file_id, FileState::Failed)
            })?;
            let _ = tokio::fs::remove_file(&part).await;
            Err(e.into())
        }
        Err(e) => {
            // `plan` now carries what each segment actually managed, including
            // the ones that failed, so writing it back preserves the resume point
            // rather than resetting it to zero.
            with_conn(&ctx.conn, |c| manifest::save_segments(c, file_id, &plan))?;
            let state = if matches!(e, downloader::DownloadError::Cancelled) {
                FileState::Pending
            } else {
                FileState::Failed
            };
            with_conn(&ctx.conn, |c| manifest::set_file_state(c, file_id, state))?;
            Err(e.into())
        }
    }
}

/// Put a downloaded, verified file into its destination.
///
/// The download slot is held until the move can actually start. Handed back at
/// once, finished files queued up for a slow hard drive while new downloads
/// kept filling the temp folder, until the SSD ran out of space. Held, a slow
/// destination slows the downloads to match, and the temp folder holds at most
/// about `file_concurrency + moves_at_once` files.
///
/// Stopped by Pause, but not by this file's own Cancel: by now the file is
/// downloaded and checked, and throwing that away is never what Cancel meant.
async fn move_into_place(
    ctx: &JobContext,
    handle: &JobHandle,
    rel_path: &str,
    part: &Path,
    dest: &Path,
    slot: &mut Option<OwnedSemaphorePermit>,
) -> Result<(), downloader::DownloadError> {
    if downloader::rename_into_place(part, dest).await? {
        drop(slot.take());
        return Ok(());
    }
    handle.begin_move(rel_path);
    let result = async {
        let _turn = tokio::select! {
            turn = ctx.moves.acquire() => turn.map_err(|_| downloader::DownloadError::Cancelled)?,
            _ = handle.cancel.cancelled() => return Err(downloader::DownloadError::Cancelled),
        };
        // Copying is disk work, not network work: the next file may download now.
        drop(slot.take());
        handle.copying.fetch_add(1, Ordering::Relaxed);
        let copied = downloader::copy_into_place(part, dest, &handle.cancel).await;
        handle.copying.fetch_sub(1, Ordering::Relaxed);
        copied
    }
    .await;
    handle.end_move(rel_path);
    result
}

/// Whether `dest` already holds this file: the right size and, when Drive gave
/// one, the right checksum.
async fn already_in_place(
    dest: &Path,
    size: u64,
    md5: Option<&str>,
    cancel: &CancellationToken,
) -> bool {
    match tokio::fs::metadata(dest).await {
        Ok(m) if m.is_file() && m.len() == size => {}
        _ => return false,
    }
    match md5 {
        // Pausable: on a hard drive this reads for minutes. A pause counts as
        // "not in place", which only means the file downloads fresh.
        Some(expected) => crate::engine::verify::md5_file_cancellable(dest, cancel)
            .await
            .ok()
            .flatten()
            .is_some_and(|actual| actual.eq_ignore_ascii_case(expected)),
        None => true,
    }
}

/// How often journaled segment progress is written. A crash loses at most this
/// much bookkeeping, which costs a few seconds of re-download — cheap next to
/// taking the database lock thousands of times a minute.
const JOURNAL_FLUSH: Duration = Duration::from_secs(2);

/// Write a batch of segment offsets on a blocking thread, in one transaction.
async fn flush_segments(
    conn: &Arc<Mutex<Connection>>,
    file_id: i64,
    latest: &std::collections::HashMap<u32, u64>,
) {
    if latest.is_empty() {
        return;
    }
    let rows: Vec<(u32, u64)> = latest.iter().map(|(k, v)| (*k, *v)).collect();
    let conn = Arc::clone(conn);
    let _ = tokio::task::spawn_blocking(move || {
        let Ok(c) = conn.lock() else { return };
        let Ok(tx) = c.unchecked_transaction() else {
            return;
        };
        {
            let Ok(mut stmt) =
                tx.prepare("UPDATE segments SET done = ?3 WHERE file_id = ?1 AND idx = ?2")
            else {
                return;
            };
            for (idx, done) in rows {
                let _ = stmt.execute(rusqlite::params![file_id, idx, done as i64]);
            }
        }
        let _ = tx.commit();
    })
    .await;
}

/// Run a short synchronous database operation. The guard is never held across an
/// await, which would both deadlock and fail to compile as `Send`.
fn with_conn<T, F>(conn: &Arc<Mutex<Connection>>, f: F) -> Result<T, anyhow::Error>
where
    F: FnOnce(&Connection) -> Result<T, crate::store::db::DbError>,
{
    let guard = conn
        .lock()
        .map_err(|_| anyhow::anyhow!("manifest lock poisoned"))?;
    Ok(f(&guard)?)
}

/// Split the run's remaining target between "download" and "copy locally".
///
/// Work booked as a local copy that turned into a download **moves** buckets, it
/// does not leave. Subtracting it from the local target without adding it to the
/// download target would shrink the grand total while the downloaded bytes kept
/// arriving, and the progress bar would run past 100%.
fn split_targets(planned_download: u64, planned_local: u64, forfeited: u64) -> (u64, u64) {
    let forfeited = forfeited.min(planned_local);
    (planned_download + forfeited, planned_local - forfeited)
}

/// Emit an aggregated snapshot on a fixed tick, with a smoothed rate.
fn spawn_reporter(
    tx: mpsc::Sender<JobProgress>,
    handle: JobHandle,
    done_files: Arc<AtomicU64>,
    total_files: u64,
    total_bytes: u64,
    local_total: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // Not zero: a resumed run starts with bytes already counted, and measuring
        // the first tick against zero would report them as one enormous burst.
        let mut last_bytes =
            handle.done_bytes.load(Ordering::Relaxed) + handle.local_bytes.load(Ordering::Relaxed);
        let mut last_at = Instant::now();
        let mut smoothed = 0f64;

        loop {
            tokio::time::sleep(PROGRESS_TICK).await;
            let now = Instant::now();
            let bytes = handle.done_bytes.load(Ordering::Relaxed);
            let local = handle.local_bytes.load(Ordering::Relaxed);
            // Rate covers both: a dedup run moves real bytes at a real speed, and
            // reporting only the downloaded half showed a dash while the disks
            // were saturated.
            let moved = bytes + local;
            let elapsed = now.duration_since(last_at).as_secs_f64().max(0.001);
            let instant_rate = (moved.saturating_sub(last_bytes)) as f64 / elapsed;
            // Exponential smoothing: a raw per-tick rate jitters too much to read.
            smoothed = if smoothed == 0.0 {
                instant_rate
            } else {
                smoothed * 0.7 + instant_rate * 0.3
            };
            last_bytes = moved;
            last_at = now;

            let (download_target, local_target) =
                split_targets(total_bytes, local_total, handle.forfeited_local());

            let snapshot = JobProgress {
                total_files,
                done_files: done_files.load(Ordering::Relaxed),
                total_bytes: download_target,
                done_bytes: bytes,
                local_total: local_target,
                local_done: local,
                bytes_per_sec: smoothed as u64,
                active_files: handle.active.load(Ordering::Relaxed),
                moving_files: handle.copying.load(Ordering::Relaxed),
                waiting_files: (handle.moving_paths().len() as u64)
                    .saturating_sub(handle.copying.load(Ordering::Relaxed)),
                ..Default::default()
            };
            if tx.send(snapshot).await.is_err() {
                break;
            }
        }
    })
}

/// Shed concurrency when Drive starts pushing back, and recover slowly.
///
/// Without this a 1 Gbps machine keeps re-triggering the same rate limit and the
/// job goes slower than it would at half the parallelism.
fn spawn_throttle_watchdog(
    client: DriveClient,
    permits: Arc<Semaphore>,
    handle: JobHandle,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        const WINDOW: Duration = Duration::from_secs(5);
        const THROTTLE_TRIGGER: u64 = 3;
        let mut last_count = client.throttle_count();
        let mut shed: Vec<tokio::sync::OwnedSemaphorePermit> = Vec::new();

        loop {
            tokio::time::sleep(WINDOW).await;
            if handle.cancel.is_cancelled() {
                break;
            }
            let now = client.throttle_count();
            let delta = now.saturating_sub(last_count);
            last_count = now;

            if delta >= THROTTLE_TRIGGER {
                // Hold permits rather than resizing: acquiring one removes it from
                // circulation until we drop it, and never below one worker.
                if permits.available_permits() > 1 {
                    if let Ok(p) = Arc::clone(&permits).try_acquire_owned() {
                        shed.push(p);
                    }
                }
            } else if delta == 0 {
                // Quiet window — give one worker back.
                shed.pop();
            }
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn superseded_name_keeps_the_extension_sortable() {
        assert_eq!(superseded_name("a/b.mp4"), "a/b (superseded).mp4");
        assert_eq!(superseded_name("README"), "README (superseded)");
    }

    #[cfg(windows)]
    #[test]
    fn part_files_live_under_a_hidden_folder_in_the_output_root() {
        let p = part_path(Path::new("D:\\Out"), None, 7, &DriveId::new("abc"));
        assert!(p.starts_with("D:\\Out\\.spillway\\tmp"));
        assert!(p.to_string_lossy().ends_with("abc.part"));
    }

    #[test]
    fn a_temp_part_is_only_called_stray_when_its_record_clearly_points_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().join("spillway-job-1").join("abc.part");
        std::fs::create_dir_all(here.parent().unwrap()).unwrap();
        std::fs::write(&here, b"x").unwrap();
        let elsewhere = dir.path().join("other.part");
        std::fs::write(&elsewhere, b"x").unwrap();

        assert!(
            !part_is_stray(&here, None),
            "a legacy row resumes from here"
        );
        assert!(part_is_stray(&here, Some(PART_IN_DESTINATION)));
        let shouted = here.to_string_lossy().to_uppercase().replace('\\', "/");
        assert!(
            !part_is_stray(&here, Some(&shouted)),
            "case and slashes don't matter"
        );
        let verbatim = format!(r"\\?\{}", here.display());
        assert!(!part_is_stray(&here, Some(&verbatim)));
        assert!(part_is_stray(&here, Some(&elsewhere.display().to_string())));
        let missing = dir.path().join("gone.part");
        assert!(part_is_stray(&here, Some(&missing.display().to_string())));
    }

    #[cfg(not(windows))]
    #[test]
    fn part_files_live_under_a_hidden_folder_in_the_output_root_on_unix() {
        let p = part_path(Path::new("/Out"), None, 7, &DriveId::new("abc"));
        assert!(p.starts_with("/Out/.spillway/tmp"));
        assert!(p.to_string_lossy().ends_with("abc.part"));
    }

    #[cfg(not(windows))]
    #[test]
    fn with_a_temp_folder_each_job_gets_its_own_folder_there_on_unix() {
        let temp = Path::new("/Fast");
        let a = part_path(Path::new("/Out"), Some(temp), 7, &DriveId::new("abc"));
        let b = part_path(Path::new("/Out"), Some(temp), 8, &DriveId::new("abc"));
        assert_eq!(a, PathBuf::from("/Fast/spillway-job-7/abc.part"));
        assert_ne!(a, b);
    }

    #[cfg(windows)]
    #[test]
    fn with_a_temp_folder_each_job_gets_its_own_folder_there() {
        let temp = Path::new("C:\\Fast");
        let a = part_path(Path::new("D:\\Out"), Some(temp), 7, &DriveId::new("abc"));
        let b = part_path(Path::new("D:\\Out"), Some(temp), 8, &DriveId::new("abc"));
        assert_eq!(a, PathBuf::from("C:\\Fast\\spillway-job-7\\abc.part"));
        assert_ne!(a, b);
    }

    /// Only `rel_path` matters to ordering; the rest is filler.
    fn item(rel: &str) -> PlannedItem {
        PlannedItem {
            scanned: ScannedFile {
                file: crate::drive::model::DriveFile {
                    id: rel.to_string(),
                    name: rel.to_string(),
                    mime_type: "video/mp4".into(),
                    size: Some(1),
                    md5_checksum: None,
                    modified_time: None,
                    version: None,
                    shortcut_details: None,
                    capabilities: None,
                    resource_key: None,
                },
                rel_path: rel.to_string(),
                resource_key: None,
            },
            action: SyncAction::Download,
        }
    }

    fn paths(items: &[PlannedItem]) -> Vec<&str> {
        items.iter().map(|i| i.scanned.rel_path.as_str()).collect()
    }

    #[test]
    fn priorities_promote_a_folder_without_reordering_anything_else() {
        let items = vec![
            item("Aerial/a.mp4"),
            item("Sony/b.mp4"),
            item("Sony/c.mp4"),
            item("Zoom/d.mp4"),
        ];
        let out = order_items(items, &Exclusions::new(["Sony"]));
        assert_eq!(
            paths(&out),
            vec!["Sony/b.mp4", "Sony/c.mp4", "Aerial/a.mp4", "Zoom/d.mp4"],
            "promotion must be stable — the rest keeps its original order"
        );
    }

    fn sized(rel: &str, size: u64) -> PlannedItem {
        let mut i = item(rel);
        i.scanned.file.size = Some(size);
        i
    }

    #[test]
    fn name_order_is_alphabetical_and_ignores_case() {
        let mut items = vec![
            item("Sony/b.mp4"),
            item("canon/z.mp4"),
            item("Canon/a.mp4"),
            item("Aerial/x.mp4"),
        ];
        sort_items(&mut items, DownloadOrder::Name);
        assert_eq!(
            paths(&items),
            vec!["Aerial/x.mp4", "Canon/a.mp4", "canon/z.mp4", "Sony/b.mp4"]
        );
    }

    #[test]
    fn largest_first_puts_the_biggest_file_at_the_head() {
        let mut items = vec![sized("b.mp4", 5), sized("a.mp4", 50), sized("c.mp4", 20)];
        sort_items(&mut items, DownloadOrder::LargestFirst);
        assert_eq!(paths(&items), vec!["a.mp4", "c.mp4", "b.mp4"]);
    }

    #[test]
    fn smallest_first_is_the_reverse_and_ties_break_by_name() {
        let mut items = vec![sized("z.mp4", 5), sized("a.mp4", 50), sized("m.mp4", 5)];
        sort_items(&mut items, DownloadOrder::SmallestFirst);
        assert_eq!(paths(&items), vec!["m.mp4", "z.mp4", "a.mp4"]);
    }

    #[test]
    fn the_cli_spellings_parse_and_nonsense_does_not() {
        assert_eq!(DownloadOrder::parse("Name"), Some(DownloadOrder::Name));
        assert_eq!(
            DownloadOrder::parse("largest"),
            Some(DownloadOrder::LargestFirst)
        );
        assert_eq!(
            DownloadOrder::parse("smallest"),
            Some(DownloadOrder::SmallestFirst)
        );
        assert_eq!(DownloadOrder::parse("random"), None);
    }

    #[test]
    fn an_empty_priority_set_leaves_the_plan_exactly_as_it_was() {
        let items = vec![item("a.mp4"), item("b.mp4")];
        let out = order_items(items, &Exclusions::default());
        assert_eq!(paths(&out), vec!["a.mp4", "b.mp4"]);
    }

    #[test]
    fn a_priority_folder_does_not_promote_a_sibling_sharing_its_prefix() {
        let items = vec![item("DroneBackup/a.mp4"), item("Drone/b.mp4")];
        let out = order_items(items, &Exclusions::new(["Drone"]));
        assert_eq!(paths(&out), vec!["Drone/b.mp4", "DroneBackup/a.mp4"]);
    }

    #[cfg(windows)]
    #[test]
    fn relative_paths_become_windows_paths() {
        let p = abs_path(Path::new("D:\\Out"), "Season 1/ep01.mp4");
        assert_eq!(p, PathBuf::from("D:\\Out\\Season 1\\ep01.mp4"));
    }

    #[cfg(not(windows))]
    #[test]
    fn relative_paths_become_real_subfolders_on_unix() {
        let p = abs_path(Path::new("/Out"), "Season 1/ep01.mp4");
        assert_eq!(p, PathBuf::from("/Out/Season 1/ep01.mp4"));
        assert_eq!(p.file_name().unwrap(), "ep01.mp4");
    }

    #[test]
    fn staging_sits_beside_the_destination_and_keeps_the_whole_name() {
        // Same directory, or the rename at the end stops being atomic.
        let dest = PathBuf::from("D:\\Out\\Season 1\\ep01.mp4");
        let staged = staging_path(&dest);
        assert_eq!(staged.parent(), dest.parent());
        assert_eq!(
            staged,
            PathBuf::from("D:\\Out\\Season 1\\ep01.mp4.spillway-part")
        );
    }

    /// A job with one tracked, complete file, for the `gone` tests below.
    fn job_with_one_tracked_file(conn: &Connection) -> i64 {
        let job = manifest::create_job(
            conn,
            &DriveId::new("root"),
            None,
            "j",
            std::path::Path::new("D:\\Out"),
        )
        .unwrap();
        manifest::upsert_file(
            conn,
            job,
            &DriveId::new("file1"),
            "a/clip.mp4",
            10,
            Some("md5"),
            Some("t1"),
            FileState::Complete,
        )
        .unwrap();
        job
    }

    #[test]
    fn a_complete_scan_reports_a_file_that_vanished_from_drive() {
        let conn = crate::store::db::open_in_memory().unwrap();
        let job = job_with_one_tracked_file(&conn);

        // Drive returned nothing and said so cleanly: the file really is gone.
        let scan = Scan::default();
        let plan = build_plan(&conn, job, &scan, DownloadOrder::Name).unwrap();
        assert_eq!(plan.gone, vec!["a/clip.mp4".to_string()]);
    }

    #[test]
    fn an_incomplete_scan_reports_nothing_as_gone() {
        let conn = crate::store::db::open_in_memory().unwrap();
        let job = job_with_one_tracked_file(&conn);

        // Same empty result, but the listing failed. "Absent from Drive" is not a
        // conclusion this scan is entitled to draw.
        let scan = Scan {
            errors: vec![("/".to_string(), "503 backend error".to_string())],
            ..Default::default()
        };
        let plan = build_plan(&conn, job, &scan, DownloadOrder::Name).unwrap();
        assert!(
            plan.gone.is_empty(),
            "a failed listing must not make tracked files look deleted: {:?}",
            plan.gone
        );
    }

    #[test]
    fn a_forfeited_copy_moves_between_buckets_and_keeps_the_grand_total() {
        // 200 GB of copying planned, 10 GB of it ends up downloaded instead.
        let (download, local) = split_targets(50, 200, 10);
        assert_eq!((download, local), (60, 190));
        // The number the progress bar divides by must not move.
        assert_eq!(download + local, 50 + 200);
    }

    #[test]
    fn forfeiting_every_planned_copy_leaves_a_pure_download() {
        let (download, local) = split_targets(0, 200, 200);
        assert_eq!((download, local), (200, 0));
        // Zero local target is what stops the UI calling an all-download run a copy.
        assert_eq!(local, 0);
    }

    #[test]
    fn forfeiting_more_than_was_planned_cannot_inflate_the_total() {
        // Belt and braces: the accounting should never let this happen, but an
        // over-count must not silently grow the denominator.
        let (download, local) = split_targets(50, 200, 999);
        assert_eq!(download + local, 250);
    }

    #[test]
    fn staging_survives_double_extensions_and_no_extension() {
        assert_eq!(
            staging_path(Path::new("D:\\a\\archive.tar.gz")),
            PathBuf::from("D:\\a\\archive.tar.gz.spillway-part")
        );
        assert_eq!(
            staging_path(Path::new("D:\\a\\README")),
            PathBuf::from("D:\\a\\README.spillway-part")
        );
    }
}
