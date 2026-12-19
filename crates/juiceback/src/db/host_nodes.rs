use rusqlite::{Connection, OptionalExtension, Result, params};

use super::types::HostNodeRecord;

const COLUMNS: &str = "id, name, url, region, kind, official, enabled, \
     (api_key != '') AS has_api_key, created_at, updated_at";

fn row_to_host_node(row: &rusqlite::Row) -> rusqlite::Result<HostNodeRecord> {
    Ok(HostNodeRecord {
        id: row.get(0)?,
        name: row.get(1)?,
        url: row.get(2)?,
        region: row.get(3)?,
        kind: row.get(4)?,
        official: row.get::<_, i64>(5)? != 0,
        enabled: row.get::<_, i64>(6)? != 0,
        has_api_key: row.get::<_, i64>(7)? != 0,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

/// Official nodes first, then alphabetical by name.
pub fn list_host_nodes(conn: &Connection) -> Result<Vec<HostNodeRecord>> {
    let sql =
        format!("SELECT {COLUMNS} FROM host_nodes ORDER BY official DESC, name COLLATE NOCASE, id");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], row_to_host_node)?;
    rows.collect()
}

/// Only enabled nodes; used by the public `/api/hosts` endpoint.
pub fn list_enabled_host_nodes(conn: &Connection) -> Result<Vec<HostNodeRecord>> {
    let sql = format!(
        "SELECT {COLUMNS} FROM host_nodes WHERE enabled = 1 \
         ORDER BY official DESC, name COLLATE NOCASE, id"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], row_to_host_node)?;
    rows.collect()
}

/// URLs of enabled nodes marked official in the admin panel. These are
/// trusted with internal juicehost auth headers.
pub fn list_trusted_host_node_urls(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT url FROM host_nodes WHERE official = 1 AND enabled = 1 ORDER BY id")?;
    let rows = stmt.query_map([], |row| row.get(0))?;
    rows.collect()
}

/// Outbound API keys for enabled host nodes. The secret is stored locally so
/// juiceback can authenticate to community nodes that do not share our
/// bootstrap key.
pub fn list_host_node_api_keys(conn: &Connection) -> Result<Vec<(String, String)>> {
    let mut stmt =
        conn.prepare("SELECT url, api_key FROM host_nodes WHERE enabled = 1 AND api_key != ''")?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    rows.collect()
}

/// Sets or clears the outbound API key for a node. Empty clears it.
pub fn set_host_node_api_key(conn: &Connection, id: i64, api_key: &str) -> Result<bool> {
    let affected = conn.execute(
        "UPDATE host_nodes SET api_key = ?1, updated_at = unixepoch() WHERE id = ?2",
        params![api_key, id],
    )?;
    Ok(affected > 0)
}

pub fn get_host_node(conn: &Connection, id: i64) -> Result<Option<HostNodeRecord>> {
    let sql = format!("SELECT {COLUMNS} FROM host_nodes WHERE id = ?1");
    conn.query_row(&sql, params![id], row_to_host_node)
        .optional()
}

/// Excludes `exclude_id` so an update may keep its own URL.
pub fn host_node_url_exists(conn: &Connection, url: &str, exclude_id: Option<i64>) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT id FROM host_nodes WHERE url = ?1 AND id != ?2",
            params![url, exclude_id.unwrap_or(-1)],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

#[allow(clippy::too_many_arguments)]
pub fn create_host_node(
    conn: &Connection,
    name: &str,
    url: &str,
    region: &str,
    kind: &str,
    official: bool,
    enabled: bool,
) -> Result<HostNodeRecord> {
    conn.execute(
        "INSERT INTO host_nodes (name, url, region, kind, official, enabled)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            name,
            url,
            region,
            kind,
            i64::from(official),
            i64::from(enabled)
        ],
    )?;
    let id = conn.last_insert_rowid();
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM host_nodes WHERE id = ?1"),
        params![id],
        row_to_host_node,
    )
}

/// `None` when no row has that id.
#[allow(clippy::too_many_arguments)]
pub fn update_host_node(
    conn: &Connection,
    id: i64,
    name: &str,
    url: &str,
    region: &str,
    kind: &str,
    official: bool,
    enabled: bool,
) -> Result<Option<HostNodeRecord>> {
    let affected = conn.execute(
        "UPDATE host_nodes SET name = ?1, url = ?2, region = ?3, kind = ?4, \
         official = ?5, enabled = ?6, updated_at = unixepoch() WHERE id = ?7",
        params![
            name,
            url,
            region,
            kind,
            i64::from(official),
            i64::from(enabled),
            id
        ],
    )?;
    if affected == 0 {
        return Ok(None);
    }
    get_host_node(conn, id)
}

pub fn delete_host_node(conn: &Connection, id: i64) -> Result<bool> {
    let affected = conn.execute("DELETE FROM host_nodes WHERE id = ?1", params![id])?;
    Ok(affected > 0)
}
