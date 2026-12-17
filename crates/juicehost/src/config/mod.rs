use std::{collections::BTreeMap, path::PathBuf};

use juiceutils::file_validation::ProtectionLevel;
use serde::{Deserialize, Serialize};

mod audio_embed;
mod ban;
mod directory;
mod error;
mod feature;
mod limits;
mod public;
mod quic;
mod r2;
mod s3;
mod secret;
mod security;
mod thread;

pub use audio_embed::{AudioEmbedFile, AudioEmbedSettings};
use ban::BanSettings;
use directory::DirectorySettings;
pub use error::ConfigError;
use feature::FeatureSettings;
use limits::LimitsSettings;
use public::PublicSettings;
use quic::QuicSettings;
use r2::R2Settings;
use s3::S3Settings;
use secret::SecretSettings;
use security::SecuritySettings;
use thread::ThreadSettings;

#[derive(Clone)]
pub struct Config {
    pub public_host: String,

    pub public_port: u16,

    pub quic_host: String,

    pub quic_port: u16,

    pub quic_cert_path: Option<std::path::PathBuf>,

    pub quic_max_connections: usize,

    pub quic_max_requests: usize,

    pub quic_handshake_seconds: u64,

    pub quic_idle_seconds: u64,

    pub quic_request_total_seconds: u64,

    pub worker_threads: usize,

    pub files_dir: PathBuf,

    pub backend_url: Option<String>,

    pub frontend_url: Option<String>,

    /// Blank means none was configured.
    pub api_key: String,

    /// Only meaningful when no key is set.
    pub allow_no_auth: bool,

    pub allowed_origins: Vec<String>,

    pub danger_level: ProtectionLevel,

    /// Peer networks trusted to supply forwarded client IPs; empty trusts none.
    pub trusted_proxy_cidrs: Vec<juiceutils::proxy::IpCidr>,

    pub s3_bucket: Option<String>,

    pub s3_region: Option<String>,

    pub s3_endpoint: Option<String>,

    pub s3_allow_http: bool,

    pub s3_access_key: Option<String>,

    pub s3_secret_key: Option<String>,

    pub r2_bucket: Option<String>,

    pub r2_endpoint: Option<String>,

    pub r2_region: String,

    pub r2_access_key: Option<String>,

    pub r2_secret_key: Option<String>,

    pub min_free_space_bytes: u64,

    pub max_file_size_bytes: u64,

    /// Empty unless the time-weighted size experiment is enabled.
    pub max_file_size_by_ttl_hours: BTreeMap<String, u64>,

    pub max_range_response_bytes: u64,

    pub max_concurrent_uploads: usize,

    pub max_concurrent_downloads: usize,

    pub max_concat_parts: usize,

    pub tcp_body_inactivity_seconds: u64,

    pub tcp_request_total_seconds: u64,

    pub tcp_max_concurrent_requests: usize,

    pub quick_link: bool,

    pub custom_id: bool,

    pub file_cache_enabled: bool,

    pub file_cache_max_age_secs: u64,

    pub default_ttl_hours: f64,

    pub allowed_ttl_hours: Vec<f64>,

    /// Upload-ticket signing key; loading fails closed when it cannot be
    /// resolved.
    pub ticket_jwt_secret: String,

    /// Mixed into hashed client IPs; empty disables it.
    pub ip_pepper: String,

    pub ban_list_file: Option<PathBuf>,

    pub audio_embed: AudioEmbedSettings,

    pub sentry: juiceutils::config::SentrySettings,
}

/// Credentials are deliberately omitted: `Config` must be safe to log even when
/// tracing is configured at debug level.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("public_host", &self.public_host)
            .field("public_port", &self.public_port)
            .field("quic_host", &self.quic_host)
            .field("quic_port", &self.quic_port)
            .field("worker_threads", &self.worker_threads)
            .field("files_dir", &self.files_dir)
            .field("api_key", &"<redacted>")
            .field("ticket_jwt_secret", &"<redacted>")
            .field("ip_pepper", &"<redacted>")
            .field("s3_access_key", &"<redacted>")
            .field("s3_secret_key", &"<redacted>")
            .field("r2_access_key", &"<redacted>")
            .field("r2_secret_key", &"<redacted>")
            .field("s3_bucket", &self.s3_bucket)
            .field("r2_bucket", &self.r2_bucket)
            .field("danger_level", &self.danger_level)
            .field("max_file_size_bytes", &self.max_file_size_bytes)
            .field("max_range_response_bytes", &self.max_range_response_bytes)
            .field("audio_embed", &self.audio_embed)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize, Serialize, Default)]
