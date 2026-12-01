//! A local control endpoint, so something other than the window can drive the
//! running app.
//!
//! Only the GUI process may use the SQLite file, so a second process (the CLI,
//! an MCP server) cannot simply open it. This puts a small JSON-RPC endpoint
//! *inside* the app instead: whatever it does happens to the same live state the
//! window shows, through the same functions the window calls.
//!
//! Off until the user switches it on in Settings. When on:
//! * it listens on `127.0.0.1` only, on a port the OS picks;
//! * every request needs a random per-launch bearer token, which is written to
//!   `%APPDATA%\Spillway\control.json` for the bridge to read;
//! * requests from a browser (an `Origin` header) and requests whose `Host` is
//!   not the loopback address are refused, which closes CSRF and DNS rebinding;
//! * actions that delete or send data need a second switch *and* `confirm: true`.
//!
//! No method returns or accepts a credential, and nothing here reads or writes
//! a path the caller names except job destinations the GUI would also accept.

mod methods;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{DefaultBodyLimit, Request, State as AxState};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{Manager, State};
use tokio_util::sync::CancellationToken;

use crate::app_state::{self, AppState};
use crate::store::manifest;

/// `meta` keys the two switches are kept under.
pub const ENABLED_KEY: &str = "control_enabled";
pub const DESTRUCTIVE_KEY: &str = "control_destructive";

/// Largest request body accepted. Real requests are a few hundred bytes.
const MAX_BODY: usize = 256 * 1024;

/// How many finished background operations are remembered.
const KEEP_OPS: usize = 50;

/// Where the bridge finds the port and token for this launch.
pub fn info_path() -> PathBuf {
    app_state::data_dir().join("control.json")
}

/// Write the file that holds the token so only this user can read it.
///
/// On macOS and Linux a plain write follows the umask, which normally leaves
/// the file readable by every account on the machine, and the port it names
/// is reachable by all of them too. Windows keeps the per-user ACL that
/// `%APPDATA%` already gives it.
#[cfg(unix)]
fn write_private(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    // `mode` only applies to a new file; one left by an older build keeps its
    // old bits until they are set here, before the token goes in.
    f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    f.write_all(contents)
}

#[cfg(not(unix))]
fn write_private(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, contents)
}

/// A background operation (a long copy, a scan) the caller polls for.
#[derive(Clone, Serialize)]
pub struct Op {
    pub id: u64,
    pub kind: String,
    pub job_id: Option<i64>,
    pub state: &'static str,
    pub started_secs_ago: u64,
    #[serde(skip)]
    pub started: Instant,
    pub progress: Option<Value>,
    pub result: Option<Value>,
    pub error: Option<String>,
}

/// The background operations, newest last. Own type so it can be tested without
/// a running app.
pub struct Ops {
    next: AtomicU64,
    map: Mutex<HashMap<u64, Op>>,
}

impl Default for Ops {
    fn default() -> Self {
        Self::new()
    }
}

impl Ops {
    pub fn new() -> Self {
        Self {
            next: AtomicU64::new(1),
            map: Mutex::new(HashMap::new()),
        }
    }

    /// Register a background operation and hand back its id.
    pub fn begin(&self, kind: &str, job_id: Option<i64>) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut ops) = self.map.lock() {
            // Drop the oldest finished ones so the list cannot grow without bound.
            if ops.len() >= KEEP_OPS {
                let mut done: Vec<(u64, Instant)> = ops
                    .values()
                    .filter(|o| o.state != "running")
                    .map(|o| (o.id, o.started))
                    .collect();
                done.sort_by_key(|(_, t)| *t);
                for (old, _) in done.into_iter().take(ops.len() + 1 - KEEP_OPS) {
                    ops.remove(&old);
                }
            }
            ops.insert(
                id,
                Op {
                    id,
                    kind: kind.to_string(),
                    job_id,
                    state: "running",
                    started_secs_ago: 0,
                    started: Instant::now(),
                    progress: None,
                    result: None,
                    error: None,
                },
            );
        }
        id
    }

    pub fn progress(&self, id: u64, progress: Value) {
        if let Ok(mut ops) = self.map.lock() {
            if let Some(op) = ops.get_mut(&id) {
                op.progress = Some(progress);
            }
        }
    }

    pub fn finish(&self, id: u64, outcome: Result<Value, String>) {
        if let Ok(mut ops) = self.map.lock() {
            if let Some(op) = ops.get_mut(&id) {
                match outcome {
                    Ok(v) => {
                        op.state = "done";
                        op.result = Some(v);
                    }
                    Err(e) => {
                        op.state = "failed";
                        op.error = Some(e);
                    }
                }
            }
        }
    }

    pub fn get(&self, id: u64) -> Option<Op> {
        let mut op = self.map.lock().ok()?.get(&id).cloned()?;
        op.started_secs_ago = op.started.elapsed().as_secs();
        Some(op)
    }

    pub fn list(&self) -> Vec<Op> {
        let mut list: Vec<Op> = self
            .map
            .lock()
            .map(|o| o.values().cloned().collect())
            .unwrap_or_default();
        for op in &mut list {
            op.started_secs_ago = op.started.elapsed().as_secs();
        }
        list.sort_by_key(|o| o.id);
        list
    }
}

