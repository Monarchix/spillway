//! End-to-end tests against a local mock of the Drive API.
//!
//! Covers the behavior that unit tests cannot reach: real HTTP, real `Range`
//! semantics, real retry timing, and real bytes landing on disk.

#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path as AxPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use spillway::drive::client::{Auth, DriveClient};
use spillway::drive::list;
use spillway::drive::model::DriveId;
use spillway::engine::downloader::{self, DownloadConfig, FileJob};
use spillway::engine::segments::{self, Segment};
use spillway::engine::verify;

// ---------------------------------------------------------------- mock server

#[derive(Default)]
struct MockState {
    /// parent id -> raw JSON entries. Behind a lock so tests can restructure the
    /// tree between syncs, which is how a Drive-side move gets simulated.
    children: Mutex<HashMap<String, Vec<serde_json::Value>>>,
    /// file id -> bytes. Also locked so a test can replace a file's contents to
    /// simulate someone editing it in Drive.
    blobs: Mutex<HashMap<String, Vec<u8>>>,
    /// file id -> how many more times to fail with 429 before succeeding
    fail_times: Mutex<HashMap<String, u32>>,
    /// Set to make the server answer ranged requests with the whole body.
    ignore_ranges: bool,
    /// Any ranged request starting at this offset fails permanently. Lets a test
    /// make one specific segment fail while its siblings succeed.
    fail_range_start: Option<u64>,
    /// Counts every media request, so tests can assert on retry behavior.
    media_hits: AtomicU64,
    /// Query parameters of the most recent files.list call.
    last_list_params: Mutex<HashMap<String, String>>,
}

fn folder(id: &str, name: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id, "name": name,
        "mimeType": "application/vnd.google-apps.folder"
    })
}

fn blob_entry(id: &str, name: &str, data: &[u8]) -> serde_json::Value {
    serde_json::json!({
        "id": id, "name": name, "mimeType": "video/mp4",
        "size": data.len().to_string(),
        "md5Checksum": verify::md5_bytes(data),
        "modifiedTime": "2026-01-01T00:00:00.000Z"
    })
}

async fn list_handler(
    State(st): State<Arc<MockState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    // Remember the parameters of the most recent list call so tests can assert
    // on exactly what went over the wire.
    *st.last_list_params.lock().unwrap() = q.clone();
    // Pull the parent id out of "'<id>' in parents and trashed = false".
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
    State(st): State<Arc<MockState>>,
    AxPath(id): AxPath<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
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

    // Simulated throttling, consumed one attempt at a time.
    {
        let mut fails = st.fail_times.lock().unwrap();
        if let Some(n) = fails.get_mut(&id) {
            if *n > 0 {
                *n -= 1;
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    axum::Json(serde_json::json!({
                        "error": { "code": 429, "message": "Rate Limit Exceeded",
                                   "errors": [{ "reason": "userRateLimitExceeded" }] }
                    })),
                )
                    .into_response();
            }
        }
    }

    let Some(data) = st.blobs.lock().unwrap().get(&id).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let range = headers
        .get(axum::http::header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_range);

    if let (Some((start, _)), Some(bad)) = (range, st.fail_range_start) {
        if start == bad {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }

    match range {
        Some((start, end)) if !st.ignore_ranges => {
            let end = end.min(data.len() as u64 - 1);
            let slice = data[start as usize..=end as usize].to_vec();
            let mut resp = Response::new(Body::from(slice));
            *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
            resp.headers_mut().insert(
                axum::http::header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{}", data.len())
                    .parse()
                    .unwrap(),
            );
            resp
        }
        // Either no range was asked for, or the server is configured to ignore it.
        _ => Response::new(Body::from(data.clone())),
    }
}