pub struct FileConfig {
    #[serde(default)]
    pub public: PublicFile,

    #[serde(default)]
    pub quic: QuicFile,

    #[serde(default)]
    pub threads: ThreadFile,

    #[serde(default)]
    pub dirs: DirectoryFile,

    #[serde(default)]
    pub security: SecurityFile,

    #[serde(default)]
    pub s3: S3File,

    #[serde(default)]
    pub r2: R2File,

    #[serde(default)]
    pub limits: LimitsFile,

    #[serde(default)]
    pub features: FeaturesFile,

    #[serde(default)]
    pub ban: BanFile,

    #[serde(default)]
    pub audio_embed: AudioEmbedFile,

    #[serde(default)]
    pub sentry: juiceutils::config::SentrySettings,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PublicFile {
    #[serde(default = "default_public_host")]
    pub host: String,

    #[serde(default = "default_public_port")]
    pub port: u16,
}

impl Default for PublicFile {
    fn default() -> Self {
        Self {
            host: default_public_host(),
            port: default_public_port(),
        }
    }
}
fn default_public_host() -> String {
    PublicSettings::DEFAULT_IP.to_owned()
}

const fn default_public_port() -> u16 {
    PublicSettings::DEFAULT_PORT
}

/// Unspecified values fall back to the public listener.
#[derive(Debug, Deserialize, Serialize)]
pub struct QuicFile {
    pub host: Option<String>,

    pub port: Option<u16>,

    #[serde(default = "default_quic_cert")]
    pub cert_path: PathBuf,

    #[serde(default = "default_quic_max_connections")]
    pub max_connections: usize,

    #[serde(default = "default_quic_max_requests")]
    pub max_requests: usize,

    #[serde(default = "default_quic_handshake", alias = "handshake_secs")]
    pub handshake_seconds: u64,

    #[serde(default = "default_quic_idle", alias = "idle_secs")]
    pub idle_seconds: u64,

