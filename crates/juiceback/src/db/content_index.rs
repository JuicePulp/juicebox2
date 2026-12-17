use rusqlite::{Connection, OptionalExtension, Result, params};

use super::types::FileRecord;

/// Optional whole-file SHA-256 on upload finalize requests. Completion records
/// it server-side so the index no longer depends on a client round trip.
pub const CONTENT_SHA256_HEADER: &str = "x-content-sha256";

const SHA256_HEX_LEN: usize = 64;

/// Lowercases and validates a hex SHA-256; `None` when malformed.
#[must_use]
pub fn normalize_sha256_hex(raw: &str) -> Option<String> {
    let sha = raw.trim().to_ascii_lowercase();
    (sha.len() == SHA256_HEX_LEN && sha.bytes().all(|b| b.is_ascii_hexdigit())).then_some(sha)
}

/// Content -> file index for one owner. Lookups always re-join `files` and
/// `client_files`, so deleted, renewed, expired, unfinished, or no-longer-owned
/// rows simply stop matching without a dedicated cleanup job.
pub fn record_content_index(
    conn: &Connection,
    user_id: &str,
    sha256_hex: &str,
    size_bytes: i64,
    file_id: &str,
    expires_at: i64,
) -> Result<()> {
    // Opportunistic, owner-scoped prune: keeps the index from growing past the
    // owner's live files without a new cleanup path.
    conn.execute(
        "DELETE FROM file_content_index
         WHERE user_id = ?1
           AND NOT EXISTS (
             SELECT 1 FROM files f
             WHERE f.id = file_content_index.file_id AND f.expires_at > unixepoch()
           )",
        params![user_id],
    )?;
    conn.execute(
        "INSERT INTO file_content_index (user_id, sha256_hex, size_bytes, file_id, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(user_id, sha256_hex, size_bytes) DO UPDATE SET
           file_id = excluded.file_id,
           expires_at = excluded.expires_at,
           created_at = unixepoch()",
        params![user_id, sha256_hex, size_bytes, file_id, expires_at],
    )?;
    Ok(())
}

/// Same-owner match only: never reveals another user's file. Public, ready,
/// unexpired, non-peer rows that the caller still owns in `client_files`.
pub fn find_live_content_file(
    conn: &Connection,
    user_id: &str,
    sha256_hex: &str,
    size_bytes: i64,
    now: i64,
) -> Result<Option<FileRecord>> {
    let file_id: Option<String> = conn
        .query_row(
            "SELECT f.id FROM file_content_index i
             JOIN files f ON f.id = i.file_id
             JOIN client_files c ON c.client_key = i.user_id AND c.file_id = f.id
             WHERE i.user_id = ?1 AND i.sha256_hex = ?2 AND i.size_bytes = ?3
               AND f.status = 'ready' AND f.expires_at > ?4
               AND f.tier != ?5 AND f.password_hash IS NULL
             ORDER BY f.uploaded_at DESC
             LIMIT 1",
            params![user_id, sha256_hex, size_bytes, now, FileRecord::TIER_PEER],
            |row| row.get(0),
        )
        .optional()?;
    match file_id {
        Some(id) => super::files::get_file(conn, &id),
        None => Ok(None),
    }
}

/// Registers `sha256_hex` for `file_id` only when the row is exactly what
/// preflight would serve: ready, unexpired, non-peer, unprotected, and still
/// owned by `user_id`. Returns whether an index row was written.
pub fn record_owned_content_index(
    conn: &Connection,
    user_id: &str,
    sha256_hex: &str,
    file_id: &str,
    now: i64,
) -> Result<bool> {
    let Some(record) = super::files::get_file(conn, file_id)? else {
        return Ok(false);
    };
    if record.status != FileRecord::STATUS_READY
        || record.expires_at <= now
        || record.is_protected()
        || record.is_peer()
        || !super::clients::client_owns_file(conn, user_id, file_id)?
    {
        return Ok(false);
    }
    record_content_index(
        conn,
        user_id,
        sha256_hex,
        record.size_bytes,
        file_id,
        record.expires_at,
    )?;
    Ok(true)
}

/// Completion-time registration is an optimization: a bad hash or a DB error
/// is logged and never fails the upload.
pub async fn record_owned_content_index_best_effort(
    state: &std::sync::Arc<crate::state::AppState>,
    user_id: &str,
    sha256_hex: &str,
    file_id: &str,
) {
    let Some(sha) = normalize_sha256_hex(sha256_hex) else {
        tracing::debug!("content index skipped for {file_id}: malformed sha256");
        return;
    };
    let owner = user_id.to_string();
    let id = file_id.to_string();
    let now = chrono::Utc::now().timestamp();
    let result = state
        .db_call("record_owned_content_index", move |db| {
            record_owned_content_index(db, &owner, &sha, &id, now)
        })
        .await;
    match result {
        Ok(true) => tracing::debug!("content index recorded for {file_id}"),
        Ok(false) => tracing::debug!("content index skipped for {file_id}: not indexable"),
        Err(error) => tracing::warn!("content index registration failed for {file_id}: {error}"),
    }
}
