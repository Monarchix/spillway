//! Uploads against a local mock of Drive's resumable protocol.
//!
//! The mock is strict where Drive is strict — chunks must start exactly where
//! the server's count ends — so an off-by-one in resume shows up here as a
//! rejected chunk or a corrupt file rather than in someone's Drive.

#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::{Path as AxPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::Router;

use spillway::drive::client::{Auth, DriveClient};
use spillway::drive::model::DriveId;
use spillway::engine::scheduler::JobHandle;
use spillway::store::{db, uploads};
use spillway::upload::protocol::CHUNK_ALIGN;
use spillway::upload::runner::{self, UploadContext};

// ---------------------------------------------------------------- mock server

struct Session {
    name: String,
    parent: String,
    total: u64,
    data: Vec<u8>,
    /// Set once the file exists. A finished session keeps answering with the
    /// same file rather than creating another, as Drive's does.
    done_id: Option<String>,
}

#[derive(Default)]
struct Mock {
    base: Mutex<String>,
    /// parent id -> child entries (JSON, as files.list returns them).
    children: Mutex<HashMap<String, Vec<serde_json::Value>>>,
    /// file id -> stored bytes.
    blobs: Mutex<HashMap<String, Vec<u8>>>,
    sessions: Mutex<HashMap<String, Session>>,
    next_id: AtomicU64,
    /// Every byte the server accepted, across all sessions. A resume that
    /// resends confirmed bytes shows up as this exceeding the file sizes.
    bytes_received: AtomicU64,
    /// Answer this many chunk PUTs with 503 before behaving.
    fail_chunks: AtomicU64,
    /// Keep only half of the next chunk while claiming a failure — models a
    /// connection that dropped mid-chunk after part of it had landed.
    keep_half_then_fail: AtomicU64,
    /// Chunks accepted.
    chunks: AtomicU64,
    /// Finish the file on the last chunk but answer 503 — the response was lost
    /// after Drive had already done the work.
    lose_final_response: std::sync::atomic::AtomicBool,
    /// When non-zero, the chunk after this many is held open forever and
    /// `holding` fires. Lets a test pause at an exact point instead of racing a
    /// localhost server that finishes a whole file in a millisecond.
    hold_after: AtomicU64,
    holding: tokio::sync::Notify,
}

impl Mock {
    fn new_id(&self, prefix: &str) -> String {
        format!("{prefix}{}", self.next_id.fetch_add(1, Ordering::Relaxed))
    }
}

async fn list(State(m): State<Arc<Mock>>, Query(q): Query<HashMap<String, String>>) -> Response {
    let query = q.get("q").cloned().unwrap_or_default();
    let parent = query.split('\'').nth(1).unwrap_or_default().to_string();
    let files = m
        .children
        .lock()
        .unwrap()
        .get(&parent)
        .cloned()
        .unwrap_or_default();
    axum::Json(serde_json::json!({ "files": files })).into_response()
}

async fn create_folder(State(m): State<Arc<Mock>>, body: Bytes) -> Response {
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let id = m.new_id("folder");
    let parent = v["parents"][0].as_str().unwrap().to_string();
    m.children
        .lock()
        .unwrap()
        .entry(parent)
        .or_default()
        .push(serde_json::json!({
            "id": id, "name": v["name"], "mimeType": "application/vnd.google-apps.folder"
        }));
    axum::Json(serde_json::json!({ "id": id })).into_response()
}

