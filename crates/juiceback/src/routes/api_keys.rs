use std::sync::Arc;

use axum::{extract::State, response::Json};
use serde::Serialize;
use utoipa::ToSchema;

use crate::{auth::InternalApiKey, db, error::AppError, state::AppState};

#[derive(Serialize, ToSchema)]
pub struct InternalApiKeysResponse {
    pub hashes: Vec<String>,
}

/// Active key hashes for juicehost; the plaintext keys never leave juiceback.
#[utoipa::path(
    get,
    path = "/internal/api-keys",
    responses(
        (status = 200, description = "SHA-256 hashes of active host API keys", body = InternalApiKeysResponse),
        (status = 401, description = "Invalid API key"),
    ),
    security(("api_key" = [])),
    tag = "Internal",
)]
pub async fn internal_api_keys_handler(
    State(state): State<Arc<AppState>>,
    _key: InternalApiKey,
) -> Result<Json<InternalApiKeysResponse>, AppError> {
    let hashes = state
        .db_call(
            "list_active_host_api_key_hashes",
            db::list_active_host_api_key_hashes,
        )
        .await?;
    Ok(Json(InternalApiKeysResponse { hashes }))
}
