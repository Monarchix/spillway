//! Breadth-first enumeration of a Drive folder tree.
//!
//! Results stream out as they arrive so the size calculator shows a live tally
//! instead of freezing on a 50,000-file folder. Levels are fetched concurrently;
//! within a level, pagination is sequential because each page's token comes from
//! the previous response.

use std::collections::HashSet;

use futures::stream::{self, StreamExt};
use tokio_util::sync::CancellationToken;

use crate::drive::client::{DriveClient, DriveError};
use crate::drive::export;
use crate::drive::model::{DriveFile, DriveId};
use crate::fsops::paths::{sanitize_component, Taken};

/// How many folders are listed in parallel. Listing is cheap per request but
/// quota-weighted heavily (100 units), so this stays modest.
const LIST_CONCURRENCY: usize = 8;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanProgress {
    pub folders: u64,
    pub files: u64,
    /// Sum of known sizes. Google-native docs contribute nothing here.
    pub bytes: u64,
    /// Counted separately: their size is unknown until exported.
    pub google_docs: u64,
    /// Files Drive says we may see but not fetch.
    pub skipped_undownloadable: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedFile {
    pub file: DriveFile,
    /// Sanitized path relative to the output root, `/`-separated.
    pub rel_path: String,
    /// Carried down from the link, needed for pre-2021 shared content.
    pub resource_key: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Scan {
    pub files: Vec<ScannedFile>,
    pub progress: ScanProgress,
    /// Folders that failed to list, by path — reported rather than aborting the scan.
    pub errors: Vec<(String, String)>,
}

/// A folder still to be visited.
struct Pending {
    id: DriveId,
    rel_path: String,
    resource_key: Option<String>,
}

/// Walk `root` and everything beneath it.
///
/// `on_progress` is called as counts change so a UI can render a live tally.
pub async fn scan<F>(
    client: &DriveClient,
    root: &DriveId,
    root_resource_key: Option<&str>,
    on_progress: F,
) -> Result<Scan, DriveError>
where
    F: FnMut(ScanProgress),
{
    scan_cancellable(
        client,
        root,
        root_resource_key,
        on_progress,
        &CancellationToken::new(),
    )
    .await
}

/// As `scan`, but stoppable.
///
/// Enumerating a large tree takes minutes, during which Pause previously did
/// nothing at all — the token was only checked once the whole walk had finished.
pub async fn scan_cancellable<F>(
    client: &DriveClient,
    root: &DriveId,
    root_resource_key: Option<&str>,
    mut on_progress: F,
    cancel: &CancellationToken,
) -> Result<Scan, DriveError>
where
    F: FnMut(ScanProgress),
{
    let mut out = Scan::default();
    // Guards against both shortcut loops and a folder reachable by two paths.
    let mut visited: HashSet<DriveId> = HashSet::new();
    visited.insert(root.clone());

    let mut level = vec![Pending {
        id: root.clone(),
        rel_path: String::new(),
        resource_key: root_resource_key.map(str::to_string),
    }];

    while !level.is_empty() {
        // Checked per level rather than per request: a level is fetched as one
        // batch, so this is the first point where stopping is clean.
        if cancel.is_cancelled() {
            return Ok(out);
        }

        // Each future owns its inputs outright. Borrowing from `level` here instead
        // makes the closure higher-ranked over the borrow's lifetime, which the
        // compiler cannot prove is general enough once the future is boxed.
        let pending: Vec<_> = level
            .iter()
            .map(|p| (p.id.clone(), p.rel_path.clone(), p.resource_key.clone()))
            .collect();

        let results = stream::iter(pending.into_iter().map(|(id, rel_path, key)| async move {
            (rel_path, list_all_pages(client, &id, key.as_deref()).await)
        }))
        .buffer_unordered(LIST_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;

        let mut next: Vec<Pending> = Vec::new();

        for (rel_path, result) in results {
            let children = match result {
                Ok(c) => c,
                Err(e) => {
                    // One unreadable folder should not sink an otherwise good scan.
                    let label = if rel_path.is_empty() {
                        "/".to_string()
                    } else {
                        rel_path
                    };
                    out.errors.push((label, e.to_string()));
                    continue;
                }
            };

            // Collision suffixes are scoped to one folder, matching the filesystem.
            let mut taken = Taken::default();

            for child in children {
                let (effective, target_key) = resolve_shortcut(child);
                let safe = sanitize_component(&effective.name);
                let name = taken.claim(&safe);
                let child_path = if rel_path.is_empty() {
                    name
                } else {
                    format!("{rel_path}/{name}")
                };

                if export::is_folder(&effective.mime_type) {
                    let id = effective.drive_id();
                    if visited.insert(id.clone()) {
                        out.progress.folders += 1;
                        next.push(Pending {
                            id,
                            rel_path: child_path,
                            resource_key: target_key.or_else(|| effective.resource_key.clone()),
                        });
                    }
                    continue;
                }

                if !effective.can_download() && !export::is_google_native(&effective.mime_type) {
                    out.progress.skipped_undownloadable += 1;
                    continue;
                }

                if export::is_google_native(&effective.mime_type) {
                    match export::export_target(&effective.mime_type) {
                        Some(t) => {
                            out.progress.google_docs += 1;
                            let named = export::with_extension(&child_path, t.extension);
                            out.files.push(ScannedFile {
                                rel_path: named,
                                resource_key: target_key.or_else(|| effective.resource_key.clone()),
                                file: effective,
                            });
                        }
                        // Unexportable native types (forms, sites) have no local
                        // representation at all — count them as skipped, not lost.
                        None => out.progress.skipped_undownloadable += 1,
                    }
                    continue;
                }

                out.progress.files += 1;
                out.progress.bytes += effective.size.unwrap_or(0);
                out.files.push(ScannedFile {
                    rel_path: child_path,
                    resource_key: target_key.or_else(|| effective.resource_key.clone()),
                    file: effective,
                });
            }

            on_progress(out.progress);
        }

        level = next;
    }

    Ok(out)
}

/// Follow a shortcut to the file it points at, so the target's own id and type
/// are what get downloaded. Non-shortcuts pass through untouched.
fn resolve_shortcut(file: DriveFile) -> (DriveFile, Option<String>) {
    if !export::is_shortcut(&file.mime_type) {
        return (file, None);
    }
    let Some(details) = file.shortcut_details.clone() else {
        return (file, None);
    };
    let Some(target_id) = details.target_id else {
        return (file, None);
    };
    let mut resolved = file.clone();
    resolved.id = target_id;
    if let Some(mime) = details.target_mime_type {
        resolved.mime_type = mime;
    }
    // The shortcut's own name is kept: it is what the user sees in Drive.
    // Size and checksum belong to the target and are refetched on download.
    resolved.size = None;
    resolved.md5_checksum = None;
    (resolved, None)
}

/// Drain every page of one folder's children.
async fn list_all_pages(
    client: &DriveClient,
    parent: &DriveId,
    resource_key: Option<&str>,
) -> Result<Vec<DriveFile>, DriveError> {
    let mut all = Vec::new();
    let mut token: Option<String> = None;
    loop {
        let page = client
            .list_children(parent, token.as_deref(), resource_key)
            .await?;
        all.extend(page.files);
        match page.next_page_token {
            Some(t) if !t.is_empty() => token = Some(t),
            _ => break,
        }
    }
    Ok(all)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::drive::model::ShortcutDetails;

    fn file(id: &str, name: &str, mime: &str) -> DriveFile {
        DriveFile {
            id: id.into(),
            name: name.into(),
            mime_type: mime.into(),
            size: None,
            md5_checksum: None,
            modified_time: None,
            version: None,
            shortcut_details: None,
            capabilities: None,
            resource_key: None,
        }
    }

    #[test]
    fn shortcut_resolves_to_its_target_id_and_type() {
        let mut s = file("shortcut1", "My Video", export::SHORTCUT);
        s.shortcut_details = Some(ShortcutDetails {
            target_id: Some("realfile".into()),
            target_mime_type: Some("video/mp4".into()),
        });
        let (resolved, _) = resolve_shortcut(s);
        assert_eq!(resolved.id, "realfile");
        assert_eq!(resolved.mime_type, "video/mp4");
        // The visible name stays the shortcut's own.
        assert_eq!(resolved.name, "My Video");
    }

    #[test]
    fn shortcut_without_details_is_left_alone() {
        let s = file("shortcut1", "Broken", export::SHORTCUT);
        let (resolved, _) = resolve_shortcut(s);
        assert_eq!(resolved.id, "shortcut1");
    }

    #[test]
    fn ordinary_file_passes_through_unchanged() {
        let f = file("f1", "clip.mp4", "video/mp4");
        let (resolved, key) = resolve_shortcut(f.clone());
        assert_eq!(resolved, f);
        assert!(key.is_none());
    }
}
