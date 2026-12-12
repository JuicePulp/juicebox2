use rusqlite::{Connection, Result, params};

use super::types::HostApiKeyRecord;

pub fn create_host_api_key(
    conn: &Connection,
    label: &str,
    key_hash: &str,
    key_prefix: &str,
    created_by: &str,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO host_api_keys (label, key_hash, key_prefix, created_by)
         VALUES (?1, ?2, ?3, ?4)",
        params![label, key_hash, key_prefix, created_by],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn list_host_api_keys(conn: &Connection) -> Result<Vec<HostApiKeyRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, label, key_prefix, enabled, created_by, created_at,
                COALESCE(revoked_by, ''), revoked_at
         FROM host_api_keys
         ORDER BY created_at DESC, id DESC",
    )?;
    stmt.query_map([], |row| {
        Ok(HostApiKeyRecord {
            id: row.get(0)?,
            label: row.get(1)?,
            key_prefix: row.get(2)?,
            enabled: row.get::<_, i64>(3)? != 0,
            created_by: row.get(4)?,
            created_at: row.get(5)?,
            revoked_by: row.get(6)?,
            revoked_at: row.get(7)?,
        })
    })?
    .collect()
}

/// Revokes once; returns false when the id is unknown or already revoked.
pub fn revoke_host_api_key(conn: &Connection, id: i64, revoked_by: &str) -> Result<bool> {
    let affected = conn.execute(
        "UPDATE host_api_keys
         SET enabled = 0, revoked_by = ?1, revoked_at = unixepoch()
         WHERE id = ?2 AND enabled = 1",
        params![revoked_by, id],
    )?;
    Ok(affected > 0)
}

/// Hashes handed to juicehost; it never sees the plaintext keys.
pub fn list_active_host_api_key_hashes(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT key_hash FROM host_api_keys WHERE enabled = 1 ORDER BY id")?;
    stmt.query_map([], |row| row.get(0))?.collect()
}
