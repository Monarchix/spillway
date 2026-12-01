//! Full sync-lifecycle tests: scan → plan → execute, then sync again.
//!
//! These verify the promises that matter most to a user: a second sync moves no
//! bytes, reorganizing Drive does not re-download, duplicate content is linked,
//! and a changed file never destroys the copy you already had.
//!
//! The mock here is deliberately separate from `integration.rs`: that one probes
//! HTTP mechanics (ranges, retries, corruption guards), this one probes decisions.

#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path as AxPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use rusqlite::Connection;
use tokio::sync::mpsc;

use spillway::drive::client::{Auth, DriveClient};
use spillway::drive::list;
use spillway::drive::model::DriveId;
use spillway::engine::scheduler::{self, JobConfig, JobContext, JobHandle};
use spillway::engine::verify;
use spillway::store::selection::Exclusions;
use spillway::store::{db, manifest};

// ---------------------------------------------------------------- mock server

#[derive(Default)]
struct Mock {
    children: Mutex<HashMap<String, Vec<serde_json::Value>>>,
    blobs: Mutex<HashMap<String, Vec<u8>>>,
    /// Every media fetch. The central assertion of most tests below is that this
    /// number does *not* move.
    media_hits: AtomicU64,
}

impl Mock {
    fn set_children(&self, parent: &str, files: Vec<serde_json::Value>) {
        self.children.lock().unwrap().insert(parent.into(), files);
    }

    fn set_blob(&self, id: &str, data: &[u8]) {
        self.blobs.lock().unwrap().insert(id.into(), data.to_vec());
    }

    fn hits(&self) -> u64 {
        self.media_hits.load(Ordering::Relaxed)
    }
}

fn folder(id: &str, name: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id, "name": name,
        "mimeType": "application/vnd.google-apps.folder"
    })
}

fn file(id: &str, name: &str, data: &[u8]) -> serde_json::Value {
    serde_json::json!({
        "id": id, "name": name, "mimeType": "video/mp4",
        "size": data.len().to_string(),
        "md5Checksum": verify::md5_bytes(data),
        "modifiedTime": "2026-01-01T00:00:00.000Z"
    })
}

async fn list_handler(
    State(st): State<Arc<Mock>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let query = q.get("q").cloned().unwrap_or_default();
    let parent = query.split('\'').nth(1).unwrap_or_default().to_string();
    let files = st
        .children
        .lock()
        .unwrap()
        .get(&parent)
        .cloned()
        .unwrap_or_default();
    axum::Json(serde_json::json!({ "files": files })).into_response()
}

