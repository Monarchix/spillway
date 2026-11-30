//! What a job is told *not* to download.
//!
//! Stored as exclusions rather than inclusions on purpose. A sync job re-scans
//! Drive every run, and new footage appears inside folders you already chose. An
//! inclusion list would silently ignore those; an exclusion list picks them up,
//! which is what someone syncing a shoot actually wants. Pure — no I/O.

use std::collections::HashSet;

/// Paths the user has deselected. A path excludes itself and everything under it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Exclusions {
    set: HashSet<String>,
}

impl Exclusions {
    pub fn new<I, S>(paths: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            set: paths
                .into_iter()
                .map(Into::into)
                .map(|p| normalize(&p))
                .filter(|p| !p.is_empty())
                .collect(),
        }
    }

    /// Whether this path is excluded, either directly or by an ancestor folder.
    pub fn excludes(&self, rel_path: &str) -> bool {
        if self.set.is_empty() {
            return false;
        }
        let path = normalize(rel_path);
        if self.set.contains(&path) {
            return true;
        }
        // Walk up the ancestors: "A/B/c.mp4" checks "A/B", then "A".
        let mut rest = path.as_str();
        while let Some(idx) = rest.rfind('/') {
            rest = &rest[..idx];
            if self.set.contains(rest) {
                return true;
            }
        }
        false
    }

    pub fn is_empty(&self) -> bool {
        self.set.is_empty()
    }

    pub fn len(&self) -> usize {
        self.set.len()
    }

    /// Sorted, so the stored form is stable and diffs stay readable.
    pub fn to_sorted_vec(&self) -> Vec<String> {
        let mut v: Vec<String> = self.set.iter().cloned().collect();
        v.sort();
        v
    }

    /// Drop entries already covered by an ancestor. Keeps the stored set minimal
    /// so unchecking a folder does not also persist each of its children.
    pub fn minimized(&self) -> Self {
        let mut kept: HashSet<String> = HashSet::new();
        for path in self.to_sorted_vec() {
            let covered = {
                let mut rest = path.as_str();
                let mut hit = false;
                while let Some(idx) = rest.rfind('/') {
                    rest = &rest[..idx];
                    if self.set.contains(rest) {
                        hit = true;
                        break;
                    }
                }
                hit
            };
            if !covered {
                kept.insert(path);
            }
        }
        Self { set: kept }
    }
}

/// Uniform separators and no leading/trailing slashes, so a path from the UI and
/// one from the scanner compare equal.
fn normalize(path: &str) -> String {
    path.replace('\\', "/").trim_matches('/').trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_excluded_by_default() {
        let e = Exclusions::default();
        assert!(!e.excludes("anything/at/all.mp4"));
        assert!(e.is_empty());
    }

    #[test]
    fn an_excluded_folder_covers_everything_beneath_it() {
        let e = Exclusions::new(["Drone"]);
        assert!(e.excludes("Drone"));
        assert!(e.excludes("Drone/clip.mp4"));
        assert!(e.excludes("Drone/Raw/deep/clip.mp4"));
        assert!(!e.excludes("Canon/clip.mp4"));
    }

    #[test]
    fn a_sibling_sharing_a_name_prefix_is_not_excluded() {
        // "Drone" must not swallow "DroneBackup" — a plain starts_with would.
        let e = Exclusions::new(["Drone"]);
        assert!(!e.excludes("DroneBackup/clip.mp4"));
        assert!(!e.excludes("Drone2/clip.mp4"));
    }

    #[test]
    fn individual_files_can_be_excluded() {
        let e = Exclusions::new(["Drone/._junk.mp4"]);
        assert!(e.excludes("Drone/._junk.mp4"));
        assert!(!e.excludes("Drone/real.mp4"));
    }

    #[test]
    fn separators_and_stray_slashes_are_normalized() {
        let e = Exclusions::new(["Drone\\Raw", "/Canon/"]);
        assert!(e.excludes("Drone/Raw/x.mp4"));
        assert!(e.excludes("Drone\\Raw\\x.mp4"));
        assert!(e.excludes("Canon/y.mp4"));
    }

    #[test]
    fn minimizing_drops_entries_an_ancestor_already_covers() {
        let e = Exclusions::new(["Drone", "Drone/Raw", "Drone/Raw/a.mp4", "Canon/b.mp4"]);
        let m = e.minimized();
        assert_eq!(m.to_sorted_vec(), vec!["Canon/b.mp4", "Drone"]);
        // Behaviour is unchanged by minimizing.
        assert!(m.excludes("Drone/Raw/a.mp4"));
        assert!(m.excludes("Canon/b.mp4"));
    }

    #[test]
    fn empty_and_whitespace_entries_are_ignored() {
        // A stray empty string would otherwise normalize to "" and, if matched
        // as an ancestor, exclude the entire job.
        let e = Exclusions::new(["", "   ", "/"]);
        assert!(e.is_empty());
        assert!(!e.excludes("anything.mp4"));
    }
}
