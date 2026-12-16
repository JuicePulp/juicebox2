//! Per-file and site-wide visitor counters, keyed by hashed IP.

use rusqlite::{Connection, Result, params};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitKind {
    View,
    Download,
}

impl HitKind {
    #[must_use]
    pub fn from_name(kind: &str) -> Option<Self> {
        match kind {
            "view" => Some(Self::View),
            "download" => Some(Self::Download),
            _ => None,
        }
    }
}

pub struct FileStatsAggregate {
    pub file_id: String,
    pub viewers: i64,
    pub views: i64,
    pub downloaders: i64,
    pub downloads: i64,
    pub last_seen_at: i64,
}

/// Site-wide totals; `uploaders` counts distinct pairing clients, not accounts.
#[derive(Debug, Default)]
pub struct SiteOverview {
    pub site_visitors: i64,

    pub site_visits: i64,

    pub uploaders: i64,

    pub file_viewers: i64,

    pub file_views: i64,

    pub file_downloads: i64,
}

pub fn record_file_hit(
    conn: &Connection,
    file_id: &str,
    ip_hash: &str,
    kind: HitKind,
    now: i64,
) -> Result<()> {
    record_file_hit_count(conn, file_id, ip_hash, kind, 1, now)
}

pub fn record_file_hit_count(
    conn: &Connection,
    file_id: &str,
    ip_hash: &str,
    kind: HitKind,
    count: u64,
    now: i64,
) -> Result<()> {
    let count = i64::try_from(count).unwrap_or(i64::MAX);
    let (views, downloads) = match kind {
        HitKind::View => (count, 0),
        HitKind::Download => (0, count),
    };
    conn.execute(
        "INSERT INTO file_stats (file_id, ip_hash, first_seen_at, last_seen_at, views, downloads)
         VALUES (?1, ?2, ?3, ?3, ?4, ?5)
         ON CONFLICT(file_id, ip_hash) DO UPDATE SET
             views = views + excluded.views,
             downloads = downloads + excluded.downloads,
             last_seen_at = excluded.last_seen_at",
        params![file_id, ip_hash, now, views, downloads],
    )?;
    Ok(())
}

pub fn record_site_visit(conn: &Connection, ip_hash: &str, now: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO site_visitors (ip_hash, first_seen_at, last_seen_at, visits)
         VALUES (?1, ?2, ?2, 1)
         ON CONFLICT(ip_hash) DO UPDATE SET
             visits = visits + 1,
             last_seen_at = excluded.last_seen_at",
        params![ip_hash, now],
    )?;
    Ok(())
}

pub fn file_stats_for_ids(conn: &Connection, ids: &[String]) -> Result<Vec<FileStatsAggregate>> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for chunk in ids.chunks(crate::constants::SQL_PARAM_CHUNK_SIZE) {
        let unique: Vec<&String> = chunk.iter().filter(|id| seen.insert(id.as_str())).collect();
        if unique.is_empty() {
            continue;
        }
        let placeholders: String = (1..=unique.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT file_id,
                COALESCE(SUM(views > 0), 0),
                COALESCE(SUM(views), 0),
                COALESCE(SUM(downloads > 0), 0),
                COALESCE(SUM(downloads), 0),
                MAX(last_seen_at)
             FROM file_stats WHERE file_id IN ({placeholders}) GROUP BY file_id"
        );
        let params: Vec<&dyn rusqlite::ToSql> =
            unique.iter().map(|s| *s as &dyn rusqlite::ToSql).collect();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params.as_slice(), |row| {
            Ok(FileStatsAggregate {
                file_id: row.get(0)?,
                viewers: row.get(1)?,
                views: row.get(2)?,
                downloaders: row.get(3)?,
                downloads: row.get(4)?,
                last_seen_at: row.get(5)?,
            })
        })?;
        for row in rows {
            out.push(row?);
        }
    }
    Ok(out)
}

pub fn site_overview(conn: &Connection) -> Result<SiteOverview> {
    conn.query_row(
        "SELECT
            (SELECT COUNT(*) FROM site_visitors),
            (SELECT COALESCE(SUM(visits), 0) FROM site_visitors),
            (SELECT COUNT(DISTINCT client_key) FROM client_files),
            (SELECT COUNT(DISTINCT ip_hash) FROM file_stats WHERE views > 0),
            (SELECT COALESCE(SUM(views), 0) FROM file_stats),
            (SELECT COALESCE(SUM(downloads), 0) FROM file_stats)",
        [],
        |row| {
            Ok(SiteOverview {
                site_visitors: row.get(0)?,
                site_visits: row.get(1)?,
                uploaders: row.get(2)?,
                file_viewers: row.get(3)?,
                file_views: row.get(4)?,
                file_downloads: row.get(5)?,
            })
        },
    )
}

pub fn delete_file_stats(conn: &Connection, file_id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM file_stats WHERE file_id = ?1",
        params![file_id],
    )?;
    Ok(())
}

/// Prunes stats for files deleted outside `delete_file`.
pub fn delete_orphan_file_stats(conn: &Connection) -> Result<usize> {
    let affected = conn.execute(
        "DELETE FROM file_stats WHERE file_id NOT IN (SELECT id FROM files)",
        [],
    )?;
    Ok(affected)
}