async fn file_handler(
    State(st): State<Arc<Mock>>,
    AxPath(id): AxPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if q.get("alt").map(String::as_str) != Some("media") {
        let meta = st
            .children
            .lock()
            .unwrap()
            .values()
            .flatten()
            .find(|f| f["id"] == id.as_str())
            .cloned()
            .unwrap_or(serde_json::json!({ "id": id }));
        return axum::Json(meta).into_response();
    }
    st.media_hits.fetch_add(1, Ordering::Relaxed);
    match st.blobs.lock().unwrap().get(&id) {
        Some(d) => Response::new(Body::from(d.clone())),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn serve(state: Mock) -> (String, Arc<Mock>) {
    let state = Arc::new(state);
    let app = Router::new()
        .route("/files", get(list_handler))
        .route("/files/{id}", get(file_handler))
        .with_state(Arc::clone(&state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state)
}

// ------------------------------------------------------------------- fixtures

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

fn context(base: &str, conn: Arc<Mutex<Connection>>, job_id: i64, root: &Path) -> Arc<JobContext> {
    // Straight to the mock: a system proxy on this machine must not intercept it.
    spillway::net::set_current(spillway::net::ProxyConfig {
        mode: spillway::net::ProxyMode::None,
        ..Default::default()
    });
    Arc::new(JobContext {
        limiter: spillway::engine::rate::RateLimiter::unlimited(),
        client: DriveClient::new(Auth::ApiKey("k".into()))
            .unwrap()
            .with_base_url(base),
        conn,
        job_id,
        root: root.to_path_buf(),
        config: JobConfig::default(),
        moves: Arc::new(tokio::sync::Semaphore::new(1)),
    })
}

fn new_job(conn: &Arc<Mutex<Connection>>, root_id: &str, name: &str, dir: &Path) -> i64 {
    let c = conn.lock().unwrap();
    manifest::create_job(&c, &DriveId::new(root_id), None, name, dir).unwrap()
}

/// One complete sync: scan, decide, execute.
async fn sync_once(
    ctx: Arc<JobContext>,
    root_id: &str,
) -> (scheduler::SyncPlan, Vec<scheduler::FileFailure>) {
    let scan = list::scan(&ctx.client, &DriveId::new(root_id), None, |_| {})
        .await
        .unwrap();
    let plan = {
        let c = ctx.conn.lock().unwrap();
        scheduler::build_plan(&c, ctx.job_id, &scan, scheduler::DownloadOrder::Name).unwrap()
    };
    let (tx, mut rx) = mpsc::channel(64);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let permits = Arc::new(tokio::sync::Semaphore::new(4));
    let failures = scheduler::run_plan(Arc::clone(&ctx), &plan, JobHandle::new(), tx, permits)
        .await
        .unwrap();
    (plan, failures)
}

// ---------------------------------------------------------------------- tests

#[tokio::test]
async fn a_second_sync_transfers_nothing() {
    let a = pattern(2000);
    let b = pattern(3000);
    let st = Mock::default();
    st.set_children(
        "root",
        vec![folder("sub", "Clips"), file("f1", "a.mp4", &a)],
    );
    st.set_children("sub", vec![file("f2", "b.mp4", &b)]);
    st.set_blob("f1", &a);
    st.set_blob("f2", &b);
    let (base, state) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job = new_job(&conn, "root", "Test", dir.path());
    let ctx = context(&base, Arc::clone(&conn), job, dir.path());

    let (plan1, failures) = sync_once(Arc::clone(&ctx), "root").await;
    assert!(failures.is_empty(), "first sync failed: {failures:?}");
    assert_eq!(plan1.download_count, 2);

    // Structure preserved on disk, nothing zipped.
    assert_eq!(tokio::fs::read(dir.path().join("a.mp4")).await.unwrap(), a);
    assert_eq!(
        tokio::fs::read(dir.path().join("Clips").join("b.mp4"))
            .await
            .unwrap(),
        b
    );

    let before = state.hits();
    let (plan2, failures2) = sync_once(Arc::clone(&ctx), "root").await;

    assert!(failures2.is_empty());
    assert_eq!(plan2.skip_count, 2, "expected both files skipped");
    assert_eq!(plan2.download_count, 0);
    assert_eq!(plan2.download_bytes, 0);
    assert_eq!(
        state.hits(),
        before,
        "re-sync issued media requests it did not need"
    );
}

#[tokio::test]
async fn a_file_moved_on_drive_moves_locally_without_downloading() {
    let a = pattern(2000);
    let st = Mock::default();
    st.set_children(
        "root",
        vec![folder("sub", "Clips"), file("f1", "a.mp4", &a)],
    );
    st.set_children("sub", vec![]);
    st.set_blob("f1", &a);
    let (base, state) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job = new_job(&conn, "root", "Test", dir.path());
    let ctx = context(&base, Arc::clone(&conn), job, dir.path());

    sync_once(Arc::clone(&ctx), "root").await;
    assert!(dir.path().join("a.mp4").exists());
    let before = state.hits();

    // Same file id, now inside the subfolder instead of at the root.
    state.set_children("root", vec![folder("sub", "Clips")]);
    state.set_children("sub", vec![file("f1", "a.mp4", &a)]);

    let (plan, failures) = sync_once(Arc::clone(&ctx), "root").await;
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(plan.move_count, 1, "expected a move, got {plan:?}");
    assert_eq!(plan.download_count, 0);
    assert_eq!(state.hits(), before, "a move re-downloaded the file");

    assert!(
        dir.path().join("Clips").join("a.mp4").exists(),
        "file did not move"
    );
    assert!(!dir.path().join("a.mp4").exists(), "old copy left behind");
}

#[tokio::test]
async fn identical_content_in_a_second_job_is_linked_not_refetched() {
    let shared = pattern(5000);
    let st = Mock::default();
    st.set_children("rootA", vec![file("f1", "clip.mp4", &shared)]);
    // A different Drive id with byte-identical content: what dedup exists for.
    st.set_children("rootB", vec![file("f2", "copy.mp4", &shared)]);
    st.set_blob("f1", &shared);
    st.set_blob("f2", &shared);
    let (base, state) = serve(st).await;

    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job_a = new_job(&conn, "rootA", "A", dir_a.path());
    let job_b = new_job(&conn, "rootB", "B", dir_b.path());

    sync_once(
        context(&base, Arc::clone(&conn), job_a, dir_a.path()),
        "rootA",
    )
    .await;
    let before = state.hits();

    let (plan, failures) = sync_once(
        context(&base, Arc::clone(&conn), job_b, dir_b.path()),
        "rootB",
    )
    .await;

    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(plan.dedup_count, 1, "expected a dedup, got {plan:?}");
    assert_eq!(
        state.hits(),
        before,
        "duplicate content was downloaded a second time"
    );
    assert_eq!(
        tokio::fs::read(dir_b.path().join("copy.mp4"))
            .await
            .unwrap(),
        shared
    );

    // The bytes still had to be produced, so the plan has to admit they exist.
    // When it did not, a run made entirely of dedups reported "0 B of 0 B" and
    // an empty progress bar while it worked through hundreds of gigabytes.
    assert_eq!(
        plan.download_bytes, 0,
        "a dedup must not be counted as a download"
    );
    assert_eq!(
        plan.local_bytes,
        shared.len() as u64,
        "dedup bytes must be reported as local work, got {plan:?}"
    );

    // Nothing half-written may survive under the destination name.
    let leftovers: Vec<_> = std::fs::read_dir(dir_b.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("spillway-part"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "staging file left behind: {leftovers:?}"
    );
}

/// A file that arrives by any route other than a download still has to appear in
/// the Transfers list, and still has to end up recorded as complete.
///
/// The local paths used to write no row at all until they finished, so a
/// multi-gigabyte cross-volume copy was absent from the UI for its whole
/// duration — the symptom that started this.
#[tokio::test]
async fn a_deduped_file_is_recorded_in_the_manifest() {
    let shared = pattern(4000);
    let st = Mock::default();
    st.set_children("rootA", vec![file("f1", "clip.mp4", &shared)]);
    st.set_children("rootB", vec![file("f2", "clip.mp4", &shared)]);
    st.set_blob("f1", &shared);
    st.set_blob("f2", &shared);
    let (base, _state) = serve(st).await;

    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job_a = new_job(&conn, "rootA", "A", dir_a.path());
    let job_b = new_job(&conn, "rootB", "B", dir_b.path());

    sync_once(
        context(&base, Arc::clone(&conn), job_a, dir_a.path()),
        "rootA",
    )
    .await;
    let (plan, failures) = sync_once(
        context(&base, Arc::clone(&conn), job_b, dir_b.path()),
        "rootB",
    )
    .await;

    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(plan.dedup_count, 1, "{plan:?}");

    let row: Option<(String, i64)> = {
        let c = conn.lock().unwrap();
        c.query_row(
            "SELECT state, size FROM files WHERE job_id = ?1 AND rel_path = 'clip.mp4'",
            rusqlite::params![job_b],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()
    };
    let Some((state, size)) = row else {
        panic!("deduped file was never written to the manifest");
    };
    assert_eq!(state, "complete");
    assert_eq!(size, shared.len() as i64);
}

/// The copy fallback, exercised for real.
///
/// A hardlink refuses to overwrite an existing destination, which is also what
/// happens after a killed run leaves a half-written file behind — so this is
/// both the cross-volume path and the recovery path. It has to end with the
/// correct bytes in place and no staging file surviving.
#[tokio::test]
async fn a_dedup_over_an_existing_file_replaces_it_and_leaves_no_staging_file() {
    let shared = pattern(6000);
    let st = Mock::default();
    st.set_children("rootA", vec![file("f1", "clip.mp4", &shared)]);
    st.set_children("rootB", vec![file("f2", "clip.mp4", &shared)]);
    st.set_blob("f1", &shared);
    st.set_blob("f2", &shared);
    let (base, _state) = serve(st).await;

    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job_a = new_job(&conn, "rootA", "A", dir_a.path());
    let job_b = new_job(&conn, "rootB", "B", dir_b.path());

    sync_once(
        context(&base, Arc::clone(&conn), job_a, dir_a.path()),
        "rootA",
    )
    .await;

    // Stand-in for the truncated leftover of an interrupted copy: right name,
    // wrong bytes, and no manifest row to mark it suspect.
    let dest = dir_b.path().join("clip.mp4");
    tokio::fs::write(&dest, b"half a file").await.unwrap();

    let (plan, failures) = sync_once(
        context(&base, Arc::clone(&conn), job_b, dir_b.path()),
        "rootB",
    )
    .await;

    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(plan.dedup_count, 1, "{plan:?}");
    assert_eq!(
        tokio::fs::read(&dest).await.unwrap(),
        shared,
        "the stale file was not replaced with the real content"
    );

    let leftovers: Vec<_> = std::fs::read_dir(dir_b.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("spillway-part"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "staging file left behind: {leftovers:?}"
    );
}

#[tokio::test]
async fn changed_content_redownloads_and_keeps_the_previous_version() {
    let v1 = pattern(1500);
    let v2: Vec<u8> = v1.iter().map(|b| b ^ 0xFF).collect();
    let st = Mock::default();
    st.set_children("root", vec![file("f1", "doc.mp4", &v1)]);
    st.set_blob("f1", &v1);
    let (base, state) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job = new_job(&conn, "root", "Test", dir.path());
    let ctx = context(&base, Arc::clone(&conn), job, dir.path());

    sync_once(Arc::clone(&ctx), "root").await;
    assert_eq!(
        tokio::fs::read(dir.path().join("doc.mp4")).await.unwrap(),
        v1
    );

    // Same id, new bytes, therefore a new checksum.
    state.set_children("root", vec![file("f1", "doc.mp4", &v2)]);
    state.set_blob("f1", &v2);

    let (plan, failures) = sync_once(Arc::clone(&ctx), "root").await;
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(plan.redownload_count, 1);
    assert_eq!(
        tokio::fs::read(dir.path().join("doc.mp4")).await.unwrap(),
        v2
    );
    // Additive mode: the old version is preserved, never destroyed.
    assert_eq!(
        tokio::fs::read(dir.path().join("doc (superseded).mp4"))
            .await
            .unwrap(),
        v1,
        "the previous version was destroyed instead of superseded"
    );
}

#[tokio::test]
async fn a_file_removed_from_drive_is_reported_but_left_on_disk() {
    let a = pattern(1200);
    let st = Mock::default();
    st.set_children("root", vec![file("f1", "keep.mp4", &a)]);
    st.set_blob("f1", &a);
    let (base, state) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job = new_job(&conn, "root", "Test", dir.path());
    let ctx = context(&base, Arc::clone(&conn), job, dir.path());

    sync_once(Arc::clone(&ctx), "root").await;
    assert!(dir.path().join("keep.mp4").exists());

    // The share is revoked, or the owner deletes it.
    state.set_children("root", vec![]);

    let (plan, _) = sync_once(Arc::clone(&ctx), "root").await;
    assert_eq!(plan.gone, vec!["keep.mp4".to_string()]);
    assert!(
        dir.path().join("keep.mp4").exists(),
        "additive mode deleted a local file"
    );
}

// ------------------------------------------------------- folder selection

/// Deselected folders must cost nothing: no requests, no files, no bytes.
#[tokio::test]
async fn excluded_folders_are_never_downloaded() {
    let keep = pattern(2000);
    let skip = pattern(9000);
    let st = Mock::default();
    st.set_children(
        "root",
        vec![folder("keep", "Drone"), folder("skip", "Canon")],
    );
    st.set_children("keep", vec![file("f1", "a.mp4", &keep)]);
    st.set_children("skip", vec![file("f2", "b.mp4", &skip)]);
    st.set_blob("f1", &keep);
    st.set_blob("f2", &skip);
    let (base, state) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job = new_job(&conn, "root", "Test", dir.path());
    {
        let c = conn.lock().unwrap();
        manifest::set_exclusions(&c, job, &Exclusions::new(["Canon"])).unwrap();
    }
    let ctx = context(&base, Arc::clone(&conn), job, dir.path());

    let (plan, failures) = sync_once(Arc::clone(&ctx), "root").await;
    assert!(failures.is_empty(), "{failures:?}");

    assert_eq!(
        plan.download_count, 1,
        "only the kept folder should download"
    );
    assert_eq!(plan.excluded_count, 1);
    assert_eq!(plan.excluded_bytes, skip.len() as u64);
    assert_eq!(state.hits(), 1, "the excluded file was still fetched");

    assert!(dir.path().join("Drone").join("a.mp4").exists());
    assert!(
        !dir.path().join("Canon").join("b.mp4").exists(),
        "a deselected file landed on disk"
    );
}

/// Excluding one file must not take its siblings with it.
#[tokio::test]
async fn excluding_a_single_file_leaves_the_rest_of_the_folder_alone() {
    let a = pattern(1000);
    let junk = pattern(500);
    let st = Mock::default();
    st.set_children(
        "root",
        vec![file("f1", "real.mp4", &a), file("f2", "._real.mp4", &junk)],
    );
    st.set_blob("f1", &a);
    st.set_blob("f2", &junk);
    let (base, _) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job = new_job(&conn, "root", "Test", dir.path());
    {
        let c = conn.lock().unwrap();
        manifest::set_exclusions(&c, job, &Exclusions::new(["._real.mp4"])).unwrap();
    }
    let ctx = context(&base, Arc::clone(&conn), job, dir.path());

    let (plan, _) = sync_once(Arc::clone(&ctx), "root").await;
    assert_eq!(plan.download_count, 1);
    assert_eq!(plan.excluded_count, 1);
    assert!(dir.path().join("real.mp4").exists());
    assert!(!dir.path().join("._real.mp4").exists());
}

/// New files inside a kept folder arrive on the next sync. This is why the
/// selection is stored as exclusions rather than a fixed list of inclusions.
#[tokio::test]
async fn files_added_later_to_a_kept_folder_are_picked_up() {
    let first = pattern(1000);
    let second = pattern(1500);
    let st = Mock::default();
    st.set_children(
        "root",
        vec![folder("keep", "Drone"), folder("skip", "Canon")],
    );
    st.set_children("keep", vec![file("f1", "a.mp4", &first)]);
    st.set_children("skip", vec![]);
    st.set_blob("f1", &first);
    let (base, state) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job = new_job(&conn, "root", "Test", dir.path());
    {
        let c = conn.lock().unwrap();
        manifest::set_exclusions(&c, job, &Exclusions::new(["Canon"])).unwrap();
    }
    let ctx = context(&base, Arc::clone(&conn), job, dir.path());

    sync_once(Arc::clone(&ctx), "root").await;

    // A new clip is uploaded into the folder the user kept.
    state.set_children(
        "keep",
        vec![file("f1", "a.mp4", &first), file("f2", "b.mp4", &second)],
    );
    state.set_blob("f2", &second);

    let (plan, failures) = sync_once(Arc::clone(&ctx), "root").await;
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(plan.download_count, 1, "the new file was not picked up");
    assert_eq!(plan.skip_count, 1);
    assert!(dir.path().join("Drone").join("b.mp4").exists());
}

/// A download that errors must surface as a failure and stay in the queue.
///
/// The downloader stops a file's sibling segments by cancelling the file's own
/// token. The scheduler used to read that cancelled token as "the user cancelled
/// this by hand": it marked the file skipped and erased its progress record. A
/// burst of network errors therefore emptied the queue, "Resume" found nothing
/// to do, and "Try again" restarted every file from byte zero.
#[tokio::test]
async fn a_file_that_errors_is_a_failure_not_a_silent_skip() {
    let a = pattern(2000);
    let st = Mock::default();
    st.set_children("root", vec![file("f1", "a.mp4", &a)]);
    // No blob: the media request answers 404, a hard error with no retry.
    let (base, _state) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job = new_job(&conn, "root", "Test", dir.path());
    let ctx = context(&base, Arc::clone(&conn), job, dir.path());

    let (_plan, failures) = sync_once(Arc::clone(&ctx), "root").await;

    assert_eq!(
        failures.len(),
        1,
        "the error must be reported: {failures:?}"
    );
    let skipped = manifest::skipped_paths(&conn.lock().unwrap(), job).unwrap();
    assert!(
        skipped.is_empty(),
        "an errored file was recorded as cancelled by hand: {skipped:?}"
    );
}

#[tokio::test]
async fn with_a_temp_folder_files_land_in_the_destination_and_the_temp_folder_empties() {
    let a = pattern(3 * 1024 * 1024 + 5);
    let b = pattern(2000);
    let st = Mock::default();
    st.set_children(
        "root",
        vec![folder("sub", "Clips"), file("f1", "a.mp4", &a)],
    );
    st.set_children("sub", vec![file("f2", "b.mp4", &b)]);
    st.set_blob("f1", &a);
    st.set_blob("f2", &b);
    let (base, _state) = serve(st).await;

    // The destination sits under the target folder and the temp folder under
    // %TEMP%: on a machine where those are different drives this is the real
    // cross-drive copy, not just a rename.
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job = new_job(&conn, "root", "Test", dir.path());
    let mut ctx = context(&base, Arc::clone(&conn), job, dir.path());
    Arc::get_mut(&mut ctx).unwrap().config.temp_dir = Some(temp.path().to_path_buf());

    let (plan, failures) = sync_once(Arc::clone(&ctx), "root").await;
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(plan.download_count, 2);

    assert_eq!(tokio::fs::read(dir.path().join("a.mp4")).await.unwrap(), a);
    assert_eq!(
        tokio::fs::read(dir.path().join("Clips").join("b.mp4"))
            .await
            .unwrap(),
        b
    );
    // Nothing was staged inside the destination, and nothing is left in temp.
    assert!(!dir.path().join(".spillway").exists());
    let job_temp = temp.path().join(format!("spillway-job-{job}"));
    let leftovers = std::fs::read_dir(&job_temp).map(|d| d.count()).unwrap_or(0);
    assert_eq!(leftovers, 0, "part files left in the temp folder");
    assert!(!dir.path().join("a.mp4.spillway-part").exists());
}

/// Whether the target folder and %TEMP% are on different drives, so a temp
/// folder test really copies rather than renames. True on the dev machine.
fn temp_is_on_another_drive(dest: &Path, temp: &Path) -> bool {
    let drive = |p: &Path| {
        p.components()
            .next()
            .map(|c| c.as_os_str().to_ascii_lowercase())
    };
    drive(dest) != drive(temp)
}

fn temp_context(
    base: &str,
    conn: &Arc<Mutex<Connection>>,
    job: i64,
    dest: &Path,
    temp: &Path,
) -> Arc<JobContext> {
    let mut ctx = context(base, Arc::clone(conn), job, dest);
    Arc::get_mut(&mut ctx).unwrap().config.temp_dir = Some(temp.to_path_buf());
    ctx
}

/// Finished files used to hand back their download slot before waiting for a
/// move, so on a slow drive they piled up in the temp folder until it was full.
#[tokio::test]
async fn a_file_waiting_to_move_keeps_its_download_slot() {
    let (a, b, c) = (pattern(2000), pattern(3000), pattern(4000));
    let st = Mock::default();
    st.set_children(
        "root",
        vec![
            file("f1", "a.mp4", &a),
            file("f2", "b.mp4", &b),
            file("f3", "c.mp4", &c),
        ],
    );
    st.set_blob("f1", &a);
    st.set_blob("f2", &b);
    st.set_blob("f3", &c);
    let (base, state) = serve(st).await;

    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let temp = tempfile::tempdir().unwrap();
    if !temp_is_on_another_drive(dir.path(), temp.path()) {
        return;
    }
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job = new_job(&conn, "root", "Test", dir.path());
    let mut ctx = temp_context(&base, &conn, job, dir.path(), temp.path());
    // No move may ever start.
    Arc::get_mut(&mut ctx).unwrap().moves = Arc::new(tokio::sync::Semaphore::new(0));

    let scan = list::scan(&ctx.client, &DriveId::new("root"), None, |_| {})
        .await
        .unwrap();
    let plan = {
        let c = conn.lock().unwrap();
        scheduler::build_plan(&c, job, &scan, scheduler::DownloadOrder::Name).unwrap()
    };
    let (tx, mut rx) = mpsc::channel(64);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let handle = JobHandle::new();
    let run = tokio::spawn({
        let (ctx, handle) = (Arc::clone(&ctx), handle.clone());
        async move {
            let permits = Arc::new(tokio::sync::Semaphore::new(1));
            scheduler::run_plan(ctx, &plan, handle, tx, permits).await
        }
    });

    for _ in 0..100 {
        if !handle.moving_paths().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(handle.moving_paths(), vec!["a.mp4".to_string()]);
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(
        state.hits(),
        1,
        "a new download started while a file waited to move"
    );

    handle.pause();
    run.await.unwrap().unwrap();
    assert!(!dir.path().join("a.mp4").exists());
    let part = temp
        .path()
        .join(format!("spillway-job-{job}"))
        .join("f1.part");
    assert_eq!(
        std::fs::read(part).unwrap(),
        a,
        "the downloaded copy must survive the pause"
    );
}

/// A file that failed its checksum used to keep its "all done" journal, so
/// every later run verified the same bad bytes and failed again, forever.
#[tokio::test]
async fn a_checksum_failure_starts_the_file_clean_next_time() {
    let a = pattern(2000);
    let st = Mock::default();
    st.set_children("root", vec![file("f1", "a.mp4", &a)]);
    st.set_blob(
        "f1",
        &pattern(1999)
            .iter()
            .chain(&[7u8])
            .copied()
            .collect::<Vec<_>>(),
    );
    let (base, state) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job = new_job(&conn, "root", "Test", dir.path());
    let ctx = temp_context(&base, &conn, job, dir.path(), temp.path());

    let (_plan, failures) = sync_once(Arc::clone(&ctx), "root").await;
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(!temp
        .path()
        .join(format!("spillway-job-{job}"))
        .join("f1.part")
        .exists());

    // Fixed on Drive's side: the next run downloads it again and succeeds.
    state.set_blob("f1", &a);
    let (_plan, failures) = sync_once(Arc::clone(&ctx), "root").await;
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(std::fs::read(dir.path().join("a.mp4")).unwrap(), a);
}

/// A crash after the move but before the file was recorded used to mean
/// downloading the whole file again although it was already in place.
#[tokio::test]
async fn a_file_already_moved_before_a_crash_is_not_downloaded_again() {
    let a = pattern(2000);
    let st = Mock::default();
    st.set_children("root", vec![file("f1", "a.mp4", &a)]);
    st.set_blob("f1", &a);
    let (base, state) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let conn = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
    let job = new_job(&conn, "root", "Test", dir.path());
    let ctx = temp_context(&base, &conn, job, dir.path(), temp.path());

    // What the crash left: the file in place, a journal saying "all done", and
    // a recorded temp copy that was already deleted.
    std::fs::write(dir.path().join("a.mp4"), &a).unwrap();
    {
        let c = conn.lock().unwrap();
        let id = manifest::upsert_file(
            &c,
            job,
            &DriveId::new("f1"),
            "a.mp4",
            a.len() as u64,
            Some(&verify::md5_bytes(&a)),
            Some("2026-01-01T00:00:00.000Z"),
            manifest::FileState::Downloading,
        )
        .unwrap();
        let seg = spillway::engine::segments::Segment {
            idx: 0,
            start: 0,
            end: a.len() as u64 - 1,
            done: a.len() as u64,
        };
        manifest::save_segments(&c, id, &[seg]).unwrap();
        let gone = temp
            .path()
            .join(format!("spillway-job-{job}"))
            .join("f1.part");
        manifest::set_part_path(&c, id, Some(&gone.display().to_string())).unwrap();
    }

    let (_plan, failures) = sync_once(Arc::clone(&ctx), "root").await;
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(
        state.hits(),
        0,
        "re-downloaded a file that was already in place"
    );
    assert_eq!(std::fs::read(dir.path().join("a.mp4")).unwrap(), a);
}

#[test]
fn the_temp_sweep_keeps_resumable_parts_and_clears_the_rest() {
    let temp = tempfile::tempdir().unwrap();
    let conn = Mutex::new(db::open_in_memory().unwrap());
    let job = {
        let c = conn.lock().unwrap();
        let job = manifest::create_job(&c, &DriveId::new("root"), None, "T", Path::new(r"D:\Out"))
            .unwrap();
        manifest::upsert_file(
            &c,
            job,
            &DriveId::new("keep"),
            "k.mp4",
            10,
            None,
            None,
            manifest::FileState::Pending,
        )
        .unwrap();
        job
    };
    let library = manifest::library_id(&conn.lock().unwrap()).unwrap();
    let mine = temp.path().join(format!("spillway-job-{job}"));
    let gone = temp.path().join("spillway-job-999");
    // Another Spillway library sharing the temp folder, with a colliding id.
    let foreign = temp.path().join("spillway-job-998");
    for (dir, owner) in [
        (&mine, library.as_str()),
        (&gone, library.as_str()),
        (&foreign, "someone-else"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(".spillway-owner"), owner).unwrap();
    }
    std::fs::write(mine.join("keep.part"), b"x").unwrap();
    std::fs::write(mine.join("stray.part"), b"x").unwrap();
    std::fs::write(gone.join("old.part"), b"x").unwrap();
    std::fs::write(foreign.join("theirs.part"), b"x").unwrap();
    std::fs::write(temp.path().join("not-ours.txt"), b"x").unwrap();

    scheduler::sweep_temp(&conn, temp.path(), None);

    assert!(mine.join("keep.part").exists());
    assert!(!mine.join("stray.part").exists());
    assert!(!gone.exists(), "a deleted job's folder must go");
    assert!(
        foreign.join("theirs.part").exists(),
        "never touch another library's folder"
    );
    assert!(
        temp.path().join("not-ours.txt").exists(),
        "never touch other files"
    );
}
