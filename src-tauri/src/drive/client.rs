//! Authenticated Drive HTTP access with a retry/backoff governor.
//!
//! Google throttles aggressively and a 1 Gbps machine will hit it. The governor
//! classifies failures, honors `Retry-After`, and backs off with full jitter so a
//! burst of parallel workers does not synchronize into a retry storm.

use std::time::Duration;

use crate::drive::model::{DriveFile, DriveId, ListPage};
use crate::upload::protocol::{content_range, next_offset, ChunkOutcome};
use thiserror::Error;

pub const DEFAULT_BASE_URL: &str = "https://www.googleapis.com/drive/v3";
/// Uploads live on a different path from everything else in the API.
pub const DEFAULT_UPLOAD_URL: &str = "https://www.googleapis.com/upload/drive/v3";
pub const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
pub const MAX_ATTEMPTS: u32 = 7;

/// The `fields` mask — requesting only what the planner needs keeps list responses
/// small, which matters when walking tens of thousands of files.
pub const FILE_FIELDS: &str = "id,name,mimeType,size,md5Checksum,modifiedTime,version,shortcutDetails,capabilities/canDownload,resourceKey";

#[derive(Debug, Error)]
pub enum DriveError {
    #[error("network error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("drive returned {status}: {message}")]
    Api {
        status: u16,
        message: String,
        reason: Option<String>,
    },
    #[error("file is not downloadable: {0}")]
    NotDownloadable(String),
    #[error("gave up after {attempts} attempts: {last}")]
    Exhausted { attempts: u32, last: String },
    #[error("invalid response: {0}")]
    Decode(String),
    #[error("proxy settings: {0}")]
    Proxy(String),
    /// Resumable sessions last about a week. After that the server forgets what
    /// it received, and the only way forward is a fresh session from byte zero.
    #[error("the upload session expired; this file starts again from the beginning")]
    SessionExpired,
}

/// How the client identifies itself. Public links need no sign-in at all.
#[derive(Debug, Clone)]
pub enum Auth {
    /// OAuth access token — reaches private files and shared drives.
    Bearer(String),
    /// Plain API key — reaches only "anyone with the link" content.
    ApiKey(String),
}

/// What to do about a failed request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    /// Permanent — surface it.
    No,
    /// Server told us exactly how long to wait.
    After(Duration),
    /// Transient — use the exponential schedule.
    Backoff,
}

/// Reasons Google gives for throttling, all of which are worth retrying.
const THROTTLE_REASONS: [&str; 4] = [
    "rateLimitExceeded",
    "userRateLimitExceeded",
    "quotaExceeded",
    "backendError",
];

/// Drive's per-file cap on publicly shared content.
///
/// Counted across *everyone* who has ever downloaded that file, not just us, and
/// it locks the file for roughly a day. Retrying is pointless and the message
/// needs to say so — the log shows these same files still failing five hours
/// later, which no backoff schedule was ever going to fix.
pub const PER_FILE_QUOTA: &str = "downloadQuotaExceeded";

/// Turn a Drive reason code into something that says what can be done about it.
pub fn humanize(reason: Option<&str>, message: &str) -> String {
    match reason {
        Some(PER_FILE_QUOTA) => "Google has locked this file for about 24 hours — its public \
             download limit is counted across everyone who fetches it, not just you. Waiting is \
             the only fix; app settings cannot change it."
            .to_string(),
        Some("storageQuotaExceeded") => "Your Google Drive is full. Free up space in Drive \
             (or in Gmail and Photos, which share it) and start the upload again."
            .to_string(),
        // Google's name for "the token lacks the scope", not a file permission.
        Some("insufficientPermissions") => "Spillway is not allowed to upload yet. Sign in again              from the Uploads screen and allow access to your Google Drive."
            .to_string(),
        Some("cannotDownloadAbusiveFile") => {
            "Google flagged this file as possibly harmful and blocked the download.".to_string()
        }
        Some("insufficientFilePermissions") | Some("forbidden") => {
            "You do not have permission to download this file. If the link is shared privately, \
             sign in with the Google account it was shared with."
                .to_string()
        }
        _ => message.to_string(),
    }
}

