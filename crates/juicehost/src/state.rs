use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use dashmap::DashMap;
use sha2::{Digest, Sha256};

use crate::{
    config::{AudioEmbedSettings, Config},
    handlers::{
        stats::HitKey,
        zip_index::{ZipIndexCache, ZipRateLimiter},
    },
    live::LiveUploads,
    storage::{R2Store, StorageBackend},
};

#[derive(Clone)]
pub struct AppState {
    pub storage: Arc<dyn StorageBackend>,

    /// Expected in `x-juicehost-api-key`; empty allows only capability/ticket
    /// requests unless `allow_no_auth`.
    pub api_key: String,

    /// SHA-256 hashes of the keys managed in juiceback, refreshed at runtime.
    /// `None` until a fetch succeeds; a non-empty list overrides `api_key`.
    pub api_key_hashes: Arc<std::sync::RwLock<Option<Vec<String>>>>,

    pub allow_no_auth: bool,

    /// Accepted `x-juiceback-origin` values; empty allows any origin.
    pub allowed_origins: Vec<String>,

    pub min_free_space_bytes: u64,

    pub max_file_size_bytes: u64,

    /// Per-retention caps; empty when the experiment is disabled.
    pub max_file_size_by_ttl_hours: std::collections::BTreeMap<String, u64>,

    pub backend_url: Option<String>,

    pub frontend_url: Option<String>,

    pub danger_level: juiceutils::file_validation::ProtectionLevel,

    pub default_ttl_hours: f64,

    pub allowed_ttl_hours: Vec<f64>,

    pub quick_link: bool,

    pub custom_id: bool,
    pub file_cache_enabled: bool,
    pub file_cache_max_age_secs: u64,

    pub ticket_jwt_secret: String,

    pub ban_list: Arc<juiceutils::ban::BanList>,

    pub ban_list_file: Option<std::path::PathBuf>,

    pub trusted_proxy_cidrs: Vec<juiceutils::proxy::IpCidr>,
    pub max_range_response_bytes: u64,
    pub max_concat_parts: usize,
    pub tcp_body_inactivity: std::time::Duration,
    pub tcp_request_total: std::time::Duration,
    /// Bounds concurrent uploads; exhausted permits surface as
    /// `ServiceUnavailable`.
    pub upload_semaphore: Arc<tokio::sync::Semaphore>,
    pub download_semaphore: Arc<tokio::sync::Semaphore>,
    /// Bounds synchronous deflate work and its per-request memory cost.
    pub zip_decode_semaphore: Arc<tokio::sync::Semaphore>,

    pub(crate) zip_index_cache: Arc<ZipIndexCache>,

    pub(crate) zip_rate_limiter: Arc<ZipRateLimiter>,

    /// Optional R2 hot tier; `None` when unconfigured or when the client failed
    /// to build.
    pub r2: Option<Arc<R2Store>>,

    pub backend_client: reqwest::Client,

    pub file_status_cache: Arc<DashMap<String, (Instant, serde_json::Value)>>,

    pub hit_buffer: Arc<DashMap<HitKey, u64>>,

    pub audio_embed: AudioEmbedSettings,

    /// Per-id embed locks with the time they were first inserted, so idle
    /// entries can be pruned instead of growing without bound.
    pub audio_embed_locks: Arc<DashMap<String, (Instant, Arc<tokio::sync::Mutex<()>>)>>,

    pub audio_embed_semaphore: Arc<tokio::sync::Semaphore>,

    pub live_uploads: LiveUploads,
}