async fn start(State(m): State<Arc<Mock>>, headers: HeaderMap, body: Bytes) -> Response {
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let total: u64 = headers["x-upload-content-length"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let sid = m.new_id("session");
    m.sessions.lock().unwrap().insert(
        sid.clone(),
        Session {
            name: v["name"].as_str().unwrap().to_string(),
            parent: v["parents"][0].as_str().unwrap().to_string(),
            total,
            data: Vec::new(),
            done_id: None,
        },
    );
    let location = format!("{}/upload/session/{sid}", m.base.lock().unwrap());
    (StatusCode::OK, [("location", location)]).into_response()
}

fn incomplete(held: u64) -> Response {
    if held == 0 {
        return StatusCode::PERMANENT_REDIRECT.into_response();
    }
    (
        StatusCode::PERMANENT_REDIRECT,
        [("range", format!("bytes=0-{}", held - 1))],
    )
        .into_response()
}

async fn chunk(
    State(m): State<Arc<Mock>>,
    AxPath(sid): AxPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let range = headers["content-range"].to_str().unwrap().to_string();
    let hold = m.hold_after.load(Ordering::Relaxed);
    if hold > 0 && !range.contains('*') && m.chunks.load(Ordering::Relaxed) >= hold {
        m.holding.notify_one();
        // Never answer. The client's cancel drops the connection; nothing from
        // this chunk is kept, exactly as when a real connection is cut.
        std::future::pending::<()>().await;
    }
    let spec = range.strip_prefix("bytes ").unwrap();
    let (span, _total) = spec.split_once('/').unwrap();

    let mut sessions = m.sessions.lock().unwrap();
    let Some(s) = sessions.get_mut(&sid) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    if span != "*" {
        // Strict like the real thing: a chunk must start exactly where the
        // server's count ends.
        let start: u64 = span.split_once('-').unwrap().0.parse().unwrap();
        assert_eq!(
            start,
            s.data.len() as u64,
            "client resumed at the wrong offset"
        );

        if m.fail_chunks.load(Ordering::Relaxed) > 0 {
            m.fail_chunks.fetch_sub(1, Ordering::Relaxed);
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        if m.keep_half_then_fail.load(Ordering::Relaxed) > 0 {
            m.keep_half_then_fail.fetch_sub(1, Ordering::Relaxed);
            let half = &body[..body.len() / 2];
            s.data.extend_from_slice(half);
            m.bytes_received
                .fetch_add(half.len() as u64, Ordering::Relaxed);
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        s.data.extend_from_slice(&body);
        m.bytes_received
            .fetch_add(body.len() as u64, Ordering::Relaxed);
        m.chunks.fetch_add(1, Ordering::Relaxed);
    }

    if s.data.len() as u64 == s.total {
        if let Some(id) = &s.done_id {
            return axum::Json(serde_json::json!({ "id": id, "size": s.total.to_string() }))
                .into_response();
        }
        let id = m.new_id("file");
        s.done_id = Some(id.clone());
        let entry = serde_json::json!({
            "id": id, "name": s.name, "mimeType": "video/mp4", "size": s.total.to_string()
        });
        m.children
            .lock()
            .unwrap()
            .entry(s.parent.clone())
            .or_default()
            .push(entry);
        m.blobs.lock().unwrap().insert(id.clone(), s.data.clone());
        if span != "*" && m.lose_final_response.swap(false, Ordering::Relaxed) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        return axum::Json(serde_json::json!({ "id": id, "size": s.total.to_string() }))
            .into_response();
    }
    incomplete(s.data.len() as u64)
}

async fn serve() -> (String, Arc<Mock>) {
    let mock = Arc::new(Mock::default());
    let app = Router::new()
        .route("/files", get(list).post(create_folder))
        .route("/upload/files", post(start))
        .route("/upload/session/{sid}", put(chunk))
        .with_state(Arc::clone(&mock));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    *mock.base.lock().unwrap() = base.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (base, mock)
}

// ------------------------------------------------------------------- fixtures

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| ((i % 251) as u8).wrapping_add(seed))
        .collect()
}

fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, bytes).unwrap();
}

struct Rig {
    ctx: Arc<UploadContext>,
    mock: Arc<Mock>,
    _dir: tempfile::TempDir,
}

