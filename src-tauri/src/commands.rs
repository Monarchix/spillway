//! The Tauri IPC surface.
//!
//! Thin by design: every command validates its input, delegates to a core module,
//! and maps errors to plain strings the UI can show. No transfer logic lives here.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, State};

use crate::app_state::AppState;
use crate::auth::oauth;
use crate::auth::store::{self, Secret};
use crate::drive::list;
use crate::drive::url;
use crate::engine::scheduler::{self, JobConfig, JobContext, JobHandle};
use crate::fsops::relocate;
use crate::store::manifest;

type Reply<T> = Result<T, String>;

// ------------------------------------------------------------------ view types

#[derive(Serialize)]
pub struct SetupStatus {
    pub has_client: bool,
    pub signed_in: bool,
    pub has_api_key: bool,
    /// Signed in *and* granted write access. A sign-in from before uploads
    /// existed only carries read-only, and needs one more consent.
    pub can_upload: bool,
}

/// Where the scope Google actually granted at the last sign-in is kept.
pub const GRANTED_SCOPE_KEY: &str = "granted_scope";

#[derive(Serialize)]
pub struct JobView {
    pub id: i64,
    pub name: String,
    pub drive_id: String,
    pub root_path: String,
    pub last_sync_at: Option<String>,
    pub file_count: i64,
    pub total_bytes: i64,
}

#[derive(Serialize, Clone)]
pub struct ScanProgressEvent {
    pub folders: u64,
    pub files: u64,
    pub bytes: u64,
    pub google_docs: u64,
}

#[derive(Serialize)]
pub struct ScanPreview {
    pub drive_id: String,
    pub resource_key: Option<String>,
    pub folders: u64,
    pub files: u64,
    pub bytes: u64,
    pub google_docs: u64,
    pub skipped: u64,
    pub errors: Vec<String>,
    /// The full folder tree with aggregate sizes, so the picker can show what
    /// each folder costs before anything is downloaded.
    pub tree: crate::drive::tree::TreeNode,
}

#[derive(Serialize, Clone)]
pub struct JobProgressEvent {
    pub job_id: i64,
    pub total_files: u64,
    pub done_files: u64,
    pub total_bytes: u64,
    pub done_bytes: u64,
    /// Bytes this run copies from a copy the library already holds, rather than
    /// fetching from Drive. Zero for an ordinary download.
    pub local_total: u64,
    pub local_done: u64,
    pub bytes_per_sec: u64,
    pub active_files: u64,
    /// Of `active_files`, those downloaded and copying out of the temp folder
    /// now, and those waiting for their turn to.
    pub moving_files: u64,
    pub waiting_files: u64,
}

#[derive(Serialize)]
pub struct SyncResult {
    pub downloaded: u64,
    pub skipped: u64,
    pub moved: u64,
    pub deduped: u64,
    pub redownloaded: u64,
    pub gone: Vec<String>,
    pub failures: Vec<FailureView>,
}

