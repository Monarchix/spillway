//! Command-line harness for the Spillway core.
//!
//! Everything the desktop app can do to a job, minus the window. Both drive the
//! same modules — `list` to enumerate, `scheduler` to plan and transfer,
//! `manifest` to record — so a run started here is indistinguishable from one
//! started by clicking Download, and either can resume the other's work.
//!
//! Credentials are read from the Windows Credential Manager, never typed on a
//! command line or echoed into shell history, and redacted from all output.

use std::path::PathBuf;
use std::sync::Arc;

use spillway::app_state::{self, AppState};
use spillway::auth::store::{self, Secret};
use spillway::commands;
use spillway::drive::client::{Auth, DriveClient};
use spillway::drive::url;
use spillway::engine::scheduler::{self, JobContext, JobHandle};
use spillway::store::{db, manifest, uploads};
use spillway::upload::runner;

const USAGE: &str = "\
spillway-cli — the Spillway core without the window

  Jobs
    jobs                             list every job with its size and progress
    add <drive-url> <folder> [name]  track a Drive folder, downloading to <folder>
    sync <job-id>                    fetch whatever is missing (resumable)
    status <job-id>                  per-folder progress and anything stuck
    retry <job-id>                   requeue every cancelled or failed file
    cancel <job-id> <rel-path>       stop one file and keep it out of future runs
    relocate <job-id> <folder>       move a job's output folder, files and all
    verify <job-id> [--deep]         check files on disk; --deep compares checksums
    rm <job-id>                      forget a job (never deletes downloaded files)

  Uploads
    uploads                          list every upload with its progress
    upload-add <folder> <drive-url> [name]
                                     send a local folder into a Drive folder
    upload <upload-id>               send whatever Drive is missing (resumable)

  Settings
    settings                         show the current transfer settings
    settings <key>=<value> ...       change them (see `settings` for key names)

  Inspection
    auth                             what credentials are stored
    parse <drive-url>                show how a link is interpreted
    scan <drive-url>                 walk a link and report totals, downloading nothing
    diagnose <drive-url>             issue one real request and print the raw reply
";

fn main() {
    app_state::migrate_legacy_data();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or_default();
    let rest = &args[args.len().min(1)..];

    let code = match cmd {
        "parse" => parse(arg(rest, 0)),
        "jobs" => jobs(),
        "auth" => auth(),
        "settings" => settings(rest),
        "add" => block_on(add(arg(rest, 0), arg(rest, 1), rest.get(2).cloned())),
        "sync" => block_on(sync(arg(rest, 0))),
        "status" => status(arg(rest, 0)),
        "retry" => retry(arg(rest, 0)),
        "cancel" => cancel(arg(rest, 0), arg(rest, 1)),
        "relocate" => block_on(relocate(arg(rest, 0), arg(rest, 1))),
        "verify" => block_on(verify(arg(rest, 0), rest.iter().any(|a| a == "--deep"))),
        "rm" => remove(arg(rest, 0)),
        "uploads" => uploads_list(),
        "upload-add" => block_on(upload_add(arg(rest, 0), arg(rest, 1), rest.get(2).cloned())),
        "upload" => block_on(upload_run(arg(rest, 0))),
        "scan" => block_on(scan(arg(rest, 0))),
        "diagnose" => block_on(async {
            diagnose(arg(rest, 0)).await;
            0
        }),
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            0
        }
        _ => {
            eprint!("{USAGE}");
            2
        }
    };
    std::process::exit(code);
}

fn arg(args: &[String], i: usize) -> &str {
    args.get(i).map(String::as_str).unwrap_or_default()
}

/// Every fallible command funnels here, so one `eprintln` covers them all.
fn run(f: impl FnOnce() -> Result<(), String>) -> i32 {
    match f() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn block_on<F: std::future::Future<Output = i32>>(fut: F) -> i32 {
    match tokio::runtime::Runtime::new() {
        Ok(rt) => rt.block_on(fut),
        Err(e) => {
            eprintln!("could not start async runtime: {e}");
            1
        }
    }
}

/// Open the manifest and restore saved settings, exactly as the app does at
/// startup — otherwise a sync from here would silently ignore the concurrency
/// the user tuned in the window.
fn state() -> Result<AppState, String> {
    let conn = db::open(&app_state::db_path()).map_err(|e| e.to_string())?;
    let state = AppState::new(conn);
    commands::load_settings_into(&state);
    Ok(state)
}

fn job_id(raw: &str) -> Result<i64, String> {
    raw.parse::<i64>()
        .map_err(|_| format!("expected a job id (a number), got {raw:?} — try `spillway-cli jobs`"))
}

fn find_job(state: &AppState, id: i64) -> Result<manifest::Job, String> {
    let conn = state.conn.lock().map_err(|_| "database busy")?;
    manifest::list_jobs(&conn)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|j| j.id == id)
        .ok_or_else(|| format!("no job {id} — try `spillway-cli jobs`"))
}

