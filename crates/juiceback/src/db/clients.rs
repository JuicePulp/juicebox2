use rusqlite::{Connection, OptionalExtension, Result, Transaction, TransactionBehavior, params};

use super::types::{ClientFileRecord, FileRecord};

pub enum ReserveQuotaOutcome {
    Reserved(Box<FileRecord>),
    Exceeded { used_bytes: u64, limit_bytes: u64 },
}

/// Sums active, non-peer file bytes linked to `user_id`.
///
/// # Errors
///
/// Returns a SQLite error when the query fails.
pub fn user_used_bytes(
    conn: &Connection,
    user_id: &str,
    now: i64,
    exclude_file_id: Option<&str>,
) -> Result<u64> {
    let used: i64 = match exclude_file_id {
        Some(exclude_id) => conn.query_row(
            "SELECT COALESCE(SUM(MAX(f.size_bytes, 0)), 0)
             FROM client_files cf
             JOIN files f ON f.id = cf.file_id
             WHERE cf.client_key = ?1 AND f.expires_at > ?2 AND f.tier != ?3 AND f.id != ?4",
            params![user_id, now, FileRecord::TIER_PEER, exclude_id],
            |row| row.get(0),
        )?,
        None => conn.query_row(
            "SELECT COALESCE(SUM(MAX(f.size_bytes, 0)), 0)
             FROM client_files cf
             JOIN files f ON f.id = cf.file_id
             WHERE cf.client_key = ?1 AND f.expires_at > ?2 AND f.tier != ?3",
            params![user_id, now, FileRecord::TIER_PEER],
            |row| row.get(0),
        )?,
    };
    Ok(u64::try_from(used).unwrap_or(0))
}

/// Atomically checks the user's quota and inserts a pending owned file.
///
/// # Errors
///
/// Returns a SQLite error when the transaction or insert fails.
pub fn reserve_owned_pending_with_quota(
    conn: &Connection,
    user_id: &str,
    mut record: FileRecord,
    now: i64,
    extra_in_flight_bytes: u64,
    limit_bytes: u64,
) -> Result<ReserveQuotaOutcome> {
    record.status = FileRecord::STATUS_UPLOADING.to_string();
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if limit_bytes > 0 {
        let used_db = user_used_bytes(&tx, user_id, now, None)?;
        let current = used_db.saturating_add(extra_in_flight_bytes);
        let requested = u64::try_from(record.size_bytes).unwrap_or(0);
        let exceeds = if requested == 0 {
            current >= limit_bytes
        } else {
            current.saturating_add(requested) > limit_bytes
        };
        if exceeds {
            return Ok(ReserveQuotaOutcome::Exceeded {
                used_bytes: current,
                limit_bytes,
            });
        }
    }
    super::files::insert_file(&tx, &record)?;
    add_client_file(&tx, user_id, &record)?;
    tx.commit()?;
    Ok(ReserveQuotaOutcome::Reserved(Box::new(record)))
}

