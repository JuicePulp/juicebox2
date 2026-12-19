use std::collections::HashSet;

use rusqlite::{Connection, Result, params};

pub fn init_db(conn: &Connection) -> Result<()> {
    create_base_schema(conn)?;
    apply_migrations(conn)?;
    Ok(())
}

pub fn migration_count() -> u32 {
    MIGRATIONS.len() as u32
}

/// Highest applied migration; 0 on a fresh database.
pub fn schema_version(conn: &Connection) -> Result<u32> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version    INTEGER PRIMARY KEY,
            applied_at INTEGER NOT NULL DEFAULT (unixepoch())
        )",
        [],
    )?;
    let max: Option<u32> =
        conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
            row.get(0)
        })?;
    Ok(max.unwrap_or(0))
}

/// Append only: the 1-based index is the version; inserting in the middle
/// renumbers every later step.
const MIGRATIONS: &[(&str, fn(&Connection) -> Result<()>)] = &[
    ("failed_logins.ip_hash", m01_failed_logins_ip_hash),
    ("files.storage_host", m02_files_storage_host),
    ("reports.email", m03_reports_email),
    ("announcements.mode", m04_announcements_mode),
    ("files.status", m05_files_status),
    ("pairing_codes.ip_hash", m06_pairing_codes_ip_hash),
    ("fetch_jobs.progress", m07_fetch_jobs_progress),
    ("client_files.legacy_index", m08_client_files_legacy_index),
    ("files.protected_links", m09_files_protected_links),
    ("reports.password", m10_reports_password),
    ("files.per_file_dek", m11_files_per_file_dek),
    ("visitor_stats", m12_visitor_stats),
    ("files.hot_tier", m13_files_hot_tier),
    ("ip_geolocation", m14_ip_geolocation),
    ("files.tier_pinned", m15_files_tier_pinned),
    ("promo_state.embed_attempt", m16_promo_state_embed_attempt),
    ("files.video_meta", m17_files_video_meta),
    ("fetch_jobs.total_bytes", m18_fetch_jobs_total_bytes),
    ("host_nodes", m19_host_nodes),
    ("files.peer_metadata", m20_files_peer_metadata),
    ("host_api_keys", m21_host_api_keys),
    ("file_content_index", m22_file_content_index),
    ("parallel_upload_parts", m23_parallel_upload_parts),
    ("host_nodes.api_key", m24_host_node_api_key),
];

fn m14_ip_geolocation(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ip_location (
            ip_hash       TEXT PRIMARY KEY,
            country       TEXT NOT NULL DEFAULT '',
            region        TEXT NOT NULL DEFAULT '',
            city          TEXT NOT NULL DEFAULT '',
            lat           REAL NOT NULL DEFAULT 0,
            lon           REAL NOT NULL DEFAULT 0,
            resolved_at   INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS geo_queue (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            enc_ip        TEXT NOT NULL,
            ip_hash       TEXT NOT NULL,
            attempts      INTEGER NOT NULL DEFAULT 0,
            enqueued_at   INTEGER NOT NULL
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_geo_queue_hash ON geo_queue(ip_hash);",
    )?;
    Ok(())
}

fn apply_migrations(conn: &Connection) -> Result<()> {
    schema_version(conn)?;
    let applied: HashSet<u32> = conn
        .prepare("SELECT version FROM schema_migrations")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for (idx, (name, migrate)) in MIGRATIONS.iter().enumerate() {
        let version = idx as u32 + 1;
        if applied.contains(&version) {
            continue;
        }
        tracing::debug!("applying schema migration v{version}: {name}");
        migrate(conn)?;

        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version) VALUES (?1)",
            params![version],
        )?;
    }
    Ok(())
}

/// Guards against re-adding a column, including ones in the base schema.
fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    Ok(conn
        .prepare(&format!("PRAGMA table_info({table})"))?
        .query_map([], |row| row.get::<_, String>(1))?
        .any(|name| name.is_ok_and(|n| n == column)))
}

