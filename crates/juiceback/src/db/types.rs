use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)] // Short-lived DB result; boxing buys nothing here.
pub enum FinishReservationResult {
    Completed(FileRecord),
    NotFound,
    NotUploading,
    InvalidToken,
}

#[derive(Debug, Clone)]
pub struct AdminUser {
    pub id: i64,

    pub username: String,

    pub password_hash: String,

    pub created_at: i64,
}

/// Abuse report; `reporter_ip` is an encrypted blob, not a readable address.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ReportRecord {
    pub id: i64,
    pub file_url: String,
    pub reason: String,
    pub details: String,
    pub reporter_ip: Option<String>,
    pub email: Option<String>,
    pub created_at: i64,

    /// Password the reporter supplied, stored in cleartext.
    pub password: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct FeedbackRecord {
    pub id: i64,
    pub message: String,
    pub email: Option<String>,
    pub reporter_ip: Option<String>,
    pub created_at: i64,
}

/// Ban entry; `ip` is a keyed hash, not a raw address.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BanRecord {
    pub ip: String,
    pub reason: String,
    pub banned_by: String,
    pub banned_at: i64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HosterRecord {
    pub host: String,
    pub first_seen_at: i64,
    pub last_seen_at: i64,
    pub last_status: String,
    pub last_error: String,
    pub banned: bool,
    pub banned_reason: String,
    pub banned_by: String,
    pub banned_at: Option<i64>,
}

/// A node offered in the upload host picker. `official` separates first-party
/// infrastructure from community-run nodes.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HostNodeRecord {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub region: String,
    pub kind: String,
    pub official: bool,
    pub enabled: bool,
    pub has_api_key: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Admin-managed key for juicehost's internal API. The secret itself is only
/// shown once at creation; `key_prefix` identifies it afterwards.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HostApiKeyRecord {
    pub id: i64,
    pub label: String,
    pub key_prefix: String,
    pub enabled: bool,
    pub created_by: String,
    pub created_at: i64,
    pub revoked_by: String,
    pub revoked_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Announcement {
    pub id: i64,
    pub message: String,
    pub link_url: String,
    pub mode: String,
    pub is_active: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Timestamps are unix seconds; content may be local or on a storage host.
#[derive(Debug, Clone)]
pub struct FileRecord {
    pub id: String,

    pub filename: String,

    pub mime_type: String,

    pub title: String,

    pub author: String,

    pub size_bytes: i64,

    pub storage_path: String,

    /// Secret authorizing deletion; compare in constant time.
    pub delete_token: String,

    pub uploaded_at: i64,

    pub expires_at: i64,

    /// Encrypted IP blob, `None` when unknown.
    pub uploader_ip: Option<String>,

    /// Remote juicehost base URL, `None` for local storage.
    pub storage_host: Option<String>,

    pub status: String,

    pub tier: String,

    pub r2_key: String,

    /// Set when an admin chose the tier; the promoter must not move it.
    pub tier_pinned: bool,

    /// Argon2 hash of the link password, `None` for public files.
    pub password_hash: Option<String>,

    pub is_encrypted: bool,

    pub enc_header: Option<String>,

    pub dek_wrapped: Option<String>,

    pub dek_salt: Option<String>,

    pub dek_escrow: Option<String>,

    /// Crypto format version; `1` means per-file key material is present.
    pub key_version: i64,

    /// Device that announced a peer row; empty for ordinary uploads.
    pub peer_device_id: String,

    /// Last peer heartbeat, Unix seconds; `0` for ordinary uploads.
    pub last_seen: i64,
}

impl FileRecord {
    pub const STATUS_UPLOADING: &str = "uploading";
    pub const STATUS_READY: &str = "ready";
    pub const STATUS_PEER: &str = "peer";
    pub const TIER_STANDARD: &str = "standard";
    pub const TIER_HOT: &str = "hot";
    pub const TIER_PEER: &str = "peer";

    #[expect(
        clippy::too_many_arguments,
        reason = "pipeline fns thread established context (state, ids, tokens); bundling params churns callers for no behavior gain"
    )]
    #[must_use]
    pub fn new(
        id: String,
        filename: String,
        mime_type: String,
        size_bytes: i64,
        delete_token: String,
        uploaded_at: i64,
        expires_at: i64,
        uploader_ip: Option<String>,
        storage_host: Option<String>,
    ) -> Self {
        Self {
            storage_path: format!("remote-{id}"),
            id,
            filename,
            mime_type,
            title: String::new(),
            author: String::new(),
            size_bytes,
            delete_token,
            uploaded_at,
            expires_at,
            uploader_ip,
            storage_host,
            status: Self::STATUS_READY.to_string(),
            tier: Self::TIER_STANDARD.to_string(),
            r2_key: String::new(),
            tier_pinned: false,
            password_hash: None,
            is_encrypted: false,
            enc_header: None,
            dek_wrapped: None,
            dek_salt: None,
            dek_escrow: None,
            key_version: 0,
            peer_device_id: String::new(),
            last_seen: 0,
        }
    }

    /// Metadata-only row for a file served from a device's local juicehost.
    /// `storage_path` is a unique placeholder: no bytes are ever written here.
    #[expect(
        clippy::too_many_arguments,
        reason = "peer registration threads the established context (ids, token, device, host); bundling it churns the single caller"
    )]
    #[must_use]
    pub fn new_peer(
        id: String,
        filename: String,
        mime_type: String,
        size_bytes: i64,
        delete_token: String,
        uploaded_at: i64,
        expires_at: i64,
        peer_relay_url: &str,
        peer_device_id: String,
    ) -> Self {
        Self {
            storage_path: format!("peer:{id}"),
            id,
            filename,
            mime_type,
            title: String::new(),
            author: String::new(),
            size_bytes,
            delete_token,
            uploaded_at,
            expires_at,
            uploader_ip: None,
            storage_host: Some(peer_relay_url.to_string()),
            status: Self::STATUS_PEER.to_string(),
            tier: Self::TIER_PEER.to_string(),
            r2_key: String::new(),
            tier_pinned: false,
            password_hash: None,
            is_encrypted: false,
            enc_header: None,
            dek_wrapped: None,
            dek_salt: None,
            dek_escrow: None,
            key_version: 0,
            peer_device_id,
            last_seen: uploaded_at,
        }
    }

    #[must_use]
    pub fn is_peer(&self) -> bool {
        self.tier == Self::TIER_PEER
    }

    #[must_use]
    pub fn is_protected(&self) -> bool {
        self.password_hash.is_some()
    }

    #[must_use]
    pub fn uses_per_file_key(&self) -> bool {
        self.key_version == crate::crypto_file::KEY_VERSION_V1
            && self.dek_wrapped.is_some()
            && self.dek_salt.is_some()
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "pipeline fns thread established context (state, ids, tokens); bundling params churns callers for no behavior gain"
    )]
    #[must_use]
    pub fn from_upload_with_token(
        id: String,
        filename: String,
        mime_type: String,
        size_bytes: i64,
        ttl_hours: f64,
        delete_token: String,
        uploader_ip: Option<String>,
        storage_host: Option<String>,
    ) -> Self {
        let now = chrono::Utc::now().timestamp();
        let ttl_secs = (ttl_hours * crate::constants::SECONDS_PER_HOUR_F64).round() as i64;
        Self::new(
            id,
            filename,
            mime_type,
            size_bytes,
            delete_token,
            now,
            now + ttl_secs,
            uploader_ip,
            storage_host,
        )
    }
}