#[derive(Serialize)]
pub struct FailureView {
    pub path: String,
    pub error: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct SettingsView {
    pub file_concurrency: usize,
    pub segment_concurrency: usize,
    pub segment_size_mb: u64,
    pub split_threshold_mb: u64,
    pub export_pdf: bool,
    // Everything below arrived after the first release, so each carries a
    // default: a settings row written by the old build must still parse, or
    // upgrading silently resets the sliders the user carefully lowered.
    /// Megabits per second, matching how an internet plan is sold. Zero is uncapped.
    #[serde(default)]
    pub rate_limit_mbps: u64,
    /// Which files are taken first. A row saved before this existed reads as by-name.
    #[serde(default)]
    pub download_order: crate::engine::scheduler::DownloadOrder,
    #[serde(default)]
    pub schedule_enabled: bool,
    #[serde(default = "default_start_hour")]
    pub schedule_start_hour: u32,
    #[serde(default = "default_end_hour")]
    pub schedule_end_hour: u32,
    #[serde(default = "default_true")]
    pub keep_awake: bool,
    #[serde(default = "default_true")]
    pub notify_on_finish: bool,
    #[serde(default)]
    pub proxy_mode: crate::net::ProxyMode,
    #[serde(default)]
    pub proxy_host: String,
    #[serde(default)]
    pub proxy_port: u16,
    #[serde(default)]
    pub proxy_username: String,
    /// Write-only. Never serialized — not back to the UI, and not into the
    /// settings row, which is plain text in the database. Empty or absent
    /// keeps whatever is stored.
    #[serde(default, skip_serializing)]
    pub proxy_password: Option<String>,
    /// Read-only: whether a password is stored, so the field can say so
    /// without the password itself ever leaving the credential store.
    #[serde(default)]
    pub proxy_has_password: bool,
    /// Download into this folder, then move each finished file into place.
    /// Empty downloads straight into the destination.
    #[serde(default)]
    pub temp_dir: String,
    /// How many finished files are moved out of the temp folder at once.
    #[serde(default = "default_moves_at_once")]
    pub moves_at_once: usize,
}

fn default_true() -> bool {
    true
}
fn default_moves_at_once() -> usize {
    1
}

/// The most finished files that may be moved out of the temp folder at once.
const MAX_MOVES_AT_ONCE: usize = 8;
fn default_start_hour() -> u32 {
    1
}
fn default_end_hour() -> u32 {
    7
}

// ---------------------------------------------------------------------- setup

#[tauri::command]
pub fn setup_status(state: State<'_, AppState>) -> SetupStatus {
    let signed_in = store::is_signed_in();
    let granted = state
        .conn
        .lock()
        .ok()
        .and_then(|c| manifest::get_meta(&c, GRANTED_SCOPE_KEY).ok().flatten())
        .unwrap_or_default();
    SetupStatus {
        has_client: store::has_client_credentials(),
        signed_in,
        has_api_key: matches!(store::get(Secret::ApiKey), Ok(Some(k)) if !k.is_empty()),
        can_upload: signed_in && oauth::grants_upload(&granted),
    }
}

#[tauri::command]
pub fn save_client_credentials(client_id: String, client_secret: String) -> Reply<()> {
    let id = client_id.trim();
    let secret = client_secret.trim();
    if id.is_empty() || secret.is_empty() {
        return Err("Both the client ID and client secret are required.".into());
    }
    // A quick shape check catches the most common paste error before a confusing
    // OAuth failure three screens later.
    if !id.ends_with(".apps.googleusercontent.com") {
        return Err(
            "That client ID looks wrong — it should end in .apps.googleusercontent.com".into(),
        );
    }
    store::set(Secret::ClientId, id).map_err(|e| e.to_string())?;
    store::set(Secret::ClientSecret, secret).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn save_api_key(api_key: String) -> Reply<()> {
    let key = api_key.trim();
    if key.is_empty() {
        return store::delete(Secret::ApiKey).map_err(|e| e.to_string());
    }
    store::set(Secret::ApiKey, key).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn sign_in(state: State<'_, AppState>) -> Reply<()> {
    let client_id = store::get(Secret::ClientId)
        .map_err(|e| e.to_string())?
        .ok_or("Add your OAuth client ID first.")?;
    let client_secret = store::get(Secret::ClientSecret)
        .map_err(|e| e.to_string())?
        .ok_or("Add your OAuth client secret first.")?;

    let tokens = oauth::interactive_login(&client_id, &client_secret)
        .await
        .map_err(|e| e.to_string())?;

    let refresh = tokens.refresh_token.ok_or(
        "Google did not return a refresh token. Set the consent screen to \"In production\" \
         and try again — in \"Testing\" mode sign-in expires every 7 days.",
    )?;
    store::set(Secret::RefreshToken, &refresh).map_err(|e| e.to_string())?;
    // Recorded rather than assumed: Google's consent screen lets each scope be
    // unticked, so what was asked for is not necessarily what was granted.
    if let Ok(conn) = state.conn.lock() {
        let _ = manifest::set_meta(
            &conn,
            GRANTED_SCOPE_KEY,
            tokens.scope.as_deref().unwrap_or_default(),
        );
    }
    state.forget_token();
    Ok(())
}

#[tauri::command]
pub fn sign_out(state: State<'_, AppState>) -> Reply<()> {
    state.forget_token();
    if let Ok(conn) = state.conn.lock() {
        let _ = manifest::set_meta(&conn, GRANTED_SCOPE_KEY, "");
    }
    store::delete(Secret::RefreshToken).map_err(|e| e.to_string())
}

// ----------------------------------------------------------------------- jobs

#[tauri::command]
pub fn list_jobs(state: State<'_, AppState>) -> Reply<Vec<JobView>> {
    let conn = state.conn.lock().map_err(|_| "database busy")?;
    let jobs = manifest::list_jobs(&conn).map_err(|e| e.to_string())?;

    jobs.into_iter()
        .map(|j| {
            let (file_count, total_bytes) = conn
                .query_row(
                    "SELECT count(*), coalesce(sum(size), 0) FROM files
                     WHERE job_id = ?1 AND state = 'complete'",
                    [j.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap_or((0, 0));
            Ok(JobView {
                id: j.id,
                name: j.name,
                drive_id: j.drive_id.as_str().to_string(),
                root_path: j.root_path.to_string_lossy().into_owned(),
                last_sync_at: j.last_sync_at,
                file_count,
                total_bytes,
            })
        })
        .collect()
}

/// Walk a link without downloading anything, streaming a live tally to the UI.
#[tauri::command]
pub async fn preview_link(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    link: String,
) -> Reply<ScanPreview> {
    let parsed = url::parse(&link).map_err(|e| e.to_string())?;
    let client = state.client().await?;

    let app_for_progress = app.clone();
    let scan = list::scan(
        &client,
        &parsed.id,
        parsed.resource_key.as_deref(),
        move |p| {
            let _ = app_for_progress.emit(
                "scan-progress",
                ScanProgressEvent {
                    folders: p.folders,
                    files: p.files,
                    bytes: p.bytes,
                    google_docs: p.google_docs,
                },
            );
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    let tree = crate::drive::tree::build(&scan.files);

    Ok(ScanPreview {
        drive_id: parsed.id.as_str().to_string(),
        resource_key: parsed.resource_key,
        folders: scan.progress.folders,
        files: scan.progress.files,
        bytes: scan.progress.bytes,
        google_docs: scan.progress.google_docs,
        skipped: scan.progress.skipped_undownloadable,
        errors: scan
            .errors
            .iter()
            .map(|(p, e)| format!("{p}: {e}"))
            .collect(),
        tree,
    })
}

/// Replace what a job should skip. Safe to call between syncs — the next run
/// simply plans against the new set.
#[tauri::command]
pub fn set_job_exclusions(
    state: State<'_, AppState>,
    job_id: i64,
    excluded: Vec<String>,
) -> Reply<()> {
    let conn = state.conn.lock().map_err(|_| "database busy")?;
    let set = crate::store::selection::Exclusions::new(excluded);
    manifest::set_exclusions(&conn, job_id, &set).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_job_exclusions(state: State<'_, AppState>, job_id: i64) -> Reply<Vec<String>> {
    let conn = state.conn.lock().map_err(|_| "database busy")?;
    Ok(manifest::exclusions_for_job(&conn, job_id)
        .map_err(|e| e.to_string())?
        .to_sorted_vec())
}

#[tauri::command]
pub fn create_job(
    state: State<'_, AppState>,
    link: String,
    name: String,
    root: String,
    excluded: Vec<String>,
) -> Reply<i64> {
    let parsed = url::parse(&link).map_err(|e| e.to_string())?;
    let root = PathBuf::from(&root);
    if !root.is_absolute() {
        return Err("Choose a full folder path for the destination.".into());
    }
    refuse_temp_overlap(&state, &root)?;
    let label = if name.trim().is_empty() {
        "Drive folder".to_string()
    } else {
        name.trim().to_string()
    };

    let conn = state.conn.lock().map_err(|_| "database busy")?;
    let job_id = manifest::create_job(
        &conn,
        &parsed.id,
        parsed.resource_key.as_deref(),
        &label,
        &root,
    )
    .map_err(|e| e.to_string())?;

    if !excluded.is_empty() {
        let set = crate::store::selection::Exclusions::new(excluded);
        manifest::set_exclusions(&conn, job_id, &set).map_err(|e| e.to_string())?;
    }
    Ok(job_id)
}

/// Scan, plan, and execute one job. Progress arrives as `job-progress` events.
#[tauri::command]
pub async fn sync_job(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    job_id: i64,
) -> Reply<SyncResult> {
    let (drive_id, resource_key, root) = {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        let job = manifest::list_jobs(&conn)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|j| j.id == job_id)
            .ok_or("That job no longer exists.")?;
        (job.drive_id, job.resource_key, job.root_path)
    };

    let client = state.client().await?;
    let config = state
        .config
        .lock()
        .map(|c| c.clone())
        .unwrap_or_else(|_| JobConfig::default());

    // Refused rather than queued. A transfer that silently does nothing for six
    // hours is indistinguishable from a broken one, and the scheduler ticker is
    // what starts jobs inside the window — pressing Start yourself is an
    // explicit act that deserves an explicit answer.
    if !config.window.allows_now() {
        return Err(format!(
            "Transfers are scheduled for {:02}:00–{:02}:00 and it is {:02}:00. \
             Turn off the schedule in Settings to run now.",
            config.window.start_hour,
            config.window.end_hour,
            crate::engine::schedule::local_hour()
        ));
    }

    // Registered *before* the scan. Enumerating a large tree takes minutes, and
    // Pause did nothing during that whole window because the handle did not yet
    // exist. The guard also removes the entry on every exit path — an early
    // return used to leave the job permanently marked "running", which then
    // blocked relocation and made a retry look like it had hung.
    let handle = JobHandle::new();
    let _running = RunningGuard::register(&state, job_id, handle.clone())?;

    // Enumerating a big tree takes minutes. Without these events the Transfers
    // screen sits on "Idle" the whole time and looks like nothing is happening.
    let app_for_scan = app.clone();
    let scan = list::scan_cancellable(
        &client,
        &drive_id,
        resource_key.as_deref(),
        move |p| {
            if let Some(state) = app_for_scan.try_state::<AppState>() {
                if let Ok(mut scans) = state.scans.lock() {
                    scans.insert(
                        job_id,
                        crate::app_state::ScanTally {
                            folders: p.folders,
                            files: p.files,
                            bytes: p.bytes,
                            google_docs: p.google_docs,
                        },
                    );
                }
            }
            let _ = app_for_scan.emit(
                "scan-progress",
                ScanProgressEvent {
                    folders: p.folders,
                    files: p.files,
                    bytes: p.bytes,
                    google_docs: p.google_docs,
                },
            );
        },
        &handle.cancel,
    )
    .await
    .map_err(|e| e.to_string());
    if let Ok(mut scans) = state.scans.lock() {
        scans.remove(&job_id);
    }
    let scan = scan?;

    // A folder that fails to list is dropped from the scan and its error kept in
    // `scan.errors`, so one unreadable subfolder cannot sink an otherwise good
    // run. Nothing read those during a sync — only the link preview and the CLI
    // did — so a transient failure on the *root* produced an empty scan, an empty
    // plan, every tracked file reported gone, and a job that finished in
    // milliseconds looking like success, without one line in the log.
    tracing::info!(
        folders = scan.progress.folders,
        files = scan.progress.files,
        bytes = scan.progress.bytes,
        google_docs = scan.progress.google_docs,
        failed_folders = scan.errors.len(),
        "scan complete"
    );
    for (folder, err) in scan.errors.iter().take(20) {
        tracing::warn!(%folder, error = %err, "could not list folder; its contents are missing from this scan");
    }

    // Refused rather than run. Continuing would plan zero work and call it done,
    // which is indistinguishable from a finished job and leaves the user staring
    // at a folder that never fills.
    if scan.files.is_empty() && !scan.errors.is_empty() {
        let (folder, err) = &scan.errors[0];
        let where_ = if folder == "/" {
            "the top folder"
        } else {
            folder
        };
        return Err(format!(
            "Could not read anything from Drive — {} folder listing(s) failed, starting with {where_} ({err}). \
             Nothing has been changed; press Start to try again.",
            scan.errors.len()
        ));
    }

    if handle.cancel.is_cancelled() {
        return Err("Paused before the download started.".into());
    }

    let plan = {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        let order = state.config.lock().map(|c| c.order).unwrap_or_default();
        scheduler::build_plan(&conn, job_id, &scan, order).map_err(|e| e.to_string())?
    };

    let (tx, mut rx) = tokio::sync::mpsc::channel::<scheduler::JobProgress>(64);
    let app_for_progress = app.clone();
    tokio::spawn(async move {
        while let Some(p) = rx.recv().await {
            if let Some(state) = app_for_progress.try_state::<AppState>() {
                if let Ok(mut map) = state.progress.lock() {
                    map.insert(
                        job_id,
                        crate::app_state::ProgressSample {
                            at: std::time::Instant::now(),
                            progress: p.clone(),
                        },
                    );
                }
            }
            // The taskbar button doubles as a progress bar, so a minimised window
            // still tells you how far along an overnight job is. Local copies
            // count: they are most of the work on a dedup run, and leaving them
            // out pinned the taskbar bar at zero for the whole job.
            set_taskbar_progress(
                &app_for_progress,
                Some((p.done_bytes + p.local_done, p.total_bytes + p.local_total)),
            );
            let _ = app_for_progress.emit(
                "job-progress",
                JobProgressEvent {
                    job_id,
                    total_files: p.total_files,
                    done_files: p.done_files,
                    total_bytes: p.total_bytes,
                    done_bytes: p.done_bytes,
                    local_total: p.local_total,
                    local_done: p.local_done,
                    bytes_per_sec: p.bytes_per_sec,
                    active_files: p.active_files,
                    moving_files: p.moving_files,
                    waiting_files: p.waiting_files,
                },
            );
        }
        // The run is over: a stale reading must not outlive it.
        if let Some(state) = app_for_progress.try_state::<AppState>() {
            if let Ok(mut map) = state.progress.lock() {
                map.remove(&job_id);
            }
        }
    });

    let ctx = Arc::new(JobContext {
        client,
        conn: Arc::clone(&state.conn),
        job_id,
        root,
        config: config.clone(),
        limiter: state.limiter(),
        moves: state.moves(),
    });

    state.sync_wake_state();
    let paused = handle.cancel.clone();
    let failures = scheduler::run_plan(ctx, &plan, handle, tx, state.permits())
        .await
        .map_err(|e| e.to_string())?;
    set_taskbar_progress(&app, None);
    let was_paused = paused.is_cancelled();

    // Persist the outcome so it survives dismissing a banner, and so a retry
    // timer can tell a locked file from a permanently refused one.
    //
    // Skipped entirely for a paused run: this call *replaces* the list, and a
    // run stopped ten seconds in has not learned anything about the files that
    // failed yesterday. Wiping them would lose the only record of why.
    if !was_paused {
        let rows: Vec<manifest::Failure> = failures
            .iter()
            .map(|f| manifest::Failure {
                rel_path: f.rel_path.clone(),
                error: f.error.clone(),
                retryable: is_worth_retrying(&f.error),
                at: String::new(),
            })
            .collect();
        if let Ok(conn) = state.conn.lock() {
            let _ = manifest::set_failures(&conn, job_id, &rows);
        }
    }

    if config.notify_on_finish {
        notify_finished(&app, &plan, failures.len());
    }

    Ok(SyncResult {
        downloaded: plan.download_count,
        skipped: plan.skip_count,
        moved: plan.move_count,
        deduped: plan.dedup_count,
        redownloaded: plan.redownload_count,
        gone: plan.gone.clone(),
        failures: failures
            .into_iter()
            .map(|f| FailureView {
                path: f.rel_path,
                error: f.error,
            })
            .collect(),
    })
}

/// Keeps the running-jobs map honest.
///
/// Without this, any early return from `sync_job` left the entry behind and the
/// job stayed "running" forever: Pause targeted a handle nobody was using, and
/// relocation refused to move a folder for a job that had long since died.
type RunningMap = Arc<std::sync::Mutex<std::collections::HashMap<i64, JobHandle>>>;

pub(crate) struct RunningGuard {
    running: RunningMap,
    /// The other direction's map. The sleep inhibitor may only be released when
    /// *both* are empty — an upload finishing must not let the machine sleep in
    /// the middle of a download, or the reverse.
    other: RunningMap,
    awake: Arc<std::sync::Mutex<Option<crate::engine::awake::AwakeGuard>>>,
    job_id: i64,
}

impl RunningGuard {
    /// Claim this job, or refuse because it is already running.
    ///
    /// The registry is keyed by job id, so a second start used to overwrite the
    /// first run's handle rather than being turned away. Everything downstream
    /// then went wrong at once: the first run became unreachable, so Pause could
    /// never stop it; both runs drew on one app-wide permit pool, so the newcomer
    /// blocked forever on `acquire_owned` while the orphan held every permit; both
    /// emitted `job-progress` for the same job id ten times a second, so the UI
    /// flickered between two unrelated sets of numbers; and because a job's root
    /// is captured at start, an orphan kept writing to the folder the job had
    /// since been moved away from.
    fn register(
        state: &State<'_, AppState>,
        job_id: i64,
        handle: JobHandle,
    ) -> Result<Self, String> {
        Self::claim(
            &state.running,
            &state.uploads_running,
            state,
            job_id,
            handle,
            "This job is already running. Pause it before starting it again.",
        )
    }

    /// The same claim for an upload. The check-and-insert happens under one
    /// lock, so two quick clicks on Start cannot both win.
    pub(crate) fn register_upload(
        state: &State<'_, AppState>,
        upload_id: i64,
        handle: JobHandle,
    ) -> Result<Self, String> {
        Self::claim(
            &state.uploads_running,
            &state.running,
            state,
            upload_id,
            handle,
            "This upload is already running.",
        )
    }

    fn claim(
        map: &RunningMap,
        other: &RunningMap,
        state: &State<'_, AppState>,
        id: i64,
        handle: JobHandle,
        busy: &str,
    ) -> Result<Self, String> {
        {
            let mut m = map.lock().map_err(|_| "state busy")?;
            if m.contains_key(&id) {
                return Err(busy.to_string());
            }
            m.insert(id, handle);
        }
        state
            .starts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Self {
            running: Arc::clone(map),
            other: Arc::clone(other),
            awake: Arc::clone(&state.awake),
            job_id: id,
        })
    }
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        let idle = match self.running.lock() {
            Ok(mut map) => {
                map.remove(&self.job_id);
                map.is_empty()
            }
            Err(_) => false,
        } && self.other.lock().map(|m| m.is_empty()).unwrap_or(false);
        // Let the machine sleep again — but only once the *last* job is gone.
        // Releasing per job would un-inhibit sleep while a second one was still
        // running, which is exactly the overnight failure this exists to prevent.
        if idle {
            if let Ok(mut guard) = self.awake.lock() {
                *guard = None;
            }
        }
    }
}

// -------------------------------------------------------------- per-file control

/// Stop one file without touching the rest of the job.
///
/// Two cases, deliberately handled by one command: a file in flight has its
/// socket dropped, and one still queued is simply marked so the planner leaves
/// it alone. From the row you clicked, those are the same action.
#[tauri::command]
pub fn cancel_file(state: State<'_, AppState>, job_id: i64, rel_path: String) -> Reply<()> {
    let in_flight = state
        .running
        .lock()
        .map(|r| r.get(&job_id).is_some_and(|h| h.cancel_file(&rel_path)))
        .unwrap_or(false);

    // An in-flight file records itself as skipped when its task unwinds, which
    // keeps the partial-file cleanup on one path instead of two.
    if !in_flight {
        let (skipped, root) = {
            let conn = state.conn.lock().map_err(|_| "database busy")?;
            let skipped =
                manifest::skip_file(&conn, job_id, &rel_path).map_err(|e| e.to_string())?;
            let root = manifest::list_jobs(&conn)
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|j| j.id == job_id)
                .map(|j| j.root_path);
            (skipped, root)
        };
        // Its journal is gone, so its partial bytes can never be resumed.
        if let (Some((drive_id, record)), Some(root)) = (skipped, root) {
            let temp = state.config.lock().ok().and_then(|c| c.temp_dir.clone());
            scheduler::discard_parts(&root, temp.as_deref(), job_id, &drive_id, record.as_deref());
        }
    }
    Ok(())
}

/// Put a cancelled or failed file back in the queue for the next run.
#[tauri::command]
pub fn retry_file(state: State<'_, AppState>, job_id: i64, rel_path: String) -> Reply<()> {
    let conn = state.conn.lock().map_err(|_| "database busy")?;
    manifest::unskip_file(&conn, job_id, &rel_path).map_err(|e| e.to_string())
}

/// Put every cancelled or failed file in this job back in the queue.
///
/// Returns the number requeued, so the UI can say what it just did rather than
/// leaving the user to guess whether the button worked.
#[tauri::command]
pub fn retry_all_files(state: State<'_, AppState>, job_id: i64) -> Reply<u64> {
    let conn = state.conn.lock().map_err(|_| "database busy")?;
    manifest::unskip_all(&conn, job_id).map_err(|e| e.to_string())
}

/// Paths whose bytes are moving right now, so the UI can pin them to the top.
#[tauri::command]
pub fn active_paths(state: State<'_, AppState>, job_id: i64) -> Reply<Vec<String>> {
    Ok(state
        .running
        .lock()
        .map(|r| r.get(&job_id).map(|h| h.active_paths()).unwrap_or_default())
        .unwrap_or_default())
}

/// Move these paths to the head of the queue for the next planning pass.
#[tauri::command]
pub fn set_job_priorities(
    state: State<'_, AppState>,
    job_id: i64,
    paths: Vec<String>,
) -> Reply<()> {
    let conn = state.conn.lock().map_err(|_| "database busy")?;
    let set = crate::store::selection::Exclusions::new(paths);
    manifest::set_priorities(&conn, job_id, &set).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_job_priorities(state: State<'_, AppState>, job_id: i64) -> Reply<Vec<String>> {
    let conn = state.conn.lock().map_err(|_| "database busy")?;
    Ok(manifest::priorities_for_job(&conn, job_id)
        .map_err(|e| e.to_string())?
        .to_sorted_vec())
}

/// Drop in-flight sockets now. Partial progress stays journaled for the resume.
#[tauri::command]
pub fn pause_job(state: State<'_, AppState>, job_id: i64) -> Reply<()> {
    let running = state.running.lock().map_err(|_| "state busy")?;
    if let Some(handle) = running.get(&job_id) {
        handle.pause();
    }
    Ok(())
}

#[tauri::command]
pub fn delete_job(state: State<'_, AppState>, job_id: i64) -> Reply<()> {
    // Only the tracking record goes; downloaded files are never touched. Its
    // partial downloads in a temp folder do go: nothing can resume them now,
    // and left behind they fill the SSD and confuse a later job given the same id.
    {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        manifest::delete_job(&conn, job_id).map_err(|e| e.to_string())?;
    }
    // A running job still has files open there; the cleanup at the next launch
    // removes its folder instead. Every temp folder this library has used is
    // checked, not just the current one, and off this thread: one may be on a
    // network share that no longer answers.
    let running = state
        .running
        .lock()
        .map(|r| r.contains_key(&job_id))
        .unwrap_or(true);
    if !running {
        let conn = Arc::clone(&state.conn);
        let temp = state.config.lock().ok().and_then(|c| c.temp_dir.clone());
        std::thread::spawn(move || scheduler::remove_job_temp(&conn, temp.as_deref(), job_id));
    }
    Ok(())
}

#[tauri::command]
pub async fn relocate_job(
    state: State<'_, AppState>,
    job_id: i64,
    new_root: String,
) -> Reply<String> {
    let is_running = state
        .running
        .lock()
        .map(|r| r.contains_key(&job_id))
        .unwrap_or(false);
    if is_running {
        return Err("Pause this job before moving its folder.".into());
    }

    let old_root = {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        manifest::list_jobs(&conn)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|j| j.id == job_id)
            .ok_or("That job no longer exists.")?
            .root_path
    };

    let new_root = PathBuf::from(&new_root);
    refuse_temp_overlap(&state, &new_root)?;
    let strategy = relocate::relocate(&old_root, &new_root)
        .await
        .map_err(|e| e.to_string())?;

    // Only after the bytes are safely moved — otherwise a failure would leave the
    // manifest pointing at a folder that does not exist.
    {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        manifest::set_job_root(&conn, job_id, &new_root).map_err(|e| e.to_string())?;
    }

    Ok(match strategy {
        relocate::Strategy::Rename => "Moved instantly (same drive).".into(),
        relocate::Strategy::CopyThenDelete => "Copied to the new drive and verified.".into(),
    })
}

#[derive(Clone, Serialize)]
pub struct DestinationProgressEvent {
    pub job_id: i64,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub files: u64,
}

/// Point a job at a new folder, even mid-transfer, and keep the old one.
///
/// A running job is paused first (partial progress is journaled), then what is
/// already downloaded — finished files and the `.part` files of the ones in
/// flight — is *copied* to the new folder. The old folder is never touched, so
/// nothing already downloaded can be lost. The UI restarts the job afterwards,
/// and it resumes from the copies at the new location.
#[tauri::command]
pub async fn change_destination(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    job_id: i64,
    new_root: String,
) -> Reply<String> {
    let old_root = {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        manifest::list_jobs(&conn)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|j| j.id == job_id)
            .ok_or("That job no longer exists.")?
            .root_path
    };
    let new_root = PathBuf::from(&new_root);
    relocate::validate(&old_root, &new_root).map_err(|e| e.to_string())?;
    refuse_temp_overlap(&state, &new_root)?;

    // Pause and wait for the run to actually let go. Its guard leaves the map
    // only once every in-flight file has flushed its journal, so after this no
    // byte is still being written into the old folder.
    let handle = state
        .running
        .lock()
        .map_err(|_| "state busy")?
        .get(&job_id)
        .cloned();
    if let Some(handle) = handle {
        handle.pause();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            let still = state
                .running
                .lock()
                .map(|r| r.contains_key(&job_id))
                .unwrap_or(true);
            if !still {
                break;
            }
            if std::time::Instant::now() > deadline {
                return Err("The transfer did not stop within two minutes. \
                            Nothing was changed; try again."
                    .into());
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }

    // Held for the whole copy so Start cannot begin writing to the old folder
    // halfway through.
    let _busy = RunningGuard::register(&state, job_id, JobHandle::new())
        .map_err(|_| "This job was started again while it was stopping. Try again.".to_string())?;

    let stats = if tokio::fs::try_exists(&old_root).await.unwrap_or(false) {
        let mut last = std::time::Instant::now() - std::time::Duration::from_secs(1);
        relocate::copy_into(&old_root, &new_root, |done, total, files| {
            // A few updates a second is plenty, and keeps the event queue small
            // on a folder of thousands of tiny files.
            if done == total || last.elapsed() >= std::time::Duration::from_millis(250) {
                last = std::time::Instant::now();
                let _ = app.emit(
                    "destination-progress",
                    DestinationProgressEvent {
                        job_id,
                        done_bytes: done,
                        total_bytes: total,
                        files,
                    },
                );
            }
        })
        .await
        .map_err(|e| format!("Copy stopped: {e}. The job still points at the old folder."))?
    } else {
        relocate::CopyStats::default()
    };

    // Only after every byte is copied — a failed copy leaves the job pointing at
    // the old folder, which still has everything.
    {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        manifest::set_job_root(&conn, job_id, &new_root).map_err(|e| e.to_string())?;
    }
    tracing::info!(
        job_id,
        from = %old_root.display(),
        to = %new_root.display(),
        copied = stats.copied_files,
        kept = stats.kept_files,
        "destination changed"
    );

    Ok(format!(
        "Now saving to {}. Copied {} file(s) ({:.1} GB){}; the old folder was left as it was.",
        new_root.display(),
        stats.copied_files,
        stats.copied_bytes as f64 / 1e9,
        if stats.kept_files > 0 {
            format!(", {} were already there", stats.kept_files)
        } else {
            String::new()
        }
    ))
}

// ------------------------------------------------------------------- settings

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Reply<SettingsView> {
    let c = state.config.lock().map_err(|_| "state busy")?;
    Ok(settings_view(&c))
}

/// The one place a config becomes a settings view. The app and the CLI both
/// save through this, so a field added here cannot be silently dropped by one
/// of them rewriting the row without it.
pub fn settings_view(c: &JobConfig) -> SettingsView {
    SettingsView {
        file_concurrency: c.file_concurrency,
        segment_concurrency: c.download.segment_concurrency,
        segment_size_mb: c.download.segment_size / (1024 * 1024),
        split_threshold_mb: c.download.split_threshold / (1024 * 1024),
        export_pdf: c.export_pdf,
        rate_limit_mbps: c.rate_limit_bytes * 8 / 1_000_000,
        download_order: c.order,
        schedule_enabled: c.window.enabled,
        schedule_start_hour: c.window.start_hour,
        schedule_end_hour: c.window.end_hour,
        keep_awake: c.keep_awake,
        notify_on_finish: c.notify_on_finish,
        proxy_mode: c.proxy.mode,
        proxy_host: c.proxy.host.clone(),
        proxy_port: c.proxy.port,
        proxy_username: c.proxy.username.clone(),
        proxy_password: None,
        proxy_has_password: stored_proxy_password(&c.proxy).is_some_and(|p| !p.is_empty()),
        temp_dir: c
            .temp_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        moves_at_once: c.moves_at_once,
    }
}

/// Make the config's proxy the route for every client built from now on,
/// joining in the password from the credential store.
pub fn apply_proxy(c: &JobConfig) {
    let mut route = c.proxy.clone();
    route.password = stored_proxy_password(&route);
    tracing::info!(route = %crate::net::describe(&route), "network route");
    crate::net::set_current(route);
}

/// The stored proxy password, released only for the proxy it was saved for.
fn stored_proxy_password(proxy: &crate::net::ProxyConfig) -> Option<String> {
    store::get(Secret::ProxyPassword)
        .ok()
        .flatten()
        .and_then(|stored| crate::net::credential_for(&stored, proxy))
}

fn proxy_from(settings: &SettingsView) -> crate::net::ProxyConfig {
    crate::net::ProxyConfig {
        mode: settings.proxy_mode,
        host: settings.proxy_host.trim().to_string(),
        port: settings.proxy_port,
        username: settings.proxy_username.trim().to_string(),
        password: None,
    }
}

/// Check a proxy works *before* it is saved, by reaching Google through it.
///
/// Any HTTP answer at all counts — an unauthenticated request gets a 401, and
/// that 401 proves the route reaches Google. Only a connection failure means
/// the proxy is wrong. The password field, if left empty, falls back to the
/// stored one, so testing does not require typing it again.
#[tauri::command]
pub async fn test_proxy(settings: SettingsView) -> Reply<String> {
    let mut route = proxy_from(&settings);
    crate::net::validate(&route)?;
    route.password = match settings.proxy_password.as_deref() {
        Some(p) if !p.is_empty() => Some(p.to_string()),
        // Only the password saved for *this* address and user. Testing some
        // other proxy must never send it the credential for the first one.
        _ => stored_proxy_password(&route),
    };
    let client = crate::net::builder_for(&route)?
        .timeout(std::time::Duration::from_secs(20))
        .connect_timeout(std::time::Duration::from_secs(12))
        .build()
        .map_err(|e| e.to_string())?;

    let started = std::time::Instant::now();
    match client
        .get("https://www.googleapis.com/drive/v3/about")
        .send()
        .await
    {
        Ok(_) => Ok(format!(
            "Reached Google Drive via {} in {} ms.",
            crate::net::describe(&route),
            started.elapsed().as_millis()
        )),
        Err(e) => Err(format!(
            "Could not reach Google Drive via {}: {}",
            crate::net::describe(&route),
            error_chain(&e)
        )),
    }
}

/// The whole cause chain. reqwest's top-level message for a failed proxy is
/// "error sending request", which says nothing about *why* — the SOCKS auth
/// failure or refused connection is two levels down.
fn error_chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(s) = cur {
        out.push_str(": ");
        out.push_str(&s.to_string());
        cur = s.source();
    }
    out
}

/// Whether waiting and trying again could plausibly change the outcome.
///
/// A quota lock clears on Google's clock, so retrying tomorrow works. A
/// permission refusal will read the same forever, and scheduling retries for it
/// only burns requests against a limit that is already tight.
pub fn is_worth_retrying(error: &str) -> bool {
    let e = error.to_lowercase();
    if e.contains("permission")
        || e.contains("flagged this file")
        || e.contains("not a recognizable")
    {
        return false;
    }
    e.contains("24 hours")
        || e.contains("quota")
        || e.contains("rate-limiting")
        || e.contains("network")
        || e.contains("timed out")
        || e.contains("gave up after")
}

#[derive(Serialize)]
pub struct FailureRow {
    pub path: String,
    pub error: String,
    /// True when waiting would plausibly help — a quota lock rather than a refusal.
    pub retryable: bool,
    pub at: String,
}

#[tauri::command]
pub async fn job_failures(state: State<'_, AppState>, job_id: i64) -> Reply<Vec<FailureRow>> {
    let handle = Arc::clone(&state.conn);
    tokio::task::spawn_blocking(move || job_failures_blocking(&handle, job_id))
        .await
        .map_err(|e| e.to_string())?
}

fn job_failures_blocking(
    conn: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    job_id: i64,
) -> Reply<Vec<FailureRow>> {
    let conn = conn.lock().map_err(|_| "database busy")?;
    Ok(manifest::failures_for_job(&conn, job_id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|f| FailureRow {
            path: f.rel_path,
            error: f.error,
            retryable: f.retryable,
            at: f.at,
        })
        .collect())
}

#[derive(Serialize)]
pub struct SpaceCheck {
    pub free_bytes: u64,
    pub needed_bytes: u64,
    pub enough: bool,
    /// Free space on the temp folder's drive, when one is set.
    pub temp_free_bytes: Option<u64>,
    /// Room the temp folder needs: the biggest files that can be in it at once.
    pub temp_needed_bytes: u64,
    pub temp_enough: bool,
    /// What the destination is on, so a hard or USB drive with no temp folder
    /// can be pointed out before it crawls.
    pub dest_drive: crate::fsops::disk::DriveKind,
    /// Whether a temp folder is set. Not the same as `temp_free_bytes` being
    /// there: a set temp folder on an unplugged drive has no free space to report.
    pub temp_set: bool,
}

/// Compare what a job still has to fetch against the free space where it lands.
///
/// Exists because the alternative is discovering it eight hours in: every
/// remaining file failing with an I/O error that says nothing about the volume
/// being full.
#[tauri::command]
pub async fn check_space(state: State<'_, AppState>, job_id: i64) -> Reply<SpaceCheck> {
    let (temp, in_temp_at_once) = state
        .config
        .lock()
        .map(|c| {
            (
                c.temp_dir.clone(),
                (c.file_concurrency + c.moves_at_once) as i64,
            )
        })
        .map_err(|_| "state busy")?;
    let (root, needed, temp_needed) = {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        let job = manifest::list_jobs(&conn)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|j| j.id == job_id)
            .ok_or("That job no longer exists.")?;
        // Everything not yet complete or cancelled is still to come. Bytes
        // already downloaded count against it only when they are already on
        // this drive: a part in a temp folder still has to be copied here.
        let needed: i64 = conn
            .query_row(
                "SELECT coalesce(sum(f.size), 0) - coalesce(sum(
                     CASE WHEN f.part_path IS NULL OR f.part_path = ?2
                     THEN (SELECT sum(s.done) FROM segments s WHERE s.file_id = f.id)
                     ELSE 0 END
                 ), 0)
                 FROM files f WHERE f.job_id = ?1 AND f.state NOT IN ('complete', 'skipped')",
                rusqlite::params![job_id, scheduler::PART_IN_DESTINATION],
                |r| r.get(0),
            )
            .unwrap_or(0);
        // The temp folder only ever holds the files downloading or waiting to
        // move, so it needs room for the biggest few, not the whole job.
        // Files resuming inside the destination never touch it, and bytes
        // already in it are already counted out of its free space.
        let temp_needed: i64 = conn
            .query_row(
                "SELECT coalesce(sum(remaining), 0) FROM (
                     SELECT f.size - CASE WHEN f.part_path IS NULL THEN 0 ELSE coalesce(
                         (SELECT sum(s.done) FROM segments s WHERE s.file_id = f.id), 0)
                     END AS remaining
                     FROM files f WHERE f.job_id = ?1
                     AND f.state NOT IN ('complete', 'skipped')
                     AND (f.part_path IS NULL OR f.part_path != ?3)
                     ORDER BY remaining DESC LIMIT ?2)",
                rusqlite::params![job_id, in_temp_at_once, scheduler::PART_IN_DESTINATION],
                |r| r.get(0),
            )
            .unwrap_or(0);
        (
            job.root_path,
            needed.max(0) as u64,
            temp_needed.max(0) as u64,
        )
    };

    let temp_set = temp.is_some();
    let (free, temp_free, dest_drive) = tokio::task::spawn_blocking(move || {
        (
            free_space_bytes(&root),
            temp.as_deref().and_then(free_space_bytes),
            crate::fsops::disk::drive_kind(&root),
        )
    })
    .await
    .unwrap_or((None, None, crate::fsops::disk::DriveKind::Unknown));
    let free = free.unwrap_or(u64::MAX);
    // A 2% margin: filling a volume to the last byte breaks more than this app.
    let fits = |free: u64, needed: u64| free == u64::MAX || free > needed + needed / 50;
    Ok(SpaceCheck {
        free_bytes: free,
        needed_bytes: needed,
        enough: fits(free, needed),
        temp_free_bytes: temp_free,
        temp_needed_bytes: temp_needed,
        temp_enough: temp_free.is_none_or(|f| fits(f, temp_needed)),
        dest_drive,
        temp_set,
    })
}

