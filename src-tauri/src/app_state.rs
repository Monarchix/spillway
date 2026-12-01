//! Shared application state behind the Tauri commands.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::Connection;

use crate::auth::oauth;
use crate::auth::store::{self, Secret};
use crate::drive::client::{Auth, DriveClient};
use crate::engine::awake::AwakeGuard;
use crate::engine::rate::RateLimiter;
use crate::engine::scheduler::{JobConfig, JobHandle, JobProgress};

/// Refresh a little before the token actually lapses, so a long scan does not
/// die mid-flight on a token that expired between request and response.
const EXPIRY_MARGIN: Duration = Duration::from_secs(120);

/// The newest progress report of a running job, kept so something other than
/// the window (the local control endpoint) can read the same numbers.
#[derive(Clone)]
pub struct ProgressSample {
    pub at: Instant,
    pub progress: JobProgress,
}

/// What a job's folder scan has counted so far.
#[derive(Clone, Copy, Default)]
pub struct ScanTally {
    pub folders: u64,
    pub files: u64,
    pub bytes: u64,
    pub google_docs: u64,
}

pub struct AppState {
    pub conn: Arc<Mutex<Connection>>,
    /// Shared so a scope guard can clean up the entry on every exit path.
    pub running: Arc<Mutex<HashMap<i64, JobHandle>>>,
    /// Uploads in flight, keyed by upload id. A separate map because upload and
    /// download ids come from different tables and would otherwise collide.
    pub uploads_running: Arc<Mutex<HashMap<i64, JobHandle>>>,
    pub config: Mutex<JobConfig>,
    /// Latest progress per running job. Written by the sync that owns the job,
    /// read by the control endpoint; the window gets the same data as events.
    /// Runs that have claimed a job since launch; tells "the window started it and
    /// it already finished" from "nothing happened".
    pub starts: std::sync::atomic::AtomicU64,
    pub progress: Arc<Mutex<HashMap<i64, ProgressSample>>>,
    /// Latest folder-scan tally per job, while its scan runs.
    pub scans: Arc<Mutex<HashMap<i64, ScanTally>>>,
    /// The local control endpoint, when it is switched on.
    pub control: tokio::sync::Mutex<Option<crate::control::ControlHandle>>,
    /// One connection budget for the whole application, not one per job.
    ///
    /// Two jobs each minting their own semaphore is double the sockets, and the
    /// number of open connections is precisely what decides whether Google
    /// serves data or its "Sorry" interstitial. Rebuilt when the setting changes.
    /// Paired with the size it was built for, so a Save that did not change
    /// the number keeps the same one.
    permits: Mutex<(usize, Arc<tokio::sync::Semaphore>)>,
    /// Likewise one bucket, so a bandwidth cap is a cap on the machine rather
    /// than a per-job allowance that multiplies with each job you start.
    limiter: Mutex<Arc<RateLimiter>>,
    /// How many finished files copy out of the temp folder at once, shared by
    /// every job for the same reason the connection budget is.
    moves: Mutex<(usize, Arc<tokio::sync::Semaphore>)>,
    /// Held while anything is running. Dropping it lets Windows sleep again.
    /// Shared so the scope guard that owns a job's lifetime can release it too.
    pub awake: Arc<Mutex<Option<AwakeGuard>>>,
    access_token: Mutex<Option<(String, Instant)>>,
}

impl AppState {
    pub fn new(conn: Connection) -> Self {
        let config = JobConfig::default();
        Self {
            conn: Arc::new(Mutex::new(conn)),
            running: Arc::new(Mutex::new(HashMap::new())),
            uploads_running: Arc::new(Mutex::new(HashMap::new())),
            starts: std::sync::atomic::AtomicU64::new(0),
            progress: Arc::new(Mutex::new(HashMap::new())),
            scans: Arc::new(Mutex::new(HashMap::new())),
            control: tokio::sync::Mutex::new(None),
            permits: Mutex::new(sized(config.file_concurrency)),
            limiter: Mutex::new(RateLimiter::new(config.rate_limit_bytes)),
            moves: Mutex::new(sized(config.moves_at_once)),
            awake: Arc::new(Mutex::new(None)),
            config: Mutex::new(config),
            access_token: Mutex::new(None),
        }
    }

