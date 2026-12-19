//! Region registry and node health. The router stores no file data.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use dashmap::DashMap;
use juiceproto::config::HostConfigResponse;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::{Config, GeoSettings};

const HOME_REGION: &str = "home";
/// Missing files are cached briefly so a hot missing id cannot hammer juiceback.
const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(10);
const NOT_FOUND_STATUS: &str = "not_found";

/// `RouteMissing` and `AuthError` are config faults, not transient failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    Unknown,
    Healthy,
    AuthError,
    RouteMissing,
    Unreachable,
}

impl HealthState {
    // Lower ranks win: config faults outrank an unreachable node.
    fn rank(self) -> u8 {
        match self {
            Self::Healthy => 0,
            Self::Unknown => 1,
            Self::Unreachable => 2,
            Self::AuthError => 3,
            Self::RouteMissing => 4,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeHealth {
    pub state: HealthState,
    pub latency_ms: Option<u64>,
    pub checked_secs_ago: Option<u64>,
    pub error: Option<String>,
}

impl Default for NodeHealth {
    fn default() -> Self {
        Self {
            state: HealthState::Unknown,
            latency_ms: None,
            checked_secs_ago: None,
            error: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeCapacity {
    pub free_bytes: u64,
    pub min_free_bytes: u64,
    /// Free bytes above the node's own reserve.
    pub usable_bytes: u64,
    pub max_file_size_bytes: Option<u64>,
    pub max_file_size_by_ttl_hours: BTreeMap<String, u64>,
    pub checked_secs_ago: Option<u64>,
}

impl NodeCapacity {
    /// A multipart concat holds every part plus the target at the same time, so
    /// require two copies of the upload size.
    fn fits(&self, size_bytes: u64, ttl_hours: Option<f64>) -> bool {
        if size_bytes > self.max_file_size_bytes.unwrap_or(u64::MAX) {
            return false;
        }
        if let Some(ttl) = ttl_hours
            && let Some(cap) = self
                .max_file_size_by_ttl_hours
                .get(&juiceutils::size_scale::ttl_key(ttl))
            && size_bytes > *cap
        {
            return false;
        }
        size_bytes.saturating_mul(2) <= self.usable_bytes
    }
}

pub struct Node {
    pub region: String,
    pub url: String,
    /// Per-node outbound API key; `None` falls back to the router's global key.
    api_key: RwLock<Option<String>>,
    health: RwLock<NodeHealth>,
    checked_at: RwLock<Option<Instant>>,
    capacity: RwLock<Option<NodeCapacity>>,
    capacity_at: RwLock<Option<Instant>>,
}

impl Node {
    fn new(region: String, url: String, api_key: Option<String>) -> Self {
        Self {
            region,
            url: url.trim_end_matches('/').to_string(),
            api_key: RwLock::new(api_key.filter(|key| !key.is_empty())),
            health: RwLock::new(NodeHealth::default()),
            checked_at: RwLock::new(None),
            capacity: RwLock::new(None),
            capacity_at: RwLock::new(None),
        }
    }

    fn api_key(&self) -> Option<String> {
        self.api_key
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Updates the per-node key and resets cached health when it changes so
    /// the next probe authenticates with the new key.
    fn set_api_key(&self, api_key: Option<String>) -> bool {
        let api_key = api_key.filter(|key| !key.is_empty());
        let changed = {
            let mut guard = self
                .api_key
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard == api_key {
                false
            } else {
                *guard = api_key;
                true
            }
        };
        if changed {
            *self
                .health
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = NodeHealth::default();
            *self
                .checked_at
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            self.clear_capacity();
        }
        changed
    }

    #[must_use]
    pub fn capacity(&self) -> Option<NodeCapacity> {
        let mut capacity = self
            .capacity
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()?;
        capacity.checked_secs_ago = self
            .capacity_at
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .map(|at| at.elapsed().as_secs());
        Some(capacity)
    }

    pub fn set_capacity(
        &self,
        free_bytes: u64,
        min_free_bytes: u64,
        max_file_size_bytes: Option<u64>,
        max_file_size_by_ttl_hours: BTreeMap<String, u64>,
    ) {
        *self
            .capacity
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(NodeCapacity {
            free_bytes,
            min_free_bytes,
            usable_bytes: free_bytes.saturating_sub(min_free_bytes),
            max_file_size_bytes,
            max_file_size_by_ttl_hours,
            checked_secs_ago: None,
        });
        *self
            .capacity_at
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
    }

    pub fn clear_capacity(&self) {
        *self
            .capacity
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *self
            .capacity_at
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    #[must_use]
    pub fn health(&self) -> NodeHealth {
        let mut health = self
            .health
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        health.checked_secs_ago = self
            .checked_at
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .map(|at| at.elapsed().as_secs());
        health
    }

    pub fn set_health(&self, health: NodeHealth) {
        *self
            .health
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = health;
        *self
            .checked_at
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
    }

    fn can_accept(&self, size_bytes: Option<u64>, ttl_hours: Option<f64>) -> bool {
        match size_bytes {
            Some(size) => self
                .capacity()
                .is_some_and(|capacity| capacity.fits(size, ttl_hours)),
            None => true,
        }
    }
}

pub struct Registry {
    pub nodes: Vec<Arc<Node>>,
}

impl Registry {
    #[must_use]
    pub fn new(config: &Config) -> Self {
        let mut nodes: Vec<Arc<Node>> = config
            .regions
            .public_juicehosts
            .iter()
            .map(|(region, url)| Arc::new(Node::new(region.clone(), url.clone(), None)))
            .collect();
        nodes.sort_by(|a, b| a.region.cmp(&b.region));

        let home = config.router.home_url.trim_end_matches('/');
        if !home.is_empty() && !nodes.iter().any(|node| node.url == home) {
            nodes.push(Arc::new(Node::new(
                HOME_REGION.to_string(),
                home.to_string(),
                None,
            )));
        }
        Self { nodes }
    }

    fn best_in<'a>(
        &'a self,
        region: &str,
        size_bytes: Option<u64>,
        ttl_hours: Option<f64>,
    ) -> Option<&'a Node> {
        if region == HOME_REGION {
            return None;
        }
        self.nodes
            .iter()
            .filter(|node| node.region == region && node.can_accept(size_bytes, ttl_hours))
            .min_by_key(|node| {
                let health = node.health();
                (health.state.rank(), health.latency_ms.unwrap_or(u64::MAX))
            })
            .map(Arc::as_ref)
    }

    fn best_overall(&self, size_bytes: Option<u64>, ttl_hours: Option<f64>) -> Option<&Node> {
        self.nodes
            .iter()
            .filter(|node| {
                node.region != HOME_REGION
                    && node.health().state == HealthState::Healthy
                    && node.can_accept(size_bytes, ttl_hours)
            })
            .min_by_key(|node| {
                let health = node.health();
                (health.state.rank(), health.latency_ms.unwrap_or(u64::MAX))
            })
            .map(Arc::as_ref)
    }

    /// Capacity-aware selection. When `size_bytes` is known, nodes without a
    /// recent capacity probe, without enough room for both parts and target, or
    /// whose per-TTL cap is too small are skipped.
    #[must_use]
    pub fn select_for(
        &self,
        geo: &GeoSettings,
        requested: Option<&str>,
        country: Option<&str>,
        colo: Option<&str>,
        size_bytes: Option<u64>,
        ttl_hours: Option<f64>,
    ) -> Option<Selection> {
        let mut candidates: Vec<(&str, &str)> = Vec::new();
        if let Some(region) = requested.map(str::trim).filter(|value| !value.is_empty()) {
            candidates.push((region, "requested"));
        }
        if let Some(region) = country
            .map(|value| value.trim().to_ascii_uppercase())
            .and_then(|value| geo.countries.get(&value).map(String::as_str))
        {
            candidates.push((region, "country"));
        }
        if let Some(region) = colo
            .map(|value| value.trim().to_ascii_uppercase())
            .and_then(|value| geo.colos.get(&value).map(String::as_str))
        {
            candidates.push((region, "colo"));
        }
        if let Some(region) = geo.default_region.as_deref() {
            candidates.push((region, "default"));
        }

        for (region, reason) in candidates {
            if let Some(node) = self.best_in(region, size_bytes, ttl_hours) {
                let health = node.health();
                if health.state == HealthState::Healthy {
                    return Some(Selection::from_node(node, reason, health));
                }
            }
        }

        self.best_overall(size_bytes, ttl_hours)
            .map(|node| Selection::from_node(node, "fallback", node.health()))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Selection {
    pub region: String,
    pub url: String,
    pub reason: String,
    pub health: NodeHealth,
    pub capacity: Option<NodeCapacity>,
}

impl Selection {
    fn from_node(node: &Node, reason: &str, health: NodeHealth) -> Self {
        Self {
            region: node.region.clone(),
            url: node.url.clone(),
            reason: reason.to_string(),
            health,
            capacity: node.capacity(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResolveRecord {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub storage_host: Option<String>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub r2_url: Option<String>,
    #[serde(default)]
    pub r2_key: Option<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteKind {
    Local,
    Remote,
    R2,
    Uploading,
}

impl RouteKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
            Self::R2 => "r2",
            Self::Uploading => "uploading",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RouteDecision {
    pub id: String,
    pub kind: RouteKind,
    pub status: String,
    pub target: Option<String>,
    pub storage_host: Option<String>,
    pub r2_url: Option<String>,
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DbHostNode {
    url: String,
    region: String,
    api_key: String,
}

/// Reads enabled storage host nodes from the central juiceback database.
fn load_db_host_nodes(path: &Path) -> Result<Vec<DbHostNode>, String> {
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = rusqlite::Connection::open_with_flags(path, flags)
        .map_err(|error| format!("cannot open host node database {}: {error}", path.display()))?;
    let _ = conn.busy_timeout(Duration::from_millis(500));
    let mut stmt = conn
        .prepare(
            "SELECT url, region, api_key FROM host_nodes \
             WHERE enabled = 1 AND kind = 'storage' \
             ORDER BY official DESC, id",
        )
        .map_err(|error| format!("cannot read host_nodes: {error}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|error| format!("cannot query host_nodes: {error}"))?;
    let mut nodes = Vec::new();
    for row in rows {
        let (url, region, api_key) =
            row.map_err(|error| format!("invalid host_nodes row: {error}"))?;
        let url = url.trim().trim_end_matches('/').to_string();
        if url.is_empty() || !is_http_url(&url) {
            continue;
        }
        nodes.push(DbHostNode {
            url,
            region,
            api_key: api_key.trim().to_string(),
        });
    }
    Ok(nodes)
}

/// `stream_client` has no overall timeout so proxied transfers are not cut off.
pub struct AppState {
    pub config: Config,
    pub registry: RwLock<Registry>,
    pub client: reqwest::Client,
    pub stream_client: reqwest::Client,
    pub cache: DashMap<String, (Instant, ResolveRecord)>,
    pub api_key: String,
    last_sync_error: RwLock<Option<String>>,
}

impl AppState {
    #[must_use]
    pub fn new(config: Config) -> Arc<Self> {
        let registry = Registry::new(&config);
        let timeout = Duration::from_millis(config.router.backend_timeout_ms.max(100));
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(2))
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let stream_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let api_key = config.api_key();
        if api_key.is_empty() {
            tracing::warn!("no API key configured; juiceback resolve will fail");
        }
        Arc::new(Self {
            config,
            registry: RwLock::new(registry),
            client,
            stream_client,
            cache: DashMap::new(),
            api_key,
            last_sync_error: RwLock::new(None),
        })
    }

    /// Snapshot of current nodes, used by the probe loop without holding the
    /// registry lock across network awaits.
    #[must_use]
    pub fn node_snapshot(&self) -> Vec<Arc<Node>> {
        self.registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .nodes
            .clone()
    }

    /// Reloads enabled storage nodes (and their per-node API keys) from the
    /// configured central database. Unchanged nodes keep their cached health;
    /// changed keys or regions reset it. On a read error the existing registry
    /// is left untouched.
    ///
    /// # Errors
    ///
    /// Returns the database error after logging it once per distinct failure.
    pub async fn sync_host_nodes(self: &Arc<Self>) -> Result<(), String> {
        let Some(path) = self
            .config
            .router
            .database_path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(std::path::PathBuf::from)
        else {
            return Ok(());
        };
        let loaded = tokio::task::spawn_blocking(move || load_db_host_nodes(&path))
            .await
            .map_err(|error| format!("host node sync task failed: {error}"))?;
        match loaded {
            Ok(rows) => {
                self.apply_host_nodes(rows);
                let had_error = self
                    .last_sync_error
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                    .is_some();
                if had_error {
                    tracing::info!("host node database sync recovered");
                }
                Ok(())
            }
            Err(error) => {
                let mut last = self
                    .last_sync_error
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if last.as_deref() != Some(error.as_str()) {
                    tracing::warn!("host node database sync failed: {error}");
                    *last = Some(error.clone());
                }
                Err(error)
            }
        }
    }

    fn apply_host_nodes(&self, rows: Vec<DbHostNode>) {
        let config = &self.config;
        let home = config.router.home_url.trim_end_matches('/');
        let aliases: HashMap<String, String> = config
            .regions
            .aliases
            .iter()
            .map(|(label, region)| (label.trim().to_ascii_lowercase(), region.trim().to_string()))
            .filter(|(_, region)| !region.is_empty())
            .collect();
        let db_keys: HashMap<String, String> = rows
            .iter()
            .filter(|row| !row.api_key.is_empty())
            .map(|row| (row.url.clone(), row.api_key.clone()))
            .collect();

        let mut guard = self
            .registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut previous: HashMap<String, Arc<Node>> = guard
            .nodes
            .drain(..)
            .map(|node| (node.url.clone(), node))
            .collect();
        let mut nodes = Vec::new();
        let mut seen = HashSet::new();

        let mut add_node = |region: String, url: String, api_key: Option<String>| {
            let url = url.trim().trim_end_matches('/').to_string();
            if url.is_empty() || !seen.insert(url.clone()) {
                return;
            }
            let node = previous
                .remove(&url)
                .filter(|node| node.region == region)
                .unwrap_or_else(|| Arc::new(Node::new(region, url, api_key.clone())));
            node.set_api_key(api_key);
            nodes.push(node);
        };

        let mut static_nodes: Vec<(&String, &String)> =
            config.regions.public_juicehosts.iter().collect();
        static_nodes.sort_by(|a, b| a.0.cmp(b.0));
        for (region, url) in static_nodes {
            let url = url.trim_end_matches('/').to_string();
            add_node(region.clone(), url.clone(), db_keys.get(&url).cloned());
        }
        if !home.is_empty() {
            add_node(
                HOME_REGION.to_string(),
                home.to_string(),
                db_keys.get(home).cloned(),
            );
        }

        for row in rows {
            if row.url == home {
                continue;
            }
            let label = row.region.trim().to_ascii_lowercase();
            let region = aliases.get(&label).cloned().unwrap_or_else(|| {
                if label.is_empty() {
                    "community".to_string()
                } else {
                    label
                }
            });
            let key = (!row.api_key.is_empty()).then_some(row.api_key);
            add_node(region, row.url, key);
        }

        guard.nodes = nodes;
    }

    /// Probes a known-missing file; a 404 means the host is healthy.
    pub async fn probe_node(&self, node: &Node) {
        let url = format!("{}/internal/file/00000000/stat", node.url);
        let started = Instant::now();
        let timeout = Duration::from_millis(self.config.router.probe_timeout_ms.max(100));
        let mut request = self.client.get(url).timeout(timeout);
        let api_key = node
            .api_key()
            .filter(|key| !key.is_empty())
            .unwrap_or_else(|| self.api_key.clone());
        if !api_key.is_empty() {
            request = request
                .header(juiceproto::headers::HOST_API_KEY, &api_key)
                .header(
                    juiceproto::headers::BACKEND_ORIGIN,
                    &self.config.router.juiceback_origin,
                );
        }
        let health = match request.send().await {
            Ok(response) => {
                let status = response.status();
                let state = match status.as_u16() {
                    200..=299 => HealthState::Healthy,
                    401 | 403 => HealthState::AuthError,
                    404 => HealthState::RouteMissing,
                    _ => HealthState::Unreachable,
                };
                NodeHealth {
                    state,
                    latency_ms: Some(
                        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    ),
                    checked_secs_ago: None,
                    error: (state != HealthState::Healthy)
                        .then(|| format!("status {}", status.as_u16())),
                }
            }
            Err(error) => NodeHealth {
                state: HealthState::Unreachable,
                latency_ms: None,
                checked_secs_ago: None,
                error: Some(error.to_string()),
            },
        };
        let previous = node.health().state;
        let current = health.state;
        let latency = health.latency_ms;
        let error = health.error.clone();
        node.set_health(health);
        if current == HealthState::Healthy {
            self.probe_capacity(node).await;
        } else {
            node.clear_capacity();
        }
        if previous == current {
            return;
        }
        if current == HealthState::Healthy {
            tracing::info!(
                "node {} healthy at {} ({} ms)",
                node.region,
                node.url,
                latency.unwrap_or_default()
            );
        } else {
            tracing::warn!(
                "node {} {} at {}: {}",
                node.region,
                match current {
                    HealthState::AuthError => "auth error",
                    HealthState::RouteMissing => "route missing",
                    HealthState::Unreachable => "unreachable",
                    HealthState::Unknown | HealthState::Healthy => "unknown",
                },
                node.url,
                error.as_deref().unwrap_or("no details")
            );
        }
    }

    /// Reads `/api/storage` and `/api/config` from the node. A failed probe
    /// clears capacity, so sized uploads will not be routed there.
    async fn probe_capacity(&self, node: &Node) {
        let timeout = Duration::from_millis(self.config.router.probe_timeout_ms.max(100));
        let storage = self
            .client
            .get(format!("{}/api/storage", node.url))
            .timeout(timeout)
            .send();
        let config = self
            .client
            .get(format!("{}/api/config", node.url))
            .timeout(timeout)
            .send();
        let (storage, config) = tokio::join!(storage, config);

        let storage = match storage {
            Ok(response) if response.status().is_success() => {
                match response.json::<serde_json::Value>().await {
                    Ok(value) => value,
                    Err(error) => {
                        tracing::debug!("node {} storage probe body invalid: {error}", node.region);
                        node.clear_capacity();
                        return;
                    }
                }
            }
            Ok(response) => {
                tracing::debug!(
                    "node {} storage probe returned {}",
                    node.region,
                    response.status()
                );
                node.clear_capacity();
                return;
            }
            Err(error) => {
                tracing::debug!("node {} storage probe failed: {error}", node.region);
                node.clear_capacity();
                return;
            }
        };

        let Some(free_bytes) = storage
            .get("free_bytes")
            .and_then(serde_json::Value::as_u64)
        else {
            node.clear_capacity();
            return;
        };
        let min_free_bytes = storage
            .get("min_free_bytes")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);

        let mut max_file_size_bytes = None;
        let mut max_file_size_by_ttl_hours = BTreeMap::new();
        if let Ok(response) = config
            && response.status().is_success()
            && let Ok(config) = response.json::<HostConfigResponse>().await
        {
            max_file_size_bytes = config
                .max_file_size_hard_bytes
                .or(config.max_file_size_bytes);
            if let Some(map) = config.max_file_size_by_ttl_hours {
                max_file_size_by_ttl_hours = map;
            }
        }

        node.set_capacity(
            free_bytes,
            min_free_bytes,
            max_file_size_bytes,
            max_file_size_by_ttl_hours,
        );
    }

    /// In-progress uploads get a 2s TTL; successes cache normally.
    pub async fn resolve(&self, id: &str) -> Result<Option<ResolveRecord>, ResolveError> {
        if let Some(entry) = self.cache.get(id) {
            let negative = entry.1.status == NOT_FOUND_STATUS;
            let ttl = if negative {
                NEGATIVE_CACHE_TTL
            } else if entry.1.status == "uploading" {
                Duration::from_secs(2)
            } else {
                Duration::from_secs(self.config.router.resolve_cache_secs)
            };
            if entry.0.elapsed() < ttl {
                return if negative {
                    Ok(None)
                } else {
                    Ok(Some(entry.1.clone()))
                };
            }
        }
        let url = format!(
            "{}/internal/resolve/{id}",
            self.config.router.juiceback_url.trim_end_matches('/')
        );
        let mut request = self.client.get(url);
        if !self.api_key.is_empty() {
            request = request.header(juiceproto::headers::HOST_API_KEY, &self.api_key);
        }
        let response = request.send().await.map_err(|error| {
            tracing::warn!("resolve {id} failed: {error}");
            ResolveError::Unavailable
        })?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            self.cache.insert(
                id.to_owned(),
                (
                    Instant::now(),
                    ResolveRecord {
                        status: NOT_FOUND_STATUS.to_owned(),
                        ..ResolveRecord::default()
                    },
                ),
            );
            return Ok(None);
        }
        if !response.status().is_success() {
            tracing::warn!("resolve {id} failed: status {}", response.status());
            return Err(ResolveError::Unavailable);
        }
        let record = response.json::<ResolveRecord>().await.map_err(|error| {
            tracing::warn!("resolve {id} returned an invalid body: {error}");
            ResolveError::Unavailable
        })?;
        if self.cache.len() > 20_000 {
            self.cache.retain(|_, entry| {
                entry.0.elapsed() < Duration::from_secs(self.config.router.resolve_cache_secs)
            });
            if self.cache.len() > 20_000 {
                self.cache.clear();
            }
        }
        self.cache
            .insert(id.to_string(), (Instant::now(), record.clone()));
        Ok(Some(record))
    }

    /// R2 wins over a configured storage host; an uploading file has no target.
    #[must_use]
    pub fn decision(
        &self,
        id: &str,
        record: &ResolveRecord,
        route: &str,
        path: &str,
    ) -> RouteDecision {
        let r2_url = record
            .r2_url
            .as_deref()
            .map(str::trim)
            .filter(|url| is_http_url(url));
        let storage_host = record
            .storage_host
            .as_deref()
            .map(str::trim)
            .filter(|host| !host.is_empty() && is_http_url(host));

        let kind = if record.status == "uploading" {
            RouteKind::Uploading
        } else if r2_url.is_some() {
            RouteKind::R2
        } else if storage_host.is_some() {
            RouteKind::Remote
        } else {
            RouteKind::Local
        };

        let relative = safe_relative_path(route, id, path);
        let target = match kind {
            RouteKind::Uploading => None,
            RouteKind::R2 => r2_url.map(ToOwned::to_owned),
            RouteKind::Remote => match (storage_host, relative.as_deref()) {
                (Some(host), Some(relative)) => {
                    Some(format!("{}/{relative}", host.trim_end_matches('/')))
                }
                _ => None,
            },
            RouteKind::Local => relative.as_ref().map(|relative| {
                format!(
                    "{}/{relative}",
                    self.config.router.home_url.trim_end_matches('/')
                )
            }),
        };

        RouteDecision {
            id: id.to_string(),
            kind,
            status: record.status.clone(),
            target,
            storage_host: record.storage_host.clone(),
            r2_url: record.r2_url.clone(),
            expires_at: record.expires_at,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ResolveError {
    #[error("route unavailable")]
    Unavailable,
}

fn is_http_url(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|url| url.scheme() == "http" || url.scheme() == "https")
}

/// Rebuilds `{route}/{id}.{ext}` from validated components. A wildcard request
/// path must have exactly that shape, so it cannot inject separators, encoded
/// characters or a second host into a redirect target.
#[must_use]
pub(crate) fn safe_relative_path(route: &str, id: &str, path: &str) -> Option<String> {
    let filename = path.trim_start_matches('/');
    if filename.contains('/') || filename.contains('\\') {
        return None;
    }
    let (path_id, ext) = filename.rsplit_once('.')?;
    if !juiceutils::ids::is_valid_id_component(path_id)
        || path_id != id
        || ext.is_empty()
        || ext.len() > 16
        || !ext.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    Some(format!("{route}/{path_id}.{ext}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        let mut config = Config::default();
        config.router.home_url = "https://f.example".to_string();
        config
            .regions
            .public_juicehosts
            .insert("eu1".to_string(), "https://f-eu1.example".to_string());
        config
            .regions
            .public_juicehosts
            .insert("us1".to_string(), "https://f-us1.example".to_string());
        config
    }

    fn mark_storage_nodes_healthy(registry: &Registry) {
        for node in &registry.nodes {
            if node.region != HOME_REGION {
                node.set_health(NodeHealth {
                    state: HealthState::Healthy,
                    latency_ms: Some(10),
                    checked_secs_ago: Some(0),
                    error: None,
                });
            }
        }
    }

    #[test]
    fn registry_includes_home_node_once() {
        let registry = Registry::new(&config());
        assert_eq!(registry.nodes.len(), 3);
        assert!(registry.nodes.iter().any(|node| node.region == HOME_REGION));
    }

    #[test]
    fn country_prefers_its_region() {
        let config = config();
        let registry = Registry::new(&config);
        mark_storage_nodes_healthy(&registry);
        let mut geo = GeoSettings::default();
        geo.countries.insert("US".to_string(), "us1".to_string());
        let selection = registry
            .select_for(&geo, None, Some("US"), None, None, None)
            .expect("selection");
        assert_eq!(selection.region, "us1");
        assert_eq!(selection.reason, "country");
    }

    #[test]
    fn explicit_region_wins_over_country() {
        let config = config();
        let registry = Registry::new(&config);
        mark_storage_nodes_healthy(&registry);
        let mut geo = GeoSettings::default();
        geo.countries.insert("US".to_string(), "us1".to_string());
        let selection = registry
            .select_for(&geo, Some("eu1"), Some("US"), None, None, None)
            .expect("selection");
        assert_eq!(selection.region, "eu1");
        assert_eq!(selection.reason, "requested");
    }

    #[test]
    fn falls_back_to_a_storage_node_not_home() {
        let config = config();
        let registry = Registry::new(&config);
        mark_storage_nodes_healthy(&registry);
        let geo = GeoSettings::default();
        let selection = registry
            .select_for(&geo, None, Some("ZZ"), None, None, None)
            .expect("selection");
        assert_eq!(selection.reason, "fallback");
        assert_ne!(selection.region, "home");
    }

    #[test]
    fn explicit_home_is_never_an_upload_target() {
        let config = config();
        let registry = Registry::new(&config);
        mark_storage_nodes_healthy(&registry);
        let geo = GeoSettings::default();
        let selection = registry
            .select_for(&geo, Some("home"), None, None, None, None)
            .expect("selection");
        assert_ne!(selection.region, "home");
    }

    #[test]
    fn sized_upload_skips_a_full_region() {
        let config = config();
        let registry = Registry::new(&config);
        mark_storage_nodes_healthy(&registry);
        for node in &registry.nodes {
            match node.region.as_str() {
                "eu1" => node.set_capacity(
                    9 * 1024 * 1024 * 1024,
                    5 * 1024 * 1024 * 1024,
                    Some(10 * 1024 * 1024 * 1024),
                    BTreeMap::new(),
                ),
                "us1" => node.set_capacity(
                    100 * 1024 * 1024 * 1024,
                    5 * 1024 * 1024 * 1024,
                    Some(10 * 1024 * 1024 * 1024),
                    BTreeMap::new(),
                ),
                _ => {}
            }
        }
        let mut geo = GeoSettings::default();
        geo.countries.insert("FR".to_string(), "eu1".to_string());
        let selection = registry
            .select_for(
                &geo,
                None,
                Some("FR"),
                None,
                Some(3 * 1024 * 1024 * 1024),
                Some(72.0),
            )
            .expect("selection");
        assert_eq!(selection.region, "us1");
        assert_eq!(selection.reason, "fallback");
    }

    #[test]
    fn sized_upload_respects_per_ttl_cap() {
        let config = config();
        let registry = Registry::new(&config);
        mark_storage_nodes_healthy(&registry);
        let mut caps = BTreeMap::new();
        caps.insert("72".to_string(), 5 * 1024 * 1024 * 1024);
        for node in &registry.nodes {
            match node.region.as_str() {
                "eu1" => node.set_capacity(
                    100 * 1024 * 1024 * 1024,
                    5 * 1024 * 1024 * 1024,
                    Some(10 * 1024 * 1024 * 1024),
                    caps.clone(),
                ),
                "us1" => node.set_capacity(
                    100 * 1024 * 1024 * 1024,
                    5 * 1024 * 1024 * 1024,
                    Some(10 * 1024 * 1024 * 1024),
                    BTreeMap::new(),
                ),
                _ => {}
            }
        }
        let mut geo = GeoSettings::default();
        geo.countries.insert("FR".to_string(), "eu1".to_string());
        let selection = registry
            .select_for(
                &geo,
                None,
                Some("FR"),
                None,
                Some(6 * 1024 * 1024 * 1024),
                Some(72.0),
            )
            .expect("selection");
        assert_eq!(selection.region, "us1");
    }

    #[test]
    fn host_node_rows_add_community_nodes_and_per_node_keys() {
        let mut config = config();
        config
            .regions
            .aliases
            .insert("United States".to_string(), "us1".to_string());
        let state = AppState::new(config);
        state.apply_host_nodes(vec![
            DbHostNode {
                url: "https://f-community.example/".to_string(),
                region: "United States".to_string(),
                api_key: "community-secret".to_string(),
            },
            DbHostNode {
                url: "https://f-eu1.example".to_string(),
                region: "Europe".to_string(),
                api_key: "official-secret".to_string(),
            },
        ]);
        let nodes = state.node_snapshot();
        let community = nodes
            .iter()
            .find(|node| node.url == "https://f-community.example")
            .expect("community node");
        assert_eq!(community.region, "us1");
        assert_eq!(community.api_key().as_deref(), Some("community-secret"));
        let official = nodes
            .iter()
            .find(|node| node.url == "https://f-eu1.example")
            .expect("static node");
        assert_eq!(official.region, "eu1");
        assert_eq!(official.api_key().as_deref(), Some("official-secret"));

        // A later sync without the community row removes it, while static
        // nodes remain and keep their identity.
        state.apply_host_nodes(Vec::new());
        let nodes = state.node_snapshot();
        assert!(
            !nodes
                .iter()
                .any(|node| node.url == "https://f-community.example")
        );
        let official_again = nodes
            .iter()
            .find(|node| node.url == "https://f-eu1.example")
            .expect("static node remains");
        assert!(Arc::ptr_eq(&official, official_again));
        assert_eq!(official_again.api_key(), None);
    }

    #[test]
    fn loads_only_enabled_storage_rows_from_database() {
        let path = std::env::temp_dir().join(format!(
            "juicerouter-host-nodes-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE host_nodes (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                url TEXT NOT NULL UNIQUE,
                region TEXT NOT NULL DEFAULT '',
                kind TEXT NOT NULL DEFAULT 'storage',
                official INTEGER NOT NULL DEFAULT 0,
                enabled INTEGER NOT NULL DEFAULT 1,
                api_key TEXT NOT NULL DEFAULT ''
            );
            INSERT INTO host_nodes (name, url, region, kind, enabled, api_key)
                VALUES ('Community', 'https://f-community.example/', 'United States', 'storage', 1, 'secret');
            INSERT INTO host_nodes (name, url, region, kind, enabled, api_key)
                VALUES ('Disabled', 'https://f-disabled.example', 'us1', 'storage', 0, 'disabled-secret');
            INSERT INTO host_nodes (name, url, region, kind, enabled, api_key)
                VALUES ('Router', 'https://f-router.example', 'us1', 'router', 1, 'router-secret');",
        )
        .unwrap();
        drop(conn);

        let rows = load_db_host_nodes(&path).unwrap();
        assert_eq!(
            rows,
            vec![DbHostNode {
                url: "https://f-community.example".to_string(),
                region: "United States".to_string(),
                api_key: "secret".to_string(),
            }]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn uploading_files_do_not_redirect() {
        let state = AppState::new(config());
        let record = ResolveRecord {
            status: "uploading".to_string(),
            storage_host: None,
            tier: None,
            r2_url: None,
            r2_key: None,
            expires_at: None,
        };
        let decision = state.decision("abc12345", &record, "v", "abc12345.mp4");
        assert_eq!(decision.kind, RouteKind::Uploading);
        assert!(decision.target.is_none());
    }

    #[test]
    fn local_files_go_to_home_node() {
        let state = AppState::new(config());
        let record = ResolveRecord {
            status: "ready".to_string(),
            storage_host: None,
            tier: None,
            r2_url: None,
            r2_key: None,
            expires_at: None,
        };
        let decision = state.decision("abc12345", &record, "f", "abc12345.mp4");
        assert_eq!(decision.kind, RouteKind::Local);
        assert_eq!(
            decision.target.as_deref(),
            Some("https://f.example/f/abc12345.mp4")
        );
    }

    #[test]
    fn redirect_paths_are_built_from_validated_components() {
        assert_eq!(
            safe_relative_path("v", "abc12345", "abc12345.mp4").as_deref(),
            Some("v/abc12345.mp4")
        );
        assert!(safe_relative_path("v", "abc12345", "other.mp4").is_none());
        assert!(safe_relative_path("v", "abc12345", "abc12345.mp4/../../x").is_none());
        assert!(safe_relative_path("v", "abc12345", "abc12345.m%2fp4").is_none());
    }

    #[test]
    fn hostile_path_yields_no_redirect_target() {
        let state = AppState::new(config());
        let record = ResolveRecord {
            status: "ready".to_owned(),
            storage_host: Some("https://f-us1.example".to_owned()),
            ..ResolveRecord::default()
        };
        let decision = state.decision("abc12345", &record, "v", "abc12345.mp4/../evil");
        assert_eq!(decision.kind, RouteKind::Remote);
        assert!(decision.target.is_none());
    }

    #[test]
    fn remote_and_r2_targets() {
        let state = AppState::new(config());
        let remote = ResolveRecord {
            status: "ready".to_string(),
            storage_host: Some("https://f-us1.example/".to_string()),
            tier: None,
            r2_url: None,
            r2_key: None,
            expires_at: None,
        };
        let decision = state.decision("abc12345", &remote, "d", "abc12345.zip");
        assert_eq!(decision.kind, RouteKind::Remote);
        assert_eq!(
            decision.target.as_deref(),
            Some("https://f-us1.example/d/abc12345.zip")
        );

        let hot = ResolveRecord {
            r2_url: Some("https://r.example/hot/abc12345.zip".to_string()),
            ..remote
        };
        let decision = state.decision("abc12345", &hot, "v", "abc12345.zip");
        assert_eq!(decision.kind, RouteKind::R2);
        assert_eq!(
            decision.target.as_deref(),
            Some("https://r.example/hot/abc12345.zip")
        );
    }
}
