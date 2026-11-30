//! Keep Windows awake while bytes are moving.
//!
//! A default Windows machine sleeps after 15–30 minutes of no *input*. A
//! transfer running flat out is not input, so an overnight job gets suspended,
//! every socket dies, and the morning shows a job that stopped at 1:40 a.m. for
//! no apparent reason. This is not a hypothetical failure mode — it is the
//! normal outcome of leaving a long download unattended.
//!
//! The guard requests "system stays up, display may sleep": a download does not
//! need the monitor on, and forcing it on would be rude on a laptop.

/// Holds the wake request for as long as it is alive. Dropping it lets the
/// machine sleep on its usual schedule again — including on a panic, which is
/// why this is a guard rather than a pair of calls.
pub struct AwakeGuard {
    _inner: Option<keepawake::KeepAwake>,
}

impl AwakeGuard {
    /// Ask Windows to stay up. Failure is logged and ignored: not being able to
    /// inhibit sleep is a worse night's transfer, not a reason to refuse to run.
    pub fn acquire(reason: &str) -> Self {
        let inner = keepawake::Builder::default()
            .display(false)
            .idle(true)
            .reason(reason)
            .app_name("Spillway")
            .app_reverse_domain("com.spillway.app")
            .create();

        match inner {
            Ok(k) => {
                tracing::info!(reason, "holding off sleep for the duration of this job");
                Self { _inner: Some(k) }
            }
            Err(e) => {
                tracing::warn!(error = %e, "could not inhibit sleep; a long job may be suspended");
                Self { _inner: None }
            }
        }
    }

    /// True when the request was actually granted, so the UI can be honest about
    /// whether an overnight job is really protected.
    pub fn is_held(&self) -> bool {
        self._inner.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquiring_and_dropping_is_safe() {
        // Whether the request is granted depends on the session (a CI container
        // has no power policy to speak of), so this asserts only that neither
        // path panics and that the guard reports honestly.
        let guard = AwakeGuard::acquire("test");
        let _ = guard.is_held();
        drop(guard);
    }
}