#[derive(Debug, Clone)]
pub struct ProtectionMaterial {
    pub password_hash: Option<String>,
    pub is_encrypted: bool,
    pub enc_header: Option<String>,
    pub dek_wrapped: Option<String>,
    pub dek_salt: Option<String>,
    pub dek_escrow: Option<String>,
    pub key_version: i64,
}

impl ProtectionMaterial {
    #[must_use]
    pub fn from_record(record: &FileRecord) -> Self {
        Self {
            password_hash: record.password_hash.clone(),
            is_encrypted: true,
            enc_header: None,
            dek_wrapped: record.dek_wrapped.clone(),
            dek_salt: record.dek_salt.clone(),
            dek_escrow: record.dek_escrow.clone(),
            key_version: record.key_version,
        }
    }

    pub fn apply_to(&self, record: &mut FileRecord) {
        record.password_hash.clone_from(&self.password_hash);
        record.is_encrypted = self.is_encrypted;
        record.enc_header.clone_from(&self.enc_header);
        record.dek_wrapped.clone_from(&self.dek_wrapped);
        record.dek_salt.clone_from(&self.dek_salt);
        record.dek_escrow.clone_from(&self.dek_escrow);
        record.key_version = self.key_version;
    }
}

/// Browser wire shape; `token` is write-only and never serialized.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ClientFileRecord {
    pub id: String,
    #[serde(default, skip_serializing)]
    pub token: String,
    #[serde(default)]
    pub n: String,
    #[serde(default)]
    pub m: String,
    #[serde(default)]
    pub s: i64,
    #[serde(default)]
    pub u: i64,
    #[serde(default)]
    pub e: i64,
}

/// Fetch job; `done`/`failed` are terminal, progress is advisory.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct FetchJob {
    pub id: String,
    pub user_id: String,
    pub source_url: String,

    pub status: String,
    pub error: String,

    #[serde(default)]
    pub file_id: String,
    pub created_at: i64,
    pub updated_at: i64,

    #[serde(default)]
    pub stage: String,

    #[serde(default)]
    pub bytes_received: i64,

    #[serde(default)]
    pub total_bytes: i64,
}

#[derive(Debug, Clone)]
pub struct ImportBan {
    pub ip: String,

    pub reason: String,

    pub banned_by: String,
}
