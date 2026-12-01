//! OAuth 2.0 Authorization Code flow with PKCE and a loopback redirect.
//!
//! This is the flow Google still supports for Desktop clients; the copy/paste
//! "OOB" flow was retired. The client secret in a desktop app is not actually
//! secret (RFC 8252 acknowledges this) — PKCE is what makes the exchange safe.

use std::collections::HashMap;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

pub const AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
pub const SCOPE_READ: &str = "https://www.googleapis.com/auth/drive.readonly";
/// Full Drive access, needed only for uploading.
///
/// `drive.file` looks like the lighter choice but cannot do the job: it only
/// reaches files the app itself created, so it cannot put anything into a folder
/// you already have. Spillway only ever *creates* with it — nothing in the app
/// modifies or deletes a Drive file.
pub const SCOPE_WRITE: &str = "https://www.googleapis.com/auth/drive";
/// Both, space-separated. Read-only is requested alongside write rather than
/// dropped because Google's consent screen lets each be unticked separately —
/// someone who declines uploading should still be able to download.
pub const SCOPE: &str =
    "https://www.googleapis.com/auth/drive.readonly https://www.googleapis.com/auth/drive";

/// Whether a granted scope string (as returned with the token) allows uploads.
///
/// Matches whole tokens: `drive.readonly` and `drive.file` both *contain*
/// `auth/drive`, and neither can write into an existing folder.
pub fn grants_upload(granted: &str) -> bool {
    granted.split_whitespace().any(|s| s == SCOPE_WRITE)
}

/// How long to wait for the user to finish consenting in their browser.
const CONSENT_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("network error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("authorization denied: {0}")]
    Denied(String),
    #[error("timed out waiting for consent")]
    Timeout,
    #[error("token endpoint returned: {0}")]
    Token(String),
    #[error("redirect did not include an authorization code")]
    NoCode,
    #[error("state mismatch — possible cross-site request forgery")]
    StateMismatch,
    #[error("proxy settings: {0}")]
    Proxy(String),
}

/// The PKCE secret pair for one authorization attempt.
#[derive(Debug, Clone)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

/// Derive the S256 challenge for a verifier: base64url(sha256(verifier)), unpadded.
pub fn challenge_for(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

/// 43–128 characters from the unreserved set, per RFC 7636 §4.1.
pub fn random_verifier() -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
    (0..64)
        .map(|_| CHARS[rand::random_range(0..CHARS.len())] as char)
        .collect()
}

impl Pkce {
    pub fn generate() -> Self {
        let verifier = random_verifier();
        let challenge = challenge_for(&verifier);
        Self {
            verifier,
            challenge,
        }
    }
}

/// Build the consent URL the system browser is sent to.
///
/// `access_type=offline` plus `prompt=consent` is what guarantees a refresh token
/// comes back; without them a repeat authorization returns only an access token.
pub fn authorize_url(client_id: &str, redirect_uri: &str, challenge: &str, state: &str) -> String {
    let params = [
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("response_type", "code"),
        ("scope", SCOPE),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
        ("access_type", "offline"),
        ("prompt", "consent"),
        ("state", state),
    ];
    let query = params
        .iter()
        .map(|(k, v)| format!("{}={}", k, urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{AUTH_ENDPOINT}?{query}")
}

/// Parse the query string of the redirect Google sends back.
pub fn parse_redirect_query(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| {
            (
                k.to_string(),
                urlencoding::decode(v).unwrap_or_default().into_owned(),
            )
        })
        .collect()
}

/// Extract the request target from an HTTP request line like `GET /?code=x HTTP/1.1`.
pub fn request_target(request_line: &str) -> Option<&str> {
    request_line.split_whitespace().nth(1)
}

#[derive(Debug, Clone, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
    /// What was actually granted, which with granular consent can be less than
    /// what was asked for.
    #[serde(default)]
    pub scope: Option<String>,
}