    #[serde(default = "default_quic_request_total", alias = "request_total_secs")]
    pub request_total_seconds: u64,
}

impl Default for QuicFile {
    fn default() -> Self {
        Self {
            host: None,
            port: None,
            cert_path: default_quic_cert(),
            max_connections: default_quic_max_connections(),
            max_requests: default_quic_max_requests(),
            handshake_seconds: default_quic_handshake(),
            idle_seconds: default_quic_idle(),
            request_total_seconds: default_quic_request_total(),
        }
    }
}

fn default_quic_cert() -> PathBuf {
    PathBuf::from("./quic-cert.der")
}

const fn default_quic_max_connections() -> usize {
    256
}

const fn default_quic_max_requests() -> usize {
    256
}

const fn default_quic_handshake() -> u64 {
    10
}

const fn default_quic_idle() -> u64 {
    30
}

const fn default_quic_request_total() -> u64 {
    600
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ThreadFile {
    #[serde(default = "default_worker_threads")]
    pub worker_threads: usize,
}

impl Default for ThreadFile {
    fn default() -> Self {
        Self {
            worker_threads: default_worker_threads(),
        }
    }
}
/// Follows the machine's available parallelism, clamped so tiny machines stay
/// usable and huge ones do not oversubscribe memory.
fn default_worker_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(4, std::num::NonZeroUsize::get)
        .clamp(2, 32)
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DirectoryFile {
    #[serde(default = "default_files_dir")]
    pub files_dir: PathBuf,

    #[serde(default)]
    pub backend_url: Option<String>,

    #[serde(default)]
    pub frontend_url: Option<String>,
}

impl Default for DirectoryFile {
    fn default() -> Self {
        Self {
            files_dir: default_files_dir(),
            backend_url: None,
            frontend_url: None,
        }
    }
}

fn default_files_dir() -> PathBuf {
    PathBuf::from("./files")
}

#[derive(Debug, Deserialize, Serialize)]
pub struct SecurityFile {
    #[serde(default = "default_danger_level")]
    pub danger_level: String,

    #[serde(default)]
    pub allowed_origins: Option<Vec<String>>,

    #[serde(default)]
    pub trusted_proxy_cidrs: Option<String>,

    #[serde(default)]
    pub allow_no_auth: bool,
}

impl Default for SecurityFile {
    fn default() -> Self {
        Self {
            danger_level: default_danger_level(),
            allowed_origins: None,
            trusted_proxy_cidrs: None,
            allow_no_auth: false,
        }
    }
}

fn default_danger_level() -> String {
    String::from("high")
}

/// Credentials come only from environment variables.
#[derive(Debug, Default, Deserialize, Serialize)]
pub struct S3File {
    #[serde(default)]
    pub bucket: Option<String>,

    #[serde(default)]
    pub region: Option<String>,

    #[serde(default)]
    pub endpoint: Option<String>,

    #[serde(default)]
    pub allow_http: bool,
}

/// Credentials come only from environment variables.
#[derive(Debug, Default, Deserialize, Serialize)]
pub struct R2File {
    #[serde(default)]
    pub bucket: Option<String>,

    #[serde(default)]
    pub endpoint: Option<String>,

    #[serde(default = "default_r2_region")]
    pub region: String,
}

fn default_r2_region() -> String {
    String::from("auto")
}

/// A single range response larger than this is almost always a misconfiguration
/// (1 TiB); reject it at load time instead of allowing unbounded memory use.
pub(crate) const MAX_RANGE_RESPONSE_MB: u64 = 1024 * 1024;

/// Caps expressed in GB, MB, and seconds before conversion.
#[derive(Debug, Deserialize, Serialize)]
pub struct LimitsFile {
    #[serde(default = "default_min_free_space_gb")]
    pub min_free_space_gb: u64,

    #[serde(default = "default_max_file_size_mb")]
    pub max_file_size_mb: u64,

    #[serde(default)]
    pub size_scale: SizeScaleFile,

    #[serde(default = "default_max_range_response_mb")]
    pub max_range_response_mb: u64,

    #[serde(default = "default_max_concurrent_uploads")]
    pub max_concurrent_uploads: usize,

    #[serde(default = "default_max_concurrent_downloads")]
    pub max_concurrent_downloads: usize,

    #[serde(default = "default_max_concat_parts")]
    pub max_concat_parts: usize,

    #[serde(
        default = "default_tcp_body_inactivity",
        alias = "tcp_body_inactivity_secs"
    )]
    pub tcp_body_inactivity_seconds: u64,

    #[serde(
        default = "default_tcp_request_total",
        alias = "tcp_request_total_secs"
    )]
    pub tcp_request_total_seconds: u64,

    #[serde(default = "default_tcp_max_concurrent")]
    pub tcp_max_concurrent_requests: usize,
}

impl Default for LimitsFile {
    fn default() -> Self {
        Self {
            min_free_space_gb: default_min_free_space_gb(),
            max_file_size_mb: default_max_file_size_mb(),
            size_scale: SizeScaleFile::default(),
            max_range_response_mb: default_max_range_response_mb(),
            max_concurrent_uploads: default_max_concurrent_uploads(),
            max_concurrent_downloads: default_max_concurrent_downloads(),
            max_concat_parts: default_max_concat_parts(),
            tcp_body_inactivity_seconds: default_tcp_body_inactivity(),
            tcp_request_total_seconds: default_tcp_request_total(),
            tcp_max_concurrent_requests: default_tcp_max_concurrent(),
        }
    }
}

/// Time-weighted file-size caps. Disabled by default so existing deployments
/// keep one global limit.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SizeScaleFile {
    #[serde(default)]
    pub enabled: bool,

    /// Deprecated linear-budget setting. Kept only so older configs parse
    /// cleanly; caps now follow a cubic curve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_gib_hours: Option<f64>,

    #[serde(default = "default_size_scale_min_file_size_mb")]
    pub min_file_size_mb: u64,
}

impl Default for SizeScaleFile {
    fn default() -> Self {
        Self {
            enabled: false,
            budget_gib_hours: None,
            min_file_size_mb: default_size_scale_min_file_size_mb(),
        }
    }
}