/// Free bytes on the volume holding `path`.
///
/// Previously this shelled out to `wmic`, which takes seconds just to start —
/// and because the command was synchronous it blocked Tauri's IPC thread, so
/// every other call queued behind it. Opening Transfers took four seconds.
fn free_space_bytes(path: &std::path::Path) -> Option<u64> {
    // Walk up until something exists: the output folder may not be created yet.
    let mut probe = path;
    loop {
        if probe.exists() {
            return fs4::available_space(probe).ok();
        }
        probe = probe.parent()?;
    }
}

/// Key under which settings are stored in the `meta` table.
pub const SETTINGS_KEY: &str = "job_config";

/// Restore saved settings at startup. Falls back to defaults on anything
/// unreadable — a corrupt row should cost you your preferences, not the app.
pub fn load_settings_into(state: &AppState) {
    let stored = {
        let Ok(conn) = state.conn.lock() else { return };
        manifest::get_meta(&conn, SETTINGS_KEY).ok().flatten()
    };
    let Some(json) = stored else { return };
    let Ok(view) = serde_json::from_str::<SettingsView>(&json) else {
        tracing::warn!("stored settings were unreadable; using defaults");
        return;
    };
    let config = {
        let Ok(mut c) = state.config.lock() else {
            return;
        };
        apply_settings(&mut c, &view);
        apply_proxy(&c);
        c.clone()
    };
    // The shared limits were built from the defaults before these were read;
    // without this a saved "files at once" was ignored until the next Save.
    state.reconfigure(&config);
}

