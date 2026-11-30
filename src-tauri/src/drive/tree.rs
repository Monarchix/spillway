//! Turn a flat scan into a folder tree with aggregate sizes.
//!
//! The scanner produces a flat list of paths because that is what the Drive API
//! gives back. Choosing what to download needs the opposite shape — a tree where
//! every folder knows how big it is. Pure — no I/O.

use serde::Serialize;

use crate::drive::list::ScannedFile;

/// Broad file category, used for the "select all video" style filters.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Folder,
    Video,
    Image,
    Audio,
    Document,
    Archive,
    Other,
}

const VIDEO: &[&str] = &[
    "mp4", "mov", "mkv", "avi", "m4v", "webm", "mts", "m2ts", "mxf", "braw", "r3d", "insv", "wmv",
    "flv", "mpg", "mpeg", "3gp", "prores",
];
const IMAGE: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "heic", "heif", "webp", "tif", "tiff", "bmp", "svg", "dng", "cr2",
    "cr3", "arw", "nef", "raf", "orf", "rw2", "psd",
];
const AUDIO: &[&str] = &[
    "mp3", "wav", "flac", "aac", "m4a", "ogg", "aiff", "aif", "wma", "opus",
];
const DOCUMENT: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "rtf", "csv", "odt",
];
const ARCHIVE: &[&str] = &["zip", "rar", "7z", "tar", "gz", "bz2", "xz", "iso"];

pub fn classify(name: &str) -> MediaKind {
    let ext = match name.rsplit_once('.') {
        Some((_, e)) => e.to_lowercase(),
        None => return MediaKind::Other,
    };
    let e = ext.as_str();
    if VIDEO.contains(&e) {
        MediaKind::Video
    } else if IMAGE.contains(&e) {
        MediaKind::Image
    } else if AUDIO.contains(&e) {
        MediaKind::Audio
    } else if DOCUMENT.contains(&e) {
        MediaKind::Document
    } else if ARCHIVE.contains(&e) {
        MediaKind::Archive
    } else {
        MediaKind::Other
    }
}

