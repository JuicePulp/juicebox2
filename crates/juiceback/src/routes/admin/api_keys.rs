use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::Json,
};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use utoipa::ToSchema;

use super::common::AdminUser;
use crate::{db, error::AppError, state::AppState};

const KEY_PREFIX: &str = "jbk_";
const KEY_BYTES: usize = 32;
const MAX_LABEL_LEN: usize = 100;

#[derive(Serialize, ToSchema)]
pub struct AdminApiKeysResponse {
    pub items: Vec<db::HostApiKeyRecord>,
}

#[derive(Deserialize, ToSchema)]
pub struct CreateApiKeyRequest {
    pub label: String,
}

/// The plaintext key is returned exactly once; only its hash and prefix
/// persist.
#[derive(Serialize, ToSchema)]
pub struct CreateApiKeyResponse {
    pub id: i64,
    pub label: String,
    pub key: String,
    pub key_prefix: String,
}

fn generate_key() -> String {
    let mut bytes = [0_u8; KEY_BYTES];
    rand::rng().fill_bytes(&mut bytes);
    format!("{KEY_PREFIX}{}", hex::encode(bytes))
}

fn hash_key(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

fn display_prefix(key: &str) -> String {
    key.chars().take(KEY_PREFIX.len() + 8).collect()
}

#[utoipa::path(
    get,
    path = "/api/admin/api-keys",
    responses(
        (status = 200, description = "All host API keys, newest first", body = AdminApiKeysResponse),
        (status = 401, description = "Not authenticated"),
    ),
    security(),
    tag = "Admin",
)]
pub async fn list_api_keys_handler(
    _admin: AdminUser,
    State(state): State<Arc<AppState>>,
) -> Result<Json<AdminApiKeysResponse>, AppError> {
    let items = state
        .db_call("list_host_api_keys", db::list_host_api_keys)
        .await?;
    Ok(Json(AdminApiKeysResponse { items }))
}

#[utoipa::path(
    post,
    path = "/api/admin/api-keys",
    request_body = CreateApiKeyRequest,
    responses(
        (status = 201, description = "Key created; the plaintext key is shown once", body = CreateApiKeyResponse),
        (status = 400, description = "Missing or oversized label"),
        (status = 401, description = "Not authenticated"),
    ),
    security(),
    tag = "Admin",
)]
pub async fn create_api_key_handler(
    admin: AdminUser,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<CreateApiKeyRequest>,
) -> Result<(StatusCode, Json<CreateApiKeyResponse>), AppError> {
    let label = payload.label.trim();
    if label.is_empty() || label.len() > MAX_LABEL_LEN {
        return Err(AppError::BadRequest(format!(
            "label is required (max {MAX_LABEL_LEN} chars)"
        )));
    }
    let label = label.to_string();
    let key = generate_key();
    let key_prefix = display_prefix(&key);
    let key_hash = hash_key(&key);
    let created_by = admin.claims.sub.clone();

    let id = state
        .db_call("create_host_api_key", {
            let label = label.clone();
            let key_hash = key_hash.clone();
            let key_prefix = key_prefix.clone();
            let created_by = created_by.clone();
            move |db| db::create_host_api_key(db, &label, &key_hash, &key_prefix, &created_by)
        })
        .await?;

    tracing::info!("admin created host API key id={id} prefix={key_prefix} by={created_by}");

    Ok((
        StatusCode::CREATED,
        Json(CreateApiKeyResponse {
            id,
            label,
            key,
            key_prefix,
        }),
    ))
}

#[utoipa::path(
    delete,
    path = "/api/admin/api-keys/{id}",
    params(("id" = i64, Path, description = "Host API key id")),
    responses(
        (status = 204, description = "Key revoked"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown or already revoked key"),
    ),
    security(),
    tag = "Admin",
)]
pub async fn revoke_api_key_handler(
    admin: AdminUser,
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<StatusCode, AppError> {
    let revoked_by = admin.claims.sub.clone();
    let revoked = state
        .db_call("revoke_host_api_key", move |db| {
            db::revoke_host_api_key(db, id, &revoked_by)
        })
        .await?;
    if !revoked {
        return Err(AppError::NotFound);
    }
    tracing::info!("admin revoked host API key id={id}");
    Ok(StatusCode::NO_CONTENT)
}
