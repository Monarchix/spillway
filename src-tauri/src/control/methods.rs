//! What the control endpoint can do.
//!
//! Each method calls the same function the window's button calls, so the bridge
//! cannot reach anything the GUI cannot, and what it changes is what the window
//! shows. Nothing here takes a credential or returns one.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Map, Value};
use tauri::{Emitter, Listener, Manager};

use super::Shared;
use crate::app_state::AppState;
use crate::commands::{self, SettingsView};
use crate::store::manifest;
use crate::upload_commands;

type Res = Result<Value, String>;

/// Settings keys the bridge may never set: the proxy password is write-only and
/// stays in the credential store.
const FORBIDDEN_SETTINGS: &[&str] = &["proxy_password", "proxy_has_password"];

pub async fn dispatch(shared: &Arc<Shared>, method: &str, p: &Value) -> Res {
    let app = shared.app();
    match method {
        // ------------------------------------------------------------- reading
        "status" => status(shared),
        "list_jobs" => list_jobs(shared),
        "job_detail" => job_detail(shared, job_id(p)?).await,
        "progress" => progress(shared, p).await,
        "folder_rows" => to_json(commands::job_folder_rows(app.state(), job_id(p)?).await?),
        "file_rows" => file_rows(shared, p).await,
        "failures" => to_json(commands::job_failures(app.state(), job_id(p)?).await?),
        "check_space" => to_json(commands::check_space(app.state(), job_id(p)?).await?),
        "plan_summary" => plan_summary(p).await,
        "logs" => logs(p).await,
        "settings_get" => settings_get(shared),
        "library" => library(shared).await,
        "uploads" => to_json(upload_commands::list_uploads(app.state()).await?),
        "upload_files" => to_json(
            upload_commands::upload_file_rows(app.state(), id_param(p, "upload_id")?).await?,
        ),
        "operation" => operation(shared, p).await,
        "operations" => to_json(shared.ops.list()),

        // ------------------------------------------------- running and pausing
        "start_job" => start_job(shared, job_id(p)?).await,
        "pause_job" => {
            commands::pause_job(app.state(), job_id(p)?)?;
            Ok(json!({ "paused": true }))
        }
        "pause_all" => Ok(json!({ "paused": pause_all(shared) })),
        "retry_file" => {
            commands::retry_file(app.state(), job_id(p)?, str_param(p, "rel_path")?)?;
            Ok(json!({ "queued": true }))
        }
        "retry_all_files" => {
            Ok(json!({ "queued": commands::retry_all_files(app.state(), job_id(p)?)? }))
        }
        "cancel_file" => {
            // Drops the file's partial download, so it asks for a yes.
            gate_confirm(p, "cancel a file (this discards its partial download)")?;
            commands::cancel_file(app.state(), job_id(p)?, str_param(p, "rel_path")?)?;
            Ok(json!({ "cancelled": true }))
        }
        "pause_upload" => {
            upload_commands::pause_upload(app.state(), id_param(p, "upload_id")?)?;
            Ok(json!({ "paused": true }))
        }
        "stop_upload" => {
            gate_confirm(
                p,
                "stop an upload (a stopped upload loses its resume sessions)",
            )?;
            upload_commands::stop_upload(app.state(), id_param(p, "upload_id")?)?;
            Ok(json!({ "stopped": true }))
        }

        // ------------------------------------------------------- jobs and setup
        "create_job" => create_job(shared, p),
        "preview_link" => preview_link(shared, str_param(p, "link")?),
        "set_exclusions" => {
            commands::set_job_exclusions(app.state(), job_id(p)?, string_list(p, "excluded")?)?;
            Ok(json!({ "saved": true }))
        }
        "set_priorities" => {
            commands::set_job_priorities(app.state(), job_id(p)?, string_list(p, "paths")?)?;
            Ok(json!({ "saved": true }))
        }
        "change_destination" => {
            // Writes into (and may replace same-named files in) another folder.
            gate_confirm(p, "change a job's destination folder")?;
            let root = str_param(p, "new_root")?;
            check_local_path(&root)?;
            change_destination(shared, job_id(p)?, root)
        }
        "verify_job" => verify_job(shared, job_id(p)?, opt_bool(p, "deep")),
        "settings_set" => settings_set(shared, p).await,

        // -------------------------------------------- destructive (two switches)
        "delete_job" => {
            gate_destructive(shared, p, "delete a job's tracking record")?;
            commands::delete_job(app.state(), job_id(p)?)?;
            let _ = app.emit("jobs-changed", ());
            Ok(json!({ "deleted": true, "files_on_disk": "untouched" }))
        }
        "relocate_job" => {
            gate_destructive(shared, p, "move a job's folder (this deletes the source)")?;
            let root = str_param(p, "new_root")?;
            check_local_path(&root)?;
            relocate_job(shared, job_id(p)?, root)
        }
        "delete_upload" => {
            gate_destructive(shared, p, "remove an upload record")?;
            upload_commands::delete_upload(app.state(), id_param(p, "upload_id")?)?;
            Ok(json!({ "deleted": true }))
        }
        "create_upload" => {
            gate_destructive(shared, p, "register an upload to Google Drive")?;
            let root = str_param(p, "local_root")?;
            check_local_path(&root)?;
            let id = upload_commands::create_upload(
                app.state(),
                root,
                opt_str(p, "dest_link").unwrap_or_default(),
                opt_str(p, "name").unwrap_or_default(),
            )
            .await?;
            Ok(json!({ "upload_id": id }))
        }
        "start_upload" => {
            gate_destructive(shared, p, "send files to Google Drive")?;
            start_upload(shared, id_param(p, "upload_id")?)
        }
        other => Err(format!("unknown method '{other}'")),
    }
}