async fn rig(files: &[(&str, Vec<u8>)]) -> Rig {
    let (base, mock) = serve().await;
    let dir = tempfile::tempdir().unwrap();
    for (rel, bytes) in files {
        write(dir.path(), rel, bytes);
    }
    let conn = db::open_in_memory().unwrap();
    let upload_id = uploads::create(&conn, "t", dir.path(), "dest", "Dest", None).unwrap();
    // Straight to the mock: a system proxy on this machine must not intercept it.
    spillway::net::set_current(spillway::net::ProxyConfig {
        mode: spillway::net::ProxyMode::None,
        ..Default::default()
    });
    let client = DriveClient::new(Auth::Bearer("tok".into()))
        .unwrap()
        .with_base_url(base);
    let ctx = Arc::new(UploadContext {
        client,
        conn: Arc::new(Mutex::new(conn)),
        upload_id,
        local_root: dir.path().to_path_buf(),
        only_files: None,
        dest: DriveId::new("dest"),
        // Four chunks for a 1 MiB file: enough to pause between.
        chunk: CHUNK_ALIGN,
        file_concurrency: 2,
    });
    Rig {
        ctx,
        mock,
        _dir: dir,
    }
}

/// Run until `chunks` chunks have been accepted, then pause mid-file.
async fn run_then_pause_after(r: &Rig, chunks: u64) {
    r.mock.hold_after.store(chunks, Ordering::Relaxed);
    let handle = JobHandle::new();
    let cancel = handle.cancel.clone();
    let mock = Arc::clone(&r.mock);
    let pauser = tokio::spawn(async move {
        mock.holding.notified().await;
        cancel.cancel();
    });
    run(&r.ctx, handle).await;
    pauser.await.unwrap();
    r.mock.hold_after.store(0, Ordering::Relaxed);
    assert_eq!(r.mock.chunks.load(Ordering::Relaxed), chunks);
}

async fn run(ctx: &Arc<UploadContext>, handle: JobHandle) -> Vec<runner::UploadFailure> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    runner::run(Arc::clone(ctx), handle, tx).await.unwrap()
}

/// The stored bytes of the file named `name` directly under `parent`.
fn stored(mock: &Mock, parent: &str, name: &str) -> Option<Vec<u8>> {
    let children = mock.children.lock().unwrap();
    let id = children.get(parent)?.iter().find(|e| e["name"] == name)?["id"]
        .as_str()?
        .to_string();
    mock.blobs.lock().unwrap().get(&id).cloned()
}

fn folder_id(mock: &Mock, parent: &str, name: &str) -> Option<String> {
    let children = mock.children.lock().unwrap();
    children
        .get(parent)?
        .iter()
        .find(|e| e["name"] == name && e["mimeType"] == "application/vnd.google-apps.folder")?["id"]
        .as_str()
        .map(str::to_string)
}

// ---------------------------------------------------------------------- tests

#[tokio::test]
async fn uploads_a_nested_folder_and_recreates_its_structure() {
    let top = pattern(1024 * 1024, 1);
    let deep = pattern(300 * 1024, 2);
    let empty: Vec<u8> = Vec::new();
    let r = rig(&[
        ("top.mp4", top.clone()),
        ("A/B/deep.mp4", deep.clone()),
        ("A/empty.txt", empty),
    ])
    .await;

    let failures = run(&r.ctx, JobHandle::new()).await;
    assert!(failures.is_empty(), "{failures:?}");

    assert_eq!(stored(&r.mock, "dest", "top.mp4").unwrap(), top);
    let a = folder_id(&r.mock, "dest", "A").unwrap();
    let b = folder_id(&r.mock, &a, "B").unwrap();
    assert_eq!(stored(&r.mock, &b, "deep.mp4").unwrap(), deep);
    // A zero-byte file is a legal, if unusual, resumable upload.
    assert_eq!(stored(&r.mock, &a, "empty.txt").unwrap(), Vec::<u8>::new());
}

#[tokio::test]
async fn a_second_run_sends_nothing() {
    let r = rig(&[
        ("a.mp4", pattern(600 * 1024, 3)),
        ("S/b.mp4", pattern(10, 4)),
    ])
    .await;
    run(&r.ctx, JobHandle::new()).await;
    let after_first = r.mock.bytes_received.load(Ordering::Relaxed);

    run(&r.ctx, JobHandle::new()).await;
    assert_eq!(
        r.mock.bytes_received.load(Ordering::Relaxed),
        after_first,
        "files already in the destination were sent again"
    );
    // And the folder was not duplicated.
    let folders = r.mock.children.lock().unwrap()["dest"]
        .iter()
        .filter(|e| e["name"] == "S")
        .count();
    assert_eq!(folders, 1);
}