const fn default_size_scale_min_file_size_mb() -> u64 {
    256
}

const fn default_min_free_space_gb() -> u64 {
    5
}

const fn default_max_file_size_mb() -> u64 {
    juiceutils::config::defaults::MAX_FILE_SIZE_MB
}

const fn default_max_range_response_mb() -> u64 {
    16
}

/// A parallel TUS upload can hold one permit per part (64) and concat takes
/// one more; keep headroom above that so a full parallel upload is not queued.
const fn default_max_concurrent_uploads() -> usize {
    96
}

const fn default_max_concurrent_downloads() -> usize {
    64
}

const fn default_max_concat_parts() -> usize {
    128
}

/// Twice a browser's typical 30s idle watchdog, so the client gives up before
/// the server does and a stalled upload is reported as a retryable timeout.
const fn default_tcp_body_inactivity() -> u64 {
    60
}

/// Body reads are bounded by the 60 s inactivity deadline; the flat total must
/// not preempt a slow-but-alive multi-hour upload (a 96 MiB part at 0.1 Mbps
/// needs ~2 h). `deadline_body` still clamps size-derived totals to 24 h.
const fn default_tcp_request_total() -> u64 {
    24 * 60 * 60
}

const fn default_tcp_max_concurrent() -> usize {
    512
}

#[derive(Debug, Deserialize, Serialize)]
pub struct FeaturesFile {
    #[serde(default = "default_true")]
    pub quick_link: bool,

    #[serde(default = "default_true")]
    pub custom_id: bool,

    #[serde(default)]
    pub file_cache_enabled: bool,

    #[serde(default = "default_file_cache_max_age")]
    pub file_cache_max_age_secs: u64,

    /// Must be in `allowed_ttl_hours`.
    #[serde(default = "default_default_ttl")]
    pub default_ttl_hours: f64,

    #[serde(default = "default_allowed_ttls")]
    pub allowed_ttl_hours: Vec<f64>,
}

impl Default for FeaturesFile {
    fn default() -> Self {
        Self {
            quick_link: true,
            custom_id: true,
            file_cache_enabled: false,
            file_cache_max_age_secs: default_file_cache_max_age(),
            default_ttl_hours: default_default_ttl(),
            allowed_ttl_hours: default_allowed_ttls(),
        }
    }
}

const fn default_true() -> bool {
    true
}

const fn default_file_cache_max_age() -> u64 {
    3600
}

const fn default_default_ttl() -> f64 {
    juiceutils::config::defaults::DEFAULT_TTL_HOURS
}

fn default_allowed_ttls() -> Vec<f64> {
    juiceutils::config::defaults::ALLOWED_TTL_HOURS.to_vec()
}

#[derive(Debug, Deserialize, Serialize, Default)]
pub struct BanFile {
    #[serde(default)]
    pub list_file: Option<PathBuf>,
}

/// Searches `JUICEHOST_CONFIG`, the working directory, then `/etc/juicebox`;
/// falls back to defaults.
fn load_file_config() -> FileConfig {
    juiceutils::config::load_service_config(
        "juicehost",
        "JUICEHOST_CONFIG",
        &[".juicehost.toml", "juicehost.toml", "config.toml"],
    )
}

impl Config {
    pub fn try_load() -> Result<Self, ConfigError> {
        Self::try_load_from(&load_file_config())
    }