fn gb(bytes: u64) -> String {
    format!("{:.2} GB", bytes as f64 / 1_073_741_824.0)
}

fn mbps(bytes_per_sec: u64) -> String {
    format!("{:.1} MB/s", bytes_per_sec as f64 / 1_048_576.0)
}

// --------------------------------------------------------------------- guard

/// A cross-process claim on one job.
///
/// The desktop app refuses to run a job twice, but its registry lives in one
/// process and cannot see this one. Two processes syncing the same job is the
/// same failure with a wider blast radius: they would fight over the permit
/// pool, interleave writes to the same `.part` files, and both record into the
/// same manifest rows. A file is the only thing both can see.
struct JobLock(PathBuf);

impl JobLock {
    fn acquire(job_id: i64) -> Result<Self, String> {
        Self::acquire_named(&format!("job-{job_id}"))
    }

    fn acquire_named(what: &str) -> Result<Self, String> {
        let path = app_state::data_dir().join(format!("{what}.lock"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                use std::io::Write;
                let _ = write!(f, "{}", std::process::id());
                Ok(Self(path))
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let owner = std::fs::read_to_string(&path).unwrap_or_default();
                Err(format!(
                    "{what} is already being transferred (by process {}). \
                     Pause it in the app, or delete {} if nothing is running.",
                    owner.trim(),
                    path.display()
                ))
            }
            Err(e) => Err(format!("could not claim {what}: {e}")),
        }
    }
}

impl Drop for JobLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// ---------------------------------------------------------------------- jobs

