use std::sync::Arc;

use axum::extract::Multipart;

use super::{
    common::sanitize_filename,
    stream::{
        stream_gzip_upload_to_juicehost, stream_protected_gzip_upload_to_juicehost,
        stream_protected_upload_to_juicehost, stream_upload_to_juicehost,
    },
    ticket::{clamp_ttl_hours, clamp_ttl_seconds},
};
use crate::{db::FileRecord, error::AppError, state::AppState};

pub struct UploadParams {
    pub(crate) file_id: String,
    pub(crate) filename: String,
    pub(crate) mime_type: String,
    pub(crate) total_bytes: i64,
    pub(crate) selected_host: Option<String>,
    pub(crate) ttl_seconds: i64,
    pub(crate) reservation: Option<FileRecord>,
    pub(crate) file_capability: String,

    pub(crate) enc_header: Option<[u8; crate::crypto_file::HEADER_LEN]>,

    pub(crate) protection: Option<super::protected::UploadProtection>,
}

/// Metadata must precede the `file` part; a `reserve_id` requires a verified
/// `reservation_token`.
pub async fn parse_multipart(
    multipart: &mut Multipart,
    state: &Arc<AppState>,
    user_id: &str,
    is_gzip: bool,
    reservation_token: Option<&str>,
    default_capability: String,
) -> Result<UploadParams, AppError> {
    let (default_ttl, allowed_ttl, mut max_size, danger) = {
        let jh = state.juicehost_config_or_refresh().await?;
        (
            jh.default_ttl_hours,
            jh.allowed_ttl_hours.clone(),
            jh.max_file_size_for_ttl(clamp_ttl_hours(
                &jh.allowed_ttl_hours,
                jh.default_ttl_hours,
                None,
            )),
            jh.danger_level,
        )
    };
    let mut ttl_seconds = clamp_ttl_seconds(&allowed_ttl, default_ttl, None);
    let mut file_id = String::new();
    let mut sanitized_filename = String::new();
    let mut mime_type = String::new();
    let mut total_bytes: i64 = 0;
    let mut selected_host: Option<String> = state.config.default_storage_host.clone();
    let mut reservation = None;
    let mut file_capability = default_capability;
    let mut password: Option<String> = None;
    let mut enc_header: Option<[u8; crate::crypto_file::HEADER_LEN]> = None;
    let mut protection: Option<super::protected::UploadProtection> = None;

    while let Some(field) = multipart.next_field().await.map_err(|e| {
        tracing::warn!("multipart field parse error: {:?}", e);
        AppError::InvalidMultipart
    })? {
        let name = field.name().unwrap_or("").to_string();

        if name == "ttl_hours" {
            let text = field.text().await.map_err(|_| AppError::InvalidMultipart)?;
            if let Ok(val) = text.parse::<f64>() {
                let ttl_hours = clamp_ttl_hours(&allowed_ttl, default_ttl, Some(val));
                ttl_seconds = clamp_ttl_seconds(&allowed_ttl, default_ttl, Some(val));
                let jh = state.juicehost_config_or_refresh().await?;
                max_size = jh.max_file_size_for_ttl(ttl_hours);
            }
        } else if name == "host" {
            let text = field.text().await.map_err(|_| AppError::InvalidMultipart)?;
            let text = text.trim().trim_end_matches('/').to_string();
            if !text.is_empty() {
                let checked = crate::storage_client::check_storage_host(
                    &text,
                    state.config.allow_private_fetch,
                )
                .await
                .map_err(|e| AppError::BadRequest(format!("invalid storage host: {e}")))?;
                selected_host = Some(checked);
            }
        } else if name == "reserve_id" {
            let text = field.text().await.map_err(|_| AppError::InvalidMultipart)?;
            let text = text.trim().to_string();
            if !text.is_empty() {
                let token = reservation_token.ok_or_else(|| {
                    AppError::Forbidden("reservation delete token required".into())
                })?;
                let existing = crate::reservation::verify_by_id(state, &text, token).await?;
                file_id = text;
                file_capability.clone_from(&existing.delete_token);
                reservation = Some(existing);
            }
        } else if name == "password" {
            let text = field.text().await.map_err(|_| AppError::InvalidMultipart)?;
            let text = text.trim().to_string();
            if !text.is_empty() {
                state
                    .config
                    .check_upload_password(&text)
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
                password = Some(text);
            }
        } else if name == "file" {
            let filename = field.file_name().unwrap_or("upload").to_string();
            sanitized_filename = sanitize_filename(&filename);

            if let Some(ref existing) = reservation {
                selected_host = existing.storage_host.clone();
            }

            mime_type = field.content_type().map_or_else(
                || {
                    mime_guess::from_path(&sanitized_filename)
                        .first_or_octet_stream()
                        .to_string()
                },
                ToString::to_string,
            );

            if file_id.is_empty() {
                file_id = nanoid::nanoid!(8);
            }

            let protected = password.is_some()
                || reservation
                    .as_ref()
                    .is_some_and(crate::db::types::FileRecord::is_protected);

            let live_total = reservation
                .as_ref()
                .map(|r| r.size_bytes.max(0) as u64)
                .filter(|size| *size > 0);

            let quota_limit = crate::quota::remaining_quota_for_upload(
                state,
                user_id,
                reservation.as_ref().map(|r| r.id.as_str()),
            )
            .await?
            .map(|rem| {
                (
                    i64::try_from(rem).unwrap_or(i64::MAX),
                    state.config.storage_quota_bytes,
                )
            });

            if protected {
                let upload_protection = super::protected::resolve_multipart_protection(
                    state,
                    password.clone(),
                    reservation.as_ref(),
                )
                .await?
                .ok_or_else(|| AppError::Internal("protected upload missing credentials".into()))?;
                let dek = upload_protection.dek(state)?;
                let (bytes, header) = if is_gzip {
                    stream_protected_gzip_upload_to_juicehost(
                        field,
                        state,
                        &file_id,
                        &sanitized_filename,
                        &mime_type,
                        selected_host.as_deref(),
                        max_size as i64,
                        quota_limit,
                        &file_capability,
                        danger,
                        &dek,
                    )
                    .await?
                } else {
                    stream_protected_upload_to_juicehost(
                        field,
                        state,
                        &file_id,
                        &sanitized_filename,
                        &mime_type,
                        selected_host.as_deref(),
                        max_size as i64,
                        quota_limit,
                        &file_capability,
                        &dek,
                    )
                    .await?
                };
                total_bytes = bytes;
                enc_header = Some(header);
                protection = Some(upload_protection);
            } else if is_gzip {
                let (bytes, read_time, push_wait) = stream_gzip_upload_to_juicehost(
                    field,
                    state,
                    &file_id,
                    &sanitized_filename,
                    &mime_type,
                    selected_host.as_deref(),
                    max_size as i64,
                    quota_limit,
                    &file_capability,
                    danger,
                    live_total,
                )
                .await?;
                total_bytes = bytes;
                let gzip_bps = if read_time.as_secs_f64() > 0.0 {
                    total_bytes as f64 / read_time.as_secs_f64()
                } else {
                    0.0
                };
                tracing::debug!(
                    "upload (gzip): read={:?} bytes={} {:.2} MB/s push_wait={:?}",
                    read_time,
                    total_bytes,
                    gzip_bps / crate::constants::BYTES_PER_MIB,
                    push_wait,
                );
            } else {
                let (bytes, _chunks, _backpressure, _push_wait) = stream_upload_to_juicehost(
                    field,
                    state,
                    &file_id,
                    &sanitized_filename,
                    &mime_type,
                    selected_host.as_deref(),
                    max_size as i64,
                    quota_limit,
                    &file_capability,
                    live_total,
                )
                .await?;
                total_bytes = bytes;
            }
            // The file is expected last; later fields would arrive after bytes are stored.
            break;
        }
    }

    Ok(UploadParams {
        file_id,
        filename: sanitized_filename,
        mime_type,
        total_bytes,
        selected_host,
        ttl_seconds,
        reservation,
        file_capability,
        enc_header,
        protection,
    })
}
