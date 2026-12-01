//! Index what is already on disk.
//!
//! Answers "which of these have I got already?" before a byte is transferred.
//! Useful when a folder was partly fetched by something else, or by an earlier
//! run whose bookkeeping was lost — the manifest cannot know about either.

use std::path::{Path, PathBuf};

use serde::Serialize;

/// A file found under the chosen folder.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LocalEntry {
    /// Path relative to the scanned root, `/`-separated to match Drive paths.
    pub rel: String,
    pub name: String,
    pub size: u64,
}

/// Folders that are ours or the operating system's, never the user's content.
fn is_ignored_dir(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        ".spillway" | ".siphon" | "$recycle.bin" | "system volume information"
    )
}

/// Walk `root` and list every file beneath it.
///
/// Iterative rather than recursive: a deep tree should not depend on stack size.
/// Unreadable subfolders are skipped rather than failing the whole scan — a
/// permission-denied folder somewhere should not cost you the entire index.
pub fn scan_folder(root: &Path) -> std::io::Result<Vec<LocalEntry>> {
    if !root.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} is not a folder", root.display()),
        ));
    }

    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();

            if file_type.is_dir() {
                if !is_ignored_dir(&name) {
                    stack.push(path);
                }
                continue;
            }
            // Symlinks are left alone: following them can escape the root
            // entirely, and can loop.
            if !file_type.is_file() {
                continue;
            }

            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            out.push(LocalEntry {
                rel: rel.to_string_lossy().replace('\\', "/"),
                name,
                size,
            });
        }
    }

    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

/// The folder that contains every one of `files`, and each file's path beneath it.
///
/// Files picked one by one can live in different folders; an upload needs a
/// single root to hang relative paths from, so this finds the deepest folder they
/// share. Files on different drives share nothing, and are refused.
pub fn common_root(files: &[PathBuf]) -> Result<(PathBuf, Vec<String>), String> {
    let mut parents = files.iter().map(|f| f.parent());
    let mut root: PathBuf = match parents.next() {
        Some(Some(p)) => p.to_path_buf(),
        _ => return Err("Choose at least one file.".into()),
    };
    for parent in parents {
        let Some(parent) = parent else {
            return Err("One of the chosen files has no folder.".into());
        };
        while !parent.starts_with(&root) {
            if !root.pop() {
                return Err("Choose files from the same drive.".into());
            }
        }
    }
    // Popping a drive letter's folder leaves the prefix alone ("D:\"), which is a
    // valid root; popping past it leaves an empty path, which is not.
    if root.as_os_str().is_empty() {
        return Err("Choose files from the same drive.".into());
    }

    let mut rels = Vec::with_capacity(files.len());
    for f in files {
        let rel = f
            .strip_prefix(&root)
            .map_err(|_| "Choose files from the same drive.".to_string())?;
        rels.push(rel.to_string_lossy().replace('\\', "/"));
    }
    Ok((root, rels))
}

/// Measure exactly the files named, without walking their folder.
///
/// The folder holding a picked file can be enormous (a Downloads folder, a camera
/// card); scanning it to then throw almost everything away would be slow for no
/// reason. A path that is gone or is not a regular file is dropped — the upload
/// then reports what it actually had to work with.
pub fn stat_files(root: &Path, rels: &[String]) -> Vec<LocalEntry> {
    let mut out: Vec<LocalEntry> = rels
        .iter()
        .filter_map(|rel| {
            let meta = std::fs::symlink_metadata(root.join(&*crate::fsops::paths::native_rel(rel)))
                .ok()?;
            if !meta.is_file() {
                return None;
            }
            let name = rel.rsplit('/').next().unwrap_or(rel).to_string();
            Some(LocalEntry {
                rel: rel.clone(),
                name,
                size: meta.len(),
            })
        })
        .collect();
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn files_in_one_folder_share_it_as_the_root() {
        let files = [
            PathBuf::from("D:\\Shoot\\a.mp4"),
            PathBuf::from("D:\\Shoot\\b.mp4"),
        ];
        let (root, rels) = common_root(&files).unwrap();
        assert_eq!(root, PathBuf::from("D:\\Shoot"));
        assert_eq!(rels, vec!["a.mp4", "b.mp4"]);
    }

    #[cfg(not(windows))]
    #[test]
    fn files_share_their_deepest_common_folder_on_unix() {
        let files = [
            PathBuf::from("/Shoot/Day1/a.mp4"),
            PathBuf::from("/Shoot/Day2/b.mp4"),
            PathBuf::from("/Shoot/c.mp4"),
        ];
        let (root, rels) = common_root(&files).unwrap();
        assert_eq!(root, PathBuf::from("/Shoot"));
        assert_eq!(rels, vec!["Day1/a.mp4", "Day2/b.mp4", "c.mp4"]);
    }

    #[cfg(windows)]
    #[test]
    fn files_in_different_folders_share_their_deepest_common_folder() {
        let files = [
            PathBuf::from("D:\\Shoot\\Day1\\a.mp4"),
            PathBuf::from("D:\\Shoot\\Day2\\b.mp4"),
            PathBuf::from("D:\\Shoot\\c.mp4"),
        ];
        let (root, rels) = common_root(&files).unwrap();
        assert_eq!(root, PathBuf::from("D:\\Shoot"));
        assert_eq!(rels, vec!["Day1/a.mp4", "Day2/b.mp4", "c.mp4"]);
    }

    #[cfg(windows)]
    #[test]
    fn files_on_different_drives_are_refused() {
        let files = [PathBuf::from("D:\\a.mp4"), PathBuf::from("E:\\b.mp4")];
        assert!(common_root(&files).is_err());
    }

    #[test]
    fn no_files_is_an_error() {
        assert!(common_root(&[]).is_err());
    }

    #[test]
    fn stat_files_measures_named_files_and_drops_missing_ones() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.mp4", b"aaa");
        write(dir.path(), "Sub/b.mp4", b"bbbb");
        write(dir.path(), "other.mp4", b"not asked for");

        let got = stat_files(
            dir.path(),
            &["Sub/b.mp4".into(), "a.mp4".into(), "gone.mp4".into()],
        );
        let seen: Vec<(&str, u64)> = got.iter().map(|e| (e.rel.as_str(), e.size)).collect();
        assert_eq!(seen, vec![("Sub/b.mp4", 4), ("a.mp4", 3)]);
    }

    fn write(root: &Path, rel: &str, bytes: &[u8]) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn lists_files_with_drive_style_relative_paths() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "top.mp4", b"aaa");
        write(dir.path(), "Drone/clip.mp4", b"bbbb");
        write(dir.path(), "Drone/Raw/deep.mp4", b"ccccc");

        let found = scan_folder(dir.path()).unwrap();
        let rels: Vec<&str> = found.iter().map(|e| e.rel.as_str()).collect();
        assert_eq!(
            rels,
            vec!["Drone/Raw/deep.mp4", "Drone/clip.mp4", "top.mp4"]
        );

        let deep = found.iter().find(|e| e.name == "deep.mp4").unwrap();
        assert_eq!(deep.size, 5);
        // Separators must match the Drive side or nothing will ever compare equal.
        assert!(!deep.rel.contains('\\'));
    }

    #[test]
    fn skips_our_own_working_folder() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "keep.mp4", b"a");
        write(dir.path(), ".spillway/tmp/abc.part", b"partial");

        let found = scan_folder(dir.path()).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rel, "keep.mp4");
    }

    #[test]
    fn an_empty_folder_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(scan_folder(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn a_missing_folder_reports_clearly() {
        let err = scan_folder(Path::new("Z:\\definitely\\not\\here")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }
}