/// Clamped rather than rejected: a slider must never be able to produce a
/// configuration that stalls the engine outright.
fn apply_settings(c: &mut JobConfig, settings: &SettingsView) {
    c.file_concurrency = settings.file_concurrency.clamp(1, 32);
    c.download.segment_concurrency = settings.segment_concurrency.clamp(1, 16);
    c.download.segment_size = settings.segment_size_mb.clamp(1, 128) * 1024 * 1024;
    c.download.split_threshold = settings.split_threshold_mb.clamp(1, 512) * 1024 * 1024;
    c.export_pdf = settings.export_pdf;
    c.order = settings.download_order;
    c.rate_limit_bytes = crate::engine::rate::mbps_to_bytes(settings.rate_limit_mbps.min(10_000));
    c.window = crate::engine::schedule::Window {
        enabled: settings.schedule_enabled,
        start_hour: settings.schedule_start_hour,
        end_hour: settings.schedule_end_hour,
    }
    .sanitized();
    c.keep_awake = settings.keep_awake;
    c.notify_on_finish = settings.notify_on_finish;
    c.proxy = proxy_from(settings);
    c.temp_dir = temp_dir_from(settings);
    c.moves_at_once = settings.moves_at_once.clamp(1, MAX_MOVES_AT_ONCE);
}