/// Sidecar files that other operating systems leave behind. They are real files
/// as far as Drive is concerned, but nobody wants them and they clutter a picker.
pub fn is_junk(name: &str) -> bool {
    // AppleDouble resource forks: a Mac upload leaves a "._" twin of every file.
    name.starts_with("._")
        || matches!(
            name.to_ascii_lowercase().as_str(),
            ".ds_store" | "thumbs.db" | "desktop.ini" | ".localized"
        )
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TreeNode {
    /// Path relative to the output root. Empty for the root node.
    pub path: String,
    pub name: String,
    pub is_folder: bool,
    /// Own size for a file; the sum of everything beneath for a folder.
    pub size: u64,
    /// Files beneath this node. 1 for a file.
    pub file_count: u64,
    pub kind: MediaKind,
    pub junk: bool,
    pub children: Vec<TreeNode>,
}

impl TreeNode {
    fn folder(path: &str, name: &str) -> Self {
        Self {
            path: path.to_string(),
            name: name.to_string(),
            is_folder: true,
            size: 0,
            file_count: 0,
            kind: MediaKind::Folder,
            junk: false,
            children: Vec::new(),
        }
    }
}

/// Build the tree. Folders that exist only as a path prefix are created implicitly,
/// so an empty intermediate directory still appears.
pub fn build(files: &[ScannedFile]) -> TreeNode {
    let mut root = TreeNode::folder("", "");

    for sf in files {
        let parts: Vec<&str> = sf.rel_path.split('/').filter(|p| !p.is_empty()).collect();
        let Some((file_name, folders)) = parts.split_last() else {
            continue;
        };

        let mut cursor = &mut root;
        let mut prefix = String::new();
        for folder in folders {
            if prefix.is_empty() {
                prefix = (*folder).to_string();
            } else {
                prefix = format!("{prefix}/{folder}");
            }
            // Look up by path rather than name: two folders can share a name at
            // different depths, and the path is what the exclusion set keys on.
            let idx = cursor
                .children
                .iter()
                .position(|c| c.is_folder && c.path == prefix);
            let idx = match idx {
                Some(i) => i,
                None => {
                    cursor.children.push(TreeNode::folder(&prefix, folder));
                    cursor.children.len() - 1
                }
            };
            cursor = &mut cursor.children[idx];
        }

        let size = sf.file.size.unwrap_or(0);
        cursor.children.push(TreeNode {
            path: sf.rel_path.clone(),
            name: (*file_name).to_string(),
            is_folder: false,
            size,
            file_count: 1,
            kind: classify(file_name),
            junk: is_junk(file_name),
            children: Vec::new(),
        });
    }

    aggregate(&mut root);
    sort(&mut root);
    root
}

/// Roll sizes and counts up from the leaves.
fn aggregate(node: &mut TreeNode) -> (u64, u64) {
    if !node.is_folder {
        return (node.size, 1);
    }
    let mut size = 0;
    let mut count = 0;
    for child in &mut node.children {
        let (s, c) = aggregate(child);
        size += s;
        count += c;
    }
    node.size = size;
    node.file_count = count;
    (size, count)
}

/// Folders first, then by name — the ordering every file manager uses, so the
/// picker matches what the user already expects from Explorer.
fn sort(node: &mut TreeNode) {
    node.children.sort_by(|a, b| {
        b.is_folder
            .cmp(&a.is_folder)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    for child in &mut node.children {
        sort(child);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::drive::model::DriveFile;

    fn scanned(path: &str, size: u64) -> ScannedFile {
        ScannedFile {
            rel_path: path.to_string(),
            resource_key: None,
            file: DriveFile {
                id: path.to_string(),
                name: path.rsplit('/').next().unwrap_or(path).to_string(),
                mime_type: "video/mp4".into(),
                size: Some(size),
                md5_checksum: None,
                modified_time: None,
                version: None,
                shortcut_details: None,
                capabilities: None,
                resource_key: None,
            },
        }
    }

    #[test]
    fn classifies_by_extension_case_insensitively() {
        assert_eq!(classify("clip.MP4"), MediaKind::Video);
        assert_eq!(classify("shot.braw"), MediaKind::Video);
        assert_eq!(classify("photo.dng"), MediaKind::Image);
        assert_eq!(classify("take.wav"), MediaKind::Audio);
        assert_eq!(classify("notes.pdf"), MediaKind::Document);
        assert_eq!(classify("bundle.zip"), MediaKind::Archive);
        assert_eq!(classify("mystery.xyz"), MediaKind::Other);
        assert_eq!(classify("README"), MediaKind::Other);
    }

    #[test]
    fn flags_the_sidecar_files_other_systems_leave_behind() {
        // A Mac upload produces one of these per real file — pure noise.
        assert!(is_junk("._DJI_0001.MP4"));
        assert!(is_junk(".DS_Store"));
        assert!(is_junk("Thumbs.db"));
        assert!(!is_junk("DJI_0001.MP4"));
        assert!(!is_junk("_important.mp4"));
    }

    #[test]
    fn builds_nested_folders_and_rolls_sizes_upward() {
        let files = vec![
            scanned("Drone/a.mp4", 100),
            scanned("Drone/b.mp4", 200),
            scanned("Drone/Raw/c.mp4", 400),
            scanned("top.mp4", 50),
        ];
        let tree = build(&files);

        assert_eq!(tree.size, 750);
        assert_eq!(tree.file_count, 4);

        let drone = tree.children.iter().find(|c| c.name == "Drone").unwrap();
        assert_eq!(drone.size, 700, "folder size must include nested folders");
        assert_eq!(drone.file_count, 3);

        let raw = drone.children.iter().find(|c| c.name == "Raw").unwrap();
        assert_eq!(raw.size, 400);
        assert_eq!(raw.path, "Drone/Raw");
    }

    #[test]
    fn folders_sort_before_files_then_alphabetically() {
        let files = vec![
            scanned("zeta.mp4", 1),
            scanned("alpha.mp4", 1),
            scanned("Beta/x.mp4", 1),
            scanned("Alpha/x.mp4", 1),
        ];
        let tree = build(&files);
        let order: Vec<&str> = tree.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(order, vec!["Alpha", "Beta", "alpha.mp4", "zeta.mp4"]);
    }

    #[test]
    fn same_folder_name_at_different_depths_stays_separate() {
        // Keyed by path, not name — otherwise these two would merge and the
        // exclusion set would deselect both at once.
        let files = vec![scanned("A/Raw/x.mp4", 10), scanned("B/Raw/y.mp4", 20)];
        let tree = build(&files);

        let a = tree.children.iter().find(|c| c.name == "A").unwrap();
        let b = tree.children.iter().find(|c| c.name == "B").unwrap();
        assert_eq!(a.children[0].path, "A/Raw");
        assert_eq!(b.children[0].path, "B/Raw");
        assert_eq!(a.size, 10);
        assert_eq!(b.size, 20);
    }

    #[test]
    fn an_empty_scan_yields_an_empty_root() {
        let tree = build(&[]);
        assert_eq!(tree.size, 0);
        assert_eq!(tree.file_count, 0);
        assert!(tree.children.is_empty());
    }
}