const CLOSE_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Spillway</title>\
<style>body{font-family:system-ui;background:#0f172a;color:#f1f5f9;display:grid;\
place-items:center;height:100vh;margin:0}div{text-align:center}h1{font-weight:600;\
font-size:1.25rem}p{color:#94a3b8}</style><div><h1>Spillway is connected</h1>\
<p>You can close this tab and return to the app.</p></div>";

/// Run the full interactive flow: open the browser, catch the redirect, swap the
/// code for tokens. Returns once Google has issued a refresh token.
pub async fn interactive_login(
    client_id: &str,
    client_secret: &str,
) -> Result<TokenResponse, AuthError> {
    // Port 0 lets the OS pick a free port; Google permits any port on 127.0.0.1
    // for Desktop clients, so nothing needs pre-registering.
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}");

    let pkce = Pkce::generate();
    let state = random_verifier();
    let url = authorize_url(client_id, &redirect_uri, &pkce.challenge, &state);
    open_browser(&url);

    let code = tokio::time::timeout(CONSENT_TIMEOUT, wait_for_code(&listener, &state))
        .await
        .map_err(|_| AuthError::Timeout)??;

    exchange_code(
        client_id,
        client_secret,
        &code,
        &pkce.verifier,
        &redirect_uri,
    )
    .await
}

/// Accept connections until one carries an authorization code.
///
/// Browsers commonly probe with a favicon request, so a single accept is not enough.
async fn wait_for_code(listener: &TcpListener, expected_state: &str) -> Result<String, AuthError> {
    loop {
        let (mut socket, _) = listener.accept().await?;
        let mut reader = BufReader::new(&mut socket);
        let mut request_line = String::new();
        // A local process that connects and says nothing must not stall sign-in.
        match tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut request_line))
            .await
        {
            Ok(read) => {
                read?;
            }
            Err(_) => continue,
        }

        let target = request_target(&request_line).unwrap_or("/").to_string();
        let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
        let params = parse_redirect_query(query);

        let is_callback = params.contains_key("code") || params.contains_key("error");
        let body = if is_callback { CLOSE_PAGE } else { "" };
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(response.as_bytes()).await?;
        socket.flush().await?;

        if let Some(err) = params.get("error") {
            return Err(AuthError::Denied(err.clone()));
        }
        if let Some(code) = params.get("code") {
            // The state check is what stops a third party from feeding us a code.
            if params.get("state").map(String::as_str) != Some(expected_state) {
                return Err(AuthError::StateMismatch);
            }
            return Ok(code.clone());
        }
    }
}