    pub fn permits(&self) -> Arc<tokio::sync::Semaphore> {
        self.permits
            .lock()
            .map(|p| Arc::clone(&p.1))
            .unwrap_or_else(|_| Arc::new(tokio::sync::Semaphore::new(1)))
    }

    pub fn moves(&self) -> Arc<tokio::sync::Semaphore> {
        self.moves
            .lock()
            .map(|m| Arc::clone(&m.1))
            .unwrap_or_else(|_| Arc::new(tokio::sync::Semaphore::new(1)))
    }

    pub fn limiter(&self) -> Arc<RateLimiter> {
        self.limiter
            .lock()
            .map(|l| Arc::clone(&l))
            .unwrap_or_else(|_| RateLimiter::unlimited())
    }

    /// Rebuild the shared budget and bucket after a settings change.
    ///
    /// Replaced rather than resized: a `Semaphore` cannot shrink below its
    /// outstanding permits, so a running job keeps the old one until it finishes
    /// and the next job picks up the new limit. That is the honest behaviour —
    /// silently yanking permits from a live transfer would strand its workers.
    ///
    /// Only when the number actually changed, though. Replaced on every Save, a
    /// job started before an unrelated change and one started after it each had
    /// their own, so "one move at a time" could become two onto the same drive.
    pub fn reconfigure(&self, config: &JobConfig) {
        if let Ok(mut p) = self.permits.lock() {
            if p.0 != config.file_concurrency.max(1) {
                *p = sized(config.file_concurrency);
            }
        }
        if let Ok(mut l) = self.limiter.lock() {
            *l = RateLimiter::new(config.rate_limit_bytes);
        }
        if let Ok(mut m) = self.moves.lock() {
            if m.0 != config.moves_at_once.max(1) {
                *m = sized(config.moves_at_once);
            }
        }
    }

    /// Take or release the sleep inhibitor to match whether anything is running.
    ///
    /// Reference-counted by the running map rather than by nesting guards: two
    /// jobs finishing at different times must not have the first one to end
    /// release the inhibitor out from under the second.
    pub fn sync_wake_state(&self) {
        let busy = self.running.lock().map(|r| !r.is_empty()).unwrap_or(false)
            || self
                .uploads_running
                .lock()
                .map(|r| !r.is_empty())
                .unwrap_or(false);
        let wanted = busy && self.config.lock().map(|c| c.keep_awake).unwrap_or(false);

        if let Ok(mut guard) = self.awake.lock() {
            match (wanted, guard.is_some()) {
                (true, false) => *guard = Some(AwakeGuard::acquire("Spillway is downloading")),
                (false, true) => *guard = None,
                _ => {}
            }
        }
    }

    /// Build a Drive client from whatever credentials are configured.
    ///
    /// Prefers OAuth, since it reaches private content; falls back to the API key,
    /// which still handles any "anyone with the link" folder.
    pub async fn client(&self) -> Result<DriveClient, String> {
        if store::is_signed_in() {
            let token = self.access_token().await?;
            return DriveClient::new(Auth::Bearer(token)).map_err(|e| e.to_string());
        }
        match store::get(Secret::ApiKey).map_err(|e| e.to_string())? {
            Some(key) if !key.is_empty() => {
                DriveClient::new(Auth::ApiKey(key)).map_err(|e| e.to_string())
            }
            _ => Err(
                "Not connected. Sign in with Google, or add an API key for public links."
                    .to_string(),
            ),
        }
    }

