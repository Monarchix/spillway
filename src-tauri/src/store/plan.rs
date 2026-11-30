//! The sync decision table: given what Drive has and what the manifest recorded,
//! decide what to do with one file. Pure — no I/O, no network.
//!
//! Additive mode: nothing here ever returns a "delete". Files that vanish from
//! Drive are reported by the caller and left alone on disk.

use crate::drive::model::DriveId;

/// A file as Drive currently describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFile {
    pub id: DriveId,
    /// Path relative to the job's output root, using `/` separators.
    pub rel_path: String,
    /// Absent for Google-native docs, which have no byte size until exported.
    pub size: Option<u64>,
    /// Absent for Google-native docs and some shortcuts.
    pub md5: Option<String>,
    pub modified: String,
}

/// What the manifest recorded the last time this file was downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestEntry {
    pub id: DriveId,
    pub rel_path: String,
    pub size: u64,
    pub md5: Option<String>,
    pub modified: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncAction {
    /// Already present and current — transfer nothing.
    Skip,
    /// Same file id at a new path: rename locally instead of re-downloading.
    Move { from: String },
    /// Never seen before.
    Download,
    /// Content changed on Drive. The old copy is kept, not destroyed.
    Redownload { supersede: String },
    /// Identical content already exists elsewhere in the library — hardlink it.
    Dedup { source: String },
}

/// Decide the action for one remote file.
///
/// `existing_with_same_md5` is the caller's lookup into the library-wide content
/// index; passing it in rather than a callback keeps this function trivially testable.
pub fn decide(
    remote: &RemoteFile,
    entry: Option<&ManifestEntry>,
    existing_with_same_md5: Option<&str>,
) -> SyncAction {
    match entry {
        Some(e) => {
            // Both checksums known and different means a genuinely new version.
            // Path changes are irrelevant here: the new content has to come down
            // regardless, and the old copy is preserved under a superseded name.
            if let (Some(remote_md5), Some(local_md5)) = (&remote.md5, &e.md5) {
                if remote_md5 != local_md5 {
                    return SyncAction::Redownload {
                        supersede: e.rel_path.clone(),
                    };
                }
            } else if remote.modified != e.modified {
                // Google-native exports have no md5, so modifiedTime is the only signal.
                return SyncAction::Redownload {
                    supersede: e.rel_path.clone(),
                };
            }

            if e.rel_path != remote.rel_path {
                SyncAction::Move {
                    from: e.rel_path.clone(),
                }
            } else {
                SyncAction::Skip
            }
        }
        None => match existing_with_same_md5 {
            Some(source) => SyncAction::Dedup {
                source: source.to_string(),
            },
            None => SyncAction::Download,
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn remote(path: &str, md5: Option<&str>, modified: &str) -> RemoteFile {
        RemoteFile {
            id: DriveId::new("id1"),
            rel_path: path.to_string(),
            size: Some(10),
            md5: md5.map(str::to_string),
            modified: modified.to_string(),
        }
    }

    fn entry(path: &str, md5: Option<&str>, modified: &str) -> ManifestEntry {
        ManifestEntry {
            id: DriveId::new("id1"),
            rel_path: path.to_string(),
            size: 10,
            md5: md5.map(str::to_string),
            modified: modified.to_string(),
        }
    }

    #[test]
    fn unchanged_file_at_same_path_is_skipped() {
        let r = remote("a/b.txt", Some("abc"), "t1");
        let e = entry("a/b.txt", Some("abc"), "t1");
        assert_eq!(decide(&r, Some(&e), None), SyncAction::Skip);
    }

    #[test]
    fn same_content_at_new_path_moves_instead_of_downloading() {
        let r = remote("new/b.txt", Some("abc"), "t1");
        let e = entry("old/b.txt", Some("abc"), "t1");
        assert_eq!(
            decide(&r, Some(&e), None),
            SyncAction::Move {
                from: "old/b.txt".to_string()
            }
        );
    }

    #[test]
    fn changed_checksum_redownloads_and_preserves_the_old_copy() {
        let r = remote("a/b.txt", Some("def"), "t2");
        let e = entry("a/b.txt", Some("abc"), "t1");
        assert_eq!(
            decide(&r, Some(&e), None),
            SyncAction::Redownload {
                supersede: "a/b.txt".to_string()
            }
        );
    }

    #[test]
    fn moved_and_changed_prefers_redownload() {
        // Content differs, so bytes must come down regardless of the path change.
        let r = remote("new/b.txt", Some("def"), "t2");
        let e = entry("old/b.txt", Some("abc"), "t1");
        assert_eq!(
            decide(&r, Some(&e), None),
            SyncAction::Redownload {
                supersede: "old/b.txt".to_string()
            }
        );
    }

    #[test]
    fn google_doc_without_md5_falls_back_to_modified_time() {
        let unchanged = decide(
            &remote("a/d.docx", None, "t1"),
            Some(&entry("a/d.docx", None, "t1")),
            None,
        );
        assert_eq!(unchanged, SyncAction::Skip);

        let changed = decide(
            &remote("a/d.docx", None, "t2"),
            Some(&entry("a/d.docx", None, "t1")),
            None,
        );
        assert_eq!(
            changed,
            SyncAction::Redownload {
                supersede: "a/d.docx".to_string()
            }
        );
    }

    #[test]
    fn unknown_file_downloads() {
        let r = remote("a/b.txt", Some("abc"), "t1");
        assert_eq!(decide(&r, None, None), SyncAction::Download);
    }

    #[test]
    fn unknown_file_with_identical_content_elsewhere_is_deduped() {
        let r = remote("a/b.txt", Some("abc"), "t1");
        assert_eq!(
            decide(&r, None, Some("other/job/c.txt")),
            SyncAction::Dedup {
                source: "other/job/c.txt".to_string()
            }
        );
    }

    #[test]
    fn known_file_never_dedups_even_if_content_matches_elsewhere() {
        // A tracked file at its expected path must stay a real file, not become
        // a hardlink to some other job's copy that a later sync could supersede.
        let r = remote("a/b.txt", Some("abc"), "t1");
        let e = entry("a/b.txt", Some("abc"), "t1");
        assert_eq!(decide(&r, Some(&e), Some("other/c.txt")), SyncAction::Skip);
    }
}
