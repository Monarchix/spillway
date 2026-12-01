//! Verify what is on disk against what the manifest claims, and queue the
//! damage for re-download.
//!
//! The manifest records intent; the disk records reality, and they drift. A file
//! deleted by hand, truncated by a full volume, or corrupted by a bad cable is
//! still "complete" as far as a re-sync is concerned, so it is silently skipped
//! forever. This is the only way to find that out short of re-downloading
//! everything.

use std::path::{Path, PathBuf};

use serde::Serialize;

/// Why a file failed verification. Kept separate because they mean different
/// things to the person reading the report — a missing file was probably deleted
/// on purpose, a truncated one never finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Damage {
    Missing,
    WrongSize,
    Corrupt,
}

impl Damage {
    pub fn as_str(self) -> &'static str {
        match self {
            Damage::Missing => "missing from disk",
            Damage::WrongSize => "wrong size on disk",
            Damage::Corrupt => "checksum does not match Drive",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DamagedFile {
    pub rel_path: String,
    pub damage: Damage,
    pub expected_size: u64,
    pub actual_size: u64,
}

/// One file's recorded truth, as the checker needs it.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub file_id: i64,
    pub rel_path: String,
    pub size: u64,
    pub md5: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RepairReport {
    pub checked: u64,
    pub ok: u64,
    pub damaged: Vec<DamagedFile>,
    /// True when checksums were compared rather than sizes alone.
    pub deep: bool,
}

/// Decide a single file's fate from facts already gathered.
///
/// Split out from the I/O so the decision table is testable without a disk: this
/// is where an off-by-one turns into "re-download 794 GB".
pub fn classify(expected: u64, actual: Option<u64>, md5_matches: Option<bool>) -> Option<Damage> {
    let Some(actual) = actual else {
        return Some(Damage::Missing);
    };
    if actual != expected {
        return Some(Damage::WrongSize);
    }
    // Only consulted when the caller actually computed it. `None` means "not
    // checked", which must not read as "failed".
    match md5_matches {
        Some(false) => Some(Damage::Corrupt),
        _ => None,
    }
}

fn abs_path(root: &Path, rel: &str) -> PathBuf {
    root.join(&*crate::fsops::paths::native_rel(rel))
}

/// Check every candidate, reporting progress as it goes.
///
/// `deep` hashes file contents, which reads every byte — on a large library that
/// is an hours-long disk-bound pass, so it is opt-in. The size-only default
/// still catches deleted and truncated files, which is the overwhelming majority
/// of real damage.
pub async fn verify_files<F>(
    root: &Path,
    candidates: &[Candidate],
    deep: bool,
    cancel: &tokio_util::sync::CancellationToken,
    mut on_progress: F,
) -> RepairReport
where
    F: FnMut(u64, u64),
{
    let mut report = RepairReport {
        deep,
        ..Default::default()
    };
    let total = candidates.len() as u64;

    for c in candidates {
        if cancel.is_cancelled() {
            break;
        }
        let path = abs_path(root, &c.rel_path);
        let actual = tokio::fs::metadata(&path).await.ok().map(|m| m.len());

        // Hashing a file whose size is already wrong tells us nothing new and
        // costs a full read, so the cheap check gates the expensive one.
        let md5_matches = match (deep, actual, &c.md5) {
            (true, Some(a), Some(expected)) if a == c.size => {
                crate::engine::verify::md5_file(&path)
                    .await
                    .ok()
                    .map(|got| got.eq_ignore_ascii_case(expected))
            }
            _ => None,
        };

        match classify(c.size, actual, md5_matches) {
            Some(damage) => report.damaged.push(DamagedFile {
                rel_path: c.rel_path.clone(),
                damage,
                expected_size: c.size,
                actual_size: actual.unwrap_or(0),
            }),
            None => report.ok += 1,
        }

        report.checked += 1;
        on_progress(report.checked, total);
    }

    report
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_is_not_there_is_missing() {
        assert_eq!(classify(100, None, None), Some(Damage::Missing));
    }

    #[test]
    fn a_short_file_is_wrong_size() {
        assert_eq!(classify(100, Some(60), None), Some(Damage::WrongSize));
        assert_eq!(classify(100, Some(140), None), Some(Damage::WrongSize));
    }

    #[test]
    fn a_matching_size_with_no_checksum_check_passes() {
        // The size-only pass must not report every file as corrupt just because
        // it declined to hash them.
        assert_eq!(classify(100, Some(100), None), None);
    }

    #[test]
    fn a_matching_size_with_a_failing_checksum_is_corrupt() {
        assert_eq!(classify(100, Some(100), Some(false)), Some(Damage::Corrupt));
    }

    #[test]
    fn a_matching_size_and_checksum_passes() {
        assert_eq!(classify(100, Some(100), Some(true)), None);
    }

    #[test]
    fn an_empty_file_that_should_be_empty_is_fine() {
        assert_eq!(classify(0, Some(0), None), None);
    }

    #[tokio::test]
    async fn verifies_a_real_folder_and_finds_the_damage() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("good.bin"), b"12345").unwrap();
        std::fs::write(root.join("short.bin"), b"1").unwrap();

        let candidates = vec![
            Candidate {
                file_id: 1,
                rel_path: "good.bin".into(),
                size: 5,
                md5: None,
            },
            Candidate {
                file_id: 2,
                rel_path: "short.bin".into(),
                size: 5,
                md5: None,
            },
            Candidate {
                file_id: 3,
                rel_path: "gone.bin".into(),
                size: 5,
                md5: None,
            },
        ];

        let cancel = tokio_util::sync::CancellationToken::new();
        let report = verify_files(root, &candidates, false, &cancel, |_, _| {}).await;

        assert_eq!((report.checked, report.ok), (3, 1));
        assert_eq!(report.damaged.len(), 2);
        assert_eq!(report.damaged[0].damage, Damage::WrongSize);
        assert_eq!(report.damaged[1].damage, Damage::Missing);
    }

    #[tokio::test]
    async fn cancelling_stops_the_walk_partway() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();

        let candidates = vec![Candidate {
            file_id: 1,
            rel_path: "a".into(),
            size: 1,
            md5: None,
        }];
        let report = verify_files(dir.path(), &candidates, false, &cancel, |_, _| {}).await;
        assert_eq!(
            report.checked, 0,
            "a cancelled verify still walked the tree"
        );
    }

    #[tokio::test]
    async fn deep_verify_catches_a_file_with_the_right_size_but_wrong_bytes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.bin"), b"hello").unwrap();

        let candidates = vec![Candidate {
            file_id: 1,
            rel_path: "a.bin".into(),
            // md5("hello") is 5d41402a..., so this is deliberately not it.
            md5: Some("00000000000000000000000000000000".into()),
            size: 5,
        }];
        let cancel = tokio_util::sync::CancellationToken::new();

        let shallow = verify_files(dir.path(), &candidates, false, &cancel, |_, _| {}).await;
        assert_eq!(shallow.ok, 1, "a size-only pass should not read contents");

        let deep = verify_files(dir.path(), &candidates, true, &cancel, |_, _| {}).await;
        assert_eq!(deep.damaged.len(), 1);
        assert_eq!(deep.damaged[0].damage, Damage::Corrupt);
    }
}
