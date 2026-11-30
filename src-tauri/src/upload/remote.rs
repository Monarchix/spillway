//! Index what is already in the destination folder.
//!
//! Separate from the download-side scanner on purpose. That one renames things
//! to be safe on Windows and throws folder ids away once it has walked them;
//! here the names must be exactly what Drive holds, because they are compared
//! against local names, and the folder ids are the whole point — they are where
//! new files go.

use std::collections::VecDeque;

use tokio_util::sync::CancellationToken;

use crate::drive::client::{DriveClient, DriveError, FOLDER_MIME};
use crate::drive::model::DriveId;
use crate::upload::plan::RemoteIndex;

/// Walk `root` and everything beneath it.
///
/// Returns `Ok(None)` when cancelled, so a Pause during a long walk is not
/// mistaken for an empty destination — which would re-upload everything.
pub async fn index(
    client: &DriveClient,
    root: &DriveId,
    cancel: &CancellationToken,
) -> Result<Option<RemoteIndex>, DriveError> {
    let mut idx = RemoteIndex::default();
    idx.folders.insert(String::new(), root.as_str().to_string());

    let mut queue: VecDeque<(DriveId, String)> = VecDeque::new();
    queue.push_back((root.clone(), String::new()));

    while let Some((id, rel)) = queue.pop_front() {
        let mut token: Option<String> = None;
        loop {
            if cancel.is_cancelled() {
                return Ok(None);
            }
            let page = client.list_children(&id, token.as_deref(), None).await?;
            for f in page.files {
                let path = if rel.is_empty() {
                    f.name.clone()
                } else {
                    format!("{rel}/{}", f.name)
                };
                if f.mime_type == FOLDER_MIME {
                    // Drive allows two folders with the same name side by side.
                    // The first one wins; files are only ever added, so choosing
                    // consistently matters more than choosing cleverly.
                    if !idx.folders.contains_key(&path) {
                        idx.folders.insert(path.clone(), f.id.clone());
                        queue.push_back((DriveId::new(f.id), path));
                    }
                } else {
                    idx.files.entry(path).or_insert(f.size);
                }
            }
            match page.next_page_token {
                Some(t) => token = Some(t),
                None => break,
            }
        }
    }
    Ok(Some(idx))
}