/// State shared by the server and its handlers.
pub struct Shared {
    app: tauri::AppHandle,
    auth: Arc<Auth>,
    allow_destructive: AtomicBool,
    pub ops: Ops,
    started_at: u64,
}

/// What `AppState` keeps while the endpoint is on.
pub struct ControlHandle {
    shutdown: CancellationToken,
    shared: Arc<Shared>,
}

impl ControlHandle {
    pub fn port(&self) -> u16 {
        self.shared.auth.port
    }

    pub fn allow_destructive(&self) -> bool {
        self.shared.allow_destructive.load(Ordering::Relaxed)
    }

    pub fn set_allow_destructive(&self, on: bool) {
        self.shared.allow_destructive.store(on, Ordering::Relaxed);
    }

    /// Stop listening and remove the file that advertised the token.
    pub fn stop(self) {
        self.shutdown.cancel();
        remove_info_file();
    }
}

pub fn remove_info_file() {
    let _ = std::fs::remove_file(info_path());
}

impl Drop for ControlHandle {
    /// A handle that is replaced or dropped must not leave its server listening.
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl Shared {
    pub fn app(&self) -> &tauri::AppHandle {
        &self.app
    }

    pub fn destructive_allowed(&self) -> bool {
        self.allow_destructive.load(Ordering::Relaxed)
    }

    pub fn port(&self) -> u16 {
        self.auth.port
    }

    pub fn started_at(&self) -> u64 {
        self.started_at
    }
}

// --------------------------------------------------------------------- server

#[derive(Deserialize)]
struct RpcRequest {
    method: String,
    #[serde(default)]
    params: Value,
}

fn digest(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}

/// Compares in time that does not depend on where the first difference is.
fn constant_time_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Who may talk to the endpoint: this launch's port and the digest of its token.
pub struct Auth {
    port: u16,
    token_digest: [u8; 32],
}

impl Auth {
    fn new(port: u16, token: &str) -> Self {
        Self {
            port,
            token_digest: digest(token),
        }
    }

    /// Whether a request may be served at all: loopback `Host`, no browser
    /// `Origin`, and the right token.
    fn check(&self, headers: &axum::http::HeaderMap) -> Result<(), StatusCode> {
        // A browser always sends Origin on a cross-origin POST; this bridge is
        // not a web API, so anything carrying one is somebody's web page.
        if headers.contains_key(header::ORIGIN) {
            return Err(StatusCode::FORBIDDEN);
        }
        // Defeats DNS rebinding: a page on evil.example resolving to 127.0.0.1
        // still sends its own name as Host.
        let host = headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let port = self.port;
        if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
            return Err(StatusCode::FORBIDDEN);
        }
        let presented = headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.strip_prefix("Bearer "))
            .unwrap_or("");
        if constant_time_eq(&digest(presented), &self.token_digest) {
            Ok(())
        } else {
            Err(StatusCode::UNAUTHORIZED)
        }
    }
}

async fn guard(AxState(auth): AxState<Arc<Auth>>, req: Request, next: Next) -> Response {
    match auth.check(req.headers()) {
        Ok(()) => next.run(req).await,
        Err(code) => code.into_response(),
    }
}

async fn rpc(AxState(shared): AxState<Arc<Shared>>, Json(req): Json<RpcRequest>) -> Json<Value> {
    let params = if req.params.is_null() {
        json!({})
    } else {
        req.params
    };
    // Everything leaving the endpoint is masked here, once, so no method can
    // forget: error strings from the HTTP client carry request URLs.
    let mut reply = match methods::dispatch(&shared, &req.method, &params).await {
        Ok(result) => json!({ "ok": true, "result": result }),
        Err(error) => json!({ "ok": false, "error": error }),
    };
    methods::scrub(&mut reply);
    Json(reply)
}

