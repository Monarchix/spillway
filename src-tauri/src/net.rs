//! How Spillway reaches the internet: the Windows system proxy, a SOCKS5 proxy,
//! or a direct connection.
//!
//! One process-wide setting rather than a parameter threaded through each
//! constructor. The app builds HTTP clients in several places — Drive requests,
//! uploads, and the OAuth token refresh — and a proxy that reaches all but one
//! of them fails in the worst way: everything works until the access token
//! expires an hour into a transfer, then the refresh goes direct and dies.
//! Building every client from `builder()` makes that impossible.

use std::sync::RwLock;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    /// Whatever Windows is set to use (Settings → Network → Proxy), plus the
    /// standard proxy environment variables. The default, and what nearly
    /// every VPN or proxy tool configures when it says "set system proxy".
    #[default]
    System,
    /// Straight out, ignoring any proxy Windows or the environment names.
    None,
    /// A SOCKS5 proxy given here.
    Socks5,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyConfig {
    pub mode: ProxyMode,
    pub host: String,
    pub port: u16,
    /// Empty means the proxy takes no credentials.
    pub username: String,
    /// Kept in Windows Credential Manager, never in the settings row.
    pub password: Option<String>,
}

static CURRENT: RwLock<Option<ProxyConfig>> = RwLock::new(None);

/// Make `config` the route for every client built from now on.
///
/// Clients already built keep the route they were made with — a transfer in
/// flight is not re-routed underneath itself. Drive clients are made per job,
/// so the next Start picks the change up.
pub fn set_current(config: ProxyConfig) {
    if let Ok(mut c) = CURRENT.write() {
        *c = Some(config);
    }
}

pub fn current() -> ProxyConfig {
    CURRENT
        .read()
        .ok()
        .and_then(|c| c.clone())
        .unwrap_or_default()
}

/// Reject a host the proxy URL cannot carry, with a message that says why.
///
/// A scheme is the common paste mistake — `socks5://127.0.0.1` into the host
/// box — and would otherwise surface as an opaque URL parse error.
pub fn validate(config: &ProxyConfig) -> Result<(), String> {
    if config.mode != ProxyMode::Socks5 {
        return Ok(());
    }
    let host = config.host.trim();
    if host.is_empty() {
        return Err("Enter the SOCKS5 proxy's address, for example 127.0.0.1.".into());
    }
    if host.contains("://") {
        return Err("Enter just the address, without socks5:// in front.".into());
    }
    if host.contains(char::is_whitespace) || host.contains('/') || host.contains('@') {
        return Err("That proxy address has characters an address cannot contain.".into());
    }
    if config.port == 0 {
        return Err("Enter the proxy's port, for example 1080.".into());
    }
    Ok(())
}

/// The proxy URL for a SOCKS5 config.
///
/// `socks5h`, not `socks5`: the proxy resolves hostnames, not this machine.
/// On a network where local DNS for Google is blocked or poisoned — the usual
/// reason for a proxy at all — resolving locally fails before the proxy is
/// ever asked. Credentials are percent-encoded because a password may contain
/// `@` or `:`, which would otherwise be read as part of the address.
pub fn socks_url(config: &ProxyConfig) -> Result<String, String> {
    validate(config)?;
    let host = config.host.trim();
    // A bare IPv6 address needs brackets in a URL.
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let user = config.username.trim();
    if user.is_empty() {
        return Ok(format!("socks5h://{host}:{}", config.port));
    }
    let pass = config.password.as_deref().unwrap_or_default();
    Ok(format!(
        "socks5h://{}:{}@{host}:{}",
        urlencoding::encode(user),
        urlencoding::encode(pass),
        config.port
    ))
}

/// A client builder routed per `config`.
pub fn builder_for(config: &ProxyConfig) -> Result<reqwest::ClientBuilder, String> {
    let builder = reqwest::Client::builder();
    Ok(match config.mode {
        // The default builder already reads the Windows proxy settings and the
        // environment; adding nothing is what "system" means.
        ProxyMode::System => builder,
        ProxyMode::None => builder.no_proxy(),
        ProxyMode::Socks5 => {
            let proxy = reqwest::Proxy::all(socks_url(config)?).map_err(|e| e.to_string())?;
            builder.proxy(proxy)
        }
    })
}

/// A client builder on the current route. Every HTTP client in the app starts here.
///
/// A proxy config that cannot be used is an error, never a quiet fallback to a
/// direct connection — someone who chose a proxy chose it for a reason.
pub fn builder() -> Result<reqwest::ClientBuilder, String> {
    builder_for(&current())
}

/// What is kept in the credential store: the password *and* the proxy it
/// belongs to.
///
/// A bare password would be handed to whatever address is typed next. Change
/// the host to try some other proxy, press Test, and the real credential for
/// the first one goes to the second. Binding it to host, port and username
/// means a stored password is only ever sent where it was entered for.
#[derive(Serialize, Deserialize)]
struct StoredCredential {
    host: String,
    port: u16,
    username: String,
    password: String,
}

