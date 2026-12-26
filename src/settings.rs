//! The `settings` table: server-local key/value pairs (wizard progress,
//! the watcher's history cursor, later policies). Not store data, and never
//! secrets — the barkd token is env-only and the wallet mnemonic is never
//! stored anywhere.
//!
//! SCHEMA NOTE (do not "simplify" this back to two columns): the table is
//! created by migrations/0003_settlement.sql with an `updated_at INTEGER
//! NOT NULL` column (0004's `IF NOT EXISTS` copy then no-ops on every
//! migration-created database). The accessors below therefore write
//! updated_at, and the defensive `ensure_table` creates (and, on an old
//! two-column table, ALTERs to) the same shape so both paths converge.

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::AppError;

/// Ensure the settings table exists with the 3-column migration schema
/// (`key`, `value`, `updated_at`). Called once on connection open by
/// [`crate::db::Db::from_connection`] and lazily on raw connections that have
/// not run migrations (such as unit tests or legacy two-column tables).
pub(crate) fn ensure_table(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS settings (\
             key TEXT PRIMARY KEY, \
             value TEXT NOT NULL, \
             updated_at INTEGER NOT NULL DEFAULT 0)",
        [],
    )?;
    // Converge a table created by the OLD two-column defensive path: add
    // the column the migration schema (0003) already requires.
    let has_updated_at: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('settings') WHERE name = 'updated_at'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)?;
    if !has_updated_at {
        conn.execute(
            "ALTER TABLE settings ADD COLUMN updated_at INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}

/// True when SQLite rejected a statement because the `settings` table (or its
/// `updated_at` column on a legacy two-column table) does not exist yet.
fn is_missing_schema(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(_, Some(msg))
            if msg.contains("no such table: settings") || msg.contains("no column named updated_at")
    )
}

/// Read one setting. Missing key → `None`.
pub fn get(conn: &Connection, key: &str) -> Result<Option<String>, AppError> {
    const SQL: &str = "SELECT value FROM settings WHERE key = ?1";
    match conn
        .query_row(SQL, params![key], |row| row.get(0))
        .optional()
    {
        Ok(val) => Ok(val),
        Err(err) if is_missing_schema(&err) => {
            ensure_table(conn)?;
            conn.query_row(SQL, params![key], |row| row.get(0))
                .optional()
                .map_err(Into::into)
        }
        Err(err) => Err(err.into()),
    }
}

/// Write one setting (upsert).
pub fn set(conn: &Connection, key: &str, value: &str) -> Result<(), AppError> {
    // updated_at is NOT NULL in the migration schema (0003) — write it.
    const SQL: &str =
        "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, strftime('%s','now'))
         ON CONFLICT(key) DO UPDATE SET value = excluded.value,
            updated_at = excluded.updated_at";
    match conn.execute(SQL, params![key, value]) {
        Ok(_) => Ok(()),
        Err(err) if is_missing_schema(&err) => {
            ensure_table(conn)?;
            conn.execute(SQL, params![key, value])?;
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

/// Delete one setting key (no-op if absent).
pub fn delete(conn: &Connection, key: &str) -> Result<(), AppError> {
    const SQL: &str = "DELETE FROM settings WHERE key = ?1";
    match conn.execute(SQL, params![key]) {
        Ok(_) => Ok(()),
        Err(err) if is_missing_schema(&err) => {
            ensure_table(conn)?;
            conn.execute(SQL, params![key])?;
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

/// Read one setting as a boolean ("true" / anything else).
pub fn get_bool(conn: &Connection, key: &str) -> Result<bool, AppError> {
    Ok(matches!(get(conn, key)?, Some(value) if value == "true"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_default_to_false() {
        let conn = Connection::open_in_memory().unwrap();
        assert!(!get_bool(&conn, "setup_complete").unwrap());
        assert_eq!(get(&conn, "missing").unwrap(), None);

        set(&conn, "setup_complete", "true").unwrap();
        assert!(get_bool(&conn, "setup_complete").unwrap());

        set(&conn, "setup_complete", "false").unwrap();
        assert!(!get_bool(&conn, "setup_complete").unwrap());

        delete(&conn, "setup_complete").unwrap();
        assert_eq!(get(&conn, "setup_complete").unwrap(), None);
    }

    #[test]
    fn settings_delete_and_set_work_first_on_raw_and_legacy_connections() {
        // Delete as the very first operation on a bare connection creates the table cleanly.
        let bare = Connection::open_in_memory().unwrap();
        delete(&bare, "missing").unwrap();
        set(&bare, "k", "v").unwrap();
        assert_eq!(get(&bare, "k").unwrap().as_deref(), Some("v"));

        // Legacy two-column table (without updated_at) converges automatically on write.
        let legacy = Connection::open_in_memory().unwrap();
        legacy
            .execute(
                "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
                [],
            )
            .unwrap();
        legacy
            .execute("INSERT INTO settings (key, value) VALUES ('old', '1')", [])
            .unwrap();
        assert_eq!(get(&legacy, "old").unwrap().as_deref(), Some("1"));
        set(&legacy, "old", "2").unwrap();
        assert_eq!(get(&legacy, "old").unwrap().as_deref(), Some("2"));
    }

    #[tokio::test]
    async fn settings_work_through_db_open_without_per_call_ddl() {
        let db = crate::db::Db::open(":memory:").unwrap();
        db.call(|conn| {
            assert_eq!(get(conn, "k")?, None);
            set(conn, "k", "one")?;
            assert_eq!(get(conn, "k")?.as_deref(), Some("one"));
            set(conn, "k", "two")?;
            assert_eq!(get(conn, "k")?.as_deref(), Some("two"));
            delete(conn, "k")?;
            assert_eq!(get(conn, "k")?, None);
            Ok(())
        })
        .await
        .unwrap();
    }
}