impl AppState {
    /// Builds state from `Config`; an R2 failure only disables the hot tier,
    /// and the backend client keeps its 2s timeout.
    #[must_use]
    pub fn new(config: &Config, storage: Arc<dyn StorageBackend>) -> Self {
        Self {
            storage,
            api_key: config.api_key.clone(),
            api_key_hashes: Arc::new(std::sync::RwLock::new(None)),
            allow_no_auth: config.allow_no_auth,
            allowed_origins: config.allowed_origins.clone(),
            min_free_space_bytes: config.min_free_space_bytes,
            max_file_size_bytes: config.max_file_size_bytes,
            max_file_size_by_ttl_hours: config.max_file_size_by_ttl_hours.clone(),
            backend_url: config.backend_url.clone(),
            frontend_url: config.frontend_url.clone(),
            danger_level: config.danger_level,
            default_ttl_hours: config.default_ttl_hours,
            allowed_ttl_hours: config.allowed_ttl_hours.clone(),
            quick_link: config.quick_link,
            custom_id: config.custom_id,
            file_cache_enabled: config.file_cache_enabled,
            file_cache_max_age_secs: config.file_cache_max_age_secs,
            ticket_jwt_secret: config.ticket_jwt_secret.clone(),
            ban_list: Arc::new(juiceutils::ban::BanList::new(config.ip_pepper.clone())),
            ban_list_file: config.ban_list_file.clone(),
            trusted_proxy_cidrs: config.trusted_proxy_cidrs.clone(),
            max_range_response_bytes: config.max_range_response_bytes,
            max_concat_parts: config.max_concat_parts,
            tcp_body_inactivity: Duration::from_secs(config.tcp_body_inactivity_seconds),
            tcp_request_total: Duration::from_secs(config.tcp_request_total_seconds),
            upload_semaphore: Arc::new(tokio::sync::Semaphore::new(config.max_concurrent_uploads)),
            download_semaphore: Arc::new(tokio::sync::Semaphore::new(
                config.max_concurrent_downloads,
            )),
            zip_decode_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
            zip_index_cache: Arc::new(DashMap::new()),
            zip_rate_limiter: Arc::new(ZipRateLimiter::new()),
            r2: match (
                config.r2_bucket.as_deref(),
                config.r2_endpoint.as_deref(),
                config.r2_access_key.as_deref(),
                config.r2_secret_key.as_deref(),
            ) {
                (Some(bucket), Some(endpoint), Some(access), Some(secret))
                    if !bucket.is_empty() && !endpoint.is_empty() =>
                {
                    match R2Store::new(bucket, endpoint, &config.r2_region, access, secret) {
                        Ok(store) => {
                            tracing::info!("R2 hot-tier enabled: bucket={bucket}");
                            Some(Arc::new(store))
                        }
                        Err(e) => {
                            tracing::error!("R2 hot-tier disabled: client build failed: {e}");
                            None
                        }
                    }
                }
                _ => None,
            },
            backend_client: reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                // The backend client is used with config-derived URLs. Never
                // follow a redirect: a stored/user-influenced storage host
                // could otherwise redirect a fetch into the private network.
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("fixed backend HTTP client configuration must be valid"),
            file_status_cache: Arc::new(DashMap::new()),
            hit_buffer: Arc::new(DashMap::new()),
            audio_embed_semaphore: Arc::new(tokio::sync::Semaphore::new(
                config.audio_embed.max_concurrent(),
            )),
            audio_embed: config.audio_embed.clone(),
            audio_embed_locks: Arc::new(DashMap::new()),
            live_uploads: LiveUploads::new(),
        }
    }

    fn with_api_key_hashes<R>(&self, f: impl FnOnce(Option<&[String]>) -> R) -> R {
        let guard = self
            .api_key_hashes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(guard.as_deref())
    }

    /// True when either the static key or a fetched override list can
    /// authenticate requests.
    #[must_use]
    pub fn api_key_configured(&self) -> bool {
        self.with_api_key_hashes(|hashes| hashes.is_some_and(|h| !h.is_empty()))
            || !self.api_key.is_empty()
    }

    /// The static bootstrap key and any fetched admin-managed key are both
    /// accepted. Comparison is constant time.
    #[must_use]
    pub fn api_key_valid(&self, provided: &str) -> bool {
        self.with_api_key_hashes(|hashes| key_matches(hashes, &self.api_key, provided))
    }

    /// Replaces the override list with the latest juiceback snapshot.
    pub fn set_api_key_hashes(&self, hashes: Vec<String>) {
        let mut guard = self
            .api_key_hashes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(hashes);
    }
}

/// Accepts the static bootstrap key or any active admin-managed key hash.
/// Internal callers such as juiceback authenticate with the bootstrap key, so
/// a non-empty admin list must not lock them out.
fn key_matches(overrides: Option<&[String]>, static_key: &str, provided: &str) -> bool {
    if !static_key.is_empty() && juiceutils::constant_time_eq(static_key, provided) {
        return true;
    }
    let Some(hashes) = overrides else {
        return false;
    };
    if hashes.is_empty() {
        return false;
    }
    let digest = hex::encode(Sha256::digest(provided.as_bytes()));
    hashes
        .iter()
        .any(|hash| juiceutils::constant_time_eq(hash, &digest))
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::key_matches;

    fn hash(key: &str) -> String {
        hex::encode(Sha256::digest(key.as_bytes()))
    }

    #[test]
    fn static_key_is_used_without_overrides() {
        assert!(key_matches(None, "static", "static"));
        assert!(!key_matches(None, "static", "other"));
        assert!(!key_matches(None, "", ""));
    }

    #[test]
    fn empty_override_list_falls_back_to_static_key() {
        assert!(key_matches(Some(&[]), "static", "static"));
    }

    #[test]
    fn non_empty_override_list_accepts_static_and_managed_keys() {
        let hashes = [hash("managed")];
        assert!(key_matches(Some(&hashes), "static", "managed"));
        assert!(key_matches(Some(&hashes), "static", "static"));
        assert!(!key_matches(Some(&hashes), "static", "wrong"));
    }
}