fn m01_failed_logins_ip_hash(conn: &Connection) -> Result<()> {
    if !has_column(conn, "failed_logins", "ip_hash")? {
        conn.execute(
            "ALTER TABLE failed_logins ADD COLUMN ip_hash TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    Ok(())
}

fn m02_files_storage_host(conn: &Connection) -> Result<()> {
    if !has_column(conn, "files", "storage_host")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN storage_host TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    Ok(())
}

fn m03_reports_email(conn: &Connection) -> Result<()> {
    if !has_column(conn, "reports", "email")? {
        conn.execute("ALTER TABLE reports ADD COLUMN email TEXT", [])?;
    }
    Ok(())
}

fn m04_announcements_mode(conn: &Connection) -> Result<()> {
    if !has_column(conn, "announcements", "mode")? {
        conn.execute(
            "ALTER TABLE announcements ADD COLUMN mode TEXT NOT NULL DEFAULT 'warning'",
            [],
        )?;
    }
    Ok(())
}

fn m05_files_status(conn: &Connection) -> Result<()> {
    if !has_column(conn, "files", "status")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN status TEXT NOT NULL DEFAULT 'ready'",
            [],
        )?;
    }

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_files_status_uploaded ON files(status, uploaded_at)",
        [],
    )?;
    Ok(())
}

fn m06_pairing_codes_ip_hash(conn: &Connection) -> Result<()> {
    if !has_column(conn, "pairing_codes", "ip_hash")? {
        conn.execute(
            "ALTER TABLE pairing_codes ADD COLUMN ip_hash TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    Ok(())
}

fn m07_fetch_jobs_progress(conn: &Connection) -> Result<()> {
    if !has_column(conn, "fetch_jobs", "stage")? {
        conn.execute(
            "ALTER TABLE fetch_jobs ADD COLUMN stage TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    if !has_column(conn, "fetch_jobs", "bytes_received")? {
        conn.execute(
            "ALTER TABLE fetch_jobs ADD COLUMN bytes_received INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}

fn m18_fetch_jobs_total_bytes(conn: &Connection) -> Result<()> {
    // ignore the duplicate-column error for databases that already have it
    let _ = conn.execute(
        "ALTER TABLE fetch_jobs ADD COLUMN total_bytes INTEGER NOT NULL DEFAULT 0",
        [],
    );
    Ok(())
}

/// Upload-picker nodes. The historical built-in official nodes are seeded once
/// so existing installs keep their current list after upgrading.
fn m19_host_nodes(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS host_nodes (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            name       TEXT NOT NULL,
            url        TEXT NOT NULL UNIQUE,
            region     TEXT NOT NULL DEFAULT '',
            kind       TEXT NOT NULL DEFAULT 'storage',
            official   INTEGER NOT NULL DEFAULT 0,
            enabled    INTEGER NOT NULL DEFAULT 1,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at INTEGER NOT NULL DEFAULT (unixepoch())
        );
        CREATE INDEX IF NOT EXISTS idx_host_nodes_order
            ON host_nodes(enabled, official DESC, name);",
    )?;
    for (name, url, region, kind) in [
        ("Europe-1", "https://f-eu1.juicey.dev", "Europe", "storage"),
        ("Europe-2", "https://f-eu2.juicey.dev", "Europe", "storage"),
        (
            "US-1",
            "https://f-us1.juicey.dev",
            "United States",
            "storage",
        ),
    ] {
        conn.execute(
            "INSERT OR IGNORE INTO host_nodes (name, url, region, kind, official, enabled)
             VALUES (?1, ?2, ?3, ?4, 1, 1)",
            params![name, url, region, kind],
        )?;
    }
    Ok(())
}

fn m20_files_peer_metadata(conn: &Connection) -> Result<()> {
    if !has_column(conn, "files", "peer_device_id")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN peer_device_id TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    if !has_column(conn, "files", "last_seen")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN last_seen INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_files_peer_device ON files(tier, peer_device_id)",
        [],
    )?;
    Ok(())
}

fn m08_client_files_legacy_index(conn: &Connection) -> Result<()> {
    conn.execute("DROP INDEX IF EXISTS idx_client_files_client", [])?;
    Ok(())
}

fn m09_files_protected_links(conn: &Connection) -> Result<()> {
    if !has_column(conn, "files", "password_hash")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN password_hash TEXT DEFAULT NULL",
            [],
        )?;
    }
    if !has_column(conn, "files", "is_encrypted")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN is_encrypted INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !has_column(conn, "files", "enc_header")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN enc_header TEXT DEFAULT NULL",
            [],
        )?;
    }
    Ok(())
}

