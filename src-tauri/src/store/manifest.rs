//! Manifest operations: what has been downloaded, where it lives, and what state
//! each transfer is in.
//!
//! Paths are stored **relative** to a job's root, with the root held in one column.
//! Relocating the output folder is therefore a single-row update, not a rewrite of
//! every file record.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};

use crate::drive::model::DriveId;
use crate::engine::segments::Segment;
use crate::store::db::DbError;
use crate::store::plan::ManifestEntry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    Pending,
    Downloading,
    Complete,
    Failed,
    /// Cancelled by hand. Distinct from `Failed` because nothing went wrong and
    /// nothing should retry it — the user said no.
    Skipped,
}

impl FileState {
    pub fn as_str(self) -> &'static str {
        match self {
            FileState::Pending => "pending",
            FileState::Downloading => "downloading",
            FileState::Complete => "complete",
            FileState::Failed => "failed",
            FileState::Skipped => "skipped",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "downloading" => FileState::Downloading,
            "complete" => FileState::Complete,
            "failed" => FileState::Failed,
            "skipped" => FileState::Skipped,
            _ => FileState::Pending,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: i64,
    pub drive_id: DriveId,
    pub resource_key: Option<String>,
    pub name: String,
    pub root_path: PathBuf,
    pub last_sync_at: Option<String>,
}

pub fn create_job(
    conn: &Connection,
    drive_id: &DriveId,
    resource_key: Option<&str>,
    name: &str,
    root: &Path,
) -> Result<i64, DbError> {
    conn.execute(
        "INSERT INTO jobs (drive_id, resource_key, name, root_path, created_at)
         VALUES (?1, ?2, ?3, ?4, datetime('now'))",
        params![
            drive_id.as_str(),
            resource_key,
            name,
            root.to_string_lossy()
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn list_jobs(conn: &Connection) -> Result<Vec<Job>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, drive_id, resource_key, name, root_path, last_sync_at
         FROM jobs ORDER BY created_at DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Job {
            id: r.get(0)?,
            drive_id: DriveId::new(r.get::<_, String>(1)?),
            resource_key: r.get(2)?,
            name: r.get(3)?,
            root_path: PathBuf::from(r.get::<_, String>(4)?),
            last_sync_at: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn delete_job(conn: &Connection, job_id: i64) -> Result<(), DbError> {
    conn.execute("DELETE FROM jobs WHERE id = ?1", params![job_id])?;
    Ok(())
}

/// Repoint a job at a new output folder. The relative paths are untouched, which
/// is the entire point of storing them relative.
pub fn set_job_root(conn: &Connection, job_id: i64, root: &Path) -> Result<(), DbError> {
    conn.execute(
        "UPDATE jobs SET root_path = ?2 WHERE id = ?1",
        params![job_id, root.to_string_lossy()],
    )?;
    Ok(())
}

pub fn mark_synced(conn: &Connection, job_id: i64) -> Result<(), DbError> {
    conn.execute(
        "UPDATE jobs SET last_sync_at = datetime('now') WHERE id = ?1",
        params![job_id],
    )?;
    Ok(())
}

/// Everything a job has recorded, keyed by Drive id for the planner's lookup.
pub fn entries_for_job(
    conn: &Connection,
    job_id: i64,
) -> Result<HashMap<DriveId, ManifestEntry>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT drive_id, rel_path, size, md5, modified FROM files
         WHERE job_id = ?1 AND state = 'complete'",
    )?;
    let rows = stmt.query_map(params![job_id], |r| {
        let id = DriveId::new(r.get::<_, String>(0)?);
        Ok((
            id.clone(),
            ManifestEntry {
                id,
                rel_path: r.get(1)?,
                size: r.get::<_, i64>(2)? as u64,
                md5: r.get(3)?,
                modified: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            },
        ))
    })?;
    Ok(rows.collect::<Result<HashMap<_, _>, _>>()?)
}

/// Insert or update one file record, returning its row id.
#[allow(clippy::too_many_arguments)]
pub fn upsert_file(
    conn: &Connection,
    job_id: i64,
    drive_id: &DriveId,
    rel_path: &str,
    size: u64,
    md5: Option<&str>,
    modified: Option<&str>,
    state: FileState,
) -> Result<i64, DbError> {
    conn.execute(
        "INSERT INTO files (job_id, drive_id, rel_path, size, md5, modified, state)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (job_id, drive_id) DO UPDATE SET
             rel_path = excluded.rel_path,
             size     = excluded.size,
             md5      = excluded.md5,
             modified = excluded.modified,
             state    = excluded.state",
        params![
            job_id,
            drive_id.as_str(),
            rel_path,
            size as i64,
            md5,
            modified,
            state.as_str()
        ],
    )?;
    let id = conn.query_row(
        "SELECT id FROM files WHERE job_id = ?1 AND drive_id = ?2",
        params![job_id, drive_id.as_str()],
        |r| r.get(0),
    )?;
    Ok(id)
}

pub fn set_file_state(conn: &Connection, file_id: i64, state: FileState) -> Result<(), DbError> {
    conn.execute(
        "UPDATE files SET state = ?2 WHERE id = ?1",
        params![file_id, state.as_str()],
    )?;
    Ok(())
}

/// Record a file's move without re-downloading it.
pub fn set_file_path(conn: &Connection, file_id: i64, rel_path: &str) -> Result<(), DbError> {
    conn.execute(
        "UPDATE files SET rel_path = ?2 WHERE id = ?1",
        params![file_id, rel_path],
    )?;
    Ok(())
}

/// Where this file's partial bytes were last written, as recorded by
/// `set_part_path`. `None` for a row that never recorded one.
pub fn get_part_path(conn: &Connection, file_id: i64) -> Result<Option<String>, DbError> {
    Ok(conn.query_row(
        "SELECT part_path FROM files WHERE id = ?1",
        params![file_id],
        |r| r.get(0),
    )?)
}

pub fn set_part_path(conn: &Connection, file_id: i64, part: Option<&str>) -> Result<(), DbError> {
    conn.execute(
        "UPDATE files SET part_path = ?2 WHERE id = ?1",
        params![file_id, part],
    )?;
    Ok(())
}

/// Close out a file in one transaction: journal and part record cleared, state
/// set. Done as separate statements, a kill between them left a row with no
/// journal and no record while its part was still on disk, and the next run
/// downloaded the whole file again although it was already in place.
pub fn finish_file(conn: &Connection, file_id: i64, state: FileState) -> Result<(), DbError> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM segments WHERE file_id = ?1", params![file_id])?;
    tx.execute(
        "UPDATE files SET part_path = NULL, state = ?2 WHERE id = ?1",
        params![file_id, state.as_str()],
    )?;
    tx.commit()?;
    Ok(())
}

const LIBRARY_ID_KEY: &str = "library_id";
const TEMP_DIRS_KEY: &str = "temp_dirs_used";

/// A random id for this database, made the first time it is asked for.
///
/// Written into every temp folder this library uses, so a cleanup only ever
/// touches its own: two Windows accounts, or a test build and the installed
/// one, can point at the same temp folder with job ids that collide.
pub fn library_id(conn: &Connection) -> Result<String, DbError> {
    if let Some(id) = get_meta(conn, LIBRARY_ID_KEY)? {
        return Ok(id);
    }
    let id = format!("{:016x}", rand::random::<u64>());
    set_meta(conn, LIBRARY_ID_KEY, &id)?;
    Ok(id)
}

/// Every temp folder a run has used, so the ones switched away from are still
/// cleaned up, not just the current one.
pub fn known_temp_dirs(conn: &Connection) -> Result<Vec<PathBuf>, DbError> {
    Ok(get_meta(conn, TEMP_DIRS_KEY)?
        .and_then(|json| serde_json::from_str::<Vec<String>>(&json).ok())
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .collect())
}

pub fn remember_temp_dir(conn: &Connection, dir: &Path) -> Result<(), DbError> {
    let mut dirs: Vec<String> = known_temp_dirs(conn)?
        .into_iter()
        .map(|p| p.display().to_string())
        .collect();
    let new = dir.display().to_string();
    if !dirs.iter().any(|d| d.eq_ignore_ascii_case(&new)) {
        dirs.push(new);
        let json = serde_json::to_string(&dirs).unwrap_or_else(|_| "[]".into());
        set_meta(conn, TEMP_DIRS_KEY, &json)?;
    }
    Ok(())
}

/// Drive id and recorded part location of every file in a job that may still
/// resume, i.e. neither finished nor cancelled. What a temp-folder sweep keeps.
pub fn resumable_parts(
    conn: &Connection,
    job_id: i64,
) -> Result<Vec<(String, Option<String>)>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT drive_id, part_path FROM files
         WHERE job_id = ?1 AND state NOT IN ('complete', 'skipped')",
    )?;
    let rows = stmt.query_map(params![job_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Every part location a job has recorded, for cleaning up after it.
pub fn recorded_part_paths(conn: &Connection, job_id: i64) -> Result<Vec<String>, DbError> {
    let mut stmt =
        conn.prepare("SELECT part_path FROM files WHERE job_id = ?1 AND part_path IS NOT NULL")?;
    let rows = stmt.query_map(params![job_id], |r| r.get(0))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

// ------------------------------------------------------------------- segments

pub fn save_segments(conn: &Connection, file_id: i64, segs: &[Segment]) -> Result<(), DbError> {
    let tx = conn.unchecked_transaction()?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO segments (file_id, idx, start, end, done) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (file_id, idx) DO UPDATE SET done = excluded.done",
        )?;
        for s in segs {
            stmt.execute(params![
                file_id,
                s.idx,
                s.start as i64,
                s.end as i64,
                s.done as i64
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn load_segments(conn: &Connection, file_id: i64) -> Result<Vec<Segment>, DbError> {
    let mut stmt =
        conn.prepare("SELECT idx, start, end, done FROM segments WHERE file_id = ?1 ORDER BY idx")?;
    let rows = stmt.query_map(params![file_id], |r| {
        Ok(Segment {
            idx: r.get::<_, i64>(0)? as u32,
            start: r.get::<_, i64>(1)? as u64,
            end: r.get::<_, i64>(2)? as u64,
            done: r.get::<_, i64>(3)? as u64,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn clear_segments(conn: &Connection, file_id: i64) -> Result<(), DbError> {
    conn.execute("DELETE FROM segments WHERE file_id = ?1", params![file_id])?;
    Ok(())
}

// -------------------------------------------------------------------- failures

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub rel_path: String,
    pub error: String,
    /// Drive said "come back later" rather than "no". Worth retrying on a timer.
    pub retryable: bool,
    pub at: String,
}

/// Replace a job's recorded failures with the outcome of the run that just ended.
///
/// Replaced rather than appended: the list should describe the current state, not
/// accumulate every failure the job has ever had.
pub fn set_failures(conn: &Connection, job_id: i64, failures: &[Failure]) -> Result<(), DbError> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM failures WHERE job_id = ?1", params![job_id])?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO failures (job_id, rel_path, error, retryable, at)
             VALUES (?1, ?2, ?3, ?4, datetime('now'))
             ON CONFLICT (job_id, rel_path) DO UPDATE SET
                 error = excluded.error, retryable = excluded.retryable, at = excluded.at",
        )?;
        for f in failures {
            stmt.execute(params![job_id, f.rel_path, f.error, f.retryable as i64])?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn failures_for_job(conn: &Connection, job_id: i64) -> Result<Vec<Failure>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT rel_path, error, retryable, at FROM failures
         WHERE job_id = ?1 ORDER BY retryable DESC, rel_path",
    )?;
    let rows = stmt.query_map(params![job_id], |r| {
        Ok(Failure {
            rel_path: r.get(0)?,
            error: r.get(1)?,
            retryable: r.get::<_, i64>(2)? != 0,
            at: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// How many failures a job is carrying, split by whether waiting would help.
pub fn failure_counts(conn: &Connection, job_id: i64) -> Result<(i64, i64), DbError> {
    Ok(conn.query_row(
        "SELECT count(*), coalesce(sum(retryable), 0) FROM failures WHERE job_id = ?1",
        params![job_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

// ----------------------------------------------------------------------- meta

/// Store a small application-level value.
///
/// Used for settings, which previously lived only in memory — every restart
/// silently reset the concurrency sliders to their defaults, which is
/// particularly unhelpful when the reason you lowered them was to stop Google
/// throttling you.
pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub fn get_meta(conn: &Connection, key: &str) -> Result<Option<String>, DbError> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
            r.get(0)
        })
        .optional()?)
}

// ----------------------------------------------------------------- exclusions

/// Replace a job's exclusion set. Minimized first so unchecking a folder stores
/// one row rather than one per descendant.
pub fn set_exclusions(
    conn: &Connection,
    job_id: i64,
    exclusions: &crate::store::selection::Exclusions,
) -> Result<(), DbError> {
    let minimal = exclusions.minimized();
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM exclusions WHERE job_id = ?1", params![job_id])?;
    {
        let mut stmt = tx.prepare("INSERT INTO exclusions (job_id, rel_path) VALUES (?1, ?2)")?;
        for path in minimal.to_sorted_vec() {
            stmt.execute(params![job_id, path])?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn exclusions_for_job(
    conn: &Connection,
    job_id: i64,
) -> Result<crate::store::selection::Exclusions, DbError> {
    let mut stmt = conn.prepare("SELECT rel_path FROM exclusions WHERE job_id = ?1")?;
    let rows = stmt.query_map(params![job_id], |r| r.get::<_, String>(0))?;
    let paths = rows.collect::<Result<Vec<_>, _>>()?;
    Ok(crate::store::selection::Exclusions::new(paths))
}

// ----------------------------------------------------------------- priorities

/// Replace a job's priority set. Same minimizing trick as exclusions: marking a
/// folder stores one row, not one per file inside it.
pub fn set_priorities(
    conn: &Connection,
    job_id: i64,
    paths: &crate::store::selection::Exclusions,
) -> Result<(), DbError> {
    let minimal = paths.minimized();
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM priorities WHERE job_id = ?1", params![job_id])?;
    {
        let mut stmt = tx.prepare("INSERT INTO priorities (job_id, rel_path) VALUES (?1, ?2)")?;
        for path in minimal.to_sorted_vec() {
            stmt.execute(params![job_id, path])?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn priorities_for_job(
    conn: &Connection,
    job_id: i64,
) -> Result<crate::store::selection::Exclusions, DbError> {
    let mut stmt = conn.prepare("SELECT rel_path FROM priorities WHERE job_id = ?1")?;
    let rows = stmt.query_map(params![job_id], |r| r.get::<_, String>(0))?;
    Ok(crate::store::selection::Exclusions::new(
        rows.collect::<Result<Vec<_>, _>>()?,
    ))
}

// --------------------------------------------------------------- interruption

/// Recover from a run that never got to finish.
///
/// A file left in `downloading` is not downloading — the process that was doing
/// it is gone. Left alone the row is a lie the planner half-believes, so every
/// launch clears them back to `pending` and reports which jobs were affected so
/// the UI can offer to pick up where it stopped.
pub fn reset_interrupted(conn: &Connection) -> Result<Vec<i64>, DbError> {
    let jobs: Vec<i64> = {
        let mut stmt =
            conn.prepare("SELECT DISTINCT job_id FROM files WHERE state = 'downloading'")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    conn.execute(
        "UPDATE files SET state = 'pending' WHERE state = 'downloading'",
        [],
    )?;
    Ok(jobs)
}

/// Bytes already journaled for a job's unfinished files — what a resume would
/// keep rather than fetch again.
pub fn resumable_bytes(conn: &Connection, job_id: i64) -> Result<u64, DbError> {
    let n: i64 = conn.query_row(
        "SELECT coalesce(sum(s.done), 0) FROM segments s
         JOIN files f ON f.id = s.file_id
         WHERE f.job_id = ?1 AND f.state != 'complete'",
        params![job_id],
        |r| r.get(0),
    )?;
    Ok(n.max(0) as u64)
}

/// Bytes already journaled for these specific Drive files in one job.
///
/// The progress bar starts here rather than at zero: a resumed file's earlier
/// bytes are genuinely on disk, and a header that ignores them says "376 GB to
/// go" when a third of it is already done.
pub fn journaled_bytes(conn: &Connection, job_id: i64, drive_ids: &[&str]) -> Result<u64, DbError> {
    let mut stmt = conn.prepare(
        "SELECT coalesce(sum(s.done), 0) FROM segments s
         JOIN files f ON f.id = s.file_id
         WHERE f.job_id = ?1 AND f.drive_id = ?2 AND f.state != 'complete'",
    )?;
    let mut total: i64 = 0;
    for id in drive_ids {
        total += stmt.query_row(params![job_id, id], |r| r.get::<_, i64>(0))?;
    }
    Ok(total.max(0) as u64)
}

// -------------------------------------------------------------------- repair

/// Every completed file a verify pass should look at.
pub fn verify_candidates(
    conn: &Connection,
    job_id: i64,
) -> Result<Vec<crate::engine::repair::Candidate>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, rel_path, size, md5 FROM files
         WHERE job_id = ?1 AND state = 'complete' ORDER BY rel_path",
    )?;
    let rows = stmt.query_map(params![job_id], |r| {
        Ok(crate::engine::repair::Candidate {
            file_id: r.get(0)?,
            rel_path: r.get(1)?,
            size: r.get::<_, i64>(2)?.max(0) as u64,
            md5: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Queue damaged files for another attempt.
///
/// The segment journal goes too. Resuming a corrupt file from its recorded
/// offset would splice good bytes onto bad ones and produce a file that fails
/// verification again — slowly, after transferring everything.
pub fn queue_for_redownload(
    conn: &Connection,
    paths: &[String],
    job_id: i64,
) -> Result<u64, DbError> {
    let tx = conn.unchecked_transaction()?;
    let mut n = 0u64;
    {
        let mut clear = tx.prepare(
            "DELETE FROM segments WHERE file_id IN
                 (SELECT id FROM files WHERE job_id = ?1 AND rel_path = ?2)",
        )?;
        let mut reset =
            tx.prepare("UPDATE files SET state = 'pending' WHERE job_id = ?1 AND rel_path = ?2")?;
        for p in paths {
            clear.execute(params![job_id, p])?;
            n += reset.execute(params![job_id, p])? as u64;
        }
    }
    tx.commit()?;
    Ok(n)
}

/// Paths the user cancelled, so planning can leave them alone.
pub fn skipped_paths(
    conn: &Connection,
    job_id: i64,
) -> Result<std::collections::HashSet<String>, DbError> {
    let mut stmt =
        conn.prepare("SELECT rel_path FROM files WHERE job_id = ?1 AND state = 'skipped'")?;
    let rows = stmt.query_map(params![job_id], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<Result<std::collections::HashSet<_>, _>>()?)
}

/// Put a skipped or failed file back in the queue.
pub fn unskip_file(conn: &Connection, job_id: i64, rel_path: &str) -> Result<(), DbError> {
    conn.execute(
        "UPDATE files SET state = 'pending'
         WHERE job_id = ?1 AND rel_path = ?2 AND state IN ('skipped', 'failed')",
        params![job_id, rel_path],
    )?;
    Ok(())
}

/// Put every skipped or failed file in this job back in the queue, and clear the
/// recorded failures with them. Returns how many files were requeued.
///
/// Undoing a cancel one row at a time is fine for one mistake and useless for
/// thirty: a cancel is permanent by design, so a job whose queue was emptied by
/// accident could otherwise only be recovered by deleting and re-adding it.
pub fn unskip_all(conn: &Connection, job_id: i64) -> Result<u64, DbError> {
    let tx = conn.unchecked_transaction()?;
    let n = tx.execute(
        "UPDATE files SET state = 'pending'
         WHERE job_id = ?1 AND state IN ('skipped', 'failed')",
        params![job_id],
    )?;
    tx.execute("DELETE FROM failures WHERE job_id = ?1", params![job_id])?;
    tx.commit()?;
    Ok(n as u64)
}

/// Mark one file as deliberately skipped, and drop whatever it had accumulated.
///
/// Returns the file's Drive id and recorded part location, so the caller can
/// delete the partial bytes too: once the journal is gone they can never be
/// resumed, and in a temp folder on a small SSD they are not free to keep.
pub fn skip_file(
    conn: &Connection,
    job_id: i64,
    rel_path: &str,
) -> Result<Option<(String, Option<String>)>, DbError> {
    let tx = conn.unchecked_transaction()?;
    let part = tx
        .query_row(
            "SELECT drive_id, part_path FROM files WHERE job_id = ?1 AND rel_path = ?2",
            params![job_id, rel_path],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    tx.execute(
        "DELETE FROM segments WHERE file_id IN
             (SELECT id FROM files WHERE job_id = ?1 AND rel_path = ?2)",
        params![job_id, rel_path],
    )?;
    tx.execute(
        "UPDATE files SET state = 'skipped', part_path = NULL
         WHERE job_id = ?1 AND rel_path = ?2",
        params![job_id, rel_path],
    )?;
    tx.commit()?;
    Ok(part)
}

// ---------------------------------------------------------------------- dedup

/// Find a completed file anywhere in the library with this checksum.
///
/// Returns an absolute path, built from the owning job's root plus the relative
/// path — which is why relocating a job does not invalidate the dedup index.
pub fn find_by_md5(conn: &Connection, md5: &str) -> Result<Option<PathBuf>, DbError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT j.root_path, f.rel_path
             FROM files f JOIN jobs j ON j.id = f.job_id
             WHERE f.md5 = ?1 AND f.state = 'complete'
             LIMIT 1",
            params![md5],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.map(|(root, rel)| PathBuf::from(root).join(&*crate::fsops::paths::native_rel(&rel))))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::store::db;

    fn setup() -> (Connection, i64) {
        let conn = db::open_in_memory().unwrap();
        let job = create_job(
            &conn,
            &DriveId::new("root1"),
            None,
            "My Folder",
            Path::new("D:\\Media"),
        )
        .unwrap();
        (conn, job)
    }

    #[test]
    fn upsert_is_idempotent_and_updates_in_place() {
        let (conn, job) = setup();
        let id1 = upsert_file(
            &conn,
            job,
            &DriveId::new("f1"),
            "a.txt",
            10,
            Some("m1"),
            Some("t1"),
            FileState::Complete,
        )
        .unwrap();
        let id2 = upsert_file(
            &conn,
            job,
            &DriveId::new("f1"),
            "b.txt",
            20,
            Some("m2"),
            Some("t2"),
            FileState::Complete,
        )
        .unwrap();
        assert_eq!(id1, id2, "a second upsert created a duplicate row");

        let entries = entries_for_job(&conn, job).unwrap();
        assert_eq!(entries.len(), 1);
        let e = &entries[&DriveId::new("f1")];
        assert_eq!(e.rel_path, "b.txt");
        assert_eq!(e.size, 20);
    }

    #[test]
    fn incomplete_files_are_not_offered_to_the_planner() {
        // A half-downloaded file must look absent, or a resume would be skipped.
        let (conn, job) = setup();
        upsert_file(
            &conn,
            job,
            &DriveId::new("f1"),
            "a.txt",
            10,
            None,
            None,
            FileState::Downloading,
        )
        .unwrap();
        assert!(entries_for_job(&conn, job).unwrap().is_empty());
    }

    #[test]
    fn segments_round_trip_and_update_progress() {
        let (conn, job) = setup();
        let file = upsert_file(
            &conn,
            job,
            &DriveId::new("f1"),
            "a.bin",
            300,
            None,
            None,
            FileState::Downloading,
        )
        .unwrap();

        let mut segs = vec![
            Segment {
                idx: 0,
                start: 0,
                end: 99,
                done: 0,
            },
            Segment {
                idx: 1,
                start: 100,
                end: 199,
                done: 0,
            },
        ];
        save_segments(&conn, file, &segs).unwrap();

        segs[0].done = 100;
        segs[1].done = 40;
        save_segments(&conn, file, &segs).unwrap();

        let loaded = load_segments(&conn, file).unwrap();
        assert_eq!(loaded.len(), 2, "re-saving duplicated segment rows");
        assert_eq!(loaded[0].done, 100);
        assert_eq!(loaded[1].done, 40);
        assert_eq!(loaded[1].remaining_range(), Some((140, 199)));
    }

    #[test]
    fn dedup_lookup_returns_an_absolute_path_under_the_job_root() {
        let (conn, job) = setup();
        upsert_file(
            &conn,
            job,
            &DriveId::new("f1"),
            "Season 1/ep01.mp4",
            10,
            Some("abc123"),
            None,
            FileState::Complete,
        )
        .unwrap();

        let found = find_by_md5(&conn, "abc123").unwrap().unwrap();
        assert_eq!(
            found,
            PathBuf::from("D:\\Media").join("Season 1").join("ep01.mp4")
        );
        assert!(find_by_md5(&conn, "nope").unwrap().is_none());
    }

    #[test]
    fn dedup_ignores_files_that_never_finished() {
        let (conn, job) = setup();
        upsert_file(
            &conn,
            job,
            &DriveId::new("f1"),
            "a.mp4",
            10,
            Some("abc"),
            None,
            FileState::Downloading,
        )
        .unwrap();
        // Hardlinking to a partial file would silently produce a truncated copy.
        assert!(find_by_md5(&conn, "abc").unwrap().is_none());
    }

    #[test]
    fn relocating_a_job_updates_every_dedup_path_at_once() {
        let (conn, job) = setup();
        upsert_file(
            &conn,
            job,
            &DriveId::new("f1"),
            "a.mp4",
            10,
            Some("abc"),
            None,
            FileState::Complete,
        )
        .unwrap();
        set_job_root(&conn, job, Path::new("E:\\Archive")).unwrap();

        let found = find_by_md5(&conn, "abc").unwrap().unwrap();
        assert_eq!(found, PathBuf::from("E:\\Archive").join("a.mp4"));
    }

    #[test]
    fn an_interrupted_run_is_reset_and_reported_on_the_next_launch() {
        let (conn, job) = setup();
        upsert_file(
            &conn,
            job,
            &DriveId::new("f1"),
            "a.mp4",
            10,
            None,
            None,
            FileState::Downloading,
        )
        .unwrap();
        upsert_file(
            &conn,
            job,
            &DriveId::new("f2"),
            "b.mp4",
            10,
            None,
            None,
            FileState::Complete,
        )
        .unwrap();

        assert_eq!(reset_interrupted(&conn).unwrap(), vec![job]);

        let states: Vec<String> = conn
            .prepare("SELECT state FROM files ORDER BY rel_path")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(states, vec!["pending", "complete"]);

        // Nothing left mid-flight, so a second launch has nothing to report.
        assert!(reset_interrupted(&conn).unwrap().is_empty());
    }

    #[test]
    fn resumable_bytes_counts_only_unfinished_files() {
        let (conn, job) = setup();
        let unfinished = upsert_file(
            &conn,
            job,
            &DriveId::new("f1"),
            "a.mp4",
            500,
            None,
            None,
            FileState::Pending,
        )
        .unwrap();
        let finished = upsert_file(
            &conn,
            job,
            &DriveId::new("f2"),
            "b.mp4",
            500,
            None,
            None,
            FileState::Complete,
        )
        .unwrap();
        save_segments(
            &conn,
            unfinished,
            &[Segment {
                idx: 0,
                start: 0,
                end: 499,
                done: 120,
            }],
        )
        .unwrap();
        save_segments(
            &conn,
            finished,
            &[Segment {
                idx: 0,
                start: 0,
                end: 499,
                done: 500,
            }],
        )
        .unwrap();

        assert_eq!(resumable_bytes(&conn, job).unwrap(), 120);
    }

    #[test]
    fn journaled_bytes_counts_only_the_named_unfinished_files() {
        let (conn, job) = setup();
        let mk = |id: &str, state| {
            upsert_file(&conn, job, &DriveId::new(id), id, 500, None, None, state).unwrap()
        };
        let a = mk("a", FileState::Pending);
        let b = mk("b", FileState::Pending);
        let done = mk("c", FileState::Complete);
        for (file, got) in [(a, 100u64), (b, 70), (done, 500)] {
            save_segments(
                &conn,
                file,
                &[Segment {
                    idx: 0,
                    start: 0,
                    end: 499,
                    done: got,
                }],
            )
            .unwrap();
        }

        assert_eq!(journaled_bytes(&conn, job, &["a", "b", "c"]).unwrap(), 170);
        assert_eq!(journaled_bytes(&conn, job, &["a"]).unwrap(), 100);
        assert_eq!(journaled_bytes(&conn, job, &[]).unwrap(), 0);
    }

    #[test]
    fn skipping_a_file_drops_its_partial_and_hides_it_from_planning() {
        let (conn, job) = setup();
        let id = upsert_file(
            &conn,
            job,
            &DriveId::new("f1"),
            "big.mp4",
            900,
            None,
            None,
            FileState::Downloading,
        )
        .unwrap();
        save_segments(
            &conn,
            id,
            &[Segment {
                idx: 0,
                start: 0,
                end: 899,
                done: 400,
            }],
        )
        .unwrap();

        skip_file(&conn, job, "big.mp4").unwrap();

        assert!(load_segments(&conn, id).unwrap().is_empty());
        assert!(skipped_paths(&conn, job).unwrap().contains("big.mp4"));

        // And it goes back in the queue on demand, without a re-scan.
        unskip_file(&conn, job, "big.mp4").unwrap();
        assert!(skipped_paths(&conn, job).unwrap().is_empty());
    }

    #[test]
    fn queueing_a_damaged_file_clears_the_offset_it_would_have_resumed_from() {
        let (conn, job) = setup();
        let id = upsert_file(
            &conn,
            job,
            &DriveId::new("f1"),
            "a.mp4",
            900,
            None,
            None,
            FileState::Complete,
        )
        .unwrap();
        save_segments(
            &conn,
            id,
            &[Segment {
                idx: 0,
                start: 0,
                end: 899,
                done: 900,
            }],
        )
        .unwrap();

        assert_eq!(
            queue_for_redownload(&conn, &["a.mp4".to_string()], job).unwrap(),
            1
        );
        // Resuming a corrupt file from byte 900 would transfer nothing and call
        // it repaired.
        assert!(load_segments(&conn, id).unwrap().is_empty());
        assert!(entries_for_job(&conn, job).unwrap().is_empty());
    }

    #[test]
    fn priorities_round_trip_and_collapse_to_the_shallowest_path() {
        let (conn, job) = setup();
        let set = crate::store::selection::Exclusions::new(vec![
            "Drone".to_string(),
            "Drone/2024".to_string(),
            "Sony".to_string(),
        ]);
        set_priorities(&conn, job, &set).unwrap();

        // "Drone/2024" is already covered by "Drone" and would only be a second
        // row to keep in sync.
        assert_eq!(
            priorities_for_job(&conn, job).unwrap().to_sorted_vec(),
            vec!["Drone".to_string(), "Sony".to_string()]
        );
    }

    #[test]
    fn verify_candidates_ignores_files_that_never_finished() {
        let (conn, job) = setup();
        upsert_file(
            &conn,
            job,
            &DriveId::new("f1"),
            "done.mp4",
            10,
            Some("m"),
            None,
            FileState::Complete,
        )
        .unwrap();
        upsert_file(
            &conn,
            job,
            &DriveId::new("f2"),
            "half.mp4",
            10,
            None,
            None,
            FileState::Pending,
        )
        .unwrap();

        let c = verify_candidates(&conn, job).unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].rel_path, "done.mp4");
    }

    #[test]
    fn moving_a_file_records_the_new_path_without_a_new_row() {
        let (conn, job) = setup();
        let id = upsert_file(
            &conn,
            job,
            &DriveId::new("f1"),
            "old/a.mp4",
            10,
            Some("abc"),
            None,
            FileState::Complete,
        )
        .unwrap();
        set_file_path(&conn, id, "new/a.mp4").unwrap();

        let entries = entries_for_job(&conn, job).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[&DriveId::new("f1")].rel_path, "new/a.mp4");
    }

    #[test]
    fn requeueing_everything_revives_only_the_stuck_files() {
        let (conn, job) = setup();
        let mk = |drive: &str, path: &str, state: FileState| {
            upsert_file(
                &conn,
                job,
                &DriveId::new(drive),
                path,
                10,
                None,
                None,
                state,
            )
            .unwrap()
        };
        mk("f1", "cancelled.mp4", FileState::Skipped);
        mk("f2", "broken.mp4", FileState::Failed);
        mk("f3", "done.mp4", FileState::Complete);
        mk("f4", "moving.mp4", FileState::Downloading);
        set_failures(
            &conn,
            job,
            &[Failure {
                rel_path: "broken.mp4".to_string(),
                error: "boom".to_string(),
                retryable: true,
                at: String::new(),
            }],
        )
        .unwrap();

        assert_eq!(unskip_all(&conn, job).unwrap(), 2);

        // The two stuck files are queued again...
        assert!(skipped_paths(&conn, job).unwrap().is_empty());
        let state = |path: &str| -> String {
            conn.query_row(
                "SELECT state FROM files WHERE job_id = ?1 AND rel_path = ?2",
                params![job, path],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(state("cancelled.mp4"), "pending");
        assert_eq!(state("broken.mp4"), "pending");

        // ...and nothing else is touched. Resetting a finished file would make a
        // 200 GB job re-download itself, and resetting one mid-flight would fight
        // the task that is still writing it.
        assert_eq!(state("done.mp4"), "complete");
        assert_eq!(state("moving.mp4"), "downloading");

        // The failure banner clears with them, or it advertises a problem the
        // user has just told us to retry.
        assert!(failures_for_job(&conn, job).unwrap().is_empty());
    }
}
