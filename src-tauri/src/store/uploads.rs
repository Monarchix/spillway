//! Upload manifest: which folder goes where, and how far each file has got.

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};

use crate::store::db::DbError;
use crate::upload::plan::LocalFile;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    pub id: i64,
    pub name: String,
    pub local_root: PathBuf,
    pub dest_id: String,
    pub dest_name: String,
    pub last_run_at: Option<String>,
    /// Paths (relative to `local_root`) of the files the user picked, or `None`
    /// when the whole folder goes.
    pub only_files: Option<Vec<String>>,
}

/// One file's resume state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadFile {
    pub id: i64,
    pub rel_path: String,
    pub size: u64,
    pub state: String,
    pub session_uri: Option<String>,
    /// Bytes the server has confirmed. Only ever set from a server answer, never
    /// from what we *sent* — those differ whenever a connection drops mid-chunk.
    pub sent: u64,
    pub error: Option<String>,
}

pub fn create(
    conn: &Connection,
    name: &str,
    local_root: &Path,
    dest_id: &str,
    dest_name: &str,
    only_files: Option<&[String]>,
) -> Result<i64, DbError> {
    // A path list that cannot be serialised is not a real possibility (it is a
    // Vec<String>), but silently storing NULL would upload the whole folder, so
    // it is surfaced rather than defaulted.
    let selection = only_files
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    conn.execute(
        "INSERT INTO uploads (name, local_root, dest_id, dest_name, created_at, only_files)
         VALUES (?1, ?2, ?3, ?4, datetime('now'), ?5)",
        params![
            name,
            local_root.to_string_lossy(),
            dest_id,
            dest_name,
            selection
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn list(conn: &Connection) -> Result<Vec<Upload>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, name, local_root, dest_id, dest_name, last_run_at, only_files
         FROM uploads ORDER BY created_at DESC, id DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        let selection: Option<String> = r.get(6)?;
        Ok(Upload {
            id: r.get(0)?,
            name: r.get(1)?,
            local_root: PathBuf::from(r.get::<_, String>(2)?),
            dest_id: r.get(3)?,
            dest_name: r.get(4)?,
            last_run_at: r.get(5)?,
            // An unreadable selection becomes an empty one — upload nothing —
            // never `None`, which would send the entire folder.
            only_files: selection.map(|s| serde_json::from_str(&s).unwrap_or_default()),
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<Upload>, DbError> {
    Ok(list(conn)?.into_iter().find(|u| u.id == id))
}

pub fn delete(conn: &Connection, id: i64) -> Result<(), DbError> {
    conn.execute("DELETE FROM uploads WHERE id = ?1", params![id])?;
    Ok(())
}

pub fn mark_run(conn: &Connection, id: i64) -> Result<(), DbError> {
    conn.execute(
        "UPDATE uploads SET last_run_at = datetime('now') WHERE id = ?1",
        params![id],
    )?;
    Ok(())
}

/// Reconcile the manifest with a fresh plan and return the files to send.
///
/// Three rules, each guarding a specific way resume goes wrong:
/// - A file already in the destination is `complete`, whatever we thought.
/// - A file whose size changed since its session opened loses the session. The
///   server would happily splice old bytes to new ones.
/// - Everything else keeps its session and confirmed offset, which is the resume.
pub fn reconcile(
    conn: &Connection,
    upload_id: i64,
    to_upload: &[LocalFile],
    already_there: &[LocalFile],
) -> Result<Vec<UploadFile>, DbError> {
    let tx = conn.unchecked_transaction()?;
    {
        let mut done = tx.prepare(
            "INSERT INTO upload_files (upload_id, rel_path, size, state)
             VALUES (?1, ?2, ?3, 'complete')
             ON CONFLICT (upload_id, rel_path) DO UPDATE SET
                 size = excluded.size, state = 'complete',
                 session_uri = NULL, sent = excluded.size, error = NULL",
        )?;
        for f in already_there {
            done.execute(params![upload_id, f.rel_path, f.size as i64])?;
        }

        let mut todo = tx.prepare(
            "INSERT INTO upload_files (upload_id, rel_path, size, state)
             VALUES (?1, ?2, ?3, 'pending')
             ON CONFLICT (upload_id, rel_path) DO UPDATE SET
                 session_uri = CASE WHEN upload_files.size = excluded.size
                                    THEN upload_files.session_uri END,
                 sent        = CASE WHEN upload_files.size = excluded.size
                                    THEN upload_files.sent ELSE 0 END,
                 size  = excluded.size,
                 state = CASE WHEN upload_files.state = 'skipped'
                              THEN 'skipped' ELSE 'pending' END,
                 error = NULL",
        )?;
        for f in to_upload {
            todo.execute(params![upload_id, f.rel_path, f.size as i64])?;
        }
    }
    tx.commit()?;

    let mut stmt = conn.prepare(
        "SELECT id, rel_path, size, state, session_uri, sent, error
         FROM upload_files WHERE upload_id = ?1 AND state = 'pending'
         ORDER BY rel_path",
    )?;
    let rows = stmt.query_map(params![upload_id], row_to_file)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn row_to_file(r: &rusqlite::Row<'_>) -> rusqlite::Result<UploadFile> {
    Ok(UploadFile {
        id: r.get(0)?,
        rel_path: r.get(1)?,
        size: r.get::<_, i64>(2)?.max(0) as u64,
        state: r.get(3)?,
        session_uri: r.get(4)?,
        sent: r.get::<_, i64>(5)?.max(0) as u64,
        error: r.get(6)?,
    })
}

pub fn set_state(conn: &Connection, file_id: i64, state: &str) -> Result<(), DbError> {
    conn.execute(
        "UPDATE upload_files SET state = ?2 WHERE id = ?1",
        params![file_id, state],
    )?;
    Ok(())
}

pub fn set_session(
    conn: &Connection,
    file_id: i64,
    uri: Option<&str>,
    sent: u64,
) -> Result<(), DbError> {
    conn.execute(
        "UPDATE upload_files SET session_uri = ?2, sent = ?3 WHERE id = ?1",
        params![file_id, uri, sent as i64],
    )?;
    Ok(())
}

pub fn set_sent(conn: &Connection, file_id: i64, sent: u64) -> Result<(), DbError> {
    conn.execute(
        "UPDATE upload_files SET sent = ?2 WHERE id = ?1",
        params![file_id, sent as i64],
    )?;
    Ok(())
}

pub fn mark_complete(conn: &Connection, file_id: i64, drive_id: &str) -> Result<(), DbError> {
    conn.execute(
        "UPDATE upload_files
         SET state = 'complete', drive_id = ?2, session_uri = NULL, sent = size, error = NULL
         WHERE id = ?1",
        params![file_id, drive_id],
    )?;
    Ok(())
}

pub fn mark_failed(conn: &Connection, file_id: i64, error: &str) -> Result<(), DbError> {
    conn.execute(
        "UPDATE upload_files SET state = 'failed', error = ?2 WHERE id = ?1",
        params![file_id, error],
    )?;
    Ok(())
}

/// Stop: forget every half-sent file so the next start begins it fresh.
///
/// Completed files are untouched — they are in Drive, and the next run's
/// comparison with the destination will skip them. Only the in-between state
/// goes, which is the difference between Stop and Pause.
pub fn discard_sessions(conn: &Connection, upload_id: i64) -> Result<u64, DbError> {
    let n = conn.execute(
        "UPDATE upload_files SET session_uri = NULL, sent = 0,
             state = CASE WHEN state = 'uploading' THEN 'pending' ELSE state END
         WHERE upload_id = ?1 AND state != 'complete'",
        params![upload_id],
    )?;
    Ok(n as u64)
}

/// Same recovery as downloads: a row left `uploading` belongs to a process that
/// is gone. Its session and offset survive, so the next start resumes it.
pub fn reset_interrupted(conn: &Connection) -> Result<Vec<i64>, DbError> {
    let ids: Vec<i64> = {
        let mut stmt =
            conn.prepare("SELECT DISTINCT upload_id FROM upload_files WHERE state = 'uploading'")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    conn.execute(
        "UPDATE upload_files SET state = 'pending' WHERE state = 'uploading'",
        [],
    )?;
    Ok(ids)
}

/// Totals for the library card: (files, bytes, complete files, confirmed bytes, failed).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub files: u64,
    pub bytes: u64,
    pub complete: u64,
    pub sent: u64,
    pub failed: u64,
}

pub fn totals(conn: &Connection, upload_id: i64) -> Result<Totals, DbError> {
    Ok(conn
        .query_row(
            "SELECT count(*), coalesce(sum(size), 0), coalesce(sum(state = 'complete'), 0),
                    coalesce(sum(CASE WHEN state = 'complete' THEN size ELSE sent END), 0),
                    coalesce(sum(state = 'failed'), 0)
             FROM upload_files WHERE upload_id = ?1 AND state != 'skipped'",
            params![upload_id],
            |r| {
                Ok(Totals {
                    files: r.get::<_, i64>(0)?.max(0) as u64,
                    bytes: r.get::<_, i64>(1)?.max(0) as u64,
                    complete: r.get::<_, i64>(2)?.max(0) as u64,
                    sent: r.get::<_, i64>(3)?.max(0) as u64,
                    failed: r.get::<_, i64>(4)?.max(0) as u64,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

/// File rows for the UI, busiest first.
pub fn file_rows(conn: &Connection, upload_id: i64) -> Result<Vec<UploadFile>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, rel_path, size, state, session_uri, sent, error
         FROM upload_files WHERE upload_id = ?1
         ORDER BY CASE state WHEN 'uploading' THEN 0 WHEN 'failed' THEN 1
                             WHEN 'pending' THEN 2 ELSE 3 END, rel_path
         LIMIT 5000",
    )?;
    let rows = stmt.query_map(params![upload_id], row_to_file)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::store::db;

    fn setup() -> (Connection, i64) {
        let conn = db::open_in_memory().unwrap();
        let id = create(
            &conn,
            "Shoot",
            Path::new("D:\\Shoot"),
            "dest",
            "Uploads",
            None,
        )
        .unwrap();
        (conn, id)
    }

    #[test]
    fn a_picked_file_list_round_trips_and_a_folder_upload_has_none() {
        let conn = db::open_in_memory().unwrap();
        let picked = vec!["a.mp4".to_string(), "Sub/b.mp4".to_string()];
        let files = create(
            &conn,
            "Picks",
            Path::new("D:\\Shoot"),
            "d",
            "n",
            Some(&picked),
        )
        .unwrap();
        let folder = create(&conn, "All", Path::new("D:\\Shoot"), "d", "n", None).unwrap();

        let all = list(&conn).unwrap();
        let got = |id| all.iter().find(|u| u.id == id).unwrap().only_files.clone();
        assert_eq!(got(files), Some(picked));
        assert_eq!(got(folder), None);
    }

    fn lf(rel: &str, size: u64) -> LocalFile {
        LocalFile {
            rel_path: rel.into(),
            size,
        }
    }

    #[test]
    fn reconcile_returns_only_what_still_has_to_go() {
        let (conn, id) = setup();
        let todo = reconcile(&conn, id, &[lf("a.mp4", 10)], &[lf("b.mp4", 20)]).unwrap();
        assert_eq!(todo.len(), 1);
        assert_eq!(todo[0].rel_path, "a.mp4");

        let t = totals(&conn, id).unwrap();
        assert_eq!((t.files, t.complete, t.sent), (2, 1, 20));
    }

    #[test]
    fn a_session_survives_the_next_reconcile_so_the_file_resumes() {
        let (conn, id) = setup();
        let f = &reconcile(&conn, id, &[lf("big.mp4", 1000)], &[]).unwrap()[0];
        set_session(&conn, f.id, Some("https://upload/s1"), 400).unwrap();

        let again = &reconcile(&conn, id, &[lf("big.mp4", 1000)], &[]).unwrap()[0];
        assert_eq!(again.session_uri.as_deref(), Some("https://upload/s1"));
        assert_eq!(again.sent, 400);
    }

    #[test]
    fn a_file_that_changed_size_loses_its_session() {
        // Resuming would splice the old file's first 400 bytes onto the new one.
        let (conn, id) = setup();
        let f = &reconcile(&conn, id, &[lf("big.mp4", 1000)], &[]).unwrap()[0];
        set_session(&conn, f.id, Some("https://upload/s1"), 400).unwrap();

        let again = &reconcile(&conn, id, &[lf("big.mp4", 1200)], &[]).unwrap()[0];
        assert_eq!(again.session_uri, None);
        assert_eq!(again.sent, 0);
        assert_eq!(again.size, 1200);
    }

    #[test]
    fn a_failed_file_is_queued_again_on_the_next_run() {
        let (conn, id) = setup();
        let f = &reconcile(&conn, id, &[lf("a.mp4", 10)], &[]).unwrap()[0];
        mark_failed(&conn, f.id, "boom").unwrap();
        let again = reconcile(&conn, id, &[lf("a.mp4", 10)], &[]).unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].error, None);
    }

    #[test]
    fn stop_discards_partial_sessions_but_keeps_finished_files() {
        let (conn, id) = setup();
        let todo = reconcile(&conn, id, &[lf("a.mp4", 10), lf("b.mp4", 10)], &[]).unwrap();
        set_session(&conn, todo[0].id, Some("s-a"), 5).unwrap();
        set_state(&conn, todo[0].id, "uploading").unwrap();
        mark_complete(&conn, todo[1].id, "drive-b").unwrap();

        discard_sessions(&conn, id).unwrap();

        let rows = file_rows(&conn, id).unwrap();
        let a = rows.iter().find(|r| r.rel_path == "a.mp4").unwrap();
        let b = rows.iter().find(|r| r.rel_path == "b.mp4").unwrap();
        assert_eq!(
            (a.state.as_str(), a.session_uri.as_deref(), a.sent),
            ("pending", None, 0)
        );
        assert_eq!(b.state, "complete");
    }

    #[test]
    fn an_interrupted_upload_keeps_its_session_across_a_restart() {
        let (conn, id) = setup();
        let f = &reconcile(&conn, id, &[lf("a.mp4", 10)], &[]).unwrap()[0];
        set_session(&conn, f.id, Some("s-a"), 5).unwrap();
        set_state(&conn, f.id, "uploading").unwrap();

        assert_eq!(reset_interrupted(&conn).unwrap(), vec![id]);
        let again = &reconcile(&conn, id, &[lf("a.mp4", 10)], &[]).unwrap()[0];
        assert_eq!((again.session_uri.as_deref(), again.sent), (Some("s-a"), 5));
    }

    #[test]
    fn deleting_an_upload_removes_its_file_rows() {
        let (conn, id) = setup();
        reconcile(&conn, id, &[lf("a.mp4", 10)], &[]).unwrap();
        delete(&conn, id).unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM upload_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }
}