pub fn device_belongs_to_user(conn: &Connection, device_id: &str, user_id: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM devices WHERE id = ?1 AND user_id = ?2",
            params![device_id, user_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// False should surface as not found to avoid leaking ids.
pub fn client_owns_file(conn: &Connection, user_id: &str, file_id: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM client_files WHERE client_key = ?1 AND file_id = ?2",
            params![user_id, file_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Upserts the row's metadata but never overwrites the stored delete token.
pub fn add_client_file(conn: &Connection, user_id: &str, record: &FileRecord) -> Result<()> {
    conn.execute(
        "INSERT INTO client_files
         (client_key, file_id, filename, mime_type, size_bytes, uploaded_at, expires_at, delete_token)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(client_key, file_id) DO UPDATE SET
           filename = excluded.filename,
           mime_type = excluded.mime_type,
           size_bytes = excluded.size_bytes,
           uploaded_at = excluded.uploaded_at,
           expires_at = excluded.expires_at",
        params![
            user_id,
            record.id,
            record.filename,
            record.mime_type,
            record.size_bytes,
            record.uploaded_at,
            record.expires_at,
            record.delete_token
        ],
    )?;
    Ok(())
}

/// Distinct users linked to any of `file_ids`.
///
/// # Errors
///
/// Returns a SQLite error when a query fails.
pub fn client_keys_for_files(conn: &Connection, file_ids: &[String]) -> Result<Vec<String>> {
    let mut keys = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for chunk in file_ids.chunks(crate::constants::SQL_PARAM_CHUNK_SIZE) {
        if chunk.is_empty() {
            continue;
        }
        let placeholders: String = (1..=chunk.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT DISTINCT client_key FROM client_files WHERE file_id IN ({placeholders})"
        );
        let mut stmt = conn.prepare(&sql)?;
        let params: Vec<&dyn rusqlite::ToSql> = chunk
            .iter()
            .map(|id| id as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt.query_map(params.as_slice(), |row| row.get::<_, String>(0))?;
        for row in rows {
            let key = row?;
            if seen.insert(key.clone()) {
                keys.push(key);
            }
        }
    }
    Ok(keys)
}

pub fn remove_client_file(conn: &Connection, user_id: &str, file_id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM client_files WHERE client_key = ?1 AND file_id = ?2",
        params![user_id, file_id],
    )?;
    Ok(())
}

pub fn import_verified_client_files(
    conn: &Connection,
    user_id: &str,
    records: &[ClientFileRecord],
) -> Result<usize> {
    let tx = conn.unchecked_transaction()?;
    let mut imported = 0;
    for record in records {
        let verified: bool = tx
            .query_row(
                "SELECT 1 FROM files WHERE id = ?1 AND storage_host = '' AND delete_token = ?2",
                params![record.id, record.token],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if verified {
            imported += tx.execute(
                "INSERT OR IGNORE INTO client_files
                 (client_key, file_id, filename, mime_type, size_bytes, uploaded_at, expires_at, delete_token)
                 SELECT ?1, id, filename, mime_type, size_bytes, uploaded_at, expires_at, delete_token
                 FROM files WHERE id = ?2",
                params![user_id, record.id],
            )?;
        }
    }
    tx.commit()?;
    Ok(imported)
}

/// Replaces the whole list in one transaction; empty drops everything.
pub fn replace_client_files(
    conn: &Connection,
    client_key: &str,
    records: &[ClientFileRecord],
) -> Result<usize> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "DELETE FROM client_files WHERE client_key = ?1",
        params![client_key],
    )?;
    for r in records {
        tx.execute(
            "INSERT OR REPLACE INTO client_files
             (client_key, file_id, filename, mime_type, size_bytes, uploaded_at, expires_at, delete_token)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![client_key, r.id, r.n, r.m, r.s, r.u, r.e, r.token],
        )?;
    }
    tx.commit()?;
    Ok(records.len())
}

pub fn list_client_files(conn: &Connection, client_key: &str) -> Result<Vec<ClientFileRecord>> {
    let mut stmt = conn.prepare(
        "SELECT file_id, delete_token, filename, mime_type, size_bytes, uploaded_at, expires_at
         FROM client_files WHERE client_key = ?1 ORDER BY uploaded_at DESC",
    )?;
    let rows = stmt.query_map(params![client_key], |row| {
        Ok(ClientFileRecord {
            id: row.get(0)?,
            token: row.get(1)?,
            n: row.get(2)?,
            m: row.get(3)?,
            s: row.get(4)?,
            u: row.get(5)?,
            e: row.get(6)?,
        })
    })?;
    rows.collect()
}

pub fn update_client_file_id(
    conn: &Connection,
    client_key: &str,
    old_id: &str,
    new_id: &str,
) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let renamed = update_client_file_id_in_tx(&tx, client_key, old_id, new_id, None)?;
    tx.commit()?;
    Ok(renamed)
}

pub fn update_client_file_id_in_tx(
    tx: &Transaction,
    client_key: &str,
    old_id: &str,
    new_id: &str,
    new_filename: Option<&str>,
) -> Result<bool> {
    if old_id == new_id {
        return Ok(false);
    }
    tx.execute(
        "DELETE FROM client_files WHERE client_key = ?1 AND file_id = ?2",
        params![client_key, new_id],
    )?;
    let affected = tx.execute(
        "UPDATE client_files SET file_id = ?1, filename = COALESCE(?4, filename) \
         WHERE client_key = ?2 AND file_id = ?3",
        params![new_id, client_key, old_id, new_filename],
    )?;
    Ok(affected > 0)
}