fn m10_reports_password(conn: &Connection) -> Result<()> {
    if !has_column(conn, "reports", "password")? {
        conn.execute(
            "ALTER TABLE reports ADD COLUMN password TEXT DEFAULT NULL",
            [],
        )?;
    }
    Ok(())
}

fn m11_files_per_file_dek(conn: &Connection) -> Result<()> {
    if !has_column(conn, "files", "dek_wrapped")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN dek_wrapped TEXT DEFAULT NULL",
            [],
        )?;
    }
    if !has_column(conn, "files", "dek_salt")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN dek_salt TEXT DEFAULT NULL",
            [],
        )?;
    }
    if !has_column(conn, "files", "dek_escrow")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN dek_escrow TEXT DEFAULT NULL",
            [],
        )?;
    }
    if !has_column(conn, "files", "key_version")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN key_version INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}

fn m13_files_hot_tier(conn: &Connection) -> Result<()> {
    if !has_column(conn, "files", "tier")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN tier TEXT NOT NULL DEFAULT 'standard'",
            [],
        )?;
    }
    if !has_column(conn, "files", "r2_key")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN r2_key TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS promo_state (
            file_id        TEXT PRIMARY KEY,
            views_seen     INTEGER NOT NULL DEFAULT 0,
            downloads_seen INTEGER NOT NULL DEFAULT 0,
            checked_at     INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_files_tier_status ON files(tier, status);",
    )?;
    Ok(())
}

fn m15_files_tier_pinned(conn: &Connection) -> Result<()> {
    if !has_column(conn, "files", "tier_pinned")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN tier_pinned INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_files_tier_pinned ON files(tier_pinned);")?;
    Ok(())
}