/// Decide whether a response is worth retrying. Pure, so the policy is testable
/// without a network.
pub fn classify(status: u16, reason: Option<&str>, retry_after_secs: Option<u64>) -> Retry {
    if let Some(secs) = retry_after_secs {
        if status == 429 || status == 403 || status >= 500 {
            return Retry::After(Duration::from_secs(secs));
        }
    }
    match status {
        429 | 408 => Retry::Backoff,
        403 => match reason {
            Some(r) if THROTTLE_REASONS.contains(&r) => Retry::Backoff,
            // Everything else at 403 is a real permission problem, including
            // cannotDownloadAbusiveFile, which the caller retries differently.
            _ => Retry::No,
        },
        s if s >= 500 => Retry::Backoff,
        _ => Retry::No,
    }
}

/// Upper bound on the delay before attempt `attempt` (0-indexed), pre-jitter.
/// Doubles from 500 ms and caps at 32 s so a stalled job still makes progress.
pub fn backoff_ceiling(attempt: u32) -> Duration {
    const BASE_MS: u64 = 500;
    const CAP_MS: u64 = 32_000;
    let ms = BASE_MS.saturating_mul(1u64 << attempt.min(20)).min(CAP_MS);
    Duration::from_millis(ms)
}

/// Full jitter: sleep a uniformly random slice of the ceiling. Without this,
/// workers that failed together retry together and re-trigger the same limit.
pub fn jittered(attempt: u32) -> Duration {
    let ceiling = backoff_ceiling(attempt).as_millis() as u64;
    Duration::from_millis(rand::random_range(0..=ceiling.max(1)))
}

/// Google's abuse frontend serves an HTML "Sorry…" page instead of the API's
/// JSON when it decides a client is asking for too much, too fast.
///
/// It never reaches the Drive API, so there is no `reason` field to classify on
/// and the raw markup is useless to show anyone. Treated as a hard throttle: the
/// request is fine, the pace is not.
pub fn is_throttle_page(body: &str) -> bool {
    let head: String = body.chars().take(700).collect::<String>().to_lowercase();
    head.contains("<html")
        && (head.contains("<title>sorry")
            || head.contains("unusual traffic")
            || head.contains("automated queries"))
}

/// Extracts `error.errors[0].reason` from a Drive error body.
pub fn reason_from_body(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    v.get("error")?
        .get("errors")?
        .get(0)?
        .get("reason")?
        .as_str()
        .map(str::to_string)
}

pub fn message_from_body(body: &str) -> String {
    if is_throttle_page(body) {
        // Anything better than pasting several hundred characters of markup at
        // someone, which is exactly what the first failed run did.
        return "Google is rate-limiting this connection (its \"Sorry\" page). \
                Lower \"Files at once\" in Settings, or sign in with Google — an \
                API key shares one anonymous quota and hits this far sooner."
            .to_string();
    }
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error")?.get("message")?.as_str().map(str::to_string))
        .unwrap_or_else(|| {
            let s: String = body.chars().take(200).collect();
            s.trim().to_string()
        })
}

#[derive(Clone)]
pub struct DriveClient {
    http: reqwest::Client,
    /// Never follows redirects. A resumable chunk is answered with `308 Resume
    /// Incomplete`, which is a redirect status to an HTTP library — following it
    /// would be wrong, and treating it as an error would make every chunk but
    /// the last look like a failure.
    upload_http: reqwest::Client,
    auth: Auth,
    base_url: String,
    upload_url: String,
    /// Counts every backoff the governor performs. The scheduler samples this to
    /// decide whether to shed file-level concurrency — without it, a fast link
    /// keeps hammering a limit it has already hit.
    throttle_events: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Shared cooling-off deadline.
    ///
    /// The abuse interstitial is aimed at the *client*, not the request, so
    /// per-request backoff has every worker independently retrying into the same
    /// wall. One run of the log shows four files each climbing their own seven-step
    /// ladder at the same moment. This gate makes them all wait together.
    throttle_until: std::sync::Arc<tokio::sync::Mutex<Option<std::time::Instant>>>,
}

