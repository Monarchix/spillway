//! Move a job's output folder.
//!
//! Because the manifest stores paths relative to a single root, relocation is one
//! database update plus the physical move. On the same volume that move is an
//! instant rename regardless of how many terabytes sit underneath it.

use std::path::{Path, PathBuf};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum RelocateError {
    #[error("destination already exists: {0}")]
    DestinationExists(PathBuf),
    #[error("cannot move a folder into itself: {0}")]
    IntoItself(PathBuf),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// How the move will be carried out, decided before anything is touched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// Same volume — an atomic rename, effectively instant.
    Rename,
    /// Different volume — every byte is copied, then the source is removed.
    CopyThenDelete,
}

/// Windows volume letter, uppercased. `None` for UNC paths, which are treated as
/// cross-volume because a rename across shares is not guaranteed.
fn volume_of(path: &Path) -> Option<char> {
    let s = path.to_string_lossy();
    let mut chars = s.chars();
    let first = chars.next()?;
    if chars.next() == Some(':') && first.is_ascii_alphabetic() {
        Some(first.to_ascii_uppercase())
    } else {
        None
    }
}

pub fn strategy_for(from: &Path, to: &Path) -> Strategy {
    match (volume_of(from), volume_of(to)) {
        (Some(a), Some(b)) if a == b => Strategy::Rename,
        // macOS has no drive letters, so ask the file system which device each
        // side is on. Without this every move on a Mac copied every byte, which
        // on one disk also needs the whole library's size free a second time.
        #[cfg(unix)]
        (None, None) if same_device(from, to) => Strategy::Rename,
        _ => Strategy::CopyThenDelete,
    }
}