fn m16_promo_state_embed_attempt(conn: &Connection) -> Result<()> {
    if !has_column(conn, "promo_state", "embed_attempt_at")? {
        conn.execute(
            "ALTER TABLE promo_state ADD COLUMN embed_attempt_at INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}

fn m17_files_video_meta(conn: &Connection) -> Result<()> {
    if !has_column(conn, "files", "title")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN title TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    if !has_column(conn, "files", "author")? {
        conn.execute(
            "ALTER TABLE files ADD COLUMN author TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    Ok(())
}

fn m12_visitor_stats(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS file_stats (
            file_id       TEXT NOT NULL,
            ip_hash       TEXT NOT NULL,
            first_seen_at INTEGER NOT NULL,
            last_seen_at  INTEGER NOT NULL,
            views         INTEGER NOT NULL DEFAULT 0,
            downloads     INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (file_id, ip_hash)
        );
        CREATE INDEX IF NOT EXISTS idx_file_stats_file ON file_stats(file_id);
        CREATE TABLE IF NOT EXISTS site_visitors (
            ip_hash       TEXT PRIMARY KEY,
            first_seen_at INTEGER NOT NULL,
            last_seen_at  INTEGER NOT NULL,
            visits        INTEGER NOT NULL DEFAULT 0
        );",
    )?;
    Ok(())
}

/// Base tables only; later columns and tables come from `MIGRATIONS`.
fn create_base_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS sessions (
            token_hash   TEXT PRIMARY KEY,
            user_id      TEXT NOT NULL,
            created_at   INTEGER NOT NULL,
            expires_at   INTEGER NOT NULL,
            last_seen_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_sessions_expires ON sessions(expires_at);",
    )?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS files (
            id            TEXT PRIMARY KEY,
            filename      TEXT NOT NULL,
            mime_type     TEXT NOT NULL,
            size_bytes    INTEGER NOT NULL,
            storage_path  TEXT NOT NULL UNIQUE,
            delete_token  TEXT NOT NULL,
            uploaded_at   INTEGER NOT NULL,
            expires_at    INTEGER NOT NULL,
            uploader_ip   TEXT
        )",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS admins (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            username      TEXT NOT NULL UNIQUE,
            password_hash TEXT NOT NULL,
            created_at    INTEGER NOT NULL DEFAULT (unixepoch())
        )",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS reports (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            file_url      TEXT NOT NULL,
            reason        TEXT NOT NULL,
            details       TEXT NOT NULL DEFAULT '',
            reporter_ip   TEXT,
            email         TEXT,
            created_at    INTEGER NOT NULL DEFAULT (unixepoch())
        )",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS banned_ips (
            ip          TEXT PRIMARY KEY,
            reason      TEXT NOT NULL DEFAULT '',
            banned_by   TEXT NOT NULL DEFAULT 'admin',
            banned_at   INTEGER NOT NULL DEFAULT (unixepoch())
        )",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS announcements (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            message     TEXT NOT NULL DEFAULT '',
            link_url    TEXT NOT NULL DEFAULT '',
            mode        TEXT NOT NULL DEFAULT 'warning',
            is_active   INTEGER NOT NULL DEFAULT 0,
            created_at  INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at  INTEGER NOT NULL DEFAULT (unixepoch())
        )",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS feedback (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            message       TEXT NOT NULL,
            email         TEXT,
            reporter_ip   TEXT,
            created_at    INTEGER NOT NULL DEFAULT (unixepoch())
        )",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS hosters (
            host          TEXT PRIMARY KEY,
            first_seen_at INTEGER NOT NULL DEFAULT (unixepoch()),
            last_seen_at  INTEGER NOT NULL DEFAULT (unixepoch()),
            last_status   TEXT NOT NULL DEFAULT 'unknown',
            last_error    TEXT NOT NULL DEFAULT '',
            banned        INTEGER NOT NULL DEFAULT 0,
            banned_reason TEXT NOT NULL DEFAULT '',
            banned_by     TEXT NOT NULL DEFAULT '',
            banned_at     INTEGER
        )",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_hosters_last_seen ON hosters(last_seen_at)",
        [],
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_expires_at ON files(expires_at)",
        [],
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_reports_created_at ON reports(created_at)",
        [],
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_feedback_created_at ON feedback(created_at)",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS failed_logins (
            username   TEXT NOT NULL,
            ip_hash    TEXT NOT NULL DEFAULT '',
            attempt_at INTEGER NOT NULL DEFAULT (unixepoch())
        )",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS aliases (
            old_id    TEXT PRIMARY KEY,
            new_id    TEXT NOT NULL,
            created_at INTEGER NOT NULL DEFAULT (unixepoch())
        )",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_failed_logins_username ON failed_logins(username)",
        [],
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_failed_logins_user_ip ON failed_logins(username, ip_hash, attempt_at)",
        [],
    )?;

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS pairing_codes (
            code_hash TEXT PRIMARY KEY,
            user_id TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL,
            used INTEGER NOT NULL DEFAULT 0,
            ip_hash TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS idx_pairing_codes_expires ON pairing_codes(expires_at);",
    )?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_pairing_codes_user ON pairing_codes(user_id, used, expires_at)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_pairing_codes_ip ON pairing_codes(ip_hash, used, expires_at)",
        [],
    )?;

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS devices (
            id TEXT PRIMARY KEY,
            user_id TEXT NOT NULL,
            device_name TEXT NOT NULL,
            paired_at INTEGER NOT NULL,
            last_seen_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_devices_user ON devices(user_id);",
    )?;

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS client_files (
            client_key   TEXT NOT NULL,
            file_id      TEXT NOT NULL,
            filename     TEXT NOT NULL DEFAULT '',
            mime_type    TEXT NOT NULL DEFAULT '',
            size_bytes   INTEGER NOT NULL DEFAULT 0,
            uploaded_at  INTEGER NOT NULL DEFAULT 0,
            expires_at   INTEGER NOT NULL DEFAULT 0,
            delete_token TEXT NOT NULL,
            PRIMARY KEY (client_key, file_id)
        );
        CREATE INDEX IF NOT EXISTS idx_client_files_client_uploaded ON client_files(client_key, uploaded_at);",
    )?;

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS fetch_jobs (
            id          TEXT PRIMARY KEY,
            user_id     TEXT NOT NULL,
            source_url  TEXT NOT NULL,
            status      TEXT NOT NULL DEFAULT 'pending',
            error       TEXT NOT NULL DEFAULT '',
            file_id     TEXT NOT NULL DEFAULT '',
            created_at  INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at  INTEGER NOT NULL DEFAULT (unixepoch())
        );
        CREATE INDEX IF NOT EXISTS idx_fetch_jobs_user ON fetch_jobs(user_id);
        CREATE INDEX IF NOT EXISTS idx_fetch_jobs_updated ON fetch_jobs(updated_at);
        CREATE INDEX IF NOT EXISTS idx_fetch_jobs_status_updated ON fetch_jobs(status, updated_at);",
    )?;

    Ok(())
}

