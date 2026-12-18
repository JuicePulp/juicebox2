use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};

use super::state::release_parallel_slot;
use crate::{
    error::AppError,
    routes::{UserId, manage::lifecycle::cancel_pending_upload},
    state::AppState,
};

/// The read also refreshes `last_activity`.
#[utoipa::path(
    get,
    path = "/api/tus/{id}",
    params(
        ("id" = String, Path, description = "The TUS upload session ID"),
    ),
    responses(
        (status = 200, description = "Upload progress", headers(
            ("Upload-Offset" = String, description = "Current byte offset"),
            ("Upload-Length" = String, description = "Total expected size"),
            ("Tus-Resumable" = String, description = "TUS protocol version"),
        )),
        (status = 404, description = "TUS session not found"),
    ),
    tag = "Uploads",
)]
pub async fn get_upload_handler(
    State(state): State<Arc<AppState>>,
    UserId(user_id): UserId,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    super::ensure_upload_owner(&state, &id, &user_id)?;
    let (offset, total_length) = {
        let mut upload = state.tus.get_mut(&id).ok_or(AppError::TusSessionNotFound)?;
        upload.last_activity = chrono::Utc::now().timestamp();
        (upload.offset, upload.total_length)
    };

    Response::builder()
        .status(StatusCode::OK)
        .header("Upload-Offset", offset.to_string())
        .header("Upload-Length", total_length.to_string())
        .header("Tus-Resumable", "1.0.0")
        .body(axum::body::Body::empty())
        .map_err(|_| AppError::Internal("response build failed".into()))
}

#[utoipa::path(
    get,
    path = "/api/tus/{id}/health",
    params(
        ("id" = String, Path, description = "The TUS upload session ID"),
    ),
    responses(
        (status = 200, description = "Backend and storage progress"),
        (status = 404, description = "TUS session not found"),
    ),
    tag = "Uploads",
)]
pub async fn health_upload_handler(
    State(state): State<Arc<AppState>>,
    UserId(user_id): UserId,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    super::ensure_upload_owner(&state, &id, &user_id)?;
    let (offset, total_length, storage_host, capability) = {
        let mut upload = state.tus.get_mut(&id).ok_or(AppError::TusSessionNotFound)?;
        upload.last_activity = chrono::Utc::now().timestamp();
        (
            upload.offset,
            upload.total_length,
            upload.storage_host.clone(),
            upload.capability.clone(),
        )
    };

    let storage = match crate::storage_client::live_part_status(
        &state,
        &id,
        storage_host.as_deref(),
        Some(capability.as_str()),
    )
    .await
    {
        Ok(status) => status,
        Err(error) => serde_json::json!({
            "found": false,
            "error": error,
        }),
    };

    Ok(Json(serde_json::json!({
        "id": id,
        "offset": offset,
        "length": total_length,
        "complete": offset >= total_length,
        "storage": storage,
    })))
}

#[utoipa::path(
    options,
    path = "/api/tus",
    responses(
        (status = 204, description = "TUS capabilities", headers(
            ("Tus-Resumable" = String, description = "TUS protocol version"),
            ("Tus-Version" = String, description = "Supported TUS version"),
            ("Tus-Extension" = String, description = "Supported TUS extensions"),
        )),
    ),
    tag = "Uploads",
)]
pub async fn options_handler() -> Response {
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .header("Tus-Resumable", "1.0.0")
        .header("Tus-Version", "1.0.0")
        .header("Tus-Extension", "creation,termination")
        .body(axum::body::Body::empty())
        .unwrap_or_else(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "tus capability check failed",
            )
                .into_response()
        })
}

/// Unknown or completed ids return `404`.
#[utoipa::path(
    delete,
    path = "/api/tus/{id}",
    params(
        ("id" = String, Path, description = "The TUS upload session ID"),
    ),
    responses(
        (status = 204, description = "TUS session deleted and temp file removed"),
        (status = 404, description = "TUS session not found"),
    ),
    tag = "Uploads",
)]
pub async fn delete_upload_handler(
    State(state): State<Arc<AppState>>,
    UserId(user_id): UserId,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    super::ensure_upload_owner(&state, &id, &user_id)?;
    let existing = state.tus.get(&id).ok_or(AppError::TusSessionNotFound)?;
    let sid = existing.session_id.clone();
    let pi = existing.part_index;
    let len = existing.total_length;
    let uid = existing.user_id.clone();
    let reserve_id = existing.reserve_id.clone();
    let upload_host = existing.storage_host.clone();
    let capability = existing.capability.clone();
    drop(existing);
    release_parallel_slot(&state, &id, sid.as_deref(), pi, len);

    // Remove any partial bytes from storage; missing objects are already clean.
    if let Err(error) = crate::storage_client::delete_file_on_juicehost(
        &state,
        &id,
        upload_host.as_deref(),
        Some(capability.as_str()),
    )
    .await
    {
        tracing::warn!("tus cancel: failed to delete partial upload id={id}: {error}");
    }

    if let Some(reserve_id) = reserve_id.as_deref() {
        let still_active = state
            .tus
            .iter()
            .any(|entry| entry.value().reserve_id.as_deref() == Some(reserve_id));
        if !still_active {
            match cancel_pending_upload(&state, reserve_id, "tus_cancel").await {
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(
                        "tus cancel: failed to release reserved upload id={reserve_id}: {error:?}"
                    );
                }
            }
        }
    }
    crate::quota::notify_quota_updated(&state, &uid);
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .header("Tus-Resumable", "1.0.0")
        .body(axum::body::Body::empty())
        .map_err(|_| AppError::Internal("response build failed".into()))
}
