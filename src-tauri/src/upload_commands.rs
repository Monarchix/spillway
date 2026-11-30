//! IPC surface for uploads. Kept apart from `commands` because it is a whole
//! second direction of transfer, and that file was already long enough.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::{Emitter, State};

use crate::app_state::AppState;
use crate::commands::{RunningGuard, GRANTED_SCOPE_KEY};
use crate::drive::model::DriveId;
use crate::drive::url;
use crate::engine::scheduler::JobHandle;
use crate::store::{manifest, uploads};
use crate::upload::protocol::DEFAULT_CHUNK;
use crate::upload::runner::{self, UploadContext, UploadProgress};

type Reply<T> = Result<T, String>;

/// Files sent at once. Each is a single stream — Drive's resumable protocol has
/// no parallel ranges — so throughput comes from running a few side by side.
/// Kept lower than downloads: most home lines upload far slower than they
/// download, and three streams already saturate them.
const UPLOAD_CONCURRENCY: usize = 3;

/// Uploads the user asked to *stop* rather than pause. Checked once the run
/// unwinds, so the half-sent sessions are discarded only after nothing is still
/// writing to them.
static STOPPING: Mutex<Option<HashSet<i64>>> = Mutex::new(None);

fn mark_stopping(id: i64) {
    if let Ok(mut s) = STOPPING.lock() {
        s.get_or_insert_with(HashSet::new).insert(id);
    }
}

fn take_stopping(id: i64) -> bool {
    STOPPING
        .lock()
        .ok()
        .and_then(|mut s| s.as_mut().map(|set| set.remove(&id)))
        .unwrap_or(false)
}

#[derive(Serialize)]
pub struct UploadView {
    pub id: i64,
    pub name: String,
    pub local_root: String,
    /// How many hand-picked files this upload holds; `None` for a whole folder.
    pub picked_files: Option<u64>,
    pub dest_id: String,
    pub dest_name: String,
    pub last_run_at: Option<String>,
    pub files: u64,
    pub bytes: u64,
    pub complete: u64,
    /// Confirmed by Drive, including the partial progress of unfinished files.
    pub sent: u64,
    pub failed: u64,
}

#[derive(Serialize, Clone)]
pub struct UploadProgressEvent {
    pub upload_id: i64,
    #[serde(flatten)]
    pub progress: UploadProgress,
}

#[derive(Serialize)]
pub struct UploadFileRow {
    pub path: String,
    pub size: u64,
    pub state: String,
    pub sent: u64,
    pub error: Option<String>,
}

#[derive(Serialize)]
pub struct UploadResult {
    pub failures: Vec<crate::commands::FailureView>,
    /// Ended by Pause or Stop rather than by running out of files.
    pub interrupted: bool,
}

fn can_upload(state: &State<'_, AppState>) -> bool {
    crate::auth::store::is_signed_in()
        && state
            .conn
            .lock()
            .ok()
            .and_then(|c| manifest::get_meta(&c, GRANTED_SCOPE_KEY).ok().flatten())
            .is_some_and(|g| crate::auth::oauth::grants_upload(&g))
}

const NEEDS_SIGN_IN: &str = "Uploading needs one more permission from Google. Use \
     \"Allow uploads\" on the Uploads screen and tick access to your Drive when Google asks.";

/// Register a folder to upload and where it goes.
///
/// `dest_link` empty means the top of My Drive. The destination is checked now —
/// that it exists, is a folder, and that we may add to it — so a typo surfaces
/// here rather than after an hour of comparing folders.
#[tauri::command]
pub async fn create_upload(
    state: State<'_, AppState>,
    local_root: String,
    dest_link: String,
    name: String,
) -> Reply<i64> {
    if !can_upload(&state) {
        return Err(NEEDS_SIGN_IN.into());
    }
    let root = PathBuf::from(local_root.trim());
    if !root.is_absolute() || !root.is_dir() {
        return Err("Choose a folder on this computer to upload.".into());
    }

    let info = checked_destination(&state, &dest_link).await?;
    let label = match name.trim() {
        "" => root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Upload".into()),
        n => n.to_string(),
    };
    let conn = state.conn.lock().map_err(|_| "database busy")?;
    uploads::create(&conn, &label, &root, &info.id, &info.name, None).map_err(|e| e.to_string())
}