impl DriveClient {
    /// Total backoffs since start. Monotonic; callers compare deltas.
    pub fn throttle_count(&self) -> u64 {
        self.throttle_events
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn note_throttle(&self) {
        self.throttle_events
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Park every worker until the shared cooling-off deadline passes.
    async fn await_cooldown(&self) {
        let deadline = { *self.throttle_until.lock().await };
        if let Some(t) = deadline {
            let now = std::time::Instant::now();
            if t > now {
                tokio::time::sleep(t - now).await;
            }
        }
    }

    /// Push the shared deadline out. Never pulls it in, so the longest cooldown
    /// any worker asks for is the one that holds.
    async fn set_cooldown(&self, wait: Duration) {
        let target = std::time::Instant::now() + wait;
        let mut guard = self.throttle_until.lock().await;
        if guard.is_none_or(|existing| target > existing) {
            *guard = Some(target);
        }
    }

    /// True when the client has no user identity — an API key names a project,
    /// not a person, so anything user-scoped is meaningless.
    pub fn is_anonymous(&self) -> bool {
        matches!(self.auth, Auth::ApiKey(_))
    }

    /// Issue one raw `files.list` with an explicit parameter set and return
    /// `(status, body)` verbatim.
    ///
    /// Exists purely for diagnosis: the normal path maps failures into typed
    /// errors, which is right for the app and useless when the question is
    /// "what exactly did the server say".
    pub async fn probe_list(
        &self,
        parent: &DriveId,
        extra: &[(&str, &str)],
    ) -> Result<(u16, String), DriveError> {
        let q = format!("'{}' in parents and trashed = false", parent.as_str());
        let url = format!("{}/files", self.base_url);
        let mut req = self.http.get(&url).query(&[("q", q.as_str())]);
        for pair in extra {
            req = req.query(&[*pair]);
        }
        let resp = self.apply_auth(req).send().await?;
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        Ok((status, body))
    }
}

impl DriveClient {
    pub fn new(auth: Auth) -> Result<Self, DriveError> {
        let http = crate::net::builder()
            .map_err(DriveError::Proxy)?
            .user_agent(concat!("spillway/", env!("CARGO_PKG_VERSION")))
            // Long-lived pooled connections matter: re-handshaking TLS per range
            // request would dominate the transfer cost on many small files.
            .pool_max_idle_per_host(32)
            .timeout(Duration::from_secs(300))
            .connect_timeout(Duration::from_secs(20))
            .build()?;
        let upload_http = crate::net::builder()
            .map_err(DriveError::Proxy)?
            .user_agent(concat!("spillway/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(300))
            .connect_timeout(Duration::from_secs(20))
            .build()?;
        Ok(Self {
            http,
            upload_http,
            auth,
            base_url: DEFAULT_BASE_URL.to_string(),
            upload_url: DEFAULT_UPLOAD_URL.to_string(),
            throttle_events: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            throttle_until: std::sync::Arc::new(tokio::sync::Mutex::new(None)),
        })
    }

    /// Point the client at a different origin — used by the integration tests to
    /// target a local mock instead of Google.
    pub fn with_base_url(mut self, base: impl Into<String>) -> Self {
        self.base_url = base.into();
        self.upload_url = format!("{}/upload", self.base_url);
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn apply_auth(&self, mut req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.auth {
            Auth::Bearer(token) => req = req.bearer_auth(token),
            // A header, not `?key=`: a URL ends up in error text, logs and the
            // database, and the key must never travel with it.
            Auth::ApiKey(key) => req = req.header("x-goog-api-key", key.as_str()),
        }
        req
    }

    /// Links shared before September 2021 require the resource key, passed as a
    /// header of `fileId/resourceKey` pairs. Omitting it yields a bare 404.
    fn apply_resource_key(
        req: reqwest::RequestBuilder,
        id: &DriveId,
        key: Option<&str>,
    ) -> reqwest::RequestBuilder {
        match key {
            Some(k) => req.header(
                "X-Goog-Drive-Resource-Keys",
                format!("{}/{}", id.as_str(), k),
            ),
            None => req,
        }
    }

    /// Send with retry. `build` is called fresh per attempt because a
    /// `RequestBuilder` is consumed by sending.
    async fn send_retrying<F>(&self, build: F) -> Result<reqwest::Response, DriveError>
    where
        F: Fn() -> reqwest::RequestBuilder,
    {
        let mut last = String::new();
        for attempt in 0..MAX_ATTEMPTS {
            // A worker that was mid-flight when someone else hit the interstitial
            // waits here too, instead of walking straight into it.
            self.await_cooldown().await;
            if attempt > 0 {
                tokio::time::sleep(jittered(attempt - 1)).await;
            }
            let resp = match build().send().await {
                Ok(r) => r,
                Err(e) => {
                    // Connection resets and timeouts are transient by nature.
                    let e = e.without_url();
                    last = e.to_string();
                    if e.is_connect() || e.is_timeout() || e.is_request() {
                        continue;
                    }
                    return Err(DriveError::Http(e));
                }
            };

            let status = resp.status().as_u16();
            if resp.status().is_success() {
                return Ok(resp);
            }

            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok());
            let body = resp.text().await.unwrap_or_default();
            let reason = reason_from_body(&body);
            let message = message_from_body(&body);
            last = format!("{status}: {message}");

            // The abuse interstitial carries no machine-readable reason, so it
            // has to be recognised from the body or it looks like a permanent
            // permission error and every remaining file fails instantly.
            if is_throttle_page(&body) {
                self.note_throttle();
                // Fires because the overall pace is too high, so the whole client
                // pauses rather than this one request retrying into the same wall.
                let wait = jittered(attempt).saturating_mul(4) + Duration::from_secs(5);
                tracing::warn!(
                    attempt,
                    wait_ms = wait.as_millis(),
                    "Google throttle page; pausing all workers"
                );
                self.set_cooldown(wait).await;
                self.await_cooldown().await;
                continue;
            }

            match classify(status, reason.as_deref(), retry_after) {
                Retry::No => {
                    return Err(DriveError::Api {
                        message: humanize(reason.as_deref(), &message),
                        status,
                        reason,
                    })
                }
                Retry::After(d) => {
                    self.note_throttle();
                    tokio::time::sleep(d).await
                }
                Retry::Backoff => self.note_throttle(),
            }
        }
        Err(DriveError::Exhausted {
            attempts: MAX_ATTEMPTS,
            last,
        })
    }

    /// One page of a folder's children.
    pub async fn list_children(
        &self,
        parent: &DriveId,
        page_token: Option<&str>,
        resource_key: Option<&str>,
    ) -> Result<ListPage, DriveError> {
        let q = format!("'{}' in parents and trashed = false", parent.as_str());
        let fields = format!("nextPageToken,files({FILE_FIELDS})");
        let url = format!("{}/files", self.base_url);

        let anonymous = self.is_anonymous();

        let resp = self
            .send_retrying(|| {
                let mut req = self.http.get(&url).query(&[
                    ("q", q.as_str()),
                    ("fields", fields.as_str()),
                    ("pageSize", "1000"),
                    ("supportsAllDrives", "true"),
                ]);
                // `corpora` names which *user's* bodies of files to search, and
                // an API key establishes no user. Sending it anonymously asks
                // Drive to scope a query to an identity that does not exist.
                // Shared-drive discovery is an OAuth-only capability anyway.
                if !anonymous {
                    req = req.query(&[
                        ("includeItemsFromAllDrives", "true"),
                        ("corpora", "allDrives"),
                    ]);
                }
                if let Some(tok) = page_token {
                    req = req.query(&[("pageToken", tok)]);
                }
                req = Self::apply_resource_key(req, parent, resource_key);
                self.apply_auth(req)
            })
            .await?;

        let text = resp.text().await?;
        serde_json::from_str(&text).map_err(|e| DriveError::Decode(e.to_string()))
    }

    /// Metadata for a single file — also how a bare `?id=` link's type is resolved.
    pub async fn get_metadata(
        &self,
        id: &DriveId,
        resource_key: Option<&str>,
    ) -> Result<DriveFile, DriveError> {
        let url = format!("{}/files/{}", self.base_url, id.as_str());
        let resp = self
            .send_retrying(|| {
                let req = self
                    .http
                    .get(&url)
                    .query(&[("fields", FILE_FIELDS), ("supportsAllDrives", "true")]);
                self.apply_auth(Self::apply_resource_key(req, id, resource_key))
            })
            .await?;
        let text = resp.text().await?;
        serde_json::from_str(&text).map_err(|e| DriveError::Decode(e.to_string()))
    }

    /// Fetch bytes, optionally a single inclusive range.
    ///
    /// Retries once with `acknowledgeAbuse=true` if Drive blocks the file as
    /// abusive — that flag is how the API says "yes, I still want it".
    pub async fn download(
        &self,
        id: &DriveId,
        range: Option<(u64, u64)>,
        resource_key: Option<&str>,
    ) -> Result<reqwest::Response, DriveError> {
        let url = format!("{}/files/{}", self.base_url, id.as_str());
        let build = |ack: bool| {
            let mut req = self
                .http
                .get(&url)
                .query(&[("alt", "media"), ("supportsAllDrives", "true")]);
            if ack {
                req = req.query(&[("acknowledgeAbuse", "true")]);
            }
            if let Some((start, end)) = range {
                req = req.header(reqwest::header::RANGE, format!("bytes={start}-{end}"));
            }
            self.apply_auth(Self::apply_resource_key(req, id, resource_key))
        };

        match self.send_retrying(|| build(false)).await {
            Err(DriveError::Api {
                status: 403,
                ref reason,
                ..
            }) if reason.as_deref() == Some("cannotDownloadAbusiveFile") => {
                self.send_retrying(|| build(true)).await
            }
            other => other,
        }
    }

    /// Export a Google-native doc. Cannot be ranged, so this always streams whole.
    pub async fn export(
        &self,
        id: &DriveId,
        mime: &str,
        resource_key: Option<&str>,
    ) -> Result<reqwest::Response, DriveError> {
        let url = format!("{}/files/{}/export", self.base_url, id.as_str());
        self.send_retrying(|| {
            let req = self.http.get(&url).query(&[("mimeType", mime)]);
            self.apply_auth(Self::apply_resource_key(req, id, resource_key))
        })
        .await
    }
}

/// What a destination folder is, as far as uploading into it goes.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub capabilities: Option<FolderCapabilities>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderCapabilities {
    #[serde(default)]
    pub can_add_children: bool,
}

impl FolderInfo {
    pub fn is_folder(&self) -> bool {
        self.mime_type == FOLDER_MIME
    }

    /// Whether we may put files in it. Absent means Drive did not say, which
    /// only happens for folders we own — so it counts as yes.
    pub fn can_add_children(&self) -> bool {
        self.capabilities
            .as_ref()
            .is_none_or(|c| c.can_add_children)
    }
}

impl DriveClient {
    /// Describe a folder we intend to upload into.
    pub async fn folder_info(&self, id: &DriveId) -> Result<FolderInfo, DriveError> {
        let url = format!("{}/files/{}", self.base_url, id.as_str());
        let resp = self
            .send_retrying(|| {
                let req = self.http.get(&url).query(&[
                    ("fields", "id,name,mimeType,capabilities/canAddChildren"),
                    ("supportsAllDrives", "true"),
                ]);
                self.apply_auth(req)
            })
            .await?;
        let text = resp.text().await?;
        serde_json::from_str(&text).map_err(|e| DriveError::Decode(e.to_string()))
    }

    /// Make a folder and return its id.
    pub async fn create_folder(&self, name: &str, parent: &DriveId) -> Result<DriveId, DriveError> {
        let url = format!("{}/files", self.base_url);
        let body = serde_json::json!({
            "name": name,
            "mimeType": FOLDER_MIME,
            "parents": [parent.as_str()],
        });
        let resp = self
            .send_retrying(|| {
                let req = self
                    .http
                    .post(&url)
                    .query(&[("fields", "id"), ("supportsAllDrives", "true")])
                    .json(&body);
                self.apply_auth(req)
            })
            .await?;
        #[derive(serde::Deserialize)]
        struct Created {
            id: String,
        }
        let text = resp.text().await?;
        let created: Created =
            serde_json::from_str(&text).map_err(|e| DriveError::Decode(e.to_string()))?;
        Ok(DriveId::new(created.id))
    }

    /// Open a resumable upload session and return its URI.
    ///
    /// No MIME type is sent: Drive infers it from the name and content, which it
    /// does better than a lookup table here would.
    pub async fn start_upload(
        &self,
        name: &str,
        parent: &DriveId,
        size: u64,
    ) -> Result<String, DriveError> {
        let url = format!("{}/files", self.upload_url);
        let body = serde_json::json!({ "name": name, "parents": [parent.as_str()] });
        let resp = self
            .send_retrying(|| {
                let req = self
                    .http
                    .post(&url)
                    .query(&[("uploadType", "resumable"), ("supportsAllDrives", "true")])
                    .header("X-Upload-Content-Length", size.to_string())
                    .json(&body);
                self.apply_auth(req)
            })
            .await?;
        resp.headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .ok_or_else(|| DriveError::Decode("upload session opened without a Location".into()))
    }

    /// Send one chunk. Not retried here: after a failure the right next step is
    /// to ask the server what it actually received, which the caller does.
    pub async fn put_chunk(
        &self,
        session: &str,
        start: u64,
        bytes: Vec<u8>,
        total: u64,
    ) -> Result<ChunkOutcome, DriveError> {
        let range = content_range(start, bytes.len() as u64, total);
        let req = self
            .upload_http
            .put(session)
            .header(reqwest::header::CONTENT_RANGE, range)
            .body(bytes);
        let resp = self.apply_auth(req).send().await?;
        Self::read_chunk_outcome(resp).await
    }

    /// Ask how much of a session the server holds, without sending anything.
    pub async fn query_upload(
        &self,
        session: &str,
        total: u64,
    ) -> Result<ChunkOutcome, DriveError> {
        let req = self
            .upload_http
            .put(session)
            .header(reqwest::header::CONTENT_RANGE, format!("bytes */{total}"))
            .header(reqwest::header::CONTENT_LENGTH, "0");
        let resp = self.apply_auth(req).send().await?;
        Self::read_chunk_outcome(resp).await
    }

    async fn read_chunk_outcome(resp: reqwest::Response) -> Result<ChunkOutcome, DriveError> {
        let status = resp.status().as_u16();
        if status == 308 {
            let range = resp
                .headers()
                .get(reqwest::header::RANGE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let next = next_offset(range.as_deref())
                .ok_or_else(|| DriveError::Decode(format!("unreadable Range header {range:?}")))?;
            return Ok(ChunkOutcome::Incomplete { next });
        }
        if resp.status().is_success() {
            #[derive(serde::Deserialize)]
            struct Uploaded {
                id: String,
                #[serde(default)]
                size: Option<String>,
            }
            let text = resp.text().await?;
            let done: Uploaded =
                serde_json::from_str(&text).map_err(|e| DriveError::Decode(e.to_string()))?;
            return Ok(ChunkOutcome::Done {
                id: done.id,
                size: done.size.and_then(|s| s.parse().ok()),
            });
        }
        if status == 404 || status == 410 {
            return Err(DriveError::SessionExpired);
        }
        let body = resp.text().await.unwrap_or_default();
        let reason = reason_from_body(&body);
        Err(DriveError::Api {
            message: humanize(reason.as_deref(), &message_from_body(&body)),
            status,
            reason,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn throttling_statuses_back_off() {
        assert_eq!(classify(429, None, None), Retry::Backoff);
        assert_eq!(classify(500, None, None), Retry::Backoff);
        assert_eq!(classify(503, None, None), Retry::Backoff);
        assert_eq!(classify(408, None, None), Retry::Backoff);
    }

    #[test]
    fn rate_limited_403_backs_off_but_plain_403_does_not() {
        assert_eq!(
            classify(403, Some("userRateLimitExceeded"), None),
            Retry::Backoff
        );
        assert_eq!(
            classify(403, Some("rateLimitExceeded"), None),
            Retry::Backoff
        );
        // A permissions failure must surface immediately, not burn seven retries.
        assert_eq!(
            classify(403, Some("insufficientFilePermissions"), None),
            Retry::No
        );
        assert_eq!(classify(403, None, None), Retry::No);
    }

    #[test]
    fn abusive_file_is_not_retried_by_the_governor() {
        // It is handled specially by download(), which re-sends with acknowledgeAbuse.
        assert_eq!(
            classify(403, Some("cannotDownloadAbusiveFile"), None),
            Retry::No
        );
    }

    #[test]
    fn client_errors_are_permanent() {
        assert_eq!(classify(404, None, None), Retry::No);
        assert_eq!(classify(401, None, None), Retry::No);
        assert_eq!(classify(400, None, None), Retry::No);
    }

    #[test]
    fn retry_after_header_wins_over_the_schedule() {
        assert_eq!(
            classify(429, None, Some(12)),
            Retry::After(Duration::from_secs(12))
        );
        assert_eq!(
            classify(503, None, Some(3)),
            Retry::After(Duration::from_secs(3))
        );
        // But a Retry-After on a permanent status is still permanent.
        assert_eq!(classify(404, None, Some(5)), Retry::No);
    }

    #[test]
    fn backoff_doubles_then_caps() {
        assert_eq!(backoff_ceiling(0), Duration::from_millis(500));
        assert_eq!(backoff_ceiling(1), Duration::from_millis(1000));
        assert_eq!(backoff_ceiling(2), Duration::from_millis(2000));
        assert_eq!(backoff_ceiling(6), Duration::from_millis(32_000));
        // Must not overflow or wrap on a large attempt count.
        assert_eq!(backoff_ceiling(64), Duration::from_millis(32_000));
    }

    #[test]
    fn extracts_reason_and_message_from_a_drive_error_body() {
        let body = r#"{"error":{"code":403,"message":"Rate Limit Exceeded",
            "errors":[{"reason":"userRateLimitExceeded","domain":"usageLimits"}]}}"#;
        assert_eq!(
            reason_from_body(body).as_deref(),
            Some("userRateLimitExceeded")
        );
        assert_eq!(message_from_body(body), "Rate Limit Exceeded");
    }

    #[test]
    fn recognises_googles_abuse_interstitial() {
        // The exact shape that failed eight files at once: HTML, not JSON, with
        // no reason field to classify on.
        let body = "<html><head><meta http-equiv=\"content-type\" content=\"text/html; \
                    charset=utf-8\"/><title>Sorry...</title><style> body { font-family: \
                    verdana, arial, sans-serif; background-color: #fff; color: #000; }</style>";
        assert!(is_throttle_page(body));
        assert!(is_throttle_page("<HTML><TITLE>Sorry</TITLE>"));
        assert!(is_throttle_page(
            "<html><body>Our systems have detected unusual traffic</body></html>"
        ));
    }

    #[test]
    fn a_normal_json_error_is_not_mistaken_for_the_throttle_page() {
        let body = r#"{"error":{"code":403,"message":"Insufficient permissions",
            "errors":[{"reason":"insufficientFilePermissions"}]}}"#;
        assert!(!is_throttle_page(body));
        assert!(!is_throttle_page(""));
        // A file legitimately named like the page must not trigger it either.
        assert!(!is_throttle_page("Sorry, this is just a plain message"));
    }

    #[test]
    fn the_throttle_page_becomes_a_readable_message() {
        let body = "<html><head><title>Sorry...</title></head><body>…</body></html>";
        let msg = message_from_body(body);
        assert!(
            !msg.contains('<'),
            "raw markup leaked into the message: {msg}"
        );
        assert!(msg.contains("rate-limiting"));
        // Says what to actually do about it.
        assert!(msg.contains("Files at once") && msg.contains("sign in"));
    }

    #[test]
    fn per_file_quota_is_explained_rather_than_echoed() {
        // Drive's own wording ("The download quota for this file has been
        // exceeded") reads like something the user misconfigured. It is not:
        // the cap counts everyone's downloads and clears on Google's clock.
        let msg = humanize(
            Some(PER_FILE_QUOTA),
            "The download quota for this file has been exceeded.",
        );
        assert!(msg.contains("24 hours"));
        assert!(msg.contains("everyone"));
        assert!(msg.contains("cannot change it"));
    }

    #[test]
    fn per_file_quota_is_never_retried() {
        // Seven attempts against a 24-hour lock is seven wasted requests that
        // make the surrounding rate limiting worse.
        assert_eq!(classify(403, Some(PER_FILE_QUOTA), None), Retry::No);
    }

    #[test]
    fn unrecognised_reasons_keep_googles_own_wording() {
        assert_eq!(humanize(None, "Something specific"), "Something specific");
        assert_eq!(humanize(Some("weirdNewReason"), "Verbatim"), "Verbatim");
    }

    #[test]
    fn malformed_error_body_does_not_panic() {
        assert_eq!(reason_from_body("not json"), None);
        assert_eq!(message_from_body("not json"), "not json");
        assert_eq!(reason_from_body("{}"), None);
    }
}