fn jobs() -> i32 {
    run(|| {
        let state = state()?;
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        let jobs = manifest::list_jobs(&conn).map_err(|e| e.to_string())?;
        if jobs.is_empty() {
            println!("no jobs yet — `spillway-cli add <drive-url> <folder>`");
            return Ok(());
        }
        println!(
            "{:>3}  {:<28} {:>7} {:>12}  {:<40} last sync",
            "id", "name", "files", "downloaded", "folder"
        );
        for j in jobs {
            let (files, bytes): (i64, i64) = conn
                .query_row(
                    "SELECT count(*), coalesce(sum(size), 0) FROM files
                     WHERE job_id = ?1 AND state = 'complete'",
                    [j.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap_or((0, 0));
            println!(
                "{:>3}  {:<28} {:>7} {:>12}  {:<40} {}",
                j.id,
                truncate(&j.name, 28),
                files,
                gb(bytes as u64),
                truncate(&j.root_path.to_string_lossy(), 40),
                j.last_sync_at.as_deref().unwrap_or("never")
            );
        }
        Ok(())
    })
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let keep: String = s.chars().take(n.saturating_sub(1)).collect();
    format!("{keep}…")
}

async fn add(link: &str, folder: &str, name: Option<String>) -> i32 {
    if link.is_empty() || folder.is_empty() {
        eprintln!("usage: spillway-cli add <drive-url> <folder> [name]");
        return 2;
    }
    let parsed = match url::parse(link) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let root = PathBuf::from(folder);
    if let Err(e) = std::fs::create_dir_all(&root) {
        eprintln!("error: could not create {}: {e}", root.display());
        return 1;
    }
    let label = name.unwrap_or_else(|| {
        root.file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Drive folder".to_string())
    });
    run(|| {
        let state = state()?;
        commands::refuse_temp_overlap(&state, &root)?;
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        let id = manifest::create_job(
            &conn,
            &parsed.id,
            parsed.resource_key.as_deref(),
            &label,
            &root,
        )
        .map_err(|e| e.to_string())?;
        println!("job {id} — {label}");
        println!("  {} -> {}", parsed.id.as_str(), root.display());
        println!("run `spillway-cli sync {id}` to start downloading");
        Ok(())
    })
}

// ---------------------------------------------------------------------- sync

async fn sync(raw: &str) -> i32 {
    let id = match job_id(raw) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };

    let state = match state() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let job = match find_job(&state, id) {
        Ok(j) => j,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let _lock = match JobLock::acquire(id) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    let client = match state.client().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let config = state
        .config
        .lock()
        .map(|c| c.clone())
        .unwrap_or_else(|_| scheduler::JobConfig::default());

    let handle = JobHandle::new();
    // Enter pauses cleanly, which is not the same as killing the process: the
    // segment journal is flushed and the next run resumes mid-file rather than
    // restarting everything that was in flight.
    pause_on_enter(handle.clone());

    eprintln!(
        "scanning {} …  (press Enter at any time to pause)",
        job.name
    );
    let scan = match spillway::drive::list::scan_cancellable(
        &client,
        &job.drive_id,
        job.resource_key.as_deref(),
        |p| {
            eprint!(
                "\r  {} folders, {} files, {}   ",
                p.folders,
                p.files,
                gb(p.bytes)
            );
        },
        &handle.cancel,
    )
    .await
    {
        Ok(s) => s,
        Err(e) => {
            eprintln!("\nerror: {e}");
            return 1;
        }
    };
    eprintln!();

    for (folder, err) in scan.errors.iter().take(20) {
        eprintln!("  warning: could not list {folder}: {err}");
    }
    if scan.files.is_empty() && !scan.errors.is_empty() {
        eprintln!(
            "error: could not read anything from Drive — {} listing(s) failed. Nothing changed.",
            scan.errors.len()
        );
        return 1;
    }

    let plan = {
        let conn = match state.conn.lock() {
            Ok(c) => c,
            Err(_) => {
                eprintln!("error: database busy");
                return 1;
            }
        };
        let order = state.config.lock().map(|c| c.order).unwrap_or_default();
        match scheduler::build_plan(&conn, id, &scan, order) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        }
    };

    println!(
        "plan: {} download, {} copy locally, {} already current, {} excluded",
        plan.download_count + plan.redownload_count,
        plan.dedup_count + plan.move_count,
        plan.skip_count,
        plan.excluded_count
    );
    println!(
        "      {} to fetch, {} to copy",
        gb(plan.download_bytes),
        gb(plan.local_bytes)
    );
    if !plan.gone.is_empty() {
        println!(
            "      {} tracked file(s) no longer on Drive",
            plan.gone.len()
        );
    }
    if plan.items.is_empty() {
        println!("nothing to do");
        return 0;
    }

    let (tx, mut rx) = tokio::sync::mpsc::channel::<scheduler::JobProgress>(64);
    let reporter = tokio::spawn(async move {
        // One line, rewritten in place. A per-tick scroll of 10 lines a second
        // makes the terminal useless for anything else.
        let mut last = std::time::Instant::now();
        while let Some(p) = rx.recv().await {
            if last.elapsed() < std::time::Duration::from_millis(500) {
                continue;
            }
            last = std::time::Instant::now();
            let done = p.done_bytes + p.local_done;
            let total = p.total_bytes + p.local_total;
            let pct = if total > 0 {
                done as f64 / total as f64 * 100.0
            } else {
                0.0
            };
            eprint!(
                "\r  {:>5.1}%  {} / {}  {}  {} files, {} active   ",
                pct,
                gb(done),
                gb(total),
                mbps(p.bytes_per_sec),
                p.done_files,
                p.active_files
            );
        }
    });

    let ctx = Arc::new(JobContext {
        client,
        conn: Arc::clone(&state.conn),
        job_id: id,
        root: job.root_path.clone(),
        config,
        limiter: state.limiter(),
        moves: state.moves(),
    });

    let failures = scheduler::run_plan(ctx, &plan, handle.clone(), tx, state.permits()).await;
    reporter.abort();
    eprintln!();

    match failures {
        Ok(f) if f.is_empty() => {
            if handle.cancel.is_cancelled() {
                println!("paused — run `spillway-cli sync {id}` to carry on");
            } else {
                println!("done");
            }
            0
        }
        Ok(f) => {
            println!("{} file(s) failed:", f.len());
            for fail in f.iter().take(20) {
                println!("  {}: {}", fail.rel_path, fail.error);
            }
            if f.len() > 20 {
                println!("  … and {} more", f.len() - 20);
            }
            println!("`spillway-cli retry {id}` requeues them");
            1
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// Pause the run when the user presses Enter.
///
/// Deliberately not a signal handler. Ctrl-C tears the process down before any
/// Rust code runs, losing up to one journal flush of progress on every file in
/// flight; this gives a way to stop that unwinds exactly as the Pause button
/// does. Ctrl-C still works, it is just the blunt option.
fn pause_on_enter(handle: JobHandle) {
    std::thread::spawn(move || {
        let mut buf = String::new();
        // Ends on Enter, or at once on EOF when stdin is not a terminal — in
        // which case the token is never flipped and the run proceeds untouched.
        if std::io::stdin().read_line(&mut buf).unwrap_or(0) > 0 {
            eprintln!("pausing — progress is kept, run sync again to resume");
            handle.pause();
        }
    });
}

// -------------------------------------------------------------------- status

fn status(raw: &str) -> i32 {
    run(|| {
        let id = job_id(raw)?;
        let state = state()?;
        let job = find_job(&state, id)?;
        let conn = state.conn.lock().map_err(|_| "database busy")?;

        println!("{} — {}", job.name, job.root_path.display());
        let mut stmt = conn
            .prepare(
                "SELECT state, count(*), coalesce(sum(size), 0) FROM files
                 WHERE job_id = ?1 GROUP BY state ORDER BY state",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut any = false;
        for row in rows {
            let (st, n, bytes) = row.map_err(|e| e.to_string())?;
            println!("  {:<12} {:>5} files  {}", st, n, gb(bytes as u64));
            any = true;
        }
        if !any {
            println!("  nothing tracked yet — run `spillway-cli sync {id}`");
        }

        let resumable = manifest::resumable_bytes(&conn, id).unwrap_or(0);
        if resumable > 0 {
            println!("  {} journalled and resumable", gb(resumable));
        }
        let failures = manifest::failures_for_job(&conn, id).map_err(|e| e.to_string())?;
        if !failures.is_empty() {
            println!("\n{} recorded failure(s):", failures.len());
            for f in failures.iter().take(10) {
                println!("  {}: {}", f.rel_path, f.error);
            }
        }
        Ok(())
    })
}

fn retry(raw: &str) -> i32 {
    run(|| {
        let id = job_id(raw)?;
        let state = state()?;
        find_job(&state, id)?;
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        let n = manifest::unskip_all(&conn, id).map_err(|e| e.to_string())?;
        println!("{n} file(s) requeued — `spillway-cli sync {id}` to fetch them");
        Ok(())
    })
}

fn cancel(raw: &str, rel_path: &str) -> i32 {
    if rel_path.is_empty() {
        eprintln!("usage: spillway-cli cancel <job-id> <rel-path>");
        return 2;
    }
    run(|| {
        let id = job_id(raw)?;
        let state = state()?;
        let job = find_job(&state, id)?;
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        let skipped = manifest::skip_file(&conn, id, rel_path).map_err(|e| e.to_string())?;
        if let Some((drive_id, record)) = skipped {
            let temp = state.config.lock().ok().and_then(|c| c.temp_dir.clone());
            scheduler::discard_parts(
                &job.root_path,
                temp.as_deref(),
                id,
                &drive_id,
                record.as_deref(),
            );
        }
        println!("{rel_path} cancelled — it will be left out of future runs");
        println!("`spillway-cli retry {id}` undoes this");
        Ok(())
    })
}

async fn relocate(raw: &str, folder: &str) -> i32 {
    if folder.is_empty() {
        eprintln!("usage: spillway-cli relocate <job-id> <folder>");
        return 2;
    }
    let id = match job_id(raw) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let prepared = (|| -> Result<(manifest::Job, PathBuf), String> {
        let state = state()?;
        let job = find_job(&state, id)?;
        let new_root = PathBuf::from(folder);
        spillway::fsops::relocate::validate(&job.root_path, &new_root)
            .map_err(|e| e.to_string())?;
        commands::refuse_temp_overlap(&state, &new_root)?;
        Ok((job, new_root))
    })();
    let (job, new_root) = match prepared {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    // A same-volume move is a rename; across volumes it is a copy, which for a
    // few hundred gigabytes is not instant. Either way the manifest stores paths
    // relative to the root, so only one row changes afterwards.
    let strategy = match spillway::fsops::relocate::relocate(&job.root_path, &new_root).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    run(|| {
        let state = state()?;
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        manifest::set_job_root(&conn, id, &new_root).map_err(|e| e.to_string())?;
        println!("moved to {} ({strategy:?})", new_root.display());
        Ok(())
    })
}

fn remove(raw: &str) -> i32 {
    run(|| {
        let id = job_id(raw)?;
        let state = state()?;
        let job = find_job(&state, id)?;
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        manifest::delete_job(&conn, id).map_err(|e| e.to_string())?;
        println!(
            "job {id} forgotten. The files in {} were not touched.",
            job.root_path.display()
        );
        Ok(())
    })
}

async fn verify(raw: &str, deep: bool) -> i32 {
    let id = match job_id(raw) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let state = match state() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let job = match find_job(&state, id) {
        Ok(j) => j,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let _lock = match JobLock::acquire(id) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    let candidates = {
        let conn = match state.conn.lock() {
            Ok(c) => c,
            Err(_) => {
                eprintln!("error: database busy");
                return 1;
            }
        };
        match manifest::verify_candidates(&conn, id) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        }
    };
    if candidates.is_empty() {
        println!("nothing recorded to verify");
        return 0;
    }

    eprintln!(
        "verifying {} file(s){} …",
        candidates.len(),
        if deep { " with checksums" } else { " by size" }
    );
    let cancel = tokio_util::sync::CancellationToken::new();
    let report = spillway::engine::repair::verify_files(
        &job.root_path,
        &candidates,
        deep,
        &cancel,
        |done, total| {
            eprint!("\r  {done} / {total}   ");
        },
    )
    .await;
    eprintln!();

    println!("checked {}, {} good", report.checked, report.ok);
    if report.damaged.is_empty() {
        return 0;
    }
    println!("{} problem(s):", report.damaged.len());
    for d in report.damaged.iter().take(20) {
        println!("  {} — {:?}", d.rel_path, d.damage);
    }
    println!("`spillway-cli sync {id}` fetches them again");
    1
}

// ------------------------------------------------------------------- uploads

/// The same gate as the Uploads screen: signed in, and Google granted full Drive
/// access rather than read-only.
fn can_upload(state: &AppState) -> Result<(), String> {
    let granted = {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        manifest::get_meta(&conn, commands::GRANTED_SCOPE_KEY)
            .ok()
            .flatten()
    };
    if store::is_signed_in() && granted.is_some_and(|g| spillway::auth::oauth::grants_upload(&g)) {
        Ok(())
    } else {
        Err("uploading needs the Drive permission — use \"Allow uploads\" on the app's Uploads screen".into())
    }
}

fn uploads_list() -> i32 {
    run(|| {
        let state = state()?;
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        let list = uploads::list(&conn).map_err(|e| e.to_string())?;
        if list.is_empty() {
            println!("no uploads yet — `spillway-cli upload-add <folder> <drive-url>`");
            return Ok(());
        }
        println!(
            "{:>3}  {:<28} {:>7} {:>12}  {:<30} -> drive folder",
            "id", "name", "files", "sent", "local folder"
        );
        for u in list {
            let t = uploads::totals(&conn, u.id).map_err(|e| e.to_string())?;
            println!(
                "{:>3}  {:<28} {:>3}/{:<3} {:>12}  {:<30} -> {}",
                u.id,
                truncate(&u.name, 28),
                t.complete,
                t.files,
                format!("{} / {}", gb(t.sent), gb(t.bytes)),
                truncate(&u.local_root.to_string_lossy(), 30),
                u.dest_name
            );
        }
        Ok(())
    })
}

async fn upload_add(folder: &str, link: &str, name: Option<String>) -> i32 {
    if folder.is_empty() || link.is_empty() {
        eprintln!("usage: spillway-cli upload-add <folder> <drive-url> [name]");
        return 2;
    }
    let root = PathBuf::from(folder);
    if !root.is_absolute() || !root.is_dir() {
        eprintln!("error: {} is not a folder on this computer", root.display());
        return 1;
    }
    let dest = match url::parse(link) {
        Ok(p) => p.id,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let state = match state() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    if let Err(e) = can_upload(&state) {
        eprintln!("error: {e}");
        return 1;
    }
    // Checked now, as the app does, so a wrong link fails here and not mid-run.
    let info = match state.client().await {
        Ok(c) => match c.folder_info(&dest).await {
            Ok(i) => i,
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        },
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    if !info.is_folder() || !info.can_add_children() {
        eprintln!(
            "error: \"{}\" is not a Drive folder you can add to",
            info.name
        );
        return 1;
    }
    let label = name.unwrap_or_else(|| {
        root.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Upload".into())
    });
    run(|| {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        let id = uploads::create(&conn, &label, &root, &info.id, &info.name, None)
            .map_err(|e| e.to_string())?;
        println!("upload {id} — {label}");
        println!("  {} -> {}", root.display(), info.name);
        println!("run `spillway-cli upload {id}` to start sending");
        Ok(())
    })
}

async fn upload_run(raw: &str) -> i32 {
    let id = match job_id(raw) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let state = match state() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    if let Err(e) = can_upload(&state) {
        eprintln!("error: {e}");
        return 1;
    }
    let upload = match state
        .conn
        .lock()
        .map_err(|_| "database busy".to_string())
        .and_then(|c| uploads::get(&c, id).map_err(|e| e.to_string()))
    {
        Ok(Some(u)) => u,
        Ok(None) => {
            eprintln!("error: no upload {id} — try `spillway-cli uploads`");
            return 1;
        }
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    // Uploads and downloads number from 1 separately, so the claim file says which.
    let _lock = match JobLock::acquire_named(&format!("upload-{id}")) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let client = match state.client().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    let handle = JobHandle::new();
    pause_on_enter(handle.clone());
    let (tx, mut rx) = tokio::sync::mpsc::channel::<runner::UploadProgress>(64);
    let reporter = tokio::spawn(async move {
        let mut last = std::time::Instant::now();
        while let Some(p) = rx.recv().await {
            if last.elapsed() < std::time::Duration::from_millis(500) {
                continue;
            }
            last = std::time::Instant::now();
            let pct = if p.total_bytes > 0 {
                p.done_bytes as f64 / p.total_bytes as f64 * 100.0
            } else {
                0.0
            };
            eprint!(
                "\r  {:?}  {:>5.1}%  {} / {}  {}  {}/{} files, {} active, {} already there   ",
                p.phase,
                pct,
                gb(p.done_bytes),
                gb(p.total_bytes),
                mbps(p.bytes_per_sec),
                p.done_files,
                p.total_files,
                p.active_files,
                p.already_there
            );
        }
    });

    eprintln!(
        "uploading {} …  (press Enter at any time to pause)",
        upload.name
    );
    let ctx = Arc::new(runner::UploadContext {
        client,
        conn: Arc::clone(&state.conn),
        upload_id: id,
        local_root: upload.local_root.clone(),
        only_files: upload.only_files.clone(),
        dest: spillway::drive::model::DriveId::new(upload.dest_id.clone()),
        chunk: spillway::upload::protocol::DEFAULT_CHUNK,
        file_concurrency: UPLOAD_CONCURRENCY,
    });
    let result = runner::run(ctx, handle.clone(), tx).await;
    reporter.abort();
    eprintln!();

    match result {
        Ok(f) if f.is_empty() => {
            if handle.cancel.is_cancelled() {
                println!("paused — run `spillway-cli upload {id}` to carry on");
            } else {
                println!("done");
            }
            0
        }
        Ok(f) => {
            println!("{} file(s) failed:", f.len());
            for fail in f.iter().take(20) {
                println!("  {}: {}", fail.rel_path, fail.error);
            }
            println!("run `spillway-cli upload {id}` again to retry them");
            1
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            1
        }
    }
}

/// Matches the app's `UPLOAD_CONCURRENCY`: one stream per file, three files at once.
const UPLOAD_CONCURRENCY: usize = 3;

// ------------------------------------------------------------------ settings

fn settings(args: &[String]) -> i32 {
    let pairs: Vec<&String> = args.iter().filter(|a| a.contains('=')).collect();
    run(|| {
        let state = state()?;
        if pairs.is_empty() {
            let c = state.config.lock().map_err(|_| "state busy")?;
            println!("files_at_once        {}", c.file_concurrency);
            println!("chunks_per_file      {}", c.download.segment_concurrency);
            println!(
                "chunk_size_mb        {}",
                c.download.segment_size / (1024 * 1024)
            );
            println!(
                "split_above_mb       {}",
                c.download.split_threshold / (1024 * 1024)
            );
            println!(
                "rate_limit_mbps      {}",
                if c.rate_limit_bytes == 0 {
                    "0 (uncapped)".to_string()
                } else {
                    (c.rate_limit_bytes * 8 / 1_000_000).to_string()
                }
            );
            println!(
                "download_order       {}",
                match c.order {
                    scheduler::DownloadOrder::Name => "name",
                    scheduler::DownloadOrder::LargestFirst => "largest",
                    scheduler::DownloadOrder::SmallestFirst => "smallest",
                }
            );
            println!("export_pdf           {}", c.export_pdf);
            println!("keep_awake           {}", c.keep_awake);
            println!("notify_on_finish     {}", c.notify_on_finish);
            println!(
                "temp_dir             {}",
                c.temp_dir
                    .as_ref()
                    .map_or("(none: inside the destination)".to_string(), |p| {
                        p.display().to_string()
                    })
            );
            println!("moves_at_once        {}", c.moves_at_once);
            println!(
                "\npeak connections     {}",
                c.file_concurrency * c.download.segment_concurrency.max(1)
            );
            return Ok(());
        }

        let roots = {
            let conn = state.conn.lock().map_err(|_| "database busy")?;
            commands::job_roots(&conn)
        };
        {
            let mut c = state.config.lock().map_err(|_| "state busy")?;
            for pair in &pairs {
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                let num = |v: &str| -> Result<u64, String> {
                    v.parse::<u64>()
                        .map_err(|_| format!("{k} needs a number, got {v:?}"))
                };
                let flag = |v: &str| -> Result<bool, String> {
                    match v {
                        "1" | "true" | "yes" | "on" => Ok(true),
                        "0" | "false" | "no" | "off" => Ok(false),
                        _ => Err(format!("{k} needs true or false, got {v:?}")),
                    }
                };
                match k {
                    "files_at_once" => c.file_concurrency = num(v)?.clamp(1, 32) as usize,
                    "chunks_per_file" => {
                        c.download.segment_concurrency = num(v)?.clamp(1, 16) as usize
                    }
                    "chunk_size_mb" => {
                        c.download.segment_size = num(v)?.clamp(1, 128) * 1024 * 1024
                    }
                    "split_above_mb" => {
                        c.download.split_threshold = num(v)?.clamp(1, 512) * 1024 * 1024
                    }
                    // Sold in megabits, stored in bytes, like the slider in the app.
                    "rate_limit_mbps" => {
                        c.rate_limit_bytes = num(v)?.min(1000) * 1_000_000 / 8;
                    }
                    "download_order" => {
                        c.order = scheduler::DownloadOrder::parse(v).ok_or_else(|| {
                            format!("download_order needs name, largest or smallest, got {v:?}")
                        })?
                    }
                    "export_pdf" => c.export_pdf = flag(v)?,
                    "keep_awake" => c.keep_awake = flag(v)?,
                    "notify_on_finish" => c.notify_on_finish = flag(v)?,
                    // Empty switches the temp folder off.
                    "temp_dir" => {
                        let dir = (!v.trim().is_empty()).then(|| PathBuf::from(v.trim()));
                        commands::validate_temp_dir(dir.as_deref(), &roots, true)?;
                        c.temp_dir = dir;
                    }
                    "moves_at_once" => c.moves_at_once = num(v)?.clamp(1, 8) as usize,
                    other => {
                        return Err(format!(
                            "unknown setting {other:?} — run `spillway-cli settings` for the list"
                        ))
                    }
                }
            }
        }

        let config = state
            .config
            .lock()
            .map(|c| c.clone())
            .map_err(|_| "state busy")?;
        state.reconfigure(&config);
        persist_settings(&state)?;
        println!("saved. {} setting(s) changed.", pairs.len());
        Ok(())
    })
}

/// Write the in-memory config back to the `meta` row the app reads at startup,
/// so a change made here survives and the window agrees with the terminal.
fn persist_settings(state: &AppState) -> Result<(), String> {
    let view = {
        let c = state.config.lock().map_err(|_| "state busy")?;
        commands::settings_view(&c)
    };
    let json = serde_json::to_string(&view).map_err(|e| e.to_string())?;
    let conn = state.conn.lock().map_err(|_| "database busy")?;
    manifest::set_meta(&conn, commands::SETTINGS_KEY, &json).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- inspection

fn auth() -> i32 {
    let signed_in = store::is_signed_in();
    let has_client = store::has_client_credentials();
    let has_key = matches!(store::get(Secret::ApiKey), Ok(Some(k)) if !k.is_empty());
    println!("google account   {}", yes_no(signed_in));
    println!("oauth client     {}", yes_no(has_client));
    println!("api key          {}", yes_no(has_key));
    if !signed_in && !has_key {
        println!("\nNot connected. Sign in from the app, or add an API key for public links.");
        return 1;
    }
    if !signed_in {
        println!("\nUsing an API key. It shares one anonymous quota, so Google throttles it far");
        println!("sooner than a signed-in account — sign in from the app if downloads stall.");
    }
    0
}

fn yes_no(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}

fn parse(link: &str) -> i32 {
    match url::parse(link) {
        Ok(r) => {
            println!("{r:?}");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// Walk the whole tree through the real enumeration path — the same code the app
/// runs — and report the totals.
async fn scan(link: &str) -> i32 {
    let parsed = match url::parse(link) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    // Prefers the signed-in account and falls back to an API key, matching the
    // app. Before this it was key-only, so `scan` failed for every user who had
    // done the normal thing and signed in with Google.
    let client = match connected_client().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    let result =
        spillway::drive::list::scan(&client, &parsed.id, parsed.resource_key.as_deref(), |p| {
            eprint!(
                "\r  {} folders, {} files, {}   ",
                p.folders,
                p.files,
                gb(p.bytes)
            );
        })
        .await;
    eprintln!();

    match result {
        Ok(s) => {
            println!("folders      {}", s.progress.folders);
            println!("files        {}", s.progress.files);
            println!("size         {}", gb(s.progress.bytes));
            println!("google docs  {}", s.progress.google_docs);
            println!("unfetchable  {}", s.progress.skipped_undownloadable);
            if !s.errors.is_empty() {
                println!("\n{} folder(s) could not be listed:", s.errors.len());
                for (folder, err) in s.errors.iter().take(20) {
                    println!("  {folder}: {err}");
                }
            }
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// Build a client the way the app does, without needing an `AppState`.
async fn connected_client() -> Result<DriveClient, String> {
    let conn = db::open(&app_state::db_path()).map_err(|e| e.to_string())?;
    let state = AppState::new(conn);
    state.client().await
}

async fn diagnose(link: &str) {
    if link.is_empty() {
        eprintln!("usage: spillway-cli diagnose <drive-url>");
        std::process::exit(2);
    }

    let parsed = match url::parse(link) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("link error: {e}");
            std::process::exit(1);
        }
    };

    println!("folder id   : {}", parsed.id);
    println!("kind        : {:?}", parsed.kind);
    println!("resource key: {:?}", parsed.resource_key);

    let key = match store::get(Secret::ApiKey) {
        Ok(Some(k)) if !k.is_empty() => k,
        _ => {
            eprintln!("\nNo API key found in Credential Manager.");
            eprintln!("Save one in Spillway under Settings first.");
            std::process::exit(1);
        }
    };

    // Enough to confirm which key is in play without revealing it.
    println!(
        "api key     : {}… ({} chars)",
        key.chars().take(6).collect::<String>(),
        key.len()
    );

    let client = match DriveClient::new(Auth::ApiKey(key)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("client error: {e}");
            std::process::exit(1);
        }
    };

    // Add one parameter at a time. The first row that stops returning 200 is
    // the parameter at fault — far more useful than a single pass/fail.
    let fields = format!(
        "nextPageToken,files({})",
        spillway::drive::client::FILE_FIELDS
    );
    let steps: Vec<(&str, Vec<(&str, &str)>)> = vec![
        ("q only", vec![]),
        ("+ pageSize=1000", vec![("pageSize", "1000")]),
        (
            "+ fields",
            vec![("pageSize", "1000"), ("fields", fields.as_str())],
        ),
        (
            "+ supportsAllDrives",
            vec![
                ("pageSize", "1000"),
                ("fields", fields.as_str()),
                ("supportsAllDrives", "true"),
            ],
        ),
        (
            "+ includeItemsFromAllDrives",
            vec![
                ("pageSize", "1000"),
                ("fields", fields.as_str()),
                ("supportsAllDrives", "true"),
                ("includeItemsFromAllDrives", "true"),
            ],
        ),
        (
            "+ corpora=allDrives",
            vec![
                ("pageSize", "1000"),
                ("fields", fields.as_str()),
                ("supportsAllDrives", "true"),
                ("includeItemsFromAllDrives", "true"),
                ("corpora", "allDrives"),
            ],
        ),
    ];

    println!("\n--- parameter bisect ---");
    for (label, extra) in steps {
        match client.probe_list(&parsed.id, &extra).await {
            Ok((status, body)) => {
                let note = if status == 200 {
                    let n = body.matches("\"id\"").count();
                    format!("OK, {n} items")
                } else {
                    body.lines()
                        .map(str::trim)
                        .find(|l| l.starts_with("\"message\""))
                        .unwrap_or("(no message in body)")
                        .to_string()
                };
                println!("{status}  {label:<30} {note}");
            }
            Err(e) => println!("---  {label:<30} transport error: {e}"),
        }
    }
}
