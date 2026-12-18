use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json,
    extract::{ConnectInfo, Multipart, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use serde::Serialize;
use utoipa::ToSchema;

use super::{
    common::{UploadResponse, upload_json_response},
    parse::parse_multipart,
};
use crate::{
    db::{self, FileRecord},
    error::AppError,
    routes::{UserId, noscript},
    state::AppState,
};
#[derive(serde::Deserialize, ToSchema)]
pub struct ReserveUploadRequest {
    pub filename: Option<String>,
    pub mime_type: Option<String>,
    pub ttl_hours: Option<f64>,
    pub host: Option<String>,
    #[serde(default)]
    pub file_size: Option<u64>,

    pub password: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ReserveResponse {
    pub id: String,
    pub url: String,
    pub raw_url: String,
    pub download_url: String,
    pub delete_token: String,
    pub status: String,
    pub protected: bool,
    pub is_encrypted: bool,
}

/// The client must present the `delete_token` as `x-delete-token` when
/// completing the same id.
#[utoipa::path(
    post,
    path = "/upload/reserve",
    request_body = ReserveUploadRequest,
    responses(
        (status = 200, description = "Upload slot reserved", body = ReserveResponse),
        (status = 413, description = "File exceeds the configured limit or the per-user storage quota (`QUOTA_EXCEEDED`)"),
        (status = 429, description = "Rate limit exceeded"),
    ),
    tag = "Uploads",
)]
#[tracing::instrument(skip_all)]
pub async fn reserve_upload_handler(
    State(state): State<Arc<AppState>>,
    UserId(user_id): UserId,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<ReserveUploadRequest>,
) -> Result<(StatusCode, Json<ReserveResponse>), AppError> {
    let jh = state.juicehost_config_or_refresh().await?;
    let default_ttl = jh.default_ttl_hours;
    let allowed_ttl = jh.allowed_ttl_hours.clone();
    let danger = jh.danger_level;
    let ttl_hours = super::ticket::clamp_ttl_hours(&allowed_ttl, default_ttl, body.ttl_hours);
    let max_file_size = jh.max_file_size_for_ttl(ttl_hours);

    let now = chrono::Utc::now().timestamp();
    let delete_token = uuid::Uuid::new_v4().to_string();

    let ttl_seconds = super::ticket::clamp_ttl_seconds(&allowed_ttl, default_ttl, body.ttl_hours);

    let filename = body.filename.unwrap_or_else(|| "upload".to_string());
    let mime_type = body
        .mime_type
        .unwrap_or_else(|| "application/octet-stream".to_string());

    super::ticket::reject_blocked_filename(&filename, danger)?;

    let selected_host = body
        .host
        .map(|h| h.trim().trim_end_matches('/').to_string())
        .filter(|h| !h.is_empty())
        .or_else(|| state.config.default_storage_host.clone());

    let file_id = nanoid::nanoid!(8);
    let declared_size = body.file_size.unwrap_or(0);
    if declared_size > max_file_size {
        return Err(AppError::PayloadTooLarge);
    }

    let encrypted_ip = super::ticket::encrypted_client_ip(&state, &headers, addr);

    let setup = match body.password.filter(|p| !p.is_empty()) {
        Some(password) => Some(super::protected::prepare_protection(&state, &password).await?),
        None => None,
    };

    let mut record = FileRecord::new(
        file_id.clone(),
        filename,
        mime_type,
        declared_size as i64,
        delete_token.clone(),
        now,
        now + ttl_seconds,
        encrypted_ip,
        selected_host.clone(),
    );
    if let Some(ref setup) = setup {
        setup.material(None).apply_to(&mut record);
    }

    let record =
        super::ticket::insert_owned_pending(&state, &user_id, record, "own_reserved_file").await?;

    let (public_url, raw_url, download_url) = super::ticket::public_urls_for(&state, &record);

    tracing::info!("reserved upload {file_id} (host={selected_host:?})");

    Ok((
        StatusCode::OK,
        Json(ReserveResponse {
            id: file_id,
            url: public_url,
            raw_url,
            download_url,
            delete_token,
            status: FileRecord::STATUS_UPLOADING.to_string(),
            protected: record.is_protected(),
            is_encrypted: record.is_encrypted,
        }),
    ))
}

fn build_upload_response(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    record: &FileRecord,
    wants_html: bool,
    ttl_seconds: i64,
    now: i64,
) -> Result<Response, AppError> {
    if wants_html {
        let (public_url, raw_url, download_url) = super::ticket::public_urls_for(state, record);
        return Ok(noscript::upload_redirect(
            headers,
            &public_url,
            &raw_url,
            &download_url,
            &record.filename,
            &record.delete_token,
            &record.id,
            &record.mime_type,
            record.size_bytes,
            now,
            now + ttl_seconds,
        ));
    }

    Ok(upload_json_response(state, record, true, headers))
}