// -------------------------------------------------------------------- params

fn id_param(p: &Value, key: &str) -> Result<i64, String> {
    p.get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("'{key}' is required (a whole number)"))
}

fn job_id(p: &Value) -> Result<i64, String> {
    id_param(p, "job_id")
}

fn str_param(p: &Value, key: &str) -> Result<String, String> {
    match p.get(key).and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => Ok(s.to_string()),
        _ => Err(format!("'{key}' is required (text)")),
    }
}

fn opt_str(p: &Value, key: &str) -> Option<String> {
    p.get(key).and_then(Value::as_str).map(str::to_string)
}

fn opt_bool(p: &Value, key: &str) -> bool {
    p.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn opt_u64(p: &Value, key: &str) -> Option<u64> {
    p.get(key).and_then(Value::as_u64)
}

fn string_list(p: &Value, key: &str) -> Result<Vec<String>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("'{key}' must be a list of text"))
            })
            .collect(),
        Some(_) => Err(format!("'{key}' must be a list of text")),
    }
}

fn to_json<T: Serialize>(v: T) -> Res {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

// -------------------------------------------------------------------- gating

/// A step that needs the user's yes, passed along as `confirm: true`.
pub(super) fn gate_confirm(p: &Value, what: &str) -> Result<(), String> {
    if opt_bool(p, "confirm") {
        Ok(())
    } else {
        Err(format!(
            "To {what}, ask the user first, then repeat the call with confirm: true."
        ))
    }
}

/// Destructive or outward-facing steps need the user's second switch in Settings
/// as well as `confirm: true`. The switch is the real gate: only the user can
/// flip it, from the window.
pub(super) fn gate_destructive(shared: &Shared, p: &Value, what: &str) -> Result<(), String> {
    check_destructive(shared.destructive_allowed(), p, what)
}

pub(super) fn check_destructive(allowed: bool, p: &Value, what: &str) -> Result<(), String> {
    if !allowed {
        return Err(format!(
            "Refused: to {what}, the user must switch on \"Allow destructive actions\" in \
             Spillway > Settings > Claude control. Tell the user; do not try to work around it."
        ));
    }
    gate_confirm(p, what)
}

// ------------------------------------------------------------------- reading

fn running_ids(state: &AppState) -> Vec<i64> {
    let mut ids: Vec<i64> = state
        .running
        .lock()
        .map(|r| r.keys().copied().collect())
        .unwrap_or_default();
    ids.sort_unstable();
    ids
}

fn status(shared: &Arc<Shared>) -> Res {
    let app = shared.app();
    let state = app.state::<AppState>();
    let (window, keep_awake, temp_dir) = state
        .config
        .lock()
        .map(|c| (c.window, c.keep_awake, c.temp_dir.clone()))
        .map_err(|_| "state busy")?;
    let mut uploads: Vec<i64> = state
        .uploads_running
        .lock()
        .map(|r| r.keys().copied().collect())
        .unwrap_or_default();
    uploads.sort_unstable();
    Ok(json!({
        "app_version": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "data_dir": crate::app_state::data_dir().display().to_string(),
        // Booleans only: the credentials themselves never leave the credential store.
        "auth": commands::setup_status(app.state()),
        "running_jobs": running_ids(&state),
        "running_uploads": uploads,
        "transfer_window": {
            "schedule_enabled": window.enabled,
            "allowed_now": window.allows_now(),
            "start_hour": window.start_hour,
            "end_hour": window.end_hour,
        },
        "keep_awake_setting": keep_awake,
        "temp_dir": temp_dir.map(|t| t.display().to_string()),
        "control": {
            "port": shared.port(),
            "allow_destructive": shared.destructive_allowed(),
            "started_at_unix": shared.started_at(),
        },
        "background_operations_running": shared.ops.list().iter().filter(|o| o.state == "running").count(),
    }))
}

fn list_jobs(shared: &Arc<Shared>) -> Res {
    let app = shared.app();
    let state = app.state::<AppState>();
    let running = running_ids(&state);
    let jobs = commands::list_jobs(app.state())?;
    let rows: Vec<Value> = jobs
        .into_iter()
        .map(|j| {
            let id = j.id;
            let mut v = serde_json::to_value(j).unwrap_or(Value::Null);
            if let Some(o) = v.as_object_mut() {
                o.insert("running".into(), json!(running.contains(&id)));
            }
            v
        })
        .collect();
    Ok(Value::Array(rows))
}

/// Counts and bytes of a job's files by state, straight from the manifest.
fn state_counts(state: &AppState, job_id: i64) -> Res {
    let conn = state.conn.lock().map_err(|_| "database busy")?;
    let mut stmt = conn
        .prepare("SELECT state, count(*), coalesce(sum(size), 0) FROM files WHERE job_id = ?1 GROUP BY state")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([job_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut out = Map::new();
    for row in rows {
        let (name, files, bytes) = row.map_err(|e| e.to_string())?;
        out.insert(name, json!({ "files": files, "bytes": bytes }));
    }
    Ok(Value::Object(out))
}

async fn job_detail(shared: &Arc<Shared>, job_id: i64) -> Res {
    let app = shared.app();
    let state = app.state::<AppState>();
    let jobs = commands::list_jobs(app.state())?;
    let job = jobs
        .into_iter()
        .find(|j| j.id == job_id)
        .ok_or("That job no longer exists.")?;
    let (exclusions, priorities, counts) = {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        let ex = manifest::exclusions_for_job(&conn, job_id)
            .map_err(|e| e.to_string())?
            .to_sorted_vec();
        let pr = manifest::priorities_for_job(&conn, job_id)
            .map_err(|e| e.to_string())?
            .to_sorted_vec();
        drop(conn);
        (ex, pr, state_counts(&state, job_id)?)
    };
    let failures = commands::job_failures(app.state(), job_id).await?;
    let running = running_ids(&state).contains(&job_id);
    Ok(json!({
        "job": job,
        "running": running,
        "files_by_state": counts,
        "excluded_folders": exclusions,
        "priority_folders": priorities,
        "failures": failures,
        "progress": progress_for(&state, job_id),
    }))
}

fn progress_for(state: &AppState, job_id: i64) -> Value {
    let running = running_ids(state).contains(&job_id);
    let sample = state
        .progress
        .lock()
        .ok()
        .and_then(|m| m.get(&job_id).cloned());
    let scan = state
        .scans
        .lock()
        .ok()
        .and_then(|m| m.get(&job_id).copied());
    match (running, sample) {
        (false, _) => json!({ "phase": "idle" }),
        (true, Some(s)) => {
            let p = &s.progress;
            let total = p.total_bytes + p.local_total;
            let done = p.done_bytes + p.local_done;
            json!({
                "phase": "transferring",
                "reading_age_ms": s.at.elapsed().as_millis() as u64,
                "total_files": p.total_files,
                "done_files": p.done_files,
                "total_bytes": p.total_bytes,
                "done_bytes": p.done_bytes,
                // Bytes copied from a copy the library already holds (dedup).
                "local_total": p.local_total,
                "local_done": p.local_done,
                "bytes_per_sec": p.bytes_per_sec,
                "active_files": p.active_files,
                "moving_files": p.moving_files,
                "waiting_files": p.waiting_files,
                "skipped_bytes": p.skipped_bytes,
                "moved_files": p.moved_files,
                "deduped_files": p.deduped_files,
                "percent": if total > 0 { (done as f64 / total as f64 * 1000.0).round() / 10.0 } else { 100.0 },
            })
        }
        (true, None) => match scan {
            Some(t) => json!({
                "phase": "scanning",
                "folders": t.folders, "files": t.files, "bytes": t.bytes, "google_docs": t.google_docs,
            }),
            None => json!({ "phase": "starting" }),
        },
    }
}

/// Live numbers for running jobs (or one job): counters, the in-flight rows, and
/// with `sample_seconds` a per-file speed measured over that long.
async fn progress(shared: &Arc<Shared>, p: &Value) -> Res {
    let app = shared.app();
    let state = app.state::<AppState>();
    let ids = match p.get("job_id").and_then(Value::as_i64) {
        Some(id) => vec![id],
        None => running_ids(&state),
    };
    let sample = opt_u64(p, "sample_seconds").unwrap_or(0).min(10);

    let mut first = Vec::new();
    if sample > 0 {
        for id in &ids {
            first.push(in_flight(shared, *id).await);
        }
        tokio::time::sleep(Duration::from_secs(sample)).await;
    }

    let mut jobs = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let mut rows = in_flight(shared, *id).await;
        if let Some(before) = first.get(i) {
            for row in &mut rows {
                let earlier = before
                    .iter()
                    .find(|b| b["path"] == row["path"])
                    .and_then(|b| b["done"].as_i64());
                if let (Some(a), Some(b)) = (earlier, row["done"].as_i64()) {
                    row["bytes_per_sec"] = json!(((b - a).max(0) as u64) / sample);
                }
            }
        }
        jobs.push(json!({
            "job_id": id,
            "running": running_ids(&state).contains(id),
            "progress": progress_for(&state, *id),
            "in_flight": rows,
        }));
    }
    Ok(json!({ "jobs": jobs }))
}

/// Files being downloaded or moved right now, as the window lists them.
async fn in_flight(shared: &Arc<Shared>, job_id: i64) -> Vec<Value> {
    let app = shared.app();
    let rows = commands::job_file_rows(app.state(), job_id, None, Some("downloading".into()))
        .await
        .unwrap_or_default();
    rows.into_iter()
        .filter_map(|r| serde_json::to_value(r).ok())
        .collect()
}

async fn file_rows(shared: &Arc<Shared>, p: &Value) -> Res {
    let app = shared.app();
    let rows = commands::job_file_rows(
        app.state(),
        job_id(p)?,
        opt_str(p, "folder"),
        opt_str(p, "state"),
    )
    .await?;
    let fetched = rows.len();
    let needle = opt_str(p, "search").map(|s| s.to_lowercase());
    let mut rows: Vec<_> = rows
        .into_iter()
        .filter(|r| {
            needle
                .as_ref()
                .is_none_or(|n| r.path.to_lowercase().contains(n))
        })
        .collect();
    let total = rows.len();
    let offset = opt_u64(p, "offset").unwrap_or(0) as usize;
    let limit = opt_u64(p, "limit").unwrap_or(200).clamp(1, 2000) as usize;
    let page: Vec<_> = rows.drain(..).skip(offset).take(limit).collect();
    Ok(json!({
        "total_matching": total,
        "offset": offset,
        // The window's query stops at 5000 rows; say so rather than imply a full list.
        "capped_at_5000": fetched >= 5000,
        "rows": page,
    }))
}

async fn library(shared: &Arc<Shared>) -> Res {
    let app = shared.app();
    let uploads = upload_commands::list_uploads(app.state()).await?;
    Ok(json!({ "jobs": list_jobs(shared)?, "uploads": uploads }))
}

fn settings_get(shared: &Arc<Shared>) -> Res {
    to_json(commands::get_settings(shared.app().state())?)
}

/// Change some settings, leaving the rest as they are.
async fn settings_set(shared: &Arc<Shared>, p: &Value) -> Res {
    let app = shared.app();
    let changes = p
        .get("changes")
        .and_then(Value::as_object)
        .ok_or("'changes' is required (an object of setting names to values)")?;
    if let Some(dir) = changes
        .get("temp_dir")
        .and_then(Value::as_str)
        .filter(|d| !d.trim().is_empty())
    {
        check_local_path(dir)?;
    }
    let current = to_json(commands::get_settings(app.state())?)?;
    let merged = merge_settings(&current, changes)?;
    let settings: SettingsView =
        serde_json::from_value(merged).map_err(|e| format!("invalid setting value: {e}"))?;
    commands::set_settings(app.state(), settings).await?;
    to_json(commands::get_settings(app.state())?)
}

/// `current` with `changes` laid over it. Unknown names and the write-only proxy
/// password are refused instead of silently ignored.
pub(super) fn merge_settings(current: &Value, changes: &Map<String, Value>) -> Res {
    let mut merged = current.as_object().cloned().ok_or("settings unreadable")?;
    for (key, value) in changes {
        // Changing the proxy host or user also deletes the stored proxy password
        // and re-routes all traffic, so the whole group is the user's to change.
        if FORBIDDEN_SETTINGS.contains(&key.as_str()) || key.starts_with("proxy_") {
            return Err(format!("'{key}' cannot be set through the bridge"));
        }
        if !merged.contains_key(key) {
            let mut known: Vec<&str> = merged
                .keys()
                .map(String::as_str)
                .filter(|k| !FORBIDDEN_SETTINGS.contains(k) && !k.starts_with("proxy_"))
                .collect();
            known.sort_unstable();
            return Err(format!(
                "unknown setting '{key}'. Known: {}",
                known.join(", ")
            ));
        }
        merged.insert(key.clone(), value.clone());
    }
    Ok(Value::Object(merged))
}

// ---------------------------------------------------------------- operations

/// Run `work` in the background and return the operation to poll.
fn spawn_op<F, Fut>(shared: &Arc<Shared>, kind: &str, job: Option<i64>, work: F) -> Res
where
    F: FnOnce(u64) -> Fut + Send + 'static,
    Fut: Future<Output = Res> + Send + 'static,
{
    let id = shared.ops.begin(kind, job);
    let s = Arc::clone(shared);
    tauri::async_runtime::spawn(async move {
        let outcome = work(id).await;
        if let Err(e) = &outcome {
            tracing::warn!(op = id, error = %e, "control operation failed");
        }
        s.ops.finish(id, outcome);
    });
    Ok(json!({ "op_id": id, "state": "running" }))
}

/// One operation, optionally waiting (up to 25 s) for it to finish.
async fn operation(shared: &Arc<Shared>, p: &Value) -> Res {
    let id = id_param(p, "op_id")? as u64;
    let deadline = std::time::Instant::now()
        + Duration::from_secs(opt_u64(p, "wait_seconds").unwrap_or(0).min(25));
    loop {
        let op = shared
            .ops
            .get(id)
            .ok_or("no such operation (it may have been forgotten)")?;
        if op.state != "running" || std::time::Instant::now() >= deadline {
            return to_json(op);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

fn pause_all(shared: &Arc<Shared>) -> usize {
    let state = shared.app().state::<AppState>();
    let mut n = 0;
    for map in [&state.running, &state.uploads_running] {
        if let Ok(map) = map.lock() {
            for handle in map.values() {
                handle.pause();
                n += 1;
            }
        }
    }
    n
}

fn create_job(shared: &Arc<Shared>, p: &Value) -> Res {
    check_local_path(&str_param(p, "root")?)?;
    let id = commands::create_job(
        shared.app().state(),
        str_param(p, "link")?,
        opt_str(p, "name").unwrap_or_default(),
        str_param(p, "root")?,
        string_list(p, "excluded")?,
    )?;
    // The window only reloads its job list after its own actions.
    let _ = shared.app().emit("jobs-changed", ());
    Ok(json!({ "job_id": id }))
}

fn preview_link(shared: &Arc<Shared>, link: String) -> Res {
    let app = shared.app().clone();
    spawn_op(shared, "preview_link", None, move |_| async move {
        let scan = commands::preview_link(app.clone(), app.state(), link).await?;
        let mut v = to_json(scan)?;
        if let Some(tree) = v.get_mut("tree") {
            prune_tree(tree, 2, 40);
        }
        Ok(v)
    })
}

/// Keep the top of a folder tree, so a preview fits in a reply.
pub(super) fn prune_tree(node: &mut Value, depth: usize, max_children: usize) {
    let Some(obj) = node.as_object_mut() else {
        return;
    };
    let Some(Value::Array(children)) = obj.get_mut("children") else {
        return;
    };
    let count = children.len();
    if depth == 0 {
        obj.remove("children");
        obj.insert("children_count".into(), json!(count));
        return;
    }
    if count > max_children {
        children.truncate(max_children);
        obj.insert("children_total".into(), json!(count));
    }
    if let Some(Value::Array(children)) = obj.get_mut("children") {
        for child in children {
            prune_tree(child, depth - 1, max_children);
        }
    }
}

/// Start (or resume) a job the way the window's Start button does, so the window
/// shows it running and handles its result. Falls back to starting it directly
/// if the window never picks the request up.
async fn start_job(shared: &Arc<Shared>, job_id: i64) -> Res {
    let app = shared.app().clone();
    let state = app.state::<AppState>();
    if !commands::list_jobs(app.state())?
        .iter()
        .any(|j| j.id == job_id)
    {
        return Err("That job no longer exists.".into());
    }
    if running_ids(&state).contains(&job_id) {
        return Err("This job is already running.".into());
    }
    if let Ok(c) = state.config.lock() {
        if !c.window.allows_now() {
            return Err(format!(
                "Transfers are scheduled for {:02}:00-{:02}:00; turn off the schedule \
                 (settings_set schedule_enabled=false) to run now.",
                c.window.start_hour, c.window.end_hour
            ));
        }
    }

    let starts_before = state.starts.load(std::sync::atomic::Ordering::Relaxed);

    // The same event the transfer-window ticker uses to hand jobs back to the
    // window, which then runs them through its one Start path.
    let _ = app.emit("schedule-resume", vec![job_id]);
    // Seen either running, or as a claim that came and went: a job with nothing
    // left to do finishes inside one poll, and must not be started a second time.
    if wait_until_claimed(&state, job_id, starts_before, Duration::from_secs(25)).await {
        let running = running_ids(&state).contains(&job_id);
        return Ok(json!({
            "started": true,
            "via": "window",
            "running": running,
            "note": if running { Value::Null } else { json!("it already finished or stopped; check spillway_job_detail") },
        }));
    }

    let direct = app.clone();
    let started = spawn_op(shared, "start_job", Some(job_id), move |_| async move {
        let result = commands::sync_job(direct.clone(), direct.state(), job_id).await?;
        // No window consumed this result, so the failures are only in the manifest.
        to_json(json!({
            "downloaded": result.downloaded, "skipped": result.skipped, "moved": result.moved,
            "deduped": result.deduped, "redownloaded": result.redownloaded,
            "gone": result.gone,
            "failures": result.failures.iter().map(|f| json!({"path": f.path, "error": f.error})).collect::<Vec<_>>(),
        }))
    })?;
    let _ = wait_until_running(&state, job_id, Duration::from_secs(10)).await;
    Ok(json!({
        "started": running_ids(&state).contains(&job_id),
        "via": "background (the window did not pick the request up; it may not show this job as running)",
        "operation": started,
    }))
}

async fn wait_until_running(state: &AppState, job_id: i64, within: Duration) -> bool {
    let deadline = std::time::Instant::now() + within;
    while std::time::Instant::now() < deadline {
        if running_ids(state).contains(&job_id) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    running_ids(state).contains(&job_id)
}

/// True once any run has claimed a job since `starts_before`, or this job is running.
async fn wait_until_claimed(
    state: &AppState,
    job_id: i64,
    starts_before: u64,
    within: Duration,
) -> bool {
    let deadline = std::time::Instant::now() + within;
    loop {
        if running_ids(state).contains(&job_id)
            || state.starts.load(std::sync::atomic::Ordering::Relaxed) != starts_before
        {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Point a job at a new folder by copying (never deleting) what is downloaded,
/// then restart it if it was running, as the window's Change folder does.
fn change_destination(shared: &Arc<Shared>, job_id: i64, new_root: String) -> Res {
    let app = shared.app().clone();
    let s = Arc::clone(shared);
    spawn_op(
        shared,
        "change_destination",
        Some(job_id),
        move |op| async move {
            let state = app.state::<AppState>();
            let was_running = running_ids(&state).contains(&job_id);
            let progress_to = Arc::clone(&s);
            let listener = app.listen("destination-progress", move |ev| {
                if let Ok(v) = serde_json::from_str::<Value>(ev.payload()) {
                    if v["job_id"] == json!(job_id) {
                        progress_to.ops.progress(op, v);
                    }
                }
            });
            let outcome =
                commands::change_destination(app.clone(), app.state(), job_id, new_root).await;
            app.unlisten(listener);
            // Restarted even when the copy failed: the job still points at the old
            // folder, which has everything, and it was running a moment ago.
            if was_running {
                let _ = app.emit("schedule-resume", vec![job_id]);
            }
            let _ = app.emit("jobs-changed", ());
            let message = outcome?;
            Ok(json!({ "message": message, "restarted_via_window": was_running }))
        },
    )
}

fn relocate_job(shared: &Arc<Shared>, job_id: i64, new_root: String) -> Res {
    let app = shared.app().clone();
    spawn_op(shared, "relocate_job", Some(job_id), move |_| async move {
        Ok(json!({ "message": commands::relocate_job(app.state(), job_id, new_root).await? }))
    })
}

fn verify_job(shared: &Arc<Shared>, job_id: i64, deep: bool) -> Res {
    let app = shared.app().clone();
    spawn_op(shared, "verify_job", Some(job_id), move |_| async move {
        to_json(commands::verify_job(app.clone(), app.state(), job_id, deep).await?)
    })
}

fn start_upload(shared: &Arc<Shared>, upload_id: i64) -> Res {
    let app = shared.app().clone();
    spawn_op(shared, "start_upload", None, move |_| async move {
        to_json(upload_commands::start_upload(app.clone(), app.state(), upload_id).await?)
    })
}

// ---------------------------------------------------------------------- logs

/// Names whose value is a credential, longest first so `api_key` wins over `key`.
const SECRET_NAMES: &[&str] = &[
    "client_secret",
    "refresh_token",
    "access_token",
    "password",
    "passwd",
    "api_key",
    "apikey",
    "secret",
    "token",
    "key",
];

/// Remove anything that looks like a credential from text. Errors from the HTTP
/// client can carry the request URL, and a URL can carry `?key=`; log lines,
/// failure messages and every other string sent to the caller go through this.
pub(super) fn redact(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < line.len() {
        // `scheme://user:password@host`
        if lower[i..].starts_with("://") {
            let start = i + 3;
            let end = line[start..]
                .find(|c: char| c == '/' || c.is_whitespace() || c == '"' || c == '\\')
                .map_or(line.len(), |n| start + n);
            if let Some(at) = line[start..end].rfind('@') {
                out.push_str("://[redacted]@");
                i = start + at + 1;
                continue;
            }
        }
        let word_start = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        // `Bearer xyz`, `Basic xyz`
        let scheme = ["bearer ", "basic "]
            .iter()
            .find(|m| word_start && lower[i..].starts_with(**m));
        if let Some(m) = scheme {
            let j = i + m.len();
            let k = value_end(bytes, j, true);
            out.push_str(&line[i..j]);
            if k > j {
                out.push_str("[redacted]");
            }
            i = k.max(j);
            continue;
        }
        // `name=value`, `name: value`, `"name":"value"`
        let name = SECRET_NAMES.iter().find(|n| lower[i..].starts_with(**n));
        if let Some(n) = name {
            let mut j = i + n.len();
            while j < line.len() && matches!(bytes[j], b'"' | b'\'') {
                j += 1;
            }
            while j < line.len() && bytes[j] == b' ' {
                j += 1;
            }
            if j < line.len() && matches!(bytes[j], b':' | b'=') {
                j += 1;
                while j < line.len() && matches!(bytes[j], b' ' | b'"' | b'\'') {
                    j += 1;
                }
                let loose = matches!(*n, "password" | "passwd" | "secret" | "client_secret");
                // `Bearer`/`Basic` after the colon is the scheme, not the value.
                let lead = ["bearer ", "basic "]
                    .iter()
                    .find(|m| lower[j..].starts_with(**m));
                if let Some(m) = lead {
                    j += m.len();
                }
                let k = value_end(bytes, j, loose);
                out.push_str(&line[i..j]);
                if k > j {
                    out.push_str("[redacted]");
                }
                i = k.max(j);
                continue;
            }
        }
        // Advance one whole character, not one byte.
        let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&line[i..i + ch_len]);
        i += ch_len;
    }
    out
}

/// Where a secret value ends. `loose` keeps going through `&`, since a password
/// may contain one; a URL parameter ends there.
fn value_end(bytes: &[u8], from: usize, loose: bool) -> usize {
    let mut k = from;
    while k < bytes.len() {
        let c = bytes[k];
        let stop = matches!(
            c,
            b' ' | b'"' | b'\'' | b'\n' | b'\r' | b'\t' | b',' | b'}' | b')'
        );
        if stop || (!loose && c == b'&') {
            break;
        }
        k += 1;
    }
    k
}

/// Redact every string inside a JSON value, in place.
pub(super) fn scrub(v: &mut Value) {
    match v {
        Value::String(s) => *s = redact(s),
        Value::Array(a) => a.iter_mut().for_each(scrub),
        Value::Object(o) => o.values_mut().for_each(scrub),
        _ => {}
    }
}

/// A destination the bridge may use: a plain drive-letter path on this computer.
/// UNC and device paths (`\\server\share`, `\\?\`) are refused because opening
/// one makes Windows authenticate to whatever host the caller named.
pub(super) fn check_local_path(p: &str) -> Result<(), String> {
    let t = p.trim();
    let b = t.as_bytes();
    let drive =
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    if !drive || t[2..].contains(':') {
        return Err(
            "Use a plain local folder path like D:\\Downloads\\Project (network, UNC and device paths are not allowed here)."
                .into(),
        );
    }
    if t.split(['\\', '/']).any(|c| c == "..") {
        return Err("The path may not contain '..'.".into());
    }
    if is_system_location(t) {
        return Err(
            "That is a drive root or a Windows system location (Windows, Program Files, \
             ProgramData, AppData, Start Menu). Pick an ordinary folder instead."
                .into(),
        );
    }
    Ok(())
}

/// Places a caller driven by untrusted text must not write into or read from:
/// drive roots, the Windows and program folders, and anything under AppData or
/// a Start Menu (where a dropped file runs at the next sign-in).
fn is_system_location(path: &str) -> bool {
    let parts: Vec<String> = path[2..]
        .split(['\\', '/'])
        .map(|c| c.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|c| !c.is_empty())
        .collect();
    let Some(first) = parts.first() else {
        return true; // a drive root
    };
    const TOP: [&str; 8] = [
        "windows",
        "program files",
        "program files (x86)",
        "programdata",
        "$recycle.bin",
        "system volume information",
        "recovery",
        "boot",
    ];
    TOP.contains(&first.as_str()) || parts.iter().any(|c| c == "appdata" || c == "start menu")
}

fn log_files() -> Vec<std::path::PathBuf> {
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(crate::app_state::data_dir())
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("spillway.log."))
                })
                .collect()
        })
        .unwrap_or_default();
    // Dated names sort chronologically; newest first.
    files.sort();
    files.reverse();
    files
}

/// The last `max_bytes` of a file, starting on a whole line.
fn tail_text(path: &std::path::Path, max_bytes: u64) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let start = len.saturating_sub(max_bytes);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    Ok(if start > 0 {
        text.split_once('\n')
            .map(|(_, rest)| rest.to_string())
            .unwrap_or_default()
    } else {
        text
    })
}

/// `YYYY-MM-DD`, the only thing a caller may use to choose a log file.
pub(super) fn valid_log_date(d: &str) -> bool {
    let b = d.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            _ => c.is_ascii_digit(),
        })
}