pub async fn exchange_code(
    client_id: &str,
    client_secret: &str,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<TokenResponse, AuthError> {
    post_token(&[
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("code", code),
        ("code_verifier", verifier),
        ("grant_type", "authorization_code"),
        ("redirect_uri", redirect_uri),
    ])
    .await
}

/// Trade a stored refresh token for a fresh access token.
pub async fn refresh(
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> Result<TokenResponse, AuthError> {
    post_token(&[
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ])
    .await
}

/// Attempts at the token endpoint before giving up.
///
/// Every request in the app depends on this one call, and it had no retry at
/// all while the Drive client beside it has a full backoff ladder. A single
/// blocked packet — a VPN reconnecting, a laptop waking, a flaky router — ended
/// an overnight transfer with "network error: error sending request".
const TOKEN_ATTEMPTS: u32 = 4;

/// A hung connection must not stall a transfer forever; Google answers this
/// endpoint in well under a second when it answers at all.
const TOKEN_TIMEOUT: Duration = Duration::from_secs(30);
const TOKEN_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Exponential with full jitter, so several workers that failed together do not
/// come back in step and reproduce the same failure.
fn token_backoff(attempt: u32) -> Duration {
    let ceiling = 500u64.saturating_mul(1 << attempt.min(6)).min(8_000);
    Duration::from_millis(rand::random_range(0..=ceiling.max(1)))
}

async fn post_token(form: &[(&str, &str)]) -> Result<TokenResponse, AuthError> {
    // Through the same route as everything else. A token refresh that went
    // direct while Drive traffic used the proxy would fail an hour into a
    // transfer, the first time the access token expired.
    let client = crate::net::builder()
        .map_err(AuthError::Proxy)?
        .timeout(TOKEN_TIMEOUT)
        .connect_timeout(TOKEN_CONNECT_TIMEOUT)
        .build()?;

    let mut last: Option<AuthError> = None;
    for attempt in 0..TOKEN_ATTEMPTS {
        if attempt > 0 {
            tokio::time::sleep(token_backoff(attempt)).await;
        }

        let sent = client.post(TOKEN_ENDPOINT).form(form).send().await;
        let resp = match sent {
            Ok(r) => r,
            // Transport failure: nothing was learned about the credentials, so
            // this is exactly the case worth trying again.
            Err(e) => {
                last = Some(AuthError::Http(e));
                continue;
            }
        };

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if status.is_success() {
            return serde_json::from_str(&text).map_err(|e| AuthError::Token(e.to_string()));
        }
        // A 4xx is a real refusal — the grant was revoked, the consent screen is
        // back in Testing mode, or the clock is wrong. Retrying cannot change
        // any of those and only delays telling the user what is actually wrong.
        if status.is_client_error() {
            return Err(AuthError::Token(text));
        }
        last = Some(AuthError::Token(format!("{status}: {text}")));
    }

    Err(last.unwrap_or_else(|| AuthError::Token("no response from Google".to_string())))
}

/// Build the `cmd /C start` command line with the URL **quoted**.
///
/// This has to be assembled by hand. Rust's argument escaping only quotes values
/// containing spaces or quotes — not `&`, which cmd.exe treats as a command
/// separator. An OAuth consent URL is nothing but `&`-joined parameters, so the
/// unquoted form is truncated at the first one and sign-in never completes.
///
/// The empty `""` before the URL is `start`'s title argument; without it `start`
/// consumes the quoted URL as the window title and opens nothing.
#[cfg_attr(not(windows), allow(dead_code))]
fn browser_command_line(url: &str) -> String {
    // A URL we generated is percent-encoded and cannot contain a quote, but
    // stripping them costs nothing and keeps the quoting unbreakable.
    format!("/C start \"\" \"{}\"", url.replace('"', ""))
}

/// Hand the URL to the system browser. Never opens an embedded webview — Google
/// blocks those, and it would also hide the address bar from the user.
fn open_browser(url: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("cmd")
            .raw_arg(browser_command_line(url))
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        // `open` takes the URL as one argument; no shell is involved, so `&`
        // needs no quoting here.
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_rfc7636_s256_test_vector() {
        // RFC 7636 Appendix B.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            challenge_for(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn generated_verifiers_are_valid_and_unique() {
        let a = Pkce::generate();
        let b = Pkce::generate();
        assert_ne!(a.verifier, b.verifier);
        assert!((43..=128).contains(&a.verifier.len()));
        assert!(a
            .verifier
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._~".contains(c)));
        assert_eq!(a.challenge, challenge_for(&a.verifier));
        // The challenge must not leak the verifier or carry base64 padding.
        assert!(!a.challenge.contains('='));
        assert_ne!(a.challenge, a.verifier);
    }

    #[test]
    fn authorize_url_requests_offline_access_and_encodes_the_scope() {
        let url = authorize_url(
            "cid.apps.googleusercontent.com",
            "http://127.0.0.1:1234",
            "chal",
            "st",
        );
        assert!(url.starts_with(AUTH_ENDPOINT));
        assert!(url.contains("code_challenge=chal"));
        assert!(url.contains("code_challenge_method=S256"));
        // Without both of these Google withholds the refresh token.
        assert!(url.contains("access_type=offline"));
        assert!(url.contains("prompt=consent"));
        assert!(url.contains("state=st"));
        // The scope is a URL, so it has to arrive percent-encoded, and the two
        // scopes are joined by an encoded space.
        assert!(url.contains(
            "scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fdrive.readonly%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fdrive"
        ));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A1234"));
    }

    #[test]
    fn only_the_full_drive_scope_counts_as_upload_permission() {
        assert!(grants_upload(SCOPE));
        assert!(grants_upload("https://www.googleapis.com/auth/drive"));
        // Substrings of the write scope, and neither can write into your folders.
        assert!(!grants_upload(
            "https://www.googleapis.com/auth/drive.readonly"
        ));
        assert!(!grants_upload("https://www.googleapis.com/auth/drive.file"));
        assert!(!grants_upload(""));
    }

    #[test]
    fn parses_the_redirect_query() {
        let p = parse_redirect_query("code=4%2F0AX&scope=drive.readonly&state=abc");
        assert_eq!(p.get("code").map(String::as_str), Some("4/0AX"));
        assert_eq!(p.get("state").map(String::as_str), Some("abc"));
    }

    #[test]
    fn detects_a_denied_consent() {
        let p = parse_redirect_query("error=access_denied");
        assert_eq!(p.get("error").map(String::as_str), Some("access_denied"));
        assert!(!p.contains_key("code"));
    }

    #[test]
    fn extracts_the_request_target() {
        assert_eq!(
            request_target("GET /?code=abc HTTP/1.1"),
            Some("/?code=abc")
        );
        assert_eq!(
            request_target("GET /favicon.ico HTTP/1.1"),
            Some("/favicon.ico")
        );
        assert_eq!(request_target(""), None);
    }

    #[test]
    fn browser_command_line_quotes_the_url() {
        // Unquoted, cmd.exe would cut the URL at the first `&` and try to run
        // "redirect_uri=..." as a separate command — sign-in would never complete.
        let url = authorize_url("cid", "http://127.0.0.1:9", "chal", "st");
        assert!(
            url.contains('&'),
            "test is meaningless if the URL has no separators"
        );

        let line = browser_command_line(&url);
        assert!(line.starts_with("/C start \"\" \""));
        assert!(line.ends_with('"'));
        // Exactly two quoted regions: the empty title, and the whole URL.
        assert_eq!(line.matches('"').count(), 4);
        assert!(line.contains(&url));
    }

    #[test]
    fn browser_command_line_cannot_be_broken_out_of() {
        let line = browser_command_line("https://x/?a=1\"&calc");
        assert_eq!(
            line.matches('"').count(),
            4,
            "quote count must stay balanced"
        );
        assert!(!line.contains("1\"&"));
    }

    #[test]
    fn token_response_tolerates_a_missing_refresh_token() {
        // Google omits it when the user has already consented and prompt was not forced.
        let r: TokenResponse =
            serde_json::from_str(r#"{"access_token":"a","expires_in":3599}"#).unwrap();
        assert_eq!(r.access_token, "a");
        assert!(r.refresh_token.is_none());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod token_retry_tests {
    use super::*;

    #[test]
    fn backoff_grows_but_stays_bounded() {
        // Full jitter means any single value is a coin toss; what must hold is
        // that no wait exceeds the ceiling, so a stalled refresh cannot park a
        // transfer for minutes.
        for attempt in 0..TOKEN_ATTEMPTS {
            for _ in 0..200 {
                assert!(token_backoff(attempt) <= Duration::from_millis(8_000));
            }
        }
    }

    #[test]
    fn the_whole_ladder_cannot_outlast_a_users_patience() {
        // Four attempts at an 8s ceiling plus the request timeouts is the worst
        // case. If this ever grows past a minute it stops being a retry and
        // starts being a hang.
        let worst = Duration::from_millis(8_000) * TOKEN_ATTEMPTS + TOKEN_TIMEOUT;
        assert!(worst <= Duration::from_secs(70), "{worst:?}");
    }
}