/// Host API keys are hashed at rest; juicehost compares SHA-256 digests.
fn m21_host_api_keys(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS host_api_keys (
            id           INTEGER PRIMARY KEY AUTOINCREMENT,
            label        TEXT NOT NULL,
            key_hash     TEXT NOT NULL UNIQUE,
            key_prefix   TEXT NOT NULL,
            enabled      INTEGER NOT NULL DEFAULT 1,
            created_by   TEXT NOT NULL DEFAULT '',
            created_at   INTEGER NOT NULL DEFAULT (unixepoch()),
            revoked_by   TEXT,
            revoked_at   INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_host_api_keys_active ON host_api_keys(enabled);",
    )?;
    Ok(())
}

/// Same-user content dedup: (owner, content hash, size) -> file id. Liveness is
/// resolved by joining `files`/`client_files`, so no expiry cleanup is needed.
fn m24_host_node_api_key(conn: &Connection) -> Result<()> {
    if !has_column(conn, "host_nodes", "api_key")? {
        conn.execute(
            "ALTER TABLE host_nodes ADD COLUMN api_key TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    Ok(())
}

fn m22_file_content_index(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS file_content_index (
            user_id    TEXT NOT NULL,
            sha256_hex TEXT NOT NULL,
            size_bytes INTEGER NOT NULL,
            file_id    TEXT NOT NULL,
            expires_at INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            PRIMARY KEY (user_id, sha256_hex, size_bytes)
        );
        CREATE INDEX IF NOT EXISTS idx_file_content_index_file ON file_content_index(file_id);",
    )?;
    Ok(())
}

/// The parts issued by a parallel direct reservation. `part_id` is unique so a
/// part object can only ever be concatenated into the file it was issued for.
fn m23_parallel_upload_parts(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS parallel_upload_parts (
            file_id    TEXT NOT NULL,
            part_index INTEGER NOT NULL,
            part_id    TEXT NOT NULL,
            part_size  INTEGER NOT NULL,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            PRIMARY KEY (file_id, part_index),
            UNIQUE (part_id)
        );
        CREATE INDEX IF NOT EXISTS idx_parallel_upload_parts_file
            ON parallel_upload_parts(file_id);",
    )?;
    Ok(())
}
