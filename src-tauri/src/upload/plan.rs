//! Decide what an upload run has to do, from what is on disk and what is
//! already in the destination folder. Pure — no I/O.
//!
//! Every run compares against the destination rather than trusting a record of
//! past runs, for the same reason the download side re-scans Drive: the
//! destination changes under us. Someone deletes a file there, and it should go
//! back up; someone already put a file there, and it should not go up twice.

use std::collections::{BTreeSet, HashMap};

/// What is already in the destination, keyed by path relative to it.
#[derive(Debug, Clone, Default)]
pub struct RemoteIndex {
    /// Folder path → Drive id. The destination itself is the empty path.
    pub folders: HashMap<String, String>,
    /// File path → size. `None` for Google-native docs, which have no size and
    /// therefore never match a local file.
    pub files: HashMap<String, Option<u64>>,
}

/// A local file as the planner sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    pub rel_path: String,
    pub size: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UploadPlan {
    /// Files to send, in path order.
    pub to_upload: Vec<LocalFile>,
    /// Already present with the same name and size.
    pub already_there: Vec<LocalFile>,
    /// Folders to create before any file is sent, parents before children.
    pub folders_to_create: Vec<String>,
}

/// The folder holding `rel_path`, or the empty string at the top level.
pub fn parent_dir(rel_path: &str) -> &str {
    rel_path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// The last path component.
pub fn leaf(rel_path: &str) -> &str {
    rel_path.rsplit_once('/').map_or(rel_path, |(_, name)| name)
}

/// Every ancestor folder of a path, nearest last: `a/b/c.mp4` → `a`, `a/b`.
fn ancestors(rel_path: &str) -> impl Iterator<Item = &str> {
    rel_path
        .match_indices('/')
        .map(move |(i, _)| &rel_path[..i])
}

/// Build the plan.
///
/// "Already there" means same path and same size. Size alone cannot prove two
/// files identical, but hashing every local file before each run would read the
/// whole tree from disk just to decide not to upload it — and a same-named,
/// same-sized file in the destination is almost always the one we sent.
pub fn build(local: &[LocalFile], remote: &RemoteIndex) -> UploadPlan {
    let mut plan = UploadPlan::default();
    let mut needed: BTreeSet<&str> = BTreeSet::new();

    for file in local {
        match remote.files.get(&file.rel_path) {
            Some(Some(size)) if *size == file.size => plan.already_there.push(file.clone()),
            _ => {
                needed.extend(ancestors(&file.rel_path));
                plan.to_upload.push(file.clone());
            }
        }
    }

    // BTreeSet order puts "a" before "a/b", which is exactly the order in which
    // they have to be created — a child cannot be made before its parent exists.
    plan.folders_to_create = needed
        .into_iter()
        .filter(|dir| !remote.folders.contains_key(*dir))
        .map(str::to_string)
        .collect();
    plan.to_upload.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(rel: &str, size: u64) -> LocalFile {
        LocalFile {
            rel_path: rel.to_string(),
            size,
        }
    }

    fn remote(folders: &[&str], files: &[(&str, Option<u64>)]) -> RemoteIndex {
        let mut idx = RemoteIndex::default();
        idx.folders.insert(String::new(), "root".into());
        for f in folders {
            idx.folders.insert((*f).to_string(), format!("id-{f}"));
        }
        for (p, s) in files {
            idx.files.insert((*p).to_string(), *s);
        }
        idx
    }

    #[test]
    fn an_empty_destination_uploads_everything_and_creates_every_folder() {
        let plan = build(
            &[
                local("top.mp4", 1),
                local("A/B/deep.mp4", 2),
                local("A/x.mp4", 3),
            ],
            &remote(&[], &[]),
        );
        assert_eq!(plan.to_upload.len(), 3);
        assert_eq!(plan.folders_to_create, vec!["A", "A/B"]);
    }

    #[test]
    fn a_file_already_there_at_the_same_size_is_left_alone() {
        let plan = build(
            &[local("A/x.mp4", 100), local("A/y.mp4", 100)],
            &remote(&["A"], &[("A/x.mp4", Some(100))]),
        );
        assert_eq!(plan.already_there, vec![local("A/x.mp4", 100)]);
        assert_eq!(plan.to_upload, vec![local("A/y.mp4", 100)]);
        assert!(plan.folders_to_create.is_empty(), "A already exists");
    }

    #[test]
    fn a_same_named_file_of_a_different_size_goes_up_again() {
        // Most likely a half-finished upload by something else, or an older cut
        // of the same video. Either way the destination does not hold this file.
        let plan = build(&[local("x.mp4", 100)], &remote(&[], &[("x.mp4", Some(60))]));
        assert_eq!(plan.to_upload.len(), 1);
    }

    #[test]
    fn a_google_doc_never_counts_as_a_match() {
        let plan = build(
            &[local("notes.docx", 10)],
            &remote(&[], &[("notes.docx", None)]),
        );
        assert_eq!(plan.to_upload.len(), 1);
    }

    #[test]
    fn folders_are_created_parents_first_and_only_where_missing() {
        let plan = build(
            &[local("A/B/C/f.mp4", 1), local("A/Z/g.mp4", 1)],
            &remote(&["A"], &[]),
        );
        assert_eq!(plan.folders_to_create, vec!["A/B", "A/B/C", "A/Z"]);
    }

    #[test]
    fn a_folder_whose_files_are_all_present_is_not_created() {
        // Nothing to put in it, so creating it would only leave an empty folder.
        let plan = build(
            &[local("A/x.mp4", 5)],
            &remote(&[], &[("A/x.mp4", Some(5))]),
        );
        assert!(plan.folders_to_create.is_empty());
    }

    #[test]
    fn path_helpers_split_on_the_last_separator() {
        assert_eq!(parent_dir("A/B/c.mp4"), "A/B");
        assert_eq!(parent_dir("c.mp4"), "");
        assert_eq!(leaf("A/B/c.mp4"), "c.mp4");
        assert_eq!(leaf("c.mp4"), "c.mp4");
    }
}