/// A global semaphore caps concurrent relays; a `reserve_id` requires
/// `x-delete-token`.
#[utoipa::path(
    post,
    path = "/upload",
    request_body(content_type = "multipart/form-data", description = "File upload with optional metadata fields (host, upload_mode, ttl_hours). Completing reserve_id requires x-delete-token."),
    responses(
        (status = 200, description = "File uploaded successfully", body = UploadResponse),
        (status = 413, description = "File too large or the per-user storage quota was exceeded (`QUOTA_EXCEEDED`)"),
        (status = 403, description = "Missing or invalid reservation delete token"),
        (status = 429, description = "Rate limit exceeded"),
    ),
    tag = "Uploads",
)]
#[tracing::instrument(skip_all)]
pub async fn upload_handler(
    State(state): State<Arc<AppState>>,
    UserId(user_id): UserId,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, AppError> {
    let raw_ip = crate::utils::client_ip(&headers, addr.ip(), &state).to_string();
    let encrypted_ip = crate::utils::encrypt_ip(&raw_ip, &state.config.ip_encryption_key);
    let hashed_ip = crate::utils::hash_ip_for_ban(&raw_ip, &state.config.ip_pepper);

    let _permit = state
        .upload_semaphore
        .acquire()
        .await
        .map_err(|_| AppError::TaskPanicked("upload semaphore closed".into()))?;

    let wants_html = noscript::wants_html(&headers);
    let is_gzip = headers
        .get(juiceproto::headers::FILE_ENCODING)
        .and_then(|v| v.to_str().ok())
        == Some("gzip");

    let parse_start = std::time::Instant::now();
    let reservation_token = headers
        .get(juiceproto::headers::DELETE_TOKEN)
        .and_then(|value| value.to_str().ok());
    let fresh_capability = uuid::Uuid::new_v4().to_string();

    let params = Box::pin(parse_multipart(
        &mut multipart,
        &state,
        &user_id,
        is_gzip,
        reservation_token,
        fresh_capability,
    ))
    .await
    .map_err(|error| {
        if matches!(error, AppError::InsufficientStorage(_)) {
            tracing::warn!(
                "upload_out_of_storage: user_id={} ip={} error={}",
                user_id,
                crate::utils::truncate_hash(&hashed_ip),
                error
            );
        }
        error
    })?;
    tracing::debug!("multipart parse total took {:?}", parse_start.elapsed());

    let now = chrono::Utc::now().timestamp();

    let protection = params.protection;
    let protected = protection.is_some();
    if protected && params.enc_header.is_none() {
        return Err(AppError::Internal(
            "protected upload missing ciphertext".into(),
        ));
    }

    let record = if let Some(ref existing) = params.reservation {
        let update_id = existing.id.clone();
        let delete_token = existing.delete_token.clone();
        let fname = params.filename.clone();
        let mtype = params.mime_type.clone();
        let enc_ip = encrypted_ip.clone();
        let mut completed = crate::reservation::finish(
            &state,
            crate::reservation::FinishRequest {
                id: update_id,
                delete_token,
                filename: fname,
                mime_type: mtype,
                size_bytes: params.total_bytes,
                uploader_ip: enc_ip,
            },
            crate::reservation::FinishPolicy::Strict,
        )
        .await?;

        tracing::info!(
            "reserved upload completed: id={} size={}",
            existing.id,
            params.total_bytes
        );
        if let Some(ref upload_protection) = protection {
            let header = params
                .enc_header
                .ok_or_else(|| AppError::Internal("protected upload missing ciphertext".into()))?;
            let material = upload_protection.material(Some(hex::encode(header)));
            super::protected::mark_protected(&state, &completed.id, &material).await?;
            material.apply_to(&mut completed);
        }
        completed
    } else {
        let mut record = FileRecord::new(
            params.file_id.clone(),
            params.filename.clone(),
            params.mime_type.clone(),
            params.total_bytes,
            params.file_capability.clone(),
            now,
            now + params.ttl_seconds,
            encrypted_ip.clone(),
            params.selected_host.clone(),
        );
        if let Some(ref upload_protection) = protection {
            let header = params
                .enc_header
                .ok_or_else(|| AppError::Internal("protected upload missing ciphertext".into()))?;
            let material = upload_protection.material(Some(hex::encode(header)));
            material.apply_to(&mut record);
        }

        let db_start = std::time::Instant::now();
        let record = db::insert_new_file(&state, record).await?;
        tracing::debug!("db insert took {:?}", db_start.elapsed());
        record
    };

    let owned_record = record.clone();
    let uid_for_own = user_id.clone();
    state
        .db_call("own_uploaded_file", move |db| {
            db::add_client_file(db, &uid_for_own, &owned_record)
        })
        .await?;
    crate::quota::notify_quota_updated(&state, &user_id);

    tracing::info!(
        "upload: id={} size={} mime={} expires_at={} ip={}",
        record.id,
        record.size_bytes,
        record.mime_type,
        record.expires_at,
        crate::utils::truncate_hash(&hashed_ip)
    );

    build_upload_response(
        &state,
        &headers,
        &record,
        wants_html,
        params.ttl_seconds,
        now,
    )
}
