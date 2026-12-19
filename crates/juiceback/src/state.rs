use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, RwLock},
};

use dashmap::DashMap;
use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;

use crate::{
    config::Config,
    error::AppError,
    hosts::DeploymentHosts,
    storage_client::JuicehostConfig,
    tus::{PartSessionMap, TusMap, TusSenderMap},
};

pub type DbPool = Pool<SqliteConnectionManager>;

fn trimmed_host(raw: &str) -> Option<&str> {
    let value = raw.trim().trim_end_matches('/');
    (!value.is_empty()).then_some(value)
}

pub struct ConnectedDevice {
    pub device_id: String,
    pub device_name: String,
    /// Closing it signals disconnect.
    pub sender: tokio::sync::mpsc::Sender<String>,
    pub connected_at: std::time::Instant,
    pub last_heartbeat: std::time::Instant,
}

#[derive(Clone, Debug)]
pub enum PresenceEvent {
    DeviceConnected {
        device_id: String,
        device_name: String,
    },
    DeviceDisconnected {
        device_id: String,
    },
    PingResponse {
        device_id: String,
    },
    QuotaUpdated {
        used_bytes: u64,
        limit_bytes: u64,
        remaining_bytes: u64,
    },
}

#[derive(Clone)]
pub struct AppState {
    pub db: DbPool,
    pub config: Arc<Config>,
    pub hosts: DeploymentHosts,
    /// Enabled nodes marked official in the admin panel. Kept in sync with
    /// `host_nodes` so trusting a node in the GUI takes effect immediately.
    pub trusted_host_nodes: Arc<RwLock<HashSet<String>>>,
    /// Per-node outbound API keys for community/remote hosts.
    pub host_node_api_keys: Arc<RwLock<HashMap<String, String>>>,
    pub http: reqwest::Client,
    pub tus: TusMap,

    pub tus_senders: TusSenderMap,

    pub part_sessions: PartSessionMap,

    pub push_handles: Arc<DashMap<String, tokio::task::JoinHandle<Result<(), String>>>>,

    /// In-memory mirror of the ban list, checked on every request.
    pub banned_ips: DashMap<String, ()>,

    pub juicehost_headers: reqwest::header::HeaderMap,

    pub upload_semaphore: Arc<tokio::sync::Semaphore>,

    /// `None` means the startup fetch failed and the server is degraded.
    pub jh_config: Arc<std::sync::RwLock<Option<Arc<JuicehostConfig>>>>,

    pub jh_config_updated_at: Arc<std::sync::RwLock<Option<std::time::Instant>>>,

    pub connected_devices: DashMap<String, Vec<Arc<tokio::sync::Mutex<ConnectedDevice>>>>,

    pub presence_listeners: DashMap<String, tokio::sync::broadcast::Sender<PresenceEvent>>,
    pub presence_semaphore: Arc<tokio::sync::Semaphore>,
    pub presence_by_ip: DashMap<std::net::IpAddr, usize>,
    pub notification_semaphore: Arc<tokio::sync::Semaphore>,
    pub mint_limiter: Arc<crate::mint_limiter::MintLimiter>,
    pub unlock_limiter: Arc<crate::mint_limiter::MintLimiter>,
}

