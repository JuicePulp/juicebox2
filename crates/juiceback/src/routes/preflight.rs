use std::sync::Arc;

use axum::{Json, extract::State, http::HeaderMap};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{db, error::AppError, routes::UserId, state::AppState};

const SHA256_HEX_LEN: usize = 64;
const MAX_FILE_ID_LEN: usize = 128;

fn normalized_sha256(raw: &str) -> Result<String, AppError> {
    let sha = raw.trim().to_ascii_lowercase();
    if sha.len() != SHA256_HEX_LEN || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::BadRequest("invalid sha256".into()));
    }
    Ok(sha)
}

fn checked_size(raw: u64) -> Result<i64, AppError> {
    i64::try_from(raw).map_err(|_| AppError::BadRequest("invalid size".into()))
}

fn no_store() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    headers
}

#[derive(Deserialize, ToSchema)]
pub struct PreflightRequest {
    pub sha256: String,
    pub size: u64,
}

/// Only the fields of a matching live file are present; a miss is just
/// `{"exists":false}`.
#[derive(Default, Serialize, ToSchema)]
pub struct PreflightResponse {
    pub exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protected: Option<bool>,
}

#[derive(Deserialize, ToSchema)]
pub struct PreflightRegisterRequest {
    pub sha256: String,
    pub size: u64,
    pub id: String,
}

#[derive(Serialize, ToSchema)]
pub struct PreflightRegisterResponse {
    pub recorded: bool,
}

/// Same-user content lookup used before an upload starts. Never reveals that
/// another user owns the same content.
#[utoipa::path(
    post,
    path = "/api/preflight",
    request_body = PreflightRequest,
    responses(
        (status = 200, description = "Match result for this user", body = PreflightResponse),
        (status = 400, description = "Invalid sha256 or size"),
    ),
    tag = "Uploads",
)]
#[tracing::instrument(skip_all)]
pub async fn preflight_handler(
    State(state): State<Arc<AppState>>,
    UserId(user_id): UserId,
    Json(body): Json<PreflightRequest>,
) -> Result<(HeaderMap, Json<PreflightResponse>), AppError> {
    let sha256 = normalized_sha256(&body.sha256)?;
    let size = checked_size(body.size)?;
    let now = chrono::Utc::now().timestamp();

    let owner = user_id;
    let hash = sha256;
    let record = state
        .db_call("preflight_content", move |db| {
            db::find_live_content_file(db, &owner, &hash, size, now)
        })
        .await?;

    let Some(record) = record else {
        return Ok((
            no_store(),
            Json(PreflightResponse {
                exists: false,
                ..PreflightResponse::default()
            }),
        ));
    };

    let (url, raw_url, download_url) = crate::utils::share_links(
        &state.config,
        record.storage_host.as_deref(),
        &record.id,
        &record.filename,
    );
    let protected = record.is_protected();
    Ok((
        no_store(),
        Json(PreflightResponse {
            exists: true,
            id: Some(record.id),
            url: Some(url),
            raw_url: Some(raw_url),
            download_url: Some(download_url),
            expires_at: Some(record.expires_at),
            protected: Some(protected),
        }),
    ))
}

/// Records content metadata for a completed upload. Ownership and liveness are
/// re-checked here, so a caller can only index files it owns. A non-match is
/// reported as `recorded:false` rather than an error to avoid leaking ids.
#[utoipa::path(
    post,
    path = "/api/preflight/register",
    request_body = PreflightRegisterRequest,
    responses(
        (status = 200, description = "Whether the content was indexed", body = PreflightRegisterResponse),
        (status = 400, description = "Invalid sha256, size, or id"),
    ),
    tag = "Uploads",
)]
#[tracing::instrument(skip_all)]
pub async fn preflight_register_handler(
    State(state): State<Arc<AppState>>,
    UserId(user_id): UserId,
    Json(body): Json<PreflightRegisterRequest>,
) -> Result<(HeaderMap, Json<PreflightRegisterResponse>), AppError> {
    let sha256 = normalized_sha256(&body.sha256)?;
    let size = checked_size(body.size)?;
    let file_id = body.id.trim().to_string();
    if file_id.is_empty() || file_id.len() > MAX_FILE_ID_LEN {
        return Err(AppError::BadRequest("invalid file id".into()));
    }
    let now = chrono::Utc::now().timestamp();

    let owner = user_id;
    let hash = sha256;
    let recorded = state
        .db_call("record_content_index", move |db| {
            let Some(record) = db::get_file(db, &file_id)? else {
                return Ok(false);
            };
            if record.size_bytes != size
                || record.status != db::FileRecord::STATUS_READY
                || record.expires_at <= now
                || record.is_protected()
                || record.is_peer()
                || !db::client_owns_file(db, &owner, &file_id)?
            {
                return Ok(false);
            }
            db::record_content_index(db, &owner, &hash, size, &file_id, record.expires_at)?;
            Ok(true)
        })
        .await?;

    Ok((no_store(), Json(PreflightRegisterResponse { recorded })))
}
