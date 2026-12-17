//! Sessions keyed by a hash of the bearer token; the token is never stored.

use rusqlite::{Connection, OptionalExtension, Result, params};

/// Touches `last_seen_at` at most once per `SESSION_TOUCH_INTERVAL_SECS`;
/// expired or unknown tokens yield `None`.
pub fn resolve_session(
    conn: &Connection,
    token_hash: &str,
    now: i64,
) -> Result<Option<(String, i64)>> {
    let row: Option<(String, i64)> = conn
        .query_row(
            "SELECT user_id, last_seen_at FROM sessions WHERE token_hash = ?1 AND expires_at > ?2",
            params![token_hash, now],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((user_id, last_seen)) = row else {
        return Ok(None);
    };

    if now - last_seen >= crate::constants::SESSION_TOUCH_INTERVAL_SECS {
        conn.execute(
            "UPDATE sessions SET last_seen_at = ?2 WHERE token_hash = ?1",
            params![token_hash, now],
        )?;
        Ok(Some((user_id, now)))
    } else {
        Ok(Some((user_id, last_seen)))
    }
}

pub fn create_session(
    conn: &Connection,
    token_hash: &str,
    user_id: &str,
    now: i64,
    expires_at: i64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO sessions (token_hash, user_id, created_at, expires_at, last_seen_at)
         VALUES (?1, ?2, ?3, ?4, ?3)",
        params![token_hash, user_id, now, expires_at],
    )?;
    Ok(())
}

/// Idle anonymous sessions are kept far shorter than the 90-day cookie life:
/// a session that owns nothing is only a throwaway identity. Sessions tied to
/// files, devices, pairing codes, fetch jobs or dedup index rows are kept until
/// their normal expiry. The window is well above `STALE_UPLOAD_TIMEOUT_SECS`,
/// so a resumable upload can never lose its owner mid-flight.
pub const UNUSED_SESSION_TTL_SECS: i64 = 6 * 60 * 60;

/// Removes expired sessions and idle sessions that own nothing. Returns the
/// number of rows deleted.
pub fn cleanup_unused_sessions(conn: &Connection, now: i64) -> Result<usize> {
    let mut deleted = conn.execute("DELETE FROM sessions WHERE expires_at <= ?1", params![now])?;
    deleted += conn.execute(
        "DELETE FROM sessions
         WHERE last_seen_at <= ?1
           AND NOT EXISTS (
               SELECT 1 FROM client_files WHERE client_files.client_key = sessions.user_id
           )
           AND NOT EXISTS (
               SELECT 1 FROM pairing_codes WHERE pairing_codes.user_id = sessions.user_id
           )
           AND NOT EXISTS (
               SELECT 1 FROM devices WHERE devices.user_id = sessions.user_id
           )
           AND NOT EXISTS (
               SELECT 1 FROM fetch_jobs WHERE fetch_jobs.user_id = sessions.user_id
           )
           AND NOT EXISTS (
               SELECT 1 FROM file_content_index
               WHERE file_content_index.user_id = sessions.user_id
           )",
        params![now.saturating_sub(UNUSED_SESSION_TTL_SECS)],
    )?;
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(conn: &Connection) {
        conn.execute_batch(
            "CREATE TABLE sessions (
                token_hash TEXT PRIMARY KEY, user_id TEXT NOT NULL,
                created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
                last_seen_at INTEGER NOT NULL
            );
            CREATE TABLE client_files (client_key TEXT NOT NULL, file_id TEXT NOT NULL);
            CREATE TABLE pairing_codes (user_id TEXT NOT NULL);
            CREATE TABLE devices (user_id TEXT NOT NULL);
            CREATE TABLE fetch_jobs (user_id TEXT NOT NULL);
            CREATE TABLE file_content_index (user_id TEXT NOT NULL);",
        )
        .unwrap();
    }

    fn insert_session(conn: &Connection, token: &str, user: &str, last_seen: i64, expires: i64) {
        conn.execute(
            "INSERT INTO sessions VALUES (?1, ?2, ?3, ?4, ?3)",
            params![token, user, last_seen, expires],
        )
        .unwrap();
    }

    #[test]
    fn cleanup_keeps_sessions_that_own_something() {
        let conn = Connection::open_in_memory().unwrap();
        setup(&conn);
        let now = 1_000_000;
        let idle = now - UNUSED_SESSION_TTL_SECS - 1;

        insert_session(&conn, "idle", "u-idle", idle, now + 10_000);
        insert_session(&conn, "fresh", "u-fresh", now - 60, now + 10_000);
        insert_session(&conn, "expired", "u-expired", now - 10, now - 1);
        insert_session(&conn, "owns-file", "u-file", idle, now + 10_000);
        insert_session(&conn, "owns-device", "u-device", idle, now + 10_000);
        insert_session(&conn, "owns-pairing", "u-pair", idle, now + 10_000);
        insert_session(&conn, "owns-fetch", "u-fetch", idle, now + 10_000);
        insert_session(&conn, "owns-index", "u-index", idle, now + 10_000);

        conn.execute("INSERT INTO client_files VALUES ('u-file', 'f1')", [])
            .unwrap();
        conn.execute("INSERT INTO devices VALUES ('u-device')", [])
            .unwrap();
        conn.execute("INSERT INTO pairing_codes VALUES ('u-pair')", [])
            .unwrap();
        conn.execute("INSERT INTO fetch_jobs VALUES ('u-fetch')", [])
            .unwrap();
        conn.execute("INSERT INTO file_content_index VALUES ('u-index')", [])
            .unwrap();

        assert_eq!(cleanup_unused_sessions(&conn, now).unwrap(), 2);
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(remaining, 6);
    }
}