impl AppState {
    pub fn new(
        pool: DbPool,
        config: Config,
        http: reqwest::Client,
        juicehost_headers: reqwest::header::HeaderMap,
        jh_config: Option<JuicehostConfig>,
    ) -> Arc<Self> {
        let mint_limiter = Arc::new(crate::mint_limiter::MintLimiter::new(
            config.dte_mint_limit,
            config.dte_mint_window_secs,
            config.dte_mint_burst,
        ));

        let unlock_limiter = Arc::new(crate::mint_limiter::MintLimiter::new(
            config.password_try_limit,
            config.password_try_window_secs,
            config.password_try_limit.clamp(1, 3),
        ));

        let max_concurrent_uploads = config.max_concurrent_uploads.max(1) as usize;
        let config_fresh = jh_config.is_some();
        let hosts = DeploymentHosts::from_config(&config);

        Arc::new(Self {
            db: pool,
            config: Arc::new(config),
            hosts,
            trusted_host_nodes: Arc::new(RwLock::new(HashSet::new())),
            host_node_api_keys: Arc::new(RwLock::new(HashMap::new())),
            http,
            tus: crate::tus::new_tus_state(),
            tus_senders: crate::tus::new_tus_sender_map(),
            part_sessions: crate::tus::new_part_session_map(),
            push_handles: Arc::new(DashMap::new()),
            banned_ips: DashMap::new(),
            juicehost_headers,
            upload_semaphore: Arc::new(tokio::sync::Semaphore::new(max_concurrent_uploads)),
            jh_config: Arc::new(std::sync::RwLock::new(jh_config.map(Arc::new))),
            jh_config_updated_at: Arc::new(std::sync::RwLock::new(
                config_fresh.then(std::time::Instant::now),
            )),
            connected_devices: DashMap::new(),
            presence_listeners: DashMap::new(),
            presence_semaphore: Arc::new(tokio::sync::Semaphore::new(
                crate::constants::MAX_SSE_CONNECTIONS,
            )),
            presence_by_ip: DashMap::new(),
            notification_semaphore: Arc::new(tokio::sync::Semaphore::new(8)),
            mint_limiter,
            unlock_limiter,
        })
    }

    #[must_use]
    pub fn is_banned(&self, ip: &str) -> bool {
        self.banned_ips.contains_key(ip)
    }

    /// Internal auth headers only go to configured first-party hosts and
    /// enabled nodes marked official in the admin panel.
    pub(crate) fn is_official_host(&self, host: &str) -> bool {
        if self.hosts.is_trusted_target(host) {
            return true;
        }
        let Some(host) = trimmed_host(host) else {
            return false;
        };
        self.trusted_host_nodes
            .read()
            .is_ok_and(|trusted| trusted.contains(host))
    }

    /// Reloads the GUI-managed trusted-host and per-node API key lists.
    pub async fn refresh_trusted_host_nodes(self: &Arc<Self>) -> Result<(), AppError> {
        let urls = self
            .db_call("list_trusted_host_node_urls", |db| {
                crate::db::list_trusted_host_node_urls(db)
            })
            .await?;
        let trusted = urls
            .into_iter()
            .filter_map(|url| trimmed_host(&url).map(str::to_owned))
            .collect();
        if let Ok(mut guard) = self.trusted_host_nodes.write() {
            *guard = trusted;
        }

        let keys = self
            .db_call("list_host_node_api_keys", |db| {
                crate::db::list_host_node_api_keys(db)
            })
            .await?;
        let keys = keys
            .into_iter()
            .filter_map(|(url, key)| trimmed_host(&url).map(|host| (host.to_owned(), key)))
            .collect();
        if let Ok(mut guard) = self.host_node_api_keys.write() {
            *guard = keys;
        }
        Ok(())
    }

    /// Per-node upload-ticket key. A remote juicehost with its own API key
    /// also uses that key as its ticket secret, so direct uploads to it must be
    /// signed with the node key instead of this deployment's JWT secret.
    pub(crate) fn ticket_secret_for_host(&self, host: Option<&str>) -> String {
        let key = host
            .and_then(trimmed_host)
            .and_then(|host| self.host_node_api_keys.read().ok()?.get(host).cloned());
        key.unwrap_or_else(|| self.config.ticket_jwt_secret.clone())
    }

