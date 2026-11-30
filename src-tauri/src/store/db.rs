//! SQLite schema and migrations.
//!
//! One database for the whole library, so the dedup index can span jobs: a file
//! already downloaded by one job is reusable by another.

use std::path::Path;

use rusqlite::Connection;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("database is newer (v{found}) than this build supports (v{supported})")]
    TooNew { found: i64, supported: i64 },
}

/// Bump this and add a migration arm when the schema changes.
pub const SCHEMA_VERSION: i64 = 7;

pub fn open(path: &Path) -> Result<Connection, DbError> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let conn = Connection::open(path)?;
    configure(&conn)?;
    migrate(&conn)?;
    Ok(conn)
}

pub fn open_in_memory() -> Result<Connection, DbError> {
    let conn = Connection::open_in_memory()?;
    configure(&conn)?;
    migrate(&conn)?;
    Ok(conn)
}

fn configure(conn: &Connection) -> Result<(), DbError> {
    // WAL keeps the progress journal writable while readers render the UI.
    // NORMAL synchronous is the right trade here: a power-loss mid-write costs a
    // few MB of re-download, and the alternative fsyncs on every 4 MB journal flush.
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    Ok(())
}

fn migrate(conn: &Connection) -> Result<(), DbError> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;

    if version > SCHEMA_VERSION {
        return Err(DbError::TooNew {
            found: version,
            supported: SCHEMA_VERSION,
        });
    }
    if version == SCHEMA_VERSION {
        return Ok(());
    }

    if version < 1 {
        conn.execute_batch(
            r#"
            CREATE TABLE jobs (
                id            INTEGER PRIMARY KEY,
                drive_id      TEXT NOT NULL,
                resource_key  TEXT,
                name          TEXT NOT NULL,
                root_path     TEXT NOT NULL,
                created_at    TEXT NOT NULL,
                last_sync_at  TEXT
            );

            CREATE TABLE files (
                id        INTEGER PRIMARY KEY,
                job_id    INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                drive_id  TEXT NOT NULL,
                rel_path  TEXT NOT NULL,
                size      INTEGER NOT NULL DEFAULT 0,
                md5       TEXT,
                modified  TEXT,
                state     TEXT NOT NULL DEFAULT 'pending',
                UNIQUE (job_id, drive_id)
            );

            -- Drives the cross-job dedup lookup.
            CREATE INDEX idx_files_md5 ON files (md5) WHERE md5 IS NOT NULL;
            CREATE INDEX idx_files_job ON files (job_id);

            CREATE TABLE segments (
                file_id  INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
                idx      INTEGER NOT NULL,
                start    INTEGER NOT NULL,
                end      INTEGER NOT NULL,
                done     INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (file_id, idx)
            );

            CREATE TABLE meta (
                key    TEXT PRIMARY KEY,
                value  TEXT NOT NULL
            );
            "#,
        )?;
    }

    if version < 2 {
        // Paths the user deselected. Exclusions rather than inclusions, so files
        // added to a chosen folder later are still picked up on the next sync.
        conn.execute_batch(
            r#"
            CREATE TABLE exclusions (
                job_id    INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                rel_path  TEXT NOT NULL,
                PRIMARY KEY (job_id, rel_path)
            );
            "#,
        )?;
    }

    if version < 3 {
        // Failures used to live only in a dismissible banner — close it and the
        // reason a file did not arrive was gone, recoverable only from the log.
        conn.execute_batch(
            r"
            CREATE TABLE failures (
                job_id    INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                rel_path  TEXT NOT NULL,
                error     TEXT NOT NULL,
                -- Set when Drive says the file is locked rather than broken, so a
                -- retry can be scheduled instead of reported as a dead end.
                retryable INTEGER NOT NULL DEFAULT 0,
                at        TEXT NOT NULL,
                PRIMARY KEY (job_id, rel_path)
            );
            ",
        )?;
    }

    if version < 4 {
        // Paths the user pushed to the head of the queue. On a job measured in
        // days, alphabetical order means a folder you actually want can be eight
        // hours away for no reason other than its name.
        //
        // Stored per job rather than as a column on `files` because a priority is
        // set from the tree — often on a folder that has no file rows yet, since
        // those are created during planning.
        conn.execute_batch(
            r"
            CREATE TABLE priorities (
                job_id    INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                rel_path  TEXT NOT NULL,
                PRIMARY KEY (job_id, rel_path)
            );
            ",
        )?;
    }

    if version < 5 {
        // Uploads mirror jobs in the other direction. The session URI is the
        // whole of resume: Drive remembers how many bytes arrived under it for
        // about a week, so keeping it here is what lets a paused upload — or one
        // interrupted by a crash or an update — continue mid-file instead of
        // sending a 40 GB video again.
        conn.execute_batch(
            r"
            CREATE TABLE uploads (
                id           INTEGER PRIMARY KEY,
                name         TEXT NOT NULL,
                local_root   TEXT NOT NULL,
                dest_id      TEXT NOT NULL,
                dest_name    TEXT NOT NULL,
                created_at   TEXT NOT NULL,
                last_run_at  TEXT
            );

            CREATE TABLE upload_files (
                id           INTEGER PRIMARY KEY,
                upload_id    INTEGER NOT NULL REFERENCES uploads(id) ON DELETE CASCADE,
                rel_path     TEXT NOT NULL,
                size         INTEGER NOT NULL,
                state        TEXT NOT NULL DEFAULT 'pending',
                session_uri  TEXT,
                sent         INTEGER NOT NULL DEFAULT 0,
                drive_id     TEXT,
                error        TEXT,
                UNIQUE (upload_id, rel_path)
            );
            CREATE INDEX idx_upload_files_upload ON upload_files (upload_id);
            ",
        )?;
    }

    if version < 6 {
        // An upload can be a hand-picked set of files rather than a whole folder.
        // Stored as a JSON array of paths relative to `local_root`; NULL keeps the
        // original meaning, "everything under the folder".
        conn.execute_batch("ALTER TABLE uploads ADD COLUMN only_files TEXT;")?;
    }

    if version < 7 {
        // Where an unfinished file's bytes live: an absolute path inside the
        // temp folder, or `@dest` for the hidden folder inside the destination.
        // Recorded so a resume uses the copy the journal describes, whatever the
        // temp folder setting says now. NULL is a row from before this existed.
        conn.execute_batch("ALTER TABLE files ADD COLUMN part_path TEXT;")?;
    }

    conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn fresh_database_is_at_the_current_version() {
        let conn = open_in_memory().unwrap();
        let v: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
    }

    #[test]
    fn migration_is_idempotent() {
        let conn = open_in_memory().unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        let tables: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='files'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 1);
    }

    #[test]
    fn refuses_a_database_from_a_newer_build() {
        let conn = Connection::open_in_memory().unwrap();
        configure(&conn).unwrap();
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 5)
            .unwrap();
        assert!(matches!(migrate(&conn), Err(DbError::TooNew { .. })));
    }

    #[test]
    fn deleting_a_job_cascades_to_its_files_and_segments() {
        let conn = open_in_memory().unwrap();
        conn.execute(
            "INSERT INTO jobs (id, drive_id, name, root_path, created_at)
             VALUES (1, 'd', 'n', 'C:\\out', 't')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO files (id, job_id, drive_id, rel_path) VALUES (1, 1, 'f', 'a.txt')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO segments (file_id, idx, start, end) VALUES (1, 0, 0, 99)",
            [],
        )
        .unwrap();

        conn.execute("DELETE FROM jobs WHERE id = 1", []).unwrap();

        let files: i64 = conn
            .query_row("SELECT count(*) FROM files", [], |r| r.get(0))
            .unwrap();
        let segs: i64 = conn
            .query_row("SELECT count(*) FROM segments", [], |r| r.get(0))
            .unwrap();
        assert_eq!((files, segs), (0, 0), "orphaned rows survived the cascade");
    }
}