    /// Ignores config files; uses defaults plus env overrides.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::try_load_from(&FileConfig::default())
    }

    fn try_load_from(file: &FileConfig) -> Result<Self, ConfigError> {
        let public = PublicSettings::load(&file.public)?;
        let quic = QuicSettings::load(&file.quic, &public)?;
        let threads = ThreadSettings::load(&file.threads)?;
        let directories = DirectorySettings::load(&file.dirs);
        let security = SecuritySettings::load(&file.security, &directories)?;
        let s3 = S3Settings::load(&file.s3)?;
        let r2 = R2Settings::load(&file.r2)?;
        let features = FeatureSettings::load(&file.features)?;
        let limits = LimitsSettings::load(&file.limits, features.allowed_ttl_hours())?;
        let secrets = SecretSettings::load(&security)?;
        let ban = BanSettings::load(&file.ban);
        let audio_embed = AudioEmbedSettings::load(&file.audio_embed)?;
        let sentry = juiceutils::config::SentrySettings::from_env_or(&file.sentry);

        Ok(Self {
            public_host: public.host().to_owned(),
            public_port: public.port(),
            quic_host: quic.host().to_owned(),
            quic_port: quic.port(),
            quic_cert_path: Some(quic.cert_path().to_owned()),
            quic_max_connections: quic.max_connections(),
            quic_max_requests: quic.max_requests(),
            quic_handshake_seconds: quic.handshake_seconds(),
            quic_idle_seconds: quic.idle_seconds(),
            quic_request_total_seconds: quic.request_total_seconds(),
            worker_threads: threads.worker_threads(),
            files_dir: directories.files_dir().to_owned(),
            backend_url: directories.backend_url().map(str::to_owned),
            frontend_url: directories.frontend_url().map(str::to_owned),
            api_key: security.api_key().to_owned(),
            allow_no_auth: security.allow_no_auth(),
            allowed_origins: security.allowed_origins().to_owned(),
            danger_level: security.danger_level(),
            trusted_proxy_cidrs: security.trusted_proxy_cidrs().to_owned(),
            s3_bucket: s3.bucket().map(str::to_owned),
            s3_region: s3.region().map(str::to_owned),
            s3_endpoint: s3.endpoint().map(str::to_owned),
            s3_allow_http: s3.allow_http(),
            s3_access_key: s3.access_key().map(str::to_owned),
            s3_secret_key: s3.secret_key().map(str::to_owned),
            r2_bucket: r2.bucket().map(str::to_owned),
            r2_endpoint: r2.endpoint().map(str::to_owned),
            r2_region: r2.region().to_owned(),
            r2_access_key: r2.access_key().map(str::to_owned),
            r2_secret_key: r2.secret_key().map(str::to_owned),
            min_free_space_bytes: limits.min_free_space_bytes(),
            max_file_size_bytes: limits.max_file_size_bytes(),
            max_file_size_by_ttl_hours: limits.max_file_size_by_ttl_hours().clone(),
            max_range_response_bytes: limits.max_range_response_bytes(),
            max_concurrent_uploads: limits.max_concurrent_uploads(),
            max_concurrent_downloads: limits.max_concurrent_downloads(),
            max_concat_parts: limits.max_concat_parts(),
            tcp_body_inactivity_seconds: limits.tcp_body_inactivity_seconds(),
            tcp_request_total_seconds: limits.tcp_request_total_seconds(),
            tcp_max_concurrent_requests: limits.tcp_max_concurrent_requests(),
            quick_link: features.quick_link(),
            custom_id: features.custom_id(),
            file_cache_enabled: features.file_cache_enabled(),
            file_cache_max_age_secs: features.file_cache_max_age_secs(),
            default_ttl_hours: features.default_ttl_hours(),
            allowed_ttl_hours: features.allowed_ttl_hours().to_owned(),
            ticket_jwt_secret: secrets.ticket_jwt_secret().to_owned(),
            ip_pepper: secrets.ip_pepper().to_owned(),
            ban_list_file: ban.list_file().cloned(),
            audio_embed,
            sentry,
        })
    }

    #[must_use]
    pub const fn is_s3_mode(&self) -> bool {
        self.s3_bucket.is_some()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn shipped_example_matches_code_defaults() {
        let text = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../juicehost.toml.example"
        ));
        let example: FileConfig = toml::from_str(text).expect("juicehost.toml.example must parse");
        let defaults = FileConfig::default();
        assert_eq!(
            example.security.danger_level, defaults.security.danger_level,
            "danger_level in juicehost.toml.example must match the code default"
        );
        assert_eq!(
            example.features.file_cache_max_age_secs, defaults.features.file_cache_max_age_secs,
            "file_cache_max_age_secs in juicehost.toml.example must match the code default"
        );
    }

    #[test]
    fn tcp_deadlines_allow_slow_but_alive_uploads() {
        // A 96 MiB part on a 0.1 Mbps link needs ~2 h; the inactivity window is
        // what aborts a dead client, not the flat total.
        assert!(default_tcp_request_total() >= 2 * 60 * 60);
        assert_eq!(default_tcp_body_inactivity(), 60);
    }

    #[test]
    fn limits_default_leaves_room_for_parallel_uploads() {
        // juiceback allows 64 parallel TUS parts and concat takes one more.
        assert!(default_max_concurrent_uploads() >= 64 + 1);
    }

    #[test]
    fn worker_threads_default_is_clamped() {
        assert!((2..=32).contains(&default_worker_threads()));
    }

    fn clear_juicehost_env() {
        for name in [
            "JUICEHOST_API_KEY",
            "JUICEHOST_ALLOW_NO_AUTH",
            "JUICEHOST_CONFIG",
            "S3_ACCESS_KEY",
            "S3_SECRET_KEY",
            "JWT_SECRET",
            "TICKET_JWT_SECRET",
            "IP_PEPPER",
            "BACKEND_URL",
            "FRONTEND_URL",
        ] {
            // SAFETY: the test's ENV_LOCK mutex serializes all env mutation in
            // this test binary, so no other thread reads these variables.
            unsafe {
                std::env::remove_var(name);
            }
        }
    }

    #[test]
    fn missing_api_key_is_optional() {
        let _guard = ENV_LOCK.lock().unwrap();
        clear_juicehost_env();
        // SAFETY: ENV_LOCK is held for the duration of this test; no other
        // test reads the environment concurrently.
        unsafe {
            std::env::set_var("TICKET_JWT_SECRET", "test-ticket-secret");
        }
        let result = Config::from_env();
        assert!(result.is_ok(), "from_env failed: {:?}", result.err());
        assert_eq!(result.unwrap().api_key, "");
        // SAFETY: ENV_LOCK is held; the variable is only read by this test.
        unsafe {
            std::env::remove_var("TICKET_JWT_SECRET");
        }
    }

    #[test]
    fn missing_ticket_secret_fails_closed() {
        let _guard = ENV_LOCK.lock().unwrap();
        clear_juicehost_env();
        let result = Config::from_env();
        assert!(
            matches!(result, Err(ConfigError::InvalidSecret(ref msg)) if msg.contains("TICKET_JWT_SECRET")),
            "expected InvalidSecret, got: {:?}",
            result
                .map(|cfg| cfg.ticket_jwt_secret.is_empty())
                .map_err(|e| e.to_string())
        );
    }

    #[test]
    fn whitespace_api_key_becomes_empty() {
        let _guard = ENV_LOCK.lock().unwrap();
        clear_juicehost_env();
        // SAFETY: ENV_LOCK is held; no other test reads these variables.
        unsafe {
            std::env::set_var("JUICEHOST_API_KEY", "   ");
            std::env::set_var("TICKET_JWT_SECRET", "test-ticket-secret");
        }
        let result = Config::from_env();
        assert!(result.is_ok());
        assert_eq!(result.unwrap().api_key, "");
        // SAFETY: ENV_LOCK is held; the variable is only read by this test.
        unsafe {
            std::env::remove_var("TICKET_JWT_SECRET");
        }
    }

    #[test]
    fn toml_values_flow_into_config() {
        let _guard = ENV_LOCK.lock().unwrap();
        // SAFETY: ENV_LOCK is held for the duration of this test; no other
        // test reads the environment concurrently.
        unsafe {
            std::env::set_var("TICKET_JWT_SECRET", "test-ticket-secret");
        }
        let file: FileConfig = toml::from_str(
            "[public]\nhost = \"10.0.0.9\"\nport = 6410\n[features]\nquick_link = false\ncustom_id = false\ndefault_ttl_hours = 6.0\nallowed_ttl_hours = [6.0, 24.0]\n",
        )
        .unwrap();
        let cfg = Config::try_load_from(&file).unwrap();
        // SAFETY: ENV_LOCK is held; the variable is only read by this test.
        unsafe {
            std::env::remove_var("TICKET_JWT_SECRET");
        }
        assert_eq!(cfg.public_host, "10.0.0.9");
        assert_eq!(cfg.public_port, 6410);
        assert!(!cfg.quick_link);
        assert!(!cfg.custom_id);
        assert_eq!(cfg.default_ttl_hours, 6.0);
    }

    #[test]
    fn size_scale_builds_caps_from_allowed_ttls() {
        let _guard = ENV_LOCK.lock().unwrap();
        // SAFETY: ENV_LOCK is held for the duration of this test; no other
        // test reads the environment concurrently.
        unsafe {
            std::env::set_var("TICKET_JWT_SECRET", "test-ticket-secret");
        }
        let file: FileConfig = toml::from_str(
            "[limits]\nmax_file_size_mb = 10240\n[limits.size_scale]\nenabled = true\nmin_file_size_mb = 200\n[features]\ndefault_ttl_hours = 72.0\nallowed_ttl_hours = [1.0, 72.0, 168.0, 336.0, 720.0]\n",
        )
        .unwrap();
        let cfg = Config::try_load_from(&file).unwrap();
        // SAFETY: ENV_LOCK is held; the variable is only read by this test.
        unsafe {
            std::env::remove_var("TICKET_JWT_SECRET");
        }
        assert_eq!(cfg.max_file_size_bytes, 10 * 1024 * 1024 * 1024);
        assert_eq!(
            cfg.max_file_size_by_ttl_hours.get("1"),
            Some(&(10 * 1024 * 1024 * 1024))
        );
        assert_eq!(
            cfg.max_file_size_by_ttl_hours.get("72"),
            Some(&(6 * 1024 * 1024 * 1024))
        );
        assert_eq!(
            cfg.max_file_size_by_ttl_hours.get("168"),
            Some(&(11 * 1024 * 1024 * 1024 / 4))
        );
        assert_eq!(
            cfg.max_file_size_by_ttl_hours.get("336"),
            Some(&(1024 * 1024 * 1024 / 2))
        );
        assert_eq!(
            cfg.max_file_size_by_ttl_hours.get("720"),
            Some(&(200 * 1024 * 1024))
        );
    }

    #[test]
    fn size_scale_disabled_keeps_one_cap() {
        let _guard = ENV_LOCK.lock().unwrap();
        // SAFETY: ENV_LOCK is held for the duration of this test; no other
        // test reads the environment concurrently.
        unsafe {
            std::env::set_var("TICKET_JWT_SECRET", "test-ticket-secret");
        }
        let file: FileConfig = toml::from_str(
            "[limits]\nmax_file_size_mb = 8192\n[features]\ndefault_ttl_hours = 72.0\nallowed_ttl_hours = [72.0, 336.0]\n",
        )
        .unwrap();
        let cfg = Config::try_load_from(&file).unwrap();
        // SAFETY: ENV_LOCK is held; the variable is only read by this test.
        unsafe {
            std::env::remove_var("TICKET_JWT_SECRET");
        }
        assert!(cfg.max_file_size_by_ttl_hours.is_empty());
        assert_eq!(cfg.max_file_size_bytes, 8 * 1024 * 1024 * 1024);
    }

    #[test]
    fn backend_url_env_overrides_file() {
        let _guard = ENV_LOCK.lock().unwrap();
        clear_juicehost_env();
        // SAFETY: ENV_LOCK is held for the duration of this test; no other
        // test reads the environment concurrently.
        unsafe {
            std::env::set_var("TICKET_JWT_SECRET", "test-ticket-secret");
        }
        let file: FileConfig = toml::from_str(
            "[dirs]\nbackend_url = \"http://file.example\"\nfrontend_url = \"http://front.example\"\n",
        )
        .unwrap();

        // SAFETY: ENV_LOCK is held; no other test reads BACKEND_URL.
        unsafe {
            std::env::set_var("BACKEND_URL", "http://env.example/");
        }
        let cfg = Config::try_load_from(&file).unwrap();
        assert_eq!(cfg.backend_url.as_deref(), Some("http://env.example"));
        assert_eq!(cfg.frontend_url.as_deref(), Some("http://front.example"));

        // SAFETY: ENV_LOCK is held; no other test reads these variables.
        unsafe {
            std::env::set_var("BACKEND_URL", "none");
            std::env::remove_var("FRONTEND_URL");
        }
        let cfg = Config::try_load_from(&file).unwrap();
        assert_eq!(cfg.backend_url, None);
        assert_eq!(cfg.frontend_url.as_deref(), Some("http://front.example"));

        // SAFETY: ENV_LOCK is held; these variables were set by this test.
        unsafe {
            std::env::remove_var("BACKEND_URL");
            std::env::remove_var("TICKET_JWT_SECRET");
        }
    }
}