fn temp_dir_from(settings: &SettingsView) -> Option<PathBuf> {
    let t = settings.temp_dir.trim();
    (!t.is_empty()).then(|| PathBuf::from(t))
}

/// Refuse a temp folder that downloads could not be written into, now rather
/// than as a failure on every file of the next run.
///
/// Also refused: one inside a job's destination, or holding one. "Move output
/// folder" and "Change folder" carry a destination's whole contents along, so
/// they would take other jobs' half-finished downloads with them, or delete them.
///
/// `probe` checks the folder on disk too. Off when the folder is unchanged, so
/// unplugging the SSD does not block saving every other setting.
pub fn validate_temp_dir(
    dir: Option<&Path>,
    job_roots: &[PathBuf],
    probe: bool,
) -> Result<(), String> {
    let Some(dir) = dir else { return Ok(()) };
    if !dir.is_absolute() {
        return Err("The temp folder needs a full path, like D:\\Spillway temp.".into());
    }
    if let Some(root) = job_roots.iter().find(|r| paths_overlap(dir, r)) {
        return Err(format!(
            "The temp folder can't be inside a job's destination ({}), or contain one. \
             Pick a separate folder.",
            root.display()
        ));
    }
    if !probe {
        return Ok(());
    }
    // Only the last folder is created, so a typo in the drive or a parent
    // folder is reported instead of quietly made.
    if let Some(parent) = dir.parent().filter(|p| !p.exists()) {
        return Err(format!(
            "{} doesn't exist. Pick a temp folder on a drive that is connected.",
            parent.display()
        ));
    }
    let unusable = |e: std::io::Error| {
        format!(
            "Spillway can't use {} as the temp folder: {e}",
            dir.display()
        )
    };
    std::fs::create_dir_all(dir).map_err(unusable)?;
    // An existing folder can still refuse writes, such as C:\Program Files.
    let probe = dir.join(".spillway-write-test");
    std::fs::write(&probe, b"ok").map_err(unusable)?;
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

/// Whether one path is inside the other, or they are the same, ignoring case
/// the way Windows does.
pub fn paths_overlap(a: &Path, b: &Path) -> bool {
    let parts = |p: &Path| -> Vec<String> {
        p.components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    let (a, b) = (parts(a), parts(b));
    a.starts_with(&b) || b.starts_with(&a)
}

/// Every job's destination folder.
pub fn job_roots(conn: &rusqlite::Connection) -> Vec<PathBuf> {
    manifest::list_jobs(conn)
        .map(|jobs| jobs.into_iter().map(|j| j.root_path).collect())
        .unwrap_or_default()
}

/// Refuse a destination that is, holds, or sits inside the temp folder.
pub fn refuse_temp_overlap(state: &AppState, root: &Path) -> Reply<()> {
    let temp = state.config.lock().ok().and_then(|c| c.temp_dir.clone());
    match temp {
        Some(t) if paths_overlap(root, &t) => Err(format!(
            "That folder overlaps the temp folder ({}). Pick a destination outside it, \
             or change the temp folder in Settings.",
            t.display()
        )),
        _ => Ok(()),
    }
}

#[tauri::command]
pub async fn set_settings(state: State<'_, AppState>, settings: SettingsView) -> Reply<()> {
    crate::net::validate(&proxy_from(&settings))?;

    // Off the IPC thread and on a clock: a temp folder on a network share that
    // has gone away can take tens of seconds to fail, and the app froze meanwhile.
    let roots = {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        job_roots(&conn)
    };
    let temp = temp_dir_from(&settings);
    let changed = state
        .config
        .lock()
        .map(|c| c.temp_dir != temp)
        .unwrap_or(true);
    let check =
        tokio::task::spawn_blocking(move || validate_temp_dir(temp.as_deref(), &roots, changed));
    match tokio::time::timeout(std::time::Duration::from_secs(15), check).await {
        Ok(Ok(result)) => result?,
        Ok(Err(e)) => return Err(e.to_string()),
        Err(_) => {
            return Err("The temp folder didn't answer within 15 seconds. \
                        Is its drive or network share reachable?"
                .into())
        }
    }

    // The password goes to the credential store, never into the settings row,
    // and is stored together with the proxy it belongs to. Three cases:
    // a new password is saved for this proxy; an empty field keeps the stored
    // one only if it was saved for this same proxy; anything else — no
    // username, or a stored password for a different proxy — is removed
    // rather than left behind to be sent somewhere it was never meant for.
    let proxy = proxy_from(&settings);
    let typed = settings.proxy_password.as_deref().filter(|p| !p.is_empty());
    if proxy.username.is_empty() {
        store::delete(Secret::ProxyPassword).map_err(|e| e.to_string())?;
    } else if let Some(p) = typed {
        store::set(
            Secret::ProxyPassword,
            &crate::net::encode_credential(&proxy, p),
        )
        .map_err(|e| e.to_string())?;
    } else if stored_proxy_password(&proxy).is_none() {
        store::delete(Secret::ProxyPassword).map_err(|e| e.to_string())?;
    }

    // Persist first: if writing fails the user should hear about it rather than
    // discover on the next launch that nothing was kept.
    if let Ok(json) = serde_json::to_string(&settings) {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        manifest::set_meta(&conn, SETTINGS_KEY, &json).map_err(|e| e.to_string())?;
    }
    {
        let mut c = state.config.lock().map_err(|_| "state busy")?;
        apply_settings(&mut c, &settings);
    }
    // The shared budget and bucket are derived from the config, so they have to
    // be rebuilt here or a new cap would not take effect until the next launch.
    let config = state
        .config
        .lock()
        .map(|c| c.clone())
        .unwrap_or_else(|_| JobConfig::default());
    state.reconfigure(&config);
    apply_proxy(&config);
    state.sync_wake_state();
    Ok(())
}

/// Every file's parent folder, computed in SQL.
///
/// SQLite has no "last index of", so this leans on `rtrim`'s character-set
/// behaviour: `replace(p,'/','')` is every non-slash character in the path, and
/// trimming those off the right leaves everything up to and including the final
/// slash. A file at the root trims away to the empty string, which is exactly
/// the group name we want for it.
const PARENT_FOLDER: &str = "rtrim(rtrim(f.rel_path, replace(f.rel_path, '/', '')), '/')";

/// Bytes on disk for a file, from the segment journal — the same figure a resume
/// reads back, so a per-file bar reflects where the engine would actually pick
/// up rather than an independent guess.
const DONE_BYTES: &str = "coalesce((SELECT sum(s.done) FROM segments s WHERE s.file_id = f.id), 0)";

/// Files ordered so the ones doing something are first.
const STATE_RANK: &str = "CASE f.state
                            WHEN 'downloading' THEN 0
                            WHEN 'pending'     THEN 1
                            WHEN 'failed'      THEN 2
                            WHEN 'skipped'     THEN 3
                            ELSE 4
                          END";

/// One row per folder, aggregated in the database.
///
/// A job can hold tens of thousands of files and this is polled every second
/// while a transfer runs. Sending every row so the UI can add them up would move
/// megabytes per poll to render a dozen progress bars; summing here sends a
/// dozen rows instead. Individual files are fetched only for the folder that is
/// actually open.
#[derive(Serialize)]
pub struct FolderRow {
    pub folder: String,
    pub files: i64,
    pub size: i64,
    pub done: i64,
    pub complete: i64,
    pub failed: i64,
    pub downloading: i64,
    pub skipped: i64,
}

#[tauri::command]
pub async fn job_folder_rows(state: State<'_, AppState>, job_id: i64) -> Reply<Vec<FolderRow>> {
    let handle = Arc::clone(&state.conn);
    tokio::task::spawn_blocking(move || {
        let conn = handle.lock().map_err(|_| "database busy")?;
        let sql = format!(
            "SELECT {PARENT_FOLDER} AS folder,
                    count(*),
                    coalesce(sum(f.size), 0),
                    sum(CASE WHEN f.state = 'complete' THEN f.size ELSE {DONE_BYTES} END),
                    sum(f.state = 'complete'),
                    sum(f.state = 'failed'),
                    sum(f.state = 'downloading'),
                    sum(f.state = 'skipped')
             FROM files f
             WHERE f.job_id = ?1
             GROUP BY folder
             ORDER BY folder"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([job_id], |r| {
                Ok(FolderRow {
                    folder: r.get(0)?,
                    files: r.get(1)?,
                    size: r.get(2)?,
                    done: r.get(3)?,
                    complete: r.get(4)?,
                    failed: r.get(5)?,
                    downloading: r.get(6)?,
                    skipped: r.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Files, optionally narrowed to one folder or one state.
///
/// Three callers, one query. `folder` scopes to an expanded group; `state`
/// scopes to the handful of files actually moving, which the UI pins above the
/// list and polls every second — on a 20,000-file job that has to be a small
/// result, not a full table scan the client filters afterwards. Both `None`
/// returns everything, which is what the search box uses.
#[tauri::command]
pub async fn job_file_rows(
    state: State<'_, AppState>,
    job_id: i64,
    folder: Option<String>,
    file_state: Option<String>,
) -> Reply<Vec<FileRow>> {
    let handle = Arc::clone(&state.conn);
    let moving: std::collections::HashSet<String> = state
        .running
        .lock()
        .map(|r| r.get(&job_id).map(|h| h.moving_paths()).unwrap_or_default())
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut rows = tokio::task::spawn_blocking(move || {
        job_file_rows_blocking(&handle, job_id, folder.as_deref(), file_state.as_deref())
    })
    .await
    .map_err(|e| e.to_string())??;
    // Shown, not stored: in the database the file is still downloading, which
    // is what a crash mid-move must find so the next run finishes the move.
    for row in rows.iter_mut().filter(|r| moving.contains(&r.path)) {
        row.state = "moving".into();
    }
    Ok(rows)
}

fn job_file_rows_blocking(
    conn: &Arc<std::sync::Mutex<rusqlite::Connection>>,
    job_id: i64,
    folder: Option<&str>,
    file_state: Option<&str>,
) -> Reply<Vec<FileRow>> {
    let conn = conn.lock().map_err(|_| "database busy")?;

    // Bound parameters rather than interpolated values: `folder` is a Drive
    // folder name and `file_state` comes from the UI, and neither belongs in
    // SQL text. Only the presence of each clause is decided here.
    let mut clauses = String::new();
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![&job_id];
    if let Some(f) = folder.as_ref() {
        clauses.push_str(&format!(" AND {PARENT_FOLDER} = ?{}", args.len() + 1));
        args.push(f);
    }
    if let Some(s) = file_state.as_ref() {
        clauses.push_str(&format!(" AND f.state = ?{}", args.len() + 1));
        args.push(s);
    }

    let sql = format!(
        "SELECT f.rel_path, f.size, f.state, {DONE_BYTES}, f.drive_id
         FROM files f
         WHERE f.job_id = ?1{clauses}
         ORDER BY {STATE_RANK}, f.rel_path
         LIMIT 5000"
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(args.as_slice(), |r| {
            Ok(FileRow {
                path: r.get(0)?,
                size: r.get(1)?,
                state: r.get(2)?,
                done: r.get(3)?,
                drive_id: r.get(4)?,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

#[derive(Serialize)]
pub struct FileRow {
    pub path: String,
    pub size: i64,
    pub state: String,
    /// Bytes on disk for this file, summed from its segment journal.
    pub done: i64,
    /// Lets the UI offer "open in Drive" without a second lookup.
    pub drive_id: String,
}

/// Index a local folder so the picker can show what is already on disk.
///
/// Deliberately independent of the manifest: the whole point is to recognise
/// files this app never downloaded.
#[tauri::command]
pub async fn scan_local_folder(root: String) -> Reply<Vec<crate::fsops::local_scan::LocalEntry>> {
    let path = PathBuf::from(root);
    // Walking a large tree is blocking work; keep it off the async runtime.
    tokio::task::spawn_blocking(move || crate::fsops::local_scan::scan_folder(&path))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// Folder holding the log and the manifest, so the UI can offer "open" links.
#[tauri::command]
pub fn data_folder() -> String {
    crate::app_state::data_dir().to_string_lossy().into_owned()
}

/// Tail of today's log, for showing failures without leaving the app.
#[tauri::command]
pub fn recent_log(lines: usize) -> Reply<String> {
    let dir = crate::app_state::data_dir();
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    let entries = std::fs::read_dir(&dir).map_err(|e| e.to_string())?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.to_string_lossy().contains("spillway.log") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        if newest.as_ref().is_none_or(|(t, _)| modified > *t) {
            newest = Some((modified, path));
        }
    }

    let Some((_, path)) = newest else {
        return Ok("No log yet — it is written once a sync runs.".into());
    };
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let tail: Vec<&str> = text.lines().rev().take(lines.min(2000)).collect();
    Ok(tail.into_iter().rev().collect::<Vec<_>>().join("\n"))
}

// ------------------------------------------------------------------ explorer

/// A `\`-rooted Windows path can never be mistaken for one of these, so job
/// roots and the log directory never trigger this; it only matters for
/// `reveal_folder`, which takes a path straight from the IPC call.
#[cfg(windows)]
fn looks_like_explorer_option(path: &Path) -> bool {
    let s = path.to_string_lossy().to_ascii_lowercase();
    matches!(s.as_str(), "/e" | "/n" | "/separate")
        || s.starts_with("/root,")
        || s.starts_with("/select,")
        || s.starts_with('-')
}

/// Reveal a path in Explorer, selected inside its parent folder.
///
/// Shells out to `explorer.exe /select,<path>` rather than going through the
/// opener plugin's `reveal_item_in_dir`. That call goes through
/// `SHOpenFolderAndSelectItems`, which on this machine took a flat ~20
/// seconds every time — confirmed with a standalone timing harness across a
/// plain thread, a tokio blocking-pool thread, and a thread actively pumping
/// a real Win32 message loop, so it is not a threading issue, just that API
/// being slow here. A bare `explorer.exe` invocation (which `/select` still
/// is) opened the same window in under a second in the same test.
#[cfg(windows)]
fn reveal_via_explorer(path: &Path) -> Reply<()> {
    use std::os::windows::process::CommandExt;
    // `.arg("/select,<path with spaces>")` makes Rust wrap the WHOLE argument in
    // quotes, which Explorer cannot parse, so it falls back to opening Documents.
    // Explorer wants the quotes around the path only, so pass the line raw.
    let mut line = std::ffi::OsString::from("/select,\"");
    line.push(path.as_os_str());
    line.push("\"");
    std::process::Command::new("explorer.exe")
        .raw_arg(line)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `open` reads a leading `-` as an option, so such a (relative) path gets a
/// `./` in front; it names the same place.
#[cfg(target_os = "macos")]
fn not_an_open_option(path: &Path) -> PathBuf {
    if path.to_string_lossy().starts_with('-') {
        Path::new(".").join(path)
    } else {
        path.to_path_buf()
    }
}

/// Reveal a path in Finder, selected inside its parent folder.
#[cfg(target_os = "macos")]
fn reveal_via_explorer(path: &Path) -> Reply<()> {
    std::process::Command::new("open")
        .arg("-R")
        .arg(not_an_open_option(path))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn reveal_via_explorer(path: &Path) -> Reply<()> {
    tauri_plugin_opener::reveal_item_in_dir(path).map_err(|e| e.to_string())
}

/// Open Explorer with one file selected.
///
/// Called from Rust rather than through the opener plugin's JS binding on
/// purpose: the JS path is gated by a capability scope, and a bare permission
/// with no scope denies every path — which is how the folder button ended up
/// silently doing nothing. Here the path is built from the job's own root, so
/// the UI never gets to name an arbitrary location.
#[tauri::command]
pub fn reveal_file(state: State<'_, AppState>, job_id: i64, rel_path: String) -> Reply<()> {
    let root = {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        manifest::list_jobs(&conn)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|j| j.id == job_id)
            .ok_or("That job no longer exists.")?
            .root_path
    };

    let target = root.join(&*crate::fsops::paths::native_rel(&rel_path));
    // A file still downloading has no final path yet; showing the folder it will
    // land in beats an error dialog.
    let to_show = if target.exists() {
        target
    } else {
        target
            .parent()
            .filter(|p| p.exists())
            .map(|p| p.to_path_buf())
            .unwrap_or(root)
    };

    reveal_via_explorer(&to_show)
}

/// Open Explorer at an arbitrary folder Spillway already knows about — a job's
/// destination root, or the log/database directory. Used in place of the
/// opener plugin's JS `openPath` binding, which routes through the same slow
/// `SHOpenFolderAndSelectItems` call as `reveal_file` above.
#[tauri::command]
pub fn reveal_folder(path: String) -> Reply<()> {
    let path = PathBuf::from(path);
    if !path.exists() {
        return Err("That folder does not exist.".into());
    }

    #[cfg(windows)]
    {
        // Unlike `reveal_via_explorer`, this opens the folder itself rather than
        // selecting it inside its parent, so it needs its own guard against a
        // path that could be read as an Explorer flag instead of a location.
        let mut arg = std::ffi::OsString::new();
        if looks_like_explorer_option(&path) {
            arg.push(".\\");
        }
        arg.push(path.as_os_str());
        std::process::Command::new("explorer.exe")
            .arg(arg)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(target_os = "macos")]
    {
        // `open` does not only show folders: given a file it opens that file in
        // its app, and given an app bundle (a folder ending in `.app`) it runs
        // it. Neither is "show me this folder", so files are refused and a
        // bundle is revealed in its parent instead.
        if !path.is_dir() {
            return Err("That folder does not exist.".into());
        }
        let mut open = std::process::Command::new("open");
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        {
            open.arg("-R");
        }
        // Opens the folder itself in Finder, like the Windows branch above.
        open.arg(not_an_open_option(&path))
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        tauri_plugin_opener::reveal_item_in_dir(&path).map_err(|e| e.to_string())
    }
}

/// Open a downloaded file with whatever Windows associates with it.
///
/// Path built from the job's own root, same as `reveal_file`, so the UI cannot
/// name an arbitrary location to launch.
#[tauri::command]
pub fn open_file(state: State<'_, AppState>, job_id: i64, rel_path: String) -> Reply<()> {
    let root = {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        manifest::list_jobs(&conn)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|j| j.id == job_id)
            .ok_or("That job no longer exists.")?
            .root_path
    };
    let target = root.join(&*crate::fsops::paths::native_rel(&rel_path));
    if !target.exists() {
        return Err("That file is not on disk yet.".into());
    }
    tauri_plugin_opener::open_path(&target, None::<&str>).map_err(|e| e.to_string())
}

/// Open this file's Drive page in the browser.
///
/// The URL is assembled here from the id already in the manifest, so the UI
/// never hands the opener an arbitrary address — which is both the safe shape
/// and the one that avoids the plugin's URL scope entirely.
#[tauri::command]
pub fn open_in_drive(state: State<'_, AppState>, job_id: i64, rel_path: String) -> Reply<()> {
    let drive_id: String = {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        conn.query_row(
            "SELECT drive_id FROM files WHERE job_id = ?1 AND rel_path = ?2",
            rusqlite::params![job_id, rel_path],
            |r| r.get(0),
        )
        .map_err(|_| "That file is not tracked yet.")?
    };
    tauri_plugin_opener::open_url(
        format!("https://drive.google.com/file/d/{drive_id}/view"),
        None::<&str>,
    )
    .map_err(|e| e.to_string())
}

// -------------------------------------------------------------- interruption

#[derive(Serialize)]
pub struct InterruptedJob {
    pub id: i64,
    pub name: String,
    /// Bytes already on disk that a resume keeps rather than fetches again.
    pub resumable_bytes: u64,
}

/// Jobs that were mid-transfer when the app last stopped.
///
/// Called once at startup. Without it the rows sit in `downloading` forever and
/// the job waits on a Start nobody knows to press — which is exactly what
/// happened every time the app was closed or updated during a long run.
#[tauri::command]
pub async fn interrupted_jobs(state: State<'_, AppState>) -> Reply<Vec<InterruptedJob>> {
    let handle = Arc::clone(&state.conn);
    tokio::task::spawn_blocking(move || {
        let conn = handle.lock().map_err(|_| "database busy")?;
        let ids = manifest::reset_interrupted(&conn).map_err(|e| e.to_string())?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let jobs = manifest::list_jobs(&conn).map_err(|e| e.to_string())?;
        Ok(jobs
            .into_iter()
            .filter(|j| ids.contains(&j.id))
            .map(|j| InterruptedJob {
                resumable_bytes: manifest::resumable_bytes(&conn, j.id).unwrap_or(0),
                id: j.id,
                name: j.name,
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

// ------------------------------------------------------------------- verify

#[derive(Serialize, Clone)]
pub struct VerifyProgressEvent {
    pub job_id: i64,
    pub checked: u64,
    pub total: u64,
}

/// Check what is on disk against what the manifest claims, and queue the damage.
///
/// `deep` compares checksums, which reads every byte — on a large library that
/// is hours of disk work, so the default only compares sizes. That still catches
/// deleted and truncated files, which is nearly all real damage.
#[tauri::command]
pub async fn verify_job(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    job_id: i64,
    deep: bool,
) -> Reply<crate::engine::repair::RepairReport> {
    if state
        .running
        .lock()
        .map(|r| r.contains_key(&job_id))
        .unwrap_or(false)
    {
        return Err("Pause this job before verifying — the files are still changing.".into());
    }

    let (root, candidates) = {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        let root = manifest::list_jobs(&conn)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|j| j.id == job_id)
            .ok_or("That job no longer exists.")?
            .root_path;
        let candidates = manifest::verify_candidates(&conn, job_id).map_err(|e| e.to_string())?;
        (root, candidates)
    };

    // Registered like a transfer so the Pause button stops a deep verify too —
    // hashing 800 GB is not something to be stuck in.
    let handle = JobHandle::new();
    let _running = RunningGuard::register(&state, job_id, handle.clone())?;

    let report = crate::engine::repair::verify_files(
        &root,
        &candidates,
        deep,
        &handle.cancel,
        |checked, total| {
            let _ = app.emit(
                "verify-progress",
                VerifyProgressEvent {
                    job_id,
                    checked,
                    total,
                },
            );
        },
    )
    .await;

    if !report.damaged.is_empty() {
        let paths: Vec<String> = report.damaged.iter().map(|d| d.rel_path.clone()).collect();
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        manifest::queue_for_redownload(&conn, &paths, job_id).map_err(|e| e.to_string())?;
    }

    Ok(report)
}

// ---------------------------------------------------------------------- tray

/// A tray icon with the two things worth doing without the window.
///
/// Long jobs run with the window minimised for hours; without this the only way
/// to pause one is to find and restore the window first.
pub fn install_tray(app: &tauri::AppHandle) -> Result<(), tauri::Error> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::TrayIconBuilder;

    let show = MenuItem::with_id(app, "show", "Show Spillway", true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause", "Pause all transfers", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &pause, &quit])?;

    TrayIconBuilder::with_id("spillway")
        .icon(
            app.default_window_icon()
                .cloned()
                .ok_or(tauri::Error::UnknownPath)?,
        )
        .tooltip("Spillway")
        .menu(&menu)
        // Left-click restores rather than opening the menu, which is what a
        // taskbar-adjacent icon is expected to do on Windows.
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let tauri::tray::TrayIconEvent::Click {
                button: tauri::tray::MouseButton::Left,
                button_state: tauri::tray::MouseButtonState::Up,
                ..
            } = event
            {
                reveal_window(tray.app_handle());
            }
        })
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => reveal_window(app),
            "pause" => {
                if let Some(state) = app.try_state::<AppState>() {
                    for map in [&state.running, &state.uploads_running] {
                        if let Ok(map) = map.lock() {
                            for handle in map.values() {
                                handle.pause();
                            }
                        }
                    }
                }
            }
            // Transfers resume from their journal, so exiting is safe — but it
            // is still an explicit choice rather than a stray click on a close
            // button, which is why it lives behind the menu.
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    Ok(())
}

fn reveal_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

// ----------------------------------------------------------------- scheduling

/// How often the schedule is re-evaluated. A window boundary is an hour, so a
/// minute of latency is invisible and the tick costs nothing.
const SCHEDULE_TICK: std::time::Duration = std::time::Duration::from_secs(60);

/// Watch the clock and hold transfers to the configured window.
///
/// Symmetric on purpose. Pausing at the boundary without ever resuming is half
/// a feature — "run overnight" means the job should actually be running at 2
/// a.m., not waiting for someone awake to press Start.
///
/// Only jobs *this ticker* paused are resumed. A job the user paused by hand
/// inside the window stays paused; the schedule does not get to override a
/// decision it did not make.
pub fn spawn_schedule_ticker(app: tauri::AppHandle) {
    // Tauri's runtime handle, not `tokio::spawn`. This is called from the
    // `setup` hook, which runs before the event loop and outside any entered
    // tokio context — `tokio::spawn` there panics on startup.
    tauri::async_runtime::spawn(async move {
        let mut allowed = true;
        let mut paused_by_schedule: Vec<i64> = Vec::new();

        loop {
            tokio::time::sleep(SCHEDULE_TICK).await;

            let Some(state) = app.try_state::<AppState>() else {
                continue;
            };
            let window = match state.config.lock() {
                Ok(c) => c.window,
                Err(_) => continue,
            };
            let now_allowed = window.allows_now();
            if now_allowed == allowed {
                continue;
            }
            allowed = now_allowed;
            let hour = crate::engine::schedule::local_hour();

            if now_allowed {
                let resume = std::mem::take(&mut paused_by_schedule);
                if !resume.is_empty() {
                    tracing::info!(
                        jobs = resume.len(),
                        hour,
                        "transfer window opened; resuming"
                    );
                    // The frontend owns starting a sync, so that Library,
                    // Transfers and this all drive the same one action with the
                    // same running-state bookkeeping.
                    let _ = app.emit("schedule-resume", resume);
                }
            } else {
                paused_by_schedule = match state.running.lock() {
                    Ok(map) => {
                        for handle in map.values() {
                            handle.pause();
                        }
                        map.keys().copied().collect()
                    }
                    Err(_) => Vec::new(),
                };
                if !paused_by_schedule.is_empty() {
                    tracing::info!(
                        jobs = paused_by_schedule.len(),
                        hour,
                        "transfer window closed; pausing"
                    );
                }
            }
            let _ = app.emit("schedule-window", now_allowed);
        }
    });
}

// ------------------------------------------------------------ desktop feedback

/// Paint the job's progress onto the taskbar button. `None` clears it.
fn set_taskbar_progress(app: &tauri::AppHandle, progress: Option<(u64, u64)>) {
    use tauri::window::{ProgressBarState, ProgressBarStatus};
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let state = match progress {
        Some((done, total)) if total > 0 => ProgressBarState {
            status: Some(ProgressBarStatus::Normal),
            progress: Some(((done.min(total) * 100) / total).min(100)),
        },
        _ => ProgressBarState {
            status: Some(ProgressBarStatus::None),
            progress: Some(0),
        },
    };
    let _ = window.set_progress_bar(state);
}

/// Tell the user a long job is done, since by definition they are not watching.
fn notify_finished(app: &tauri::AppHandle, plan: &scheduler::SyncPlan, failures: usize) {
    use tauri_plugin_notification::NotificationExt;

    let body = if failures > 0 {
        format!(
            "{} downloaded, {} skipped, {failures} still need attention.",
            plan.download_count, plan.skip_count
        )
    } else {
        format!(
            "{} downloaded, {} already up to date.",
            plan.download_count, plan.skip_count
        )
    };
    let _ = app
        .notification()
        .builder()
        .title("Spillway finished")
        .body(body)
        .show();
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn overlapping_folders_are_caught_either_way_round_and_ignoring_case() {
        assert!(paths_overlap(
            Path::new(r"D:\Out\tmp"),
            Path::new(r"d:\out")
        ));
        assert!(paths_overlap(
            Path::new(r"D:\Out"),
            Path::new(r"D:\Out\tmp")
        ));
        assert!(paths_overlap(Path::new(r"D:\Out"), Path::new(r"D:\OUT")));
        // A shared prefix of characters is not a shared folder.
        assert!(!paths_overlap(Path::new(r"D:\Out2"), Path::new(r"D:\Out")));
        assert!(!paths_overlap(Path::new(r"C:\Fast"), Path::new(r"D:\Out")));
    }

    #[cfg(not(windows))]
    #[test]
    fn overlapping_folders_are_caught_either_way_round_on_unix_paths() {
        assert!(paths_overlap(
            Path::new("/Volumes/Out/tmp"),
            Path::new("/volumes/out")
        ));
        assert!(paths_overlap(
            Path::new("/Volumes/Out"),
            Path::new("/Volumes/Out/tmp")
        ));
        assert!(!paths_overlap(
            Path::new("/Volumes/Out2"),
            Path::new("/Volumes/Out")
        ));
        assert!(!paths_overlap(
            Path::new("/Fast"),
            Path::new("/Volumes/Out")
        ));
    }

    #[test]
    fn a_temp_folder_is_refused_inside_a_destination_or_under_a_missing_parent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Out");
        let inside = root.join("tmp");
        assert!(validate_temp_dir(Some(&inside), std::slice::from_ref(&root), true).is_err());
        assert!(validate_temp_dir(Some(&dir.path().join("no").join("such")), &[], true).is_err());
        assert!(validate_temp_dir(Some(Path::new("relative")), &[], true).is_err());

        let ok = dir.path().join("Temp");
        validate_temp_dir(Some(&ok), std::slice::from_ref(&root), true).unwrap();
        // Unchanged and unplugged: only the overlap rule still applies.
        let gone = dir.path().join("no").join("such");
        validate_temp_dir(Some(&gone), &[], false).unwrap();
        assert!(validate_temp_dir(Some(&inside), std::slice::from_ref(&root), false).is_err());
        assert!(ok.is_dir());
        assert!(
            !ok.join(".spillway-write-test").exists(),
            "the probe must clean up"
        );
    }

    #[test]
    fn quota_locks_are_worth_retrying_but_refusals_are_not() {
        // The whole point of the retry timer: these clear on Google's clock.
        assert!(is_worth_retrying(
            "Google has locked this file for about 24 hours"
        ));
        assert!(is_worth_retrying("Google is rate-limiting this connection"));
        assert!(is_worth_retrying("network error: connection reset"));
        assert!(is_worth_retrying("gave up after 7 attempts"));

        // These read the same tomorrow; retrying only spends requests.
        assert!(!is_worth_retrying(
            "You do not have permission to download this file."
        ));
        assert!(!is_worth_retrying(
            "Google flagged this file as possibly harmful"
        ));
    }

    #[test]
    fn rejects_a_client_id_that_is_not_a_google_oauth_id() {
        let err = save_client_credentials("abc123".into(), "secret".into()).unwrap_err();
        assert!(err.contains("apps.googleusercontent.com"));
    }

    #[test]
    fn rejects_blank_credentials() {
        assert!(save_client_credentials("   ".into(), "s".into()).is_err());
        assert!(
            save_client_credentials("x.apps.googleusercontent.com".into(), " ".into()).is_err()
        );
    }

    // `reveal_item_in_dir` (what these used to call) goes through
    // `SHOpenFolderAndSelectItems`, which took a flat ~20 seconds on the
    // machine this was diagnosed on, no matter which thread called it —
    // confirmed with a standalone timing harness before this fix landed. A
    // regression back to that call would make these tests hang, not fail
    // outright, so the bound is generous but still far under that stall.
    const MUST_RETURN_WITHIN: std::time::Duration = std::time::Duration::from_secs(5);

    #[cfg(target_os = "macos")]
    #[test]
    fn reveal_folder_will_not_hand_a_file_to_open_on_a_mac() {
        // `open <file>` would open it in its app rather than show a folder.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("script.command");
        std::fs::write(&file, b"echo hi").unwrap();
        assert!(reveal_folder(file.to_string_lossy().into_owned()).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_leading_dash_is_never_read_as_an_open_option() {
        assert_eq!(
            not_an_open_option(Path::new("-a Calculator")),
            PathBuf::from("./-a Calculator")
        );
        assert_eq!(
            not_an_open_option(Path::new("/Users/x/-dl")),
            PathBuf::from("/Users/x/-dl")
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn reveal_folder_returns_quickly_for_a_real_directory() {
        let start = std::time::Instant::now();
        let result = reveal_folder(std::env::temp_dir().to_string_lossy().into_owned());
        assert!(result.is_ok(), "{result:?}");
        assert!(
            start.elapsed() < MUST_RETURN_WITHIN,
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn reveal_folder_rejects_a_missing_path_without_hanging() {
        let start = std::time::Instant::now();
        let result = reveal_folder(r"Z:\definitely\not\a\real\spillway\path".into());
        assert!(result.is_err());
        assert!(
            start.elapsed() < MUST_RETURN_WITHIN,
            "{:?}",
            start.elapsed()
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn reveal_via_explorer_returns_quickly_for_a_real_file() {
        let marker = std::env::temp_dir().join("spillway-reveal-test-marker.txt");
        std::fs::write(&marker, b"x").unwrap();
        let start = std::time::Instant::now();
        let result = reveal_via_explorer(&marker);
        let _ = std::fs::remove_file(&marker);
        assert!(result.is_ok(), "{result:?}");
        assert!(
            start.elapsed() < MUST_RETURN_WITHIN,
            "{:?}",
            start.elapsed()
        );
    }
}