/// Register a hand-picked set of files to upload.
///
/// The files may sit in different folders; they are filed under their deepest
/// shared folder so the layout beneath it is recreated in Drive. Same
/// destination checks as `create_upload`.
#[tauri::command]
pub async fn create_file_upload(
    state: State<'_, AppState>,
    files: Vec<String>,
    dest_link: String,
    name: String,
) -> Reply<i64> {
    if !can_upload(&state) {
        return Err(NEEDS_SIGN_IN.into());
    }
    let paths: Vec<PathBuf> = files.iter().map(|f| PathBuf::from(f.trim())).collect();
    if paths.iter().any(|p| {
        // `symlink_metadata`, to agree with the run-time scan, which never follows links.
        !p.is_absolute() || !std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file())
    }) {
        return Err("One of the chosen files is not on this computer any more.".into());
    }
    let (root, rels) = crate::fsops::local_scan::common_root(&paths)?;

    let info = checked_destination(&state, &dest_link).await?;
    let label = match (name.trim(), paths.as_slice()) {
        ("", [only]) => only
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Upload".into()),
        ("", _) => format!("{} files", paths.len()),
        (n, _) => n.to_string(),
    };
    let conn = state.conn.lock().map_err(|_| "database busy")?;
    uploads::create(&conn, &label, &root, &info.id, &info.name, Some(&rels))
        .map_err(|e| e.to_string())
}

/// Resolve the destination link and confirm we may add to it, so a typo surfaces
/// when the upload is created rather than after an hour of comparing folders.
async fn checked_destination(
    state: &State<'_, AppState>,
    dest_link: &str,
) -> Reply<crate::drive::client::FolderInfo> {
    let dest = if dest_link.trim().is_empty() {
        DriveId::new("root")
    } else {
        url::parse(dest_link).map_err(|e| e.to_string())?.id
    };

    let client = state.client().await?;
    let info = client.folder_info(&dest).await.map_err(|e| e.to_string())?;
    if !info.is_folder() {
        return Err(
            "That link is a file, not a folder. Paste a link to the folder to upload into.".into(),
        );
    }
    if !info.can_add_children() {
        return Err(format!(
            "You can view \"{}\" but not add to it. Ask its owner for editor access, or pick \
             another folder.",
            info.name
        ));
    }
    Ok(info)
}