/// Put the checks in front of `routes`.
fn guarded(auth: Arc<Auth>, routes: Router) -> Router {
    routes
        .layer(middleware::from_fn_with_state(auth, guard))
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

fn router(shared: Arc<Shared>) -> Router {
    let auth = Arc::clone(&shared.auth);
    guarded(
        auth,
        Router::new().route("/rpc", post(rpc)).with_state(shared),
    )
}

/// Start listening. The port is chosen by the OS and the token is new every time.
pub async fn start(
    app: tauri::AppHandle,
    allow_destructive: bool,
) -> Result<ControlHandle, String> {
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .map_err(|e| format!("could not open the control port: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();

    let token: String = rand::random::<[u8; 32]>()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let started_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let shared = Arc::new(Shared {
        app,
        auth: Arc::new(Auth::new(port, &token)),
        allow_destructive: AtomicBool::new(allow_destructive),
        ops: Ops::new(),
        started_at,
    });

    let info = json!({
        "port": port,
        "token": token,
        "pid": std::process::id(),
        "started_at": started_at,
    });
    write_private(&info_path(), info.to_string().as_bytes())
        .map_err(|e| format!("could not write {}: {e}", info_path().display()))?;

    let shutdown = CancellationToken::new();
    let stop = shutdown.clone();
    let app_router = router(Arc::clone(&shared));
    tauri::async_runtime::spawn(async move {
        let served = axum::serve(listener, app_router)
            .with_graceful_shutdown(async move { stop.cancelled().await })
            .await;
        if let Err(e) = served {
            tracing::warn!(error = %e, "control endpoint stopped");
        }
    });
    tracing::info!(
        port,
        allow_destructive,
        "control endpoint listening on 127.0.0.1"
    );
    Ok(ControlHandle { shutdown, shared })
}

// ------------------------------------------------------- switches (the window)

#[derive(Serialize)]
pub struct ControlStatus {
    pub enabled: bool,
    pub allow_destructive: bool,
    pub port: Option<u16>,
}

fn read_switch(conn: &rusqlite::Connection, key: &str) -> bool {
    manifest::get_meta(conn, key).ok().flatten().as_deref() == Some("1")
}

async fn current_status(state: &AppState) -> ControlStatus {
    let guard = state.control.lock().await;
    ControlStatus {
        enabled: guard.is_some(),
        allow_destructive: guard.as_ref().is_some_and(|c| c.allow_destructive()),
        port: guard.as_ref().map(|c| c.port()),
    }
}

/// Start the endpoint at launch if the user left it switched on. Only "on" is
/// remembered across launches; the destructive switch always starts off.
pub fn start_if_enabled(app: &tauri::AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        // Under the same lock `set_control` takes, and re-read there, so a
        // toggle made while this runs is neither overwritten nor undone.
        let mut guard = state.control.lock().await;
        let enabled = state
            .conn
            .lock()
            .map(|conn| read_switch(&conn, ENABLED_KEY))
            .unwrap_or(false);
        if !enabled {
            // A file left by a crashed run would advertise a dead token.
            remove_info_file();
            return;
        }
        if guard.is_some() {
            return;
        }
        match start(app.clone(), false).await {
            Ok(handle) => *guard = Some(handle),
            Err(e) => tracing::warn!(error = %e, "control endpoint did not start"),
        }
    });
}

#[tauri::command]
pub async fn control_status(state: State<'_, AppState>) -> Result<ControlStatus, String> {
    Ok(current_status(&state).await)
}

/// The two switches in Settings. Turning the endpoint off stops it at once.
#[tauri::command]
pub async fn set_control(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
    allow_destructive: bool,
) -> Result<ControlStatus, String> {
    // Destructive actions without the endpoint make no sense, and saving that
    // combination would arm them the next time it is switched on.
    let allow_destructive = enabled && allow_destructive;
    {
        let conn = state.conn.lock().map_err(|_| "database busy")?;
        manifest::set_meta(&conn, ENABLED_KEY, if enabled { "1" } else { "0" })
            .map_err(|e| e.to_string())?;
        // Not remembered: a standing permission would outlive the moment the
        // user gave it. It lasts until Spillway restarts or control is switched off.
        manifest::set_meta(&conn, DESTRUCTIVE_KEY, "0").map_err(|e| e.to_string())?;
    }
    let mut guard = state.control.lock().await;
    match (enabled, guard.as_ref()) {
        (true, Some(running)) => running.set_allow_destructive(allow_destructive),
        (true, None) => *guard = Some(start(app, allow_destructive).await?),
        (false, _) => {
            if let Some(running) = guard.take() {
                running.stop();
            }
        }
    }
    drop(guard);
    Ok(current_status(&state).await)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