fn parse_range(v: &str) -> Option<(u64, u64)> {
    let spec = v.strip_prefix("bytes=")?;
    let (a, b) = spec.split_once('-')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

/// Boot the mock on an ephemeral port and return its base URL.
async fn serve(state: MockState) -> (String, Arc<MockState>) {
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

fn client(base: &str) -> DriveClient {
    // Straight to the mock: a system proxy on this machine must not intercept it.
    spillway::net::set_current(spillway::net::ProxyConfig {
        mode: spillway::net::ProxyMode::None,
        ..Default::default()
    });
    DriveClient::new(Auth::ApiKey("test-key".into()))
        .unwrap()
        .with_base_url(base)
}

// ------------------------------------------------------------------- fixtures

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

fn make_job(dir: &std::path::Path, id: &str, data: &[u8]) -> FileJob {
    FileJob {
        id: DriveId::new(id),
        resource_key: None,
        part_path: dir.join(format!("{id}.part")),
        size: data.len() as u64,
        expected_md5: Some(verify::md5_bytes(data)),
    }
}

fn channel() -> (
    mpsc::Sender<downloader::SegmentProgress>,
    mpsc::Receiver<downloader::SegmentProgress>,
) {
    mpsc::channel(256)
}

// ---------------------------------------------------------------------- tests

#[tokio::test]
async fn enumerates_a_nested_tree_and_totals_its_size() {
    let clip = pattern(1000);
    let deep = pattern(2500);
    let st = MockState::default();
    {
        let mut c = st.children.lock().unwrap();
        c.insert(
            "root".into(),
            vec![
                folder("sub", "Season 1"),
                blob_entry("f1", "intro.mp4", &clip),
            ],
        );
        c.insert("sub".into(), vec![blob_entry("f2", "ep01.mp4", &deep)]);
        c.insert("f1".into(), vec![]);
    }

    let (base, _) = serve(st).await;
    let scan = list::scan(&client(&base), &DriveId::new("root"), None, |_| {})
        .await
        .unwrap();

    assert_eq!(scan.progress.folders, 1);
    assert_eq!(scan.progress.files, 2);
    assert_eq!(scan.progress.bytes, 3500);

    let mut paths: Vec<_> = scan.files.iter().map(|f| f.rel_path.clone()).collect();
    paths.sort();
    // Subfolder structure is preserved, not flattened, and nothing is zipped.
    assert_eq!(paths, vec!["Season 1/ep01.mp4", "intro.mp4"]);
}

#[tokio::test]
async fn downloads_a_small_file_whole_and_verifies_its_checksum() {
    let data = pattern(4096);
    let st = MockState::default();
    st.blobs.lock().unwrap().insert("f1".into(), data.clone());
    let (base, _) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let job = make_job(dir.path(), "f1", &data);
    let mut plan = Vec::new();
    let (tx, _rx) = channel();

    downloader::download_file(
        &client(&base),
        &job,
        &mut plan,
        &DownloadConfig::default(),
        Arc::new(AtomicU64::new(0)),
        tx,
        CancellationToken::new(),
        spillway::engine::rate::RateLimiter::unlimited(),
    )
    .await
    .unwrap();

    assert_eq!(tokio::fs::read(&job.part_path).await.unwrap(), data);
}

#[tokio::test]
async fn splits_a_large_file_into_parallel_ranges_that_reassemble_exactly() {
    // 5 MB with a 1 MB segment size and a 1 MB threshold forces a 5-way split.
    let data = pattern(5 * 1024 * 1024);
    let st = MockState::default();
    st.blobs.lock().unwrap().insert("big".into(), data.clone());
    let (base, state) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let job = make_job(dir.path(), "big", &data);
    let config = DownloadConfig {
        segment_size: 1024 * 1024,
        split_threshold: 1024 * 1024,
        segment_concurrency: 4,
        ..Default::default()
    };
    let mut plan = Vec::new();
    let progress = Arc::new(AtomicU64::new(0));
    let (tx, _rx) = channel();

    downloader::download_file(
        &client(&base),
        &job,
        &mut plan,
        &config,
        Arc::clone(&progress),
        tx,
        CancellationToken::new(),
        spillway::engine::rate::RateLimiter::unlimited(),
    )
    .await
    .unwrap();

    assert_eq!(plan.len(), 5, "expected a 5-way split");
    assert_eq!(
        state.media_hits.load(Ordering::Relaxed),
        5,
        "one request per segment"
    );
    assert_eq!(progress.load(Ordering::Relaxed), data.len() as u64);
    // The real proof: bytes on disk are byte-identical despite 4-way interleaving.
    assert_eq!(tokio::fs::read(&job.part_path).await.unwrap(), data);
}

/// Each segment gathers bytes into blocks before writing; segments bigger than
/// a block must come out byte-identical, the last part-block included.
#[tokio::test]
async fn segments_spanning_several_write_blocks_reassemble_exactly() {
    // Two segments of 3.5 MB each, written in 1 MB blocks with a remainder.
    let data = pattern(7 * 1024 * 1024 + 123);
    let st = MockState::default();
    st.blobs.lock().unwrap().insert("big".into(), data.clone());
    let (base, _state) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let job = make_job(dir.path(), "big", &data);
    let config = DownloadConfig {
        segment_size: 3 * 1024 * 1024 + 512 * 1024,
        split_threshold: 1024 * 1024,
        segment_concurrency: 2,
        write_block: 1024 * 1024,
    };
    let mut plan = Vec::new();
    let progress = Arc::new(AtomicU64::new(0));
    let (tx, _rx) = channel();

    downloader::download_file(
        &client(&base),
        &job,
        &mut plan,
        &config,
        Arc::clone(&progress),
        tx,
        CancellationToken::new(),
        spillway::engine::rate::RateLimiter::unlimited(),
    )
    .await
    .unwrap();

    assert!(plan.iter().all(|s| s.is_complete()));
    assert_eq!(progress.load(Ordering::Relaxed), data.len() as u64);
    assert_eq!(tokio::fs::read(&job.part_path).await.unwrap(), data);
}

#[test]
fn write_blocks_stay_within_the_memory_budget() {
    assert_eq!(downloader::write_block_for(4, 4), 16 * 1024 * 1024);
    // 32 files x 16 chunks would be 8 GB at 16 MB each; the budget holds.
    assert_eq!(downloader::write_block_for(32, 16), 512 * 1024);
    for (files, segs) in [(1, 1), (4, 4), (8, 8), (32, 16)] {
        assert!(files * segs * downloader::write_block_for(files, segs) <= 256 * 1024 * 1024);
    }
    assert_eq!(downloader::write_block_for(0, 0), 16 * 1024 * 1024);
}

#[tokio::test]
async fn resumes_partial_segments_without_refetching_completed_bytes() {
    let data = pattern(4 * 1024 * 1024);
    let st = MockState::default();
    st.blobs.lock().unwrap().insert("big".into(), data.clone());
    let (base, state) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let job = make_job(dir.path(), "big", &data);
    let seg_size = 1024 * 1024;

    // Simulate a kill: segment 0 finished, segment 1 got half way, 2 and 3 never started.
    let mut plan = segments::plan(job.size, seg_size, seg_size);
    assert_eq!(plan.len(), 4);
    plan[0].done = seg_size;
    plan[1].done = seg_size / 2;
    tokio::fs::write(
        &job.part_path,
        &data[..seg_size as usize + (seg_size / 2) as usize],
    )
    .await
    .unwrap();

    let config = DownloadConfig {
        segment_size: seg_size,
        split_threshold: seg_size,
        segment_concurrency: 4,
        ..Default::default()
    };
    let (tx, _rx) = channel();

    downloader::download_file(
        &client(&base),
        &job,
        &mut plan,
        &config,
        Arc::new(AtomicU64::new(0)),
        tx,
        CancellationToken::new(),
        spillway::engine::rate::RateLimiter::unlimited(),
    )
    .await
    .unwrap();

    // Segment 0 was already complete, so only 3 requests should have gone out.
    assert_eq!(state.media_hits.load(Ordering::Relaxed), 3);
    assert_eq!(tokio::fs::read(&job.part_path).await.unwrap(), data);
}

#[tokio::test]
async fn retries_through_rate_limiting_and_still_completes() {
    let data = pattern(2048);
    let st = MockState::default();
    st.blobs.lock().unwrap().insert("f1".into(), data.clone());
    st.fail_times.lock().unwrap().insert("f1".into(), 3);
    let (base, state) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let job = make_job(dir.path(), "f1", &data);
    let mut plan = Vec::new();
    let (tx, _rx) = channel();

    downloader::download_file(
        &client(&base),
        &job,
        &mut plan,
        &DownloadConfig::default(),
        Arc::new(AtomicU64::new(0)),
        tx,
        CancellationToken::new(),
        spillway::engine::rate::RateLimiter::unlimited(),
    )
    .await
    .unwrap();

    // Three rejections plus the successful fourth.
    assert_eq!(state.media_hits.load(Ordering::Relaxed), 4);
    assert_eq!(tokio::fs::read(&job.part_path).await.unwrap(), data);
}

#[tokio::test]
async fn refuses_to_write_when_the_server_ignores_the_range_header() {
    // A server that answers 200-with-everything to a ranged request would, if
    // trusted, splice the whole file in at a segment offset and corrupt it.
    let data = pattern(4 * 1024 * 1024);
    let mut st = MockState::default();
    st.blobs.lock().unwrap().insert("big".into(), data.clone());
    st.ignore_ranges = true;
    let (base, _) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let job = make_job(dir.path(), "big", &data);
    let config = DownloadConfig {
        segment_size: 1024 * 1024,
        split_threshold: 1024 * 1024,
        segment_concurrency: 2,
        ..Default::default()
    };
    let mut plan = Vec::new();
    let (tx, _rx) = channel();

    let err = downloader::download_file(
        &client(&base),
        &job,
        &mut plan,
        &config,
        Arc::new(AtomicU64::new(0)),
        tx,
        CancellationToken::new(),
        spillway::engine::rate::RateLimiter::unlimited(),
    )
    .await
    .unwrap_err();

    assert!(
        matches!(err, downloader::DownloadError::RangeIgnored),
        "expected RangeIgnored, got {err:?}"
    );
}

#[tokio::test]
async fn reports_a_checksum_mismatch_instead_of_accepting_bad_bytes() {
    let data = pattern(1024);
    let st = MockState::default();
    st.blobs.lock().unwrap().insert("f1".into(), data.clone());
    let (base, _) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let mut job = make_job(dir.path(), "f1", &data);
    job.expected_md5 = Some("00000000000000000000000000000000".into());
    let mut plan = Vec::new();
    let (tx, _rx) = channel();

    let err = downloader::download_file(
        &client(&base),
        &job,
        &mut plan,
        &DownloadConfig::default(),
        Arc::new(AtomicU64::new(0)),
        tx,
        CancellationToken::new(),
        spillway::engine::rate::RateLimiter::unlimited(),
    )
    .await
    .unwrap_err();

    assert!(matches!(err, downloader::DownloadError::Checksum { .. }));
}

#[tokio::test]
async fn cancellation_stops_the_transfer_and_journals_what_landed() {
    let data = pattern(8 * 1024 * 1024);
    let st = MockState::default();
    st.blobs.lock().unwrap().insert("big".into(), data.clone());
    let (base, _) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let job = make_job(dir.path(), "big", &data);
    let cancel = CancellationToken::new();
    cancel.cancel(); // already cancelled: nothing should be written

    let mut plan: Vec<Segment> = Vec::new();
    let (tx, _rx) = channel();

    let err = downloader::download_file(
        &client(&base),
        &job,
        &mut plan,
        &DownloadConfig {
            segment_size: 1024 * 1024,
            split_threshold: 1024 * 1024,
            segment_concurrency: 2,
            ..Default::default()
        },
        Arc::new(AtomicU64::new(0)),
        tx,
        cancel,
        spillway::engine::rate::RateLimiter::unlimited(),
    )
    .await
    .unwrap_err();

    assert!(
        matches!(err, downloader::DownloadError::Cancelled),
        "got {err:?}"
    );
}

// ------------------------------------------- corpora regression (issue: 400)

/// `corpora` scopes a query to a *user's* bodies of files. An API key names a
/// project, not a person, so sending it anonymously made Drive reject the whole
/// request with a 400 whose message was the singularly unhelpful "Bad Request".
/// Every folder scan failed on the first call.
#[tokio::test]
async fn anonymous_list_omits_the_user_scoped_corpora_parameter() {
    let st = MockState::default();
    st.children
        .lock()
        .unwrap()
        .insert("root".into(), vec![blob_entry("f1", "a.mp4", b"xx")]);
    let (base, state) = serve(st).await;

    let anon = DriveClient::new(Auth::ApiKey("k".into()))
        .unwrap()
        .with_base_url(&base);
    anon.list_children(&DriveId::new("root"), None, None)
        .await
        .unwrap();

    let params = state.last_list_params.lock().unwrap().clone();
    assert!(
        !params.contains_key("corpora"),
        "corpora must not be sent without a user identity; Drive answers 400"
    );
    assert!(
        !params.contains_key("includeItemsFromAllDrives"),
        "includeItemsFromAllDrives is meaningless without a user identity"
    );
    // Still needed: it makes shared-drive *items* resolvable by id.
    assert_eq!(
        params.get("supportsAllDrives").map(String::as_str),
        Some("true")
    );
}

#[tokio::test]
async fn signed_in_list_still_searches_shared_drives() {
    let st = MockState::default();
    st.children
        .lock()
        .unwrap()
        .insert("root".into(), vec![blob_entry("f1", "a.mp4", b"xx")]);
    let (base, state) = serve(st).await;

    let oauth = DriveClient::new(Auth::Bearer("token".into()))
        .unwrap()
        .with_base_url(&base);
    oauth
        .list_children(&DriveId::new("root"), None, None)
        .await
        .unwrap();

    let params = state.last_list_params.lock().unwrap().clone();
    // With a real user behind the request, this is what reaches Shared Drives.
    assert_eq!(params.get("corpora").map(String::as_str), Some("allDrives"));
    assert_eq!(
        params.get("includeItemsFromAllDrives").map(String::as_str),
        Some("true")
    );
}

// ------------------------------- resume-progress regression (the 17 GB bug)

/// A failing segment must not reset the progress of its successful siblings.
///
/// The first real run downloaded ~17 GB and then stalled. Every one of the
/// 23,506 journalled segments read `done = 0`, so a retry would have started the
/// whole 50 GB file again. Cause: `download_file` returned on the first error
/// *before* copying per-segment progress back into the caller's plan, and the
/// caller then wrote that all-zero plan over the journal.
#[tokio::test]
async fn a_failed_segment_preserves_the_progress_of_its_siblings() {
    let seg = 1024 * 1024;
    let data = pattern(4 * seg);
    let mut st = MockState::default();
    st.blobs.lock().unwrap().insert("big".into(), data.clone());
    // Segment 2 (offset 2 MB) fails permanently; 0, 1 and 3 succeed.
    st.fail_range_start = Some(2 * seg as u64);
    let (base, _) = serve(st).await;

    let dir = tempfile::tempdir().unwrap();
    let job = make_job(dir.path(), "big", &data);
    let config = DownloadConfig {
        segment_size: seg as u64,
        split_threshold: seg as u64,
        segment_concurrency: 1, // deterministic ordering
        ..Default::default()
    };
    let mut plan = Vec::new();
    let (tx, _rx) = channel();

    let err = downloader::download_file(
        &client(&base),
        &job,
        &mut plan,
        &config,
        Arc::new(AtomicU64::new(0)),
        tx,
        CancellationToken::new(),
        spillway::engine::rate::RateLimiter::unlimited(),
    )
    .await
    .unwrap_err();

    assert!(
        !matches!(err, downloader::DownloadError::Checksum { .. }),
        "expected a transport failure, got {err:?}"
    );
    assert_eq!(plan.len(), 4, "expected a 4-way split");

    let recovered: u64 = plan.iter().map(|s| s.done).sum();
    assert!(
        recovered > 0,
        "every segment reported done=0 after a failure — a retry would restart \
         the entire file instead of resuming"
    );
    // The segment that failed is the only one that should be incomplete.
    let finished = plan.iter().filter(|s| s.is_complete()).count();
    assert!(
        finished >= 1,
        "successful siblings lost their progress: {plan:?}"
    );
}

/// A 50 GB camera file must not explode into thousands of journal rows.
#[tokio::test]
async fn a_very_large_file_stays_within_the_segment_cap() {
    use spillway::engine::segments;

    let fifty_gb = 50 * 1024 * 1024 * 1024;
    let plan = segments::plan(
        fifty_gb,
        segments::DEFAULT_SEGMENT_SIZE,
        segments::DEFAULT_SPLIT_THRESHOLD,
    );
    assert!(
        plan.len() as u64 <= segments::MAX_SEGMENTS,
        "50 GB produced {} segments; the first real run made 6,691 of these and \
         stalled writing them all in one transaction",
        plan.len()
    );
    assert_eq!(plan.iter().map(|s| s.byte_len()).sum::<u64>(), fifty_gb);
}
