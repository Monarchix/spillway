//! Credential storage in the Windows Credential Manager.
//!
//! Refresh tokens, the OAuth client secret, and the API key never touch a config
//! file on disk — they live in the OS credential vault, encrypted per-user.

use keyring::Entry;
use thiserror::Error;

const SERVICE: &str = "spillway.drive";
/// Where secrets lived when the app was called Siphon. Read once and copied over.
const LEGACY_SERVICE: &str = "siphon.drive";

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("credential store error: {0}")]
    Keyring(#[from] keyring::Error),
}

/// Which secret is being stored. A closed set rather than free-form strings, so a
/// typo in a key name cannot silently create a second, empty credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Secret {
    RefreshToken,
    ClientId,
    ClientSecret,
    ApiKey,
    /// The SOCKS5 proxy password. Here rather than in the settings row, with
    /// every other secret.
    ProxyPassword,
}

impl Secret {
    fn key(self) -> &'static str {
        match self {
            Secret::RefreshToken => "refresh_token",
            Secret::ClientId => "client_id",
            Secret::ClientSecret => "client_secret",
            Secret::ApiKey => "api_key",
            Secret::ProxyPassword => "proxy_password",
        }
    }
}

fn entry(secret: Secret) -> Result<Entry, StoreError> {
    Ok(Entry::new(SERVICE, secret.key())?)
}

pub fn set(secret: Secret, value: &str) -> Result<(), StoreError> {
    entry(secret)?.set_password(value)?;
    Ok(())
}

/// Read a secret. A missing entry is `Ok(None)`, not an error — "not signed in
/// yet" is an ordinary state, not a failure.
pub fn get(secret: Secret) -> Result<Option<String>, StoreError> {
    match entry(secret)?.get_password() {
        Ok(v) => Ok(Some(v)),
        Err(keyring::Error::NoEntry) => legacy_get(secret),
        Err(e) => Err(StoreError::Keyring(e)),
    }
}

/// Fall back to a secret saved under the old app name, and move it to the new
/// one so the next read finds it directly.
fn legacy_get(secret: Secret) -> Result<Option<String>, StoreError> {
    let old = Entry::new(LEGACY_SERVICE, secret.key())?;
    match old.get_password() {
        Ok(v) => {
            if set(secret, &v).is_ok() {
                let _ = old.delete_credential();
            }
            Ok(Some(v))
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(StoreError::Keyring(e)),
    }
}

pub fn delete(secret: Secret) -> Result<(), StoreError> {
    match entry(secret)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(StoreError::Keyring(e)),
    }
}

/// Whether a full OAuth client has been configured by the setup wizard.
pub fn has_client_credentials() -> bool {
    matches!(get(Secret::ClientId), Ok(Some(id)) if !id.is_empty())
        && matches!(get(Secret::ClientSecret), Ok(Some(s)) if !s.is_empty())
}

pub fn is_signed_in() -> bool {
    matches!(get(Secret::RefreshToken), Ok(Some(t)) if !t.is_empty())
}

/// Forget everything — used by "Sign out" and by the wizard's reset.
pub fn clear_all() -> Result<(), StoreError> {
    for s in [
        Secret::RefreshToken,
        Secret::ClientId,
        Secret::ClientSecret,
        Secret::ApiKey,
        Secret::ProxyPassword,
    ] {
        delete(s)?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn secret_keys_are_distinct() {
        let keys = [
            Secret::RefreshToken.key(),
            Secret::ClientId.key(),
            Secret::ClientSecret.key(),
            Secret::ApiKey.key(),
        ];
        let unique: std::collections::HashSet<_> = keys.iter().collect();
        assert_eq!(unique.len(), keys.len(), "two secrets share a storage key");
    }

    /// Touches the real Windows credential vault, so it is opt-in via
    /// `cargo test -- --ignored` rather than part of the default run.
    #[test]
    #[ignore]
    fn round_trips_a_secret_through_the_vault() {
        set(Secret::ApiKey, "test-value").unwrap();
        assert_eq!(get(Secret::ApiKey).unwrap().as_deref(), Some("test-value"));
        delete(Secret::ApiKey).unwrap();
        assert_eq!(get(Secret::ApiKey).unwrap(), None);
    }
}