async fn logs(p: &Value) -> Res {
    let lines = opt_u64(p, "lines").unwrap_or(100).clamp(1, 1000) as usize;
    let grep = opt_str(p, "grep").map(|g| g.to_lowercase());
    let level = opt_str(p, "level").map(|l| l.to_uppercase());
    let date = opt_str(p, "date");
    if let Some(d) = &date {
        if !valid_log_date(d) {
            return Err("'date' must look like 2026-11-02".into());
        }
    }
    tokio::task::spawn_blocking(move || {
        let files = log_files();
        let path = match &date {
            Some(d) => {
                let want = format!("spillway.log.{d}");
                files
                    .into_iter()
                    .find(|f| f.file_name().and_then(|n| n.to_str()) == Some(&want))
                    .ok_or_else(|| format!("no log for {d}"))?
            }
            None => files.into_iter().next().ok_or("No log yet.")?,
        };
        // Masked before filtering: matching on the raw text would let `grep`
        // confirm a guess at a secret one character at a time.
        let text = redact(&tail_text(&path, 4 * 1024 * 1024).map_err(|e| e.to_string())?);
        let picked = filter_lines(&text, grep.as_deref(), level.as_deref(), lines);
        Ok(json!({
            "file": path.file_name().and_then(|n| n.to_str()),
            "lines": picked,
        }))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The last `max` lines that match `grep` (lower-cased) and carry `level`.
pub(super) fn filter_lines<'a>(
    text: &'a str,
    grep: Option<&str>,
    level: Option<&str>,
    max: usize,
) -> Vec<&'a str> {
    let mut picked: Vec<&str> = text
        .lines()
        .filter(|l| grep.is_none_or(|g| l.to_lowercase().contains(g)))
        .filter(|l| level.is_none_or(|lv| l.split_whitespace().take(3).any(|w| w == lv)))
        .collect();
    let drop = picked.len().saturating_sub(max);
    picked.drain(..drop);
    picked
}

/// What the planner decided for recent runs: how many files to download, how
/// many to copy from a copy the library already holds (dedup), how many to skip.
async fn plan_summary(p: &Value) -> Res {
    let wanted = p.get("job_id").and_then(Value::as_i64);
    let max = opt_u64(p, "max").unwrap_or(5).clamp(1, 50) as usize;
    tokio::task::spawn_blocking(move || {
        let mut found: Vec<Value> = Vec::new();
        for path in log_files().into_iter().take(3) {
            let text = tail_text(&path, 8 * 1024 * 1024).map_err(|e| e.to_string())?;
            for line in text.lines().filter(|l| l.contains("plan built")) {
                let fields = parse_fields(line);
                if wanted.is_some_and(|w| fields.get("job_id").and_then(Value::as_i64) != Some(w)) {
                    continue;
                }
                found.push(json!({
                    "time": line.split_whitespace().next(),
                    "fields": fields,
                }));
            }
            if found.len() >= max {
                break;
            }
        }
        // Log files were read newest first, but lines inside one are oldest first.
        let keep = found.len().saturating_sub(max);
        found.drain(..keep);
        Ok(json!({ "plans": found, "note": "download = fetched from Drive, dedup = copied from an existing copy, skip = already correct" }))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// `key=value` tokens of a tracing line, numbers kept as numbers.
pub(super) fn parse_fields(line: &str) -> Map<String, Value> {
    let mut out = Map::new();
    for token in line.split_whitespace() {
        let Some((k, v)) = token.split_once('=') else {
            continue;
        };
        if k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let value = v
            .parse::<i64>()
            .map(|n| json!(n))
            .unwrap_or_else(|_| json!(redact(v)));
        out.insert(k.to_string(), value);
    }
    out
}