#[tauri::command]
pub async fn list_uploads(state: State<'_, AppState>) -> Reply<Vec<UploadView>> {
    let conn = Arc::clone(&state.conn);
    tokio::task::spawn_blocking(move || {
        let c = conn.lock().map_err(|_| "database busy")?;
        let list = uploads::list(&c).map_err(|e| e.to_string())?;
        list.into_iter()
            .map(|u| {
                let t = uploads::totals(&c, u.id).map_err(|e| e.to_string())?;
                Ok(UploadView {
                    id: u.id,
                    name: u.name,
                    local_root: u.local_root.to_string_lossy().into_owned(),
                    picked_files: u.only_files.as_ref().map(|f| f.len() as u64),
                    dest_id: u.dest_id,
                    dest_name: u.dest_name,
                    last_run_at: u.last_run_at,
                    files: t.files,
                    bytes: t.bytes,
                    complete: t.complete,
                    sent: t.sent,
                    failed: t.failed,
                })
            })
            .collect()
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Compare, then send whatever the destination is missing. Resumes any file
/// whose session is still alive. Progress arrives as `upload-progress` events.
#[tauri::command]
pub async fn start_upload(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    upload_id: i64,
) -> Reply<UploadResult> {
    if !can_upload(&state) {
        return Err(NEEDS_SIGN_IN.into());
    }
    let upload = {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        uploads::get(&conn, upload_id)
            .map_err(|e| e.to_string())?
            .ok_or("That upload no longer exists.")?
    };
    if !upload.local_root.is_dir() {
        return Err(format!(
            "{} is not there any more. Reconnect the drive or pick the folder again.",
            upload.local_root.display()
        ));
    }

    let client = state.client().await?;
    let handle = JobHandle::new();
    let _running = RunningGuard::register_upload(&state, upload_id, handle.clone())?;
    state.sync_wake_state();
    // A stale stop request from a run that ended on its own must not discard
    // the sessions of this one.
    let _ = take_stopping(upload_id);

    let (tx, mut rx) = tokio::sync::mpsc::channel::<UploadProgress>(64);
    let forward = app.clone();
    tokio::spawn(async move {
        while let Some(progress) = rx.recv().await {
            let _ = forward.emit(
                "upload-progress",
                UploadProgressEvent {
                    upload_id,
                    progress,
                },
            );
        }
    });

    let ctx = Arc::new(UploadContext {
        client,
        conn: Arc::clone(&state.conn),
        upload_id,
        local_root: upload.local_root.clone(),
        only_files: upload.only_files.clone(),
        dest: DriveId::new(upload.dest_id.clone()),
        chunk: DEFAULT_CHUNK,
        file_concurrency: UPLOAD_CONCURRENCY,
    });

    let result = runner::run(ctx, handle.clone(), tx).await;
    let interrupted = handle.cancel.is_cancelled();

    // Stop is Pause plus forgetting. Done here, after the run has unwound, so no
    // task is still writing an offset into a session being discarded.
    if take_stopping(upload_id) {
        if let Ok(conn) = state.conn.lock() {
            let _ = uploads::discard_sessions(&conn, upload_id);
        }
    }

    let failures = result.map_err(|e| format!("{e:#}"))?;
    if !interrupted {
        notify_finished(&app, &state, &upload.name, failures.len());
    }
    Ok(UploadResult {
        failures: failures
            .into_iter()
            .map(|f| crate::commands::FailureView {
                path: f.rel_path,
                error: f.error,
            })
            .collect(),
        interrupted,
    })
}

/// Stop now and keep every session, so Start continues mid-file.
#[tauri::command]
pub fn pause_upload(state: State<'_, AppState>, upload_id: i64) -> Reply<()> {
    let running = state.uploads_running.lock().map_err(|_| "state busy")?;
    if let Some(h) = running.get(&upload_id) {
        h.pause();
    }
    Ok(())
}

/// Stop now and discard partial progress. Files already in Drive stay there,
/// and the next Start skips them; only the half-sent ones begin again.
#[tauri::command]
pub fn stop_upload(state: State<'_, AppState>, upload_id: i64) -> Reply<()> {
    let handle = state
        .uploads_running
        .lock()
        .map_err(|_| "state busy")?
        .get(&upload_id)
        .cloned();
    match handle {
        Some(h) => {
            mark_stopping(upload_id);
            h.pause();
        }
        // Not running — a paused upload being abandoned. Nothing can race us.
        None => {
            let conn = state.conn.lock().map_err(|_| "database busy")?;
            uploads::discard_sessions(&conn, upload_id).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Forget an upload. Nothing in Drive and nothing on disk is touched.
#[tauri::command]
pub fn delete_upload(state: State<'_, AppState>, upload_id: i64) -> Reply<()> {
    if state
        .uploads_running
        .lock()
        .map(|r| r.contains_key(&upload_id))
        .unwrap_or(false)
    {
        return Err("Stop this upload before removing it.".into());
    }
    let conn = state.conn.lock().map_err(|_| "database busy")?;
    uploads::delete(&conn, upload_id).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn upload_file_rows(
    state: State<'_, AppState>,
    upload_id: i64,
) -> Reply<Vec<UploadFileRow>> {
    let conn = Arc::clone(&state.conn);
    tokio::task::spawn_blocking(move || {
        let c = conn.lock().map_err(|_| "database busy")?;
        Ok(uploads::file_rows(&c, upload_id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|f| UploadFileRow {
                path: f.rel_path,
                size: f.size,
                state: f.state,
                sent: f.sent,
                error: f.error,
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Ids of uploads currently running, so the screen agrees with reality after
/// being closed and reopened mid-transfer.
#[tauri::command]
pub fn running_uploads(state: State<'_, AppState>) -> Vec<i64> {
    state
        .uploads_running
        .lock()
        .map(|r| r.keys().copied().collect())
        .unwrap_or_default()
}

fn notify_finished(
    app: &tauri::AppHandle,
    state: &State<'_, AppState>,
    name: &str,
    failures: usize,
) {
    use tauri_plugin_notification::NotificationExt;
    if !state
        .config
        .lock()
        .map(|c| c.notify_on_finish)
        .unwrap_or(false)
    {
        return;
    }
    let body = if failures > 0 {
        format!("{name}: finished, but {failures} file(s) need attention.")
    } else {
        format!("{name} is in Google Drive.")
    };
    let _ = app
        .notification()
        .builder()
        .title("Upload finished")
        .body(body)
        .show();
}