    /// Internal headers to use for a custom host. Per-node keys override the
    /// shared bootstrap key while keeping the deployment origin header.
    pub(crate) fn headers_for_host(&self, host: &str) -> Option<reqwest::header::HeaderMap> {
        let host = trimmed_host(host)?;
        let key = self.host_node_api_keys.read().ok()?.get(host)?.clone();
        let value = reqwest::header::HeaderValue::from_str(&key).ok()?;
        let mut headers = self.juicehost_headers.clone();
        headers.insert(juiceproto::headers::HOST_API_KEY, value);
        Some(headers)
    }

    /// `ServiceUnavailable` in degraded mode.
    pub fn juicehost_config(&self) -> Result<Arc<JuicehostConfig>, AppError> {
        let cfg = self
            .jh_config
            .read()
            .map_err(|_| AppError::Internal("config lock poisoned".into()))?
            .clone();
        cfg.ok_or_else(|| {
            AppError::ServiceUnavailable("juicehost config unavailable (degraded mode)".into())
        })
    }

    pub async fn refresh_juicehost_config(&self) -> Result<Arc<JuicehostConfig>, String> {
        let cfg = crate::storage_client::fetch_juicehost_config(
            &self.http,
            &self.config.juicehost_url,
            &self.juicehost_headers,
        )
        .await?;
        let fresh = Arc::new(cfg);
        if let Ok(mut slot) = self.jh_config.write() {
            *slot = Some(Arc::clone(&fresh));
        }
        if let Ok(mut at) = self.jh_config_updated_at.write() {
            *at = Some(std::time::Instant::now());
        }
        Ok(fresh)
    }

    /// Retries the fetch once if startup left the cache empty.
    pub async fn juicehost_config_or_refresh(&self) -> Result<Arc<JuicehostConfig>, AppError> {
        if let Ok(cfg) = self.juicehost_config() {
            return Ok(cfg);
        }
        self.refresh_juicehost_config()
            .await
            .map_err(AppError::ServiceUnavailable)
    }

    pub fn juicehost_config_stale(&self) -> bool {
        let at = self
            .jh_config_updated_at
            .read()
            .map_or(None, |guard| *guard);
        match at {
            None => self.jh_config.read().is_ok_and(|slot| slot.is_some()),
            Some(instant) => {
                instant.elapsed()
                    >= std::time::Duration::from_secs(
                        crate::constants::HEALTHY_CONFIG_REFRESH_INTERVAL_SECS,
                    )
            }
        }
    }

    pub fn reload_banned_ips(&self) {
        if let Ok(conn) = self.db.get()
            && let Ok(ips) = crate::db::load_banned_ips_set(&conn)
        {
            self.banned_ips.clear();
            for ip in ips {
                self.banned_ips.insert(ip, ());
            }
            tracing::info!("reloaded {} banned IPs", self.banned_ips.len());
        }
    }

    pub async fn ban_ip(
        self: &Arc<Self>,
        ip: &str,
        reason: &str,
        banned_by: &str,
    ) -> Result<(), AppError> {
        let ip_c = ip.to_string();
        let reason_c = reason.to_string();
        let banned_by_c = banned_by.to_string();
        self.db_call("ban_ip", move |db| {
            crate::db::ban_ip(db, &ip_c, &reason_c, &banned_by_c)
        })
        .await?;
        self.banned_ips.insert(ip.to_string(), ());
        crate::ban_push::push_ban(self, ip);
        Ok(())
    }

    pub async fn unban_ip(self: &Arc<Self>, ip: &str) -> Result<bool, AppError> {
        let ip_c = ip.to_string();
        let deleted = self
            .db_call("unban_ip", move |db| crate::db::unban_ip(db, &ip_c))
            .await?;
        if deleted {
            self.banned_ips.remove(ip);
            crate::ban_push::push_unban(self, ip);
        }
        Ok(deleted)
    }

    pub async fn import_bans(
        self: &Arc<Self>,
        bans: Vec<crate::db::ImportBan>,
    ) -> Result<usize, AppError> {
        let hashes: Vec<String> = bans.iter().map(|b| b.ip.clone()).collect();
        let count = self
            .db_call("insert_banned_ips", move |db| {
                crate::db::insert_banned_ips(db, &bans)
            })
            .await?;
        for h in hashes {
            self.banned_ips.insert(h, ());
        }
        crate::ban_push::push_snapshot(self);
        Ok(count)
    }