    /// A valid access token, refreshed from the stored refresh token when stale.
    async fn access_token(&self) -> Result<String, String> {
        if let Ok(guard) = self.access_token.lock() {
            if let Some((token, expires_at)) = guard.as_ref() {
                if Instant::now() + EXPIRY_MARGIN < *expires_at {
                    return Ok(token.clone());
                }
            }
        }

        let client_id = require(Secret::ClientId, "OAuth client ID")?;
        let client_secret = require(Secret::ClientSecret, "OAuth client secret")?;
        let refresh_token = require(Secret::RefreshToken, "sign-in")?;

        // The two failures need different advice. A network fault is nobody's
        // fault and resolves itself; a refusal from Google means the grant is
        // gone and no amount of waiting brings it back.
        let resp = oauth::refresh(&client_id, &client_secret, &refresh_token)
            .await
            .map_err(|e| match e {
                oauth::AuthError::Http(_) => format!(
                    "Could not reach Google to refresh your session ({e}).                      Check your connection and press Resume — the transfer picks up                      where it stopped, nothing is lost."
                ),
                _ => format!(
                    "Google refused to refresh your session ({e}). Sign in again in                      Settings. If this keeps happening, set the OAuth consent screen                      to \"In production\" — in \"Testing\" it expires every 7 days."
                ),
            })?;

        let ttl = Duration::from_secs(resp.expires_in.unwrap_or(3600));
        if let Ok(mut guard) = self.access_token.lock() {
            *guard = Some((resp.access_token.clone(), Instant::now() + ttl));
        }
        Ok(resp.access_token)
    }

    pub fn forget_token(&self) {
        if let Ok(mut guard) = self.access_token.lock() {
            *guard = None;
        }
    }
}

fn require(secret: Secret, label: &str) -> Result<String, String> {
    store::get(secret)
        .map_err(|e| e.to_string())?
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("Missing {label}. Finish setup in Settings."))
}

/// Where the manifest database lives: `%APPDATA%\Spillway\spillway.db` on
/// Windows, `~/Library/Application Support/Spillway/spillway.db` on macOS.
#[cfg(not(target_os = "macos"))]
pub fn data_dir() -> PathBuf {
    std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("Spillway")
}

/// macOS has no `%APPDATA%`. An app started from Finder runs with `/` as its
/// working folder, so the Windows fallback of `.` would point somewhere
/// unwritable.
#[cfg(target_os = "macos")]
pub fn data_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Library")
        .join("Application Support")
        .join("Spillway")
}

/// Keep the data folder to its owner on macOS and Linux. It holds the
/// database, the logs and, while the control endpoint is on, its token.
/// A default Mac already keeps `~/Library` private; this does not rely on it.
/// Windows keeps the per-user ACL that `%APPDATA%` already has.
#[cfg(unix)]
pub fn restrict_to_owner(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
pub fn restrict_to_owner(_dir: &std::path::Path) -> std::io::Result<()> {
    Ok(())
}

pub fn db_path() -> PathBuf {
    data_dir().join("spillway.db")
}

/// The app was called Siphon before it was open-sourced. Carry an existing
/// install's data folder and database over once, so jobs and history survive
/// the rename. Does nothing when there is nothing old to move, or when the new
/// folder already exists. Best-effort: a failure leaves the old files untouched.
pub fn migrate_legacy_data() {
    let Ok(appdata) = std::env::var("APPDATA").map(PathBuf::from) else {
        return;
    };
    let old_dir = appdata.join("Siphon");
    let new_dir = data_dir();
    if new_dir.exists() || !old_dir.is_dir() {
        return;
    }
    if std::fs::rename(&old_dir, &new_dir).is_err() {
        return;
    }
    for suffix in ["", "-wal", "-shm"] {
        let from = new_dir.join(format!("siphon.db{suffix}"));
        if from.exists() {
            let _ = std::fs::rename(&from, new_dir.join(format!("spillway.db{suffix}")));
        }
    }
}

/// A semaphore of `n` permits (at least one), with the size it was built for.
fn sized(n: usize) -> (usize, Arc<tokio::sync::Semaphore>) {
    let n = n.max(1);
    (n, Arc::new(tokio::sync::Semaphore::new(n)))
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    #[test]
    fn the_data_folder_is_closed_to_other_accounts() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("Spillway");
        std::fs::create_dir(&data).unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();

        super::restrict_to_owner(&data).unwrap();

        let mode = std::fs::metadata(&data).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
}