/// Whether `from` and the place `to` will be created in sit on one device.
/// `to` does not exist yet, so its nearest existing parent stands in for it.
/// Anything unreadable counts as different: copying is slow but always works.
#[cfg(unix)]
fn same_device(from: &Path, to: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Some(existing) = to.ancestors().find(|p| p.exists()) else {
        return false;
    };
    match (std::fs::metadata(from), std::fs::metadata(existing)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

/// Reject moves that would nest a folder inside itself, which would otherwise
/// recurse forever during the copy.
pub fn validate(from: &Path, to: &Path) -> Result<(), RelocateError> {
    let from_norm = from.to_string_lossy().to_lowercase().replace('/', "\\");
    let to_norm = to.to_string_lossy().to_lowercase().replace('/', "\\");

    if to_norm == from_norm {
        return Err(RelocateError::IntoItself(to.to_path_buf()));
    }
    if to_norm.starts_with(&format!("{}\\", from_norm.trim_end_matches('\\'))) {
        return Err(RelocateError::IntoItself(to.to_path_buf()));
    }
    Ok(())
}

/// Move `from` to `to`. The caller updates the manifest root afterwards, and must
/// have stopped any running job first — this does not check.
pub async fn relocate(from: &Path, to: &Path) -> Result<Strategy, RelocateError> {
    validate(from, to)?;
    if tokio::fs::try_exists(to).await.unwrap_or(false) {
        return Err(RelocateError::DestinationExists(to.to_path_buf()));
    }
    if let Some(parent) = to.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let strategy = strategy_for(from, to);
    match strategy {
        Strategy::Rename => {
            // A cross-volume rename fails with a specific error; fall back rather
            // than surfacing it, since the user asked for a move either way.
            if tokio::fs::rename(from, to).await.is_ok() {
                return Ok(Strategy::Rename);
            }
            copy_tree(from, to).await?;
            tokio::fs::remove_dir_all(from).await?;
            Ok(Strategy::CopyThenDelete)
        }
        Strategy::CopyThenDelete => {
            copy_tree(from, to).await?;
            // Only after every byte is safely at the destination.
            tokio::fs::remove_dir_all(from).await?;
            Ok(Strategy::CopyThenDelete)
        }
    }
}

/// What `copy_into` did, for the message shown afterwards.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CopyStats {
    pub copied_files: u64,
    pub copied_bytes: u64,
    /// Already at the destination with the same size, so left alone.
    pub kept_files: u64,
}

/// Copy everything under `from` into `to` and leave `from` exactly as it was.
///
/// This is the "change destination" path: the user keeps the old folder, so
/// nothing is ever removed from it. Unlike `relocate`, `to` may already exist —
/// a file there with the same size is assumed to be the same file and skipped,
/// so pointing at a folder that was half-filled by an earlier attempt picks up
/// where it stopped. Each file is written as `<name>.spillway-copy` and renamed
/// into place, so an interrupted copy never leaves a short file that a later
/// run would mistake for a finished one. `.spillway\*.part` files come along too,
/// which is what lets a paused download resume mid-file at the new location.
pub async fn copy_into<F>(
    from: &Path,
    to: &Path,
    mut on_progress: F,
) -> Result<CopyStats, RelocateError>
where
    F: FnMut(u64, u64, u64),
{
    validate(from, to)?;

    // Sized up front so the progress bar has a real denominator.
    let mut files: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
    let mut stack = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((src_dir, dst_dir)) = stack.pop() {
        let mut entries = tokio::fs::read_dir(&src_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let src = entry.path();
            let dst = dst_dir.join(entry.file_name());
            let ft = entry.file_type().await?;
            if ft.is_dir() {
                stack.push((src, dst));
            } else if ft.is_file() {
                // A copy left over from an interrupted change is never a source.
                if src.extension().is_some_and(|e| e == "spillway-copy") {
                    continue;
                }
                let len = entry.metadata().await?.len();
                files.push((src, dst, len));
            }
        }
    }

    let total: u64 = files.iter().map(|f| f.2).sum();
    let mut done = 0u64;
    let mut stats = CopyStats::default();
    tokio::fs::create_dir_all(to).await?;
    on_progress(0, total, 0);

    for (src, dst, len) in files {
        // A partial's length is only the furthest byte written so far, so two
        // copies at different progress can be the same size. Keeping the one
        // already there left a stale partial behind a journal that describes
        // the newer one, and the file failed its checksum at the very end.
        let partial = src
            .strip_prefix(from)
            .ok()
            .and_then(|r| r.components().next())
            .is_some_and(|c| c.as_os_str().eq_ignore_ascii_case(".spillway"));
        let same = !partial
            && tokio::fs::metadata(&dst)
                .await
                .map(|m| m.is_file() && m.len() == len)
                .unwrap_or(false);
        if same {
            stats.kept_files += 1;
        } else {
            if let Some(parent) = dst.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let mut staged = dst.clone().into_os_string();
            staged.push(".spillway-copy");
            let staged = PathBuf::from(staged);
            tokio::fs::copy(&src, &staged).await?;
            tokio::fs::rename(&staged, &dst).await?;
            stats.copied_files += 1;
            stats.copied_bytes += len;
        }
        done += len;
        on_progress(done, total, stats.copied_files + stats.kept_files);
    }
    Ok(stats)
}

/// Recursively copy a directory tree. Iterative rather than recursive so a deeply
/// nested Drive folder cannot blow the stack.
async fn copy_tree(from: &Path, to: &Path) -> Result<(), RelocateError> {
    tokio::fs::create_dir_all(to).await?;
    let mut stack = vec![(from.to_path_buf(), to.to_path_buf())];

    while let Some((src_dir, dst_dir)) = stack.pop() {
        tokio::fs::create_dir_all(&dst_dir).await?;
        let mut entries = tokio::fs::read_dir(&src_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let src = entry.path();
            let dst = dst_dir.join(entry.file_name());
            if entry.file_type().await?.is_dir() {
                stack.push((src, dst));
            } else {
                tokio::fs::copy(&src, &dst).await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_partial_at_the_target_is_replaced_even_when_the_same_size() {
        // Same length, different progress: the copy already there is stale.
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let from = src.path().join("job");
        let to = dst.path().join("job");
        let parts = from.join(".spillway").join("tmp");
        tokio::fs::create_dir_all(&parts).await.unwrap();
        tokio::fs::write(parts.join("x.part"), b"newer")
            .await
            .unwrap();
        tokio::fs::write(from.join("done.mp4"), b"same!")
            .await
            .unwrap();
        let stale = to.join(".spillway").join("tmp");
        tokio::fs::create_dir_all(&stale).await.unwrap();
        tokio::fs::write(stale.join("x.part"), b"older")
            .await
            .unwrap();
        tokio::fs::write(to.join("done.mp4"), b"same!")
            .await
            .unwrap();

        let stats = copy_into(&from, &to, |_, _, _| {}).await.unwrap();

        assert_eq!(
            tokio::fs::read(stale.join("x.part")).await.unwrap(),
            b"newer"
        );
        assert_eq!(
            stats.kept_files, 1,
            "a finished file of the same size is still kept"
        );
    }

    #[test]
    fn same_volume_moves_are_renames() {
        assert_eq!(
            strategy_for(Path::new("D:\\a"), Path::new("D:\\b")),
            Strategy::Rename
        );
        // Drive letters are case-insensitive on Windows.
        assert_eq!(
            strategy_for(Path::new("d:\\a"), Path::new("D:\\b")),
            Strategy::Rename
        );
    }

    #[test]
    fn cross_volume_and_unc_moves_copy() {
        assert_eq!(
            strategy_for(Path::new("C:\\a"), Path::new("D:\\b")),
            Strategy::CopyThenDelete
        );
        assert_eq!(
            strategy_for(Path::new("\\\\srv\\share\\a"), Path::new("D:\\b")),
            Strategy::CopyThenDelete
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_move_on_one_unix_disk_is_a_rename() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("Media");
        tokio::fs::create_dir_all(from.join("Season 1"))
            .await
            .unwrap();
        tokio::fs::write(from.join("Season 1").join("ep01.mp4"), b"video")
            .await
            .unwrap();
        // The target's parent does not exist yet; its nearest parent decides.
        let to = dir.path().join("New").join("Media");
        assert_eq!(strategy_for(&from, &to), Strategy::Rename);

        assert_eq!(relocate(&from, &to).await.unwrap(), Strategy::Rename);
        assert!(!from.exists());
        assert_eq!(
            tokio::fs::read(to.join("Season 1").join("ep01.mp4"))
                .await
                .unwrap(),
            b"video"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_unix_source_is_copied_not_renamed() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            strategy_for(&dir.path().join("missing"), &dir.path().join("b")),
            Strategy::CopyThenDelete
        );
    }

    #[test]
    fn refuses_to_move_a_folder_into_itself() {
        assert!(validate(Path::new("D:\\Media"), Path::new("D:\\Media")).is_err());
        assert!(validate(Path::new("D:\\Media"), Path::new("D:\\Media\\Sub")).is_err());
        // A sibling with a shared prefix is fine — "D:\MediaOld" is not inside "D:\Media".
        assert!(validate(Path::new("D:\\Media"), Path::new("D:\\MediaOld")).is_ok());
    }

    #[tokio::test]
    async fn copies_a_nested_tree_faithfully() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let nested = src.path().join("a").join("b");
        tokio::fs::create_dir_all(&nested).await.unwrap();
        tokio::fs::write(src.path().join("top.txt"), b"top")
            .await
            .unwrap();
        tokio::fs::write(nested.join("deep.bin"), b"deep")
            .await
            .unwrap();

        let target = dst.path().join("out");
        copy_tree(src.path(), &target).await.unwrap();

        assert_eq!(
            tokio::fs::read(target.join("top.txt")).await.unwrap(),
            b"top"
        );
        assert_eq!(
            tokio::fs::read(target.join("a").join("b").join("deep.bin"))
                .await
                .unwrap(),
            b"deep"
        );
    }

    #[tokio::test]
    async fn refuses_to_overwrite_an_existing_destination() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let err = relocate(src.path(), dst.path()).await.unwrap_err();
        assert!(matches!(err, RelocateError::DestinationExists(_)));
    }

    #[tokio::test]
    async fn copy_into_keeps_the_source_and_merges_into_an_existing_folder() {
        let base = tempfile::tempdir().unwrap();
        let from = base.path().join("from");
        let to = base.path().join("to");
        let parts = from.join(".spillway").join("parts");
        tokio::fs::create_dir_all(&parts).await.unwrap();
        tokio::fs::write(from.join("a.mp4"), b"video")
            .await
            .unwrap();
        tokio::fs::write(parts.join("x.part"), b"half")
            .await
            .unwrap();
        // Already there with the right size: left alone.
        tokio::fs::create_dir_all(&to).await.unwrap();
        tokio::fs::write(to.join("a.mp4"), b"VIDEO").await.unwrap();

        let stats = copy_into(&from, &to, |_, _, _| {}).await.unwrap();

        assert_eq!(stats.kept_files, 1);
        assert_eq!(stats.copied_files, 1);
        assert_eq!(tokio::fs::read(to.join("a.mp4")).await.unwrap(), b"VIDEO");
        assert_eq!(
            tokio::fs::read(to.join(".spillway").join("parts").join("x.part"))
                .await
                .unwrap(),
            b"half"
        );
        // Nothing removed from the old folder.
        assert_eq!(tokio::fs::read(from.join("a.mp4")).await.unwrap(), b"video");
        assert!(parts.join("x.part").exists());
    }

    #[tokio::test]
    async fn relocation_preserves_content_and_clears_the_source() {
        let base = tempfile::tempdir().unwrap();
        let from = base.path().join("from");
        let to = base.path().join("to");
        tokio::fs::create_dir_all(from.join("sub")).await.unwrap();
        tokio::fs::write(from.join("sub").join("x.bin"), b"payload")
            .await
            .unwrap();

        relocate(&from, &to).await.unwrap();

        assert_eq!(
            tokio::fs::read(to.join("sub").join("x.bin")).await.unwrap(),
            b"payload"
        );
        assert!(!from.exists(), "source folder survived the move");
    }
}