    /// `name` only labels panic errors. Transient `SQLITE_BUSY`/`SQLITE_LOCKED`
    /// failures are retried a couple of times before surfacing as a 503.
    pub async fn db_call<T, F>(self: &Arc<Self>, name: &'static str, f: F) -> Result<T, AppError>
    where
        F: Fn(&rusqlite::Connection) -> Result<T, rusqlite::Error> + Send + 'static,
        T: Send + 'static,
    {
        let pool = self.db.clone();
        tokio::task::spawn_blocking(move || {
            let mut attempt = 0_u8;
            loop {
                let conn = pool
                    .get()
                    .map_err(|e| AppError::DbPoolError(e.to_string()))?;
                match f(&conn) {
                    Ok(value) => return Ok(value),
                    Err(err) if crate::error::is_retryable_db_error(&err) && attempt < 2 => {
                        let jitter = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.subsec_nanos() as u64 % 25);
                        std::thread::sleep(std::time::Duration::from_millis(
                            20 * u64::from(attempt) + jitter,
                        ));
                        attempt += 1;
                    }
                    Err(err) => return Err(AppError::from(err)),
                }
            }
        })
        .await
        .map_err(|_| AppError::TaskPanicked(format!("db task '{name}' panicked")))?
    }

    /// Commits only on `Ok`; an `Err` rolls back.
    pub async fn db_transaction<T, F>(
        self: &Arc<Self>,
        name: &'static str,
        f: F,
    ) -> Result<T, AppError>
    where
        F: FnOnce(&rusqlite::Transaction) -> Result<T, rusqlite::Error> + Send + 'static,
        T: Send + 'static,
    {
        let pool = self.db.clone();
        tokio::task::spawn_blocking(move || run_db_transaction(&pool, f))
            .await
            .map_err(|_| AppError::TaskPanicked(format!("db task '{name}' panicked")))?
    }
}

fn run_db_transaction<T, F>(pool: &DbPool, f: F) -> Result<T, AppError>
where
    F: FnOnce(&rusqlite::Transaction) -> Result<T, rusqlite::Error>,
{
    let mut conn = pool
        .get()
        .map_err(|e| AppError::DbPoolError(e.to_string()))?;
    let tx = conn.transaction().map_err(AppError::from)?;
    let out = f(&tx).map_err(AppError::from)?;
    tx.commit().map_err(AppError::from)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory_pool() -> DbPool {
        Pool::builder()
            .max_size(1)
            .build(r2d2_sqlite::SqliteConnectionManager::memory())
            .unwrap()
    }

    fn table_count(pool: &DbPool) -> i64 {
        pool.get()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM t", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn transaction_commits_on_ok() {
        let pool = memory_pool();
        run_db_transaction(&pool, |tx| {
            tx.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)", [])?;
            tx.execute("INSERT INTO t (id) VALUES (1)", [])?;
            Ok(())
        })
        .unwrap();
        assert_eq!(table_count(&pool), 1);
    }

    #[test]
    fn transaction_rolls_back_on_err() {
        let pool = memory_pool();
        run_db_transaction(&pool, |tx| {
            tx.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)", [])?;
            tx.execute("INSERT INTO t (id) VALUES (1)", [])?;
            Ok(())
        })
        .unwrap();
        let failed: Result<(), AppError> = run_db_transaction(&pool, |tx| {
            tx.execute("INSERT INTO t (id) VALUES (2)", [])?;

            tx.execute("INSERT INTO t (id) VALUES (2)", [])?;
            Ok(())
        });
        assert!(failed.is_err());
        assert_eq!(table_count(&pool), 1);
    }
}