#[tokio::test]
async fn pausing_mid_file_resumes_without_resending_confirmed_bytes() {
    let data = pattern(1024 * 1024, 5);
    let r = rig(&[("big.mp4", data.clone())]).await;
    run_then_pause_after(&r, 2).await;
    assert!(
        stored(&r.mock, "dest", "big.mp4").is_none(),
        "should have paused before finishing"
    );

    // The session survived the pause, so the resume continues it.
    run(&r.ctx, JobHandle::new()).await;
    assert_eq!(stored(&r.mock, "dest", "big.mp4").unwrap(), data);
    assert_eq!(
        r.mock.bytes_received.load(Ordering::Relaxed),
        data.len() as u64,
        "the resume resent bytes the server already held"
    );
}

#[tokio::test]
async fn a_dropped_chunk_resumes_from_what_the_server_actually_kept() {
    let data = pattern(1024 * 1024, 6);
    let r = rig(&[("big.mp4", data.clone())]).await;
    // Half of one chunk lands, then the request fails. The client must ask the
    // server where it got to rather than resend the whole chunk — the mock
    // asserts on the offset, so a wrong guess fails loudly.
    r.mock.keep_half_then_fail.store(1, Ordering::Relaxed);
    r.mock.fail_chunks.store(1, Ordering::Relaxed);

    let failures = run(&r.ctx, JobHandle::new()).await;
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(stored(&r.mock, "dest", "big.mp4").unwrap(), data);
}

#[tokio::test]
async fn an_expired_session_restarts_the_file_and_still_finishes() {
    let data = pattern(1024 * 1024, 7);
    let r = rig(&[("big.mp4", data.clone())]).await;

    // Get partway, pause, then let the session lapse.
    run_then_pause_after(&r, 1).await;

    r.mock.sessions.lock().unwrap().clear();
    let failures = run(&r.ctx, JobHandle::new()).await;
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(stored(&r.mock, "dest", "big.mp4").unwrap(), data);
}

#[tokio::test]
async fn stop_discards_the_session_so_the_file_starts_over() {
    let data = pattern(1024 * 1024, 8);
    let r = rig(&[("big.mp4", data.clone())]).await;
    run_then_pause_after(&r, 2).await;

    {
        let conn = r.ctx.conn.lock().unwrap();
        uploads::discard_sessions(&conn, r.ctx.upload_id).unwrap();
    }
    run(&r.ctx, JobHandle::new()).await;

    assert_eq!(stored(&r.mock, "dest", "big.mp4").unwrap(), data);
    // Two chunks from the stopped run, then the whole file again from zero.
    assert_eq!(
        r.mock.bytes_received.load(Ordering::Relaxed),
        2 * CHUNK_ALIGN + data.len() as u64
    );
}

#[tokio::test]
async fn a_lost_final_response_is_recognised_as_finished_not_resent() {
    // Drive completed the file, but the answer to the last chunk never arrived.
    // Asking the session must be taken at its word: the file is done. Ignoring
    // that answer either fails a file that is safely in Drive, or opens a new
    // session and uploads a second copy.
    let data = pattern(1024 * 1024, 9);
    let r = rig(&[("big.mp4", data.clone())]).await;
    r.mock.lose_final_response.store(true, Ordering::Relaxed);

    let failures = run(&r.ctx, JobHandle::new()).await;
    assert!(failures.is_empty(), "{failures:?}");
    let copies = r.mock.children.lock().unwrap()["dest"]
        .iter()
        .filter(|e| e["name"] == "big.mp4")
        .count();
    assert_eq!(copies, 1, "the file was uploaded twice");
    assert_eq!(
        r.mock.bytes_received.load(Ordering::Relaxed),
        data.len() as u64
    );
}