fn same_proxy(a_host: &str, a_port: u16, a_user: &str, b: &ProxyConfig) -> bool {
    a_host.eq_ignore_ascii_case(b.host.trim()) && a_port == b.port && a_user == b.username.trim()
}

/// Serialize a password together with the proxy it is for.
pub fn encode_credential(config: &ProxyConfig, password: &str) -> String {
    serde_json::to_string(&StoredCredential {
        host: config.host.trim().to_string(),
        port: config.port,
        username: config.username.trim().to_string(),
        password: password.to_string(),
    })
    .unwrap_or_default()
}

/// The stored password, but only if it was saved for this exact proxy.
/// Anything unreadable counts as no password rather than a guess.
pub fn credential_for(stored: &str, config: &ProxyConfig) -> Option<String> {
    let c: StoredCredential = serde_json::from_str(stored).ok()?;
    same_proxy(&c.host, c.port, &c.username, config).then_some(c.password)
}

/// A short human description, for logs and the settings screen.
pub fn describe(config: &ProxyConfig) -> String {
    match config.mode {
        ProxyMode::System => "system proxy".into(),
        ProxyMode::None => "direct connection".into(),
        ProxyMode::Socks5 => format!("SOCKS5 {}:{}", config.host.trim(), config.port),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn socks(host: &str, port: u16, user: &str, pass: Option<&str>) -> ProxyConfig {
        ProxyConfig {
            mode: ProxyMode::Socks5,
            host: host.into(),
            port,
            username: user.into(),
            password: pass.map(str::to_string),
        }
    }

    #[test]
    fn socks_urls_resolve_names_at_the_proxy() {
        assert_eq!(
            socks_url(&socks("127.0.0.1", 1080, "", None)).unwrap(),
            "socks5h://127.0.0.1:1080"
        );
    }

    #[test]
    fn credentials_with_url_syntax_in_them_are_encoded() {
        // An unencoded '@' or ':' in the password would be read as the start
        // of the host, and the proxy would be asked for the wrong address.
        let url = socks_url(&socks("proxy.lan", 1080, "me", Some("p@ss:w/rd"))).unwrap();
        assert_eq!(url, "socks5h://me:p%40ss%3Aw%2Frd@proxy.lan:1080");
    }

    #[test]
    fn a_bare_ipv6_address_is_bracketed() {
        assert_eq!(
            socks_url(&socks("::1", 1080, "", None)).unwrap(),
            "socks5h://[::1]:1080"
        );
    }

    #[test]
    fn bad_addresses_are_explained_rather_than_parsed() {
        assert!(validate(&socks("", 1080, "", None))
            .unwrap_err()
            .contains("address"));
        assert!(validate(&socks("socks5://1.2.3.4", 1080, "", None))
            .unwrap_err()
            .contains("without socks5://"));
        assert!(validate(&socks("a b", 1080, "", None)).is_err());
        assert!(validate(&socks("1.2.3.4", 0, "", None))
            .unwrap_err()
            .contains("port"));
    }

    #[test]
    fn system_and_direct_need_no_address() {
        let mut c = socks("", 0, "", None);
        c.mode = ProxyMode::System;
        assert!(validate(&c).is_ok());
        c.mode = ProxyMode::None;
        assert!(validate(&c).is_ok());
    }

    #[test]
    fn a_stored_password_is_only_released_to_the_proxy_it_was_saved_for() {
        let saved = socks("proxy.corp", 1080, "alice", None);
        let stored = encode_credential(&saved, "s3cret");

        assert_eq!(credential_for(&stored, &saved).as_deref(), Some("s3cret"));
        // Case and stray spaces in the host are the same proxy.
        assert_eq!(
            credential_for(&stored, &socks(" PROXY.corp ", 1080, "alice", None)).as_deref(),
            Some("s3cret")
        );
        // A different address, port or user is somewhere else entirely.
        assert_eq!(
            credential_for(&stored, &socks("1.2.3.4", 1080, "alice", None)),
            None
        );
        assert_eq!(
            credential_for(&stored, &socks("proxy.corp", 9050, "alice", None)),
            None
        );
        assert_eq!(
            credential_for(&stored, &socks("proxy.corp", 1080, "bob", None)),
            None
        );
    }

    #[test]
    fn an_unreadable_stored_credential_is_treated_as_none() {
        assert_eq!(
            credential_for("plain-old-password", &socks("h", 1, "u", None)),
            None
        );
    }

    #[test]
    fn every_mode_builds_a_client() {
        for mode in [ProxyMode::System, ProxyMode::None, ProxyMode::Socks5] {
            let mut c = socks("127.0.0.1", 1080, "u", Some("p"));
            c.mode = mode;
            assert!(builder_for(&c).unwrap().build().is_ok(), "{mode:?}");
        }
    }

    #[test]
    fn modes_serialize_as_plain_words_for_the_settings_screen() {
        assert_eq!(
            serde_json::to_string(&ProxyMode::Socks5).unwrap(),
            "\"socks5\""
        );
        assert_eq!(
            serde_json::from_str::<ProxyMode>("\"none\"").unwrap(),
            ProxyMode::None
        );
    }
}
