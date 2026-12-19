use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::HeaderMap,
    response::Response,
};
use serde::Serialize;
use utoipa::ToSchema;

use super::{
    common::{UploadResponse, enforce_mint_limit, region_host, upload_json_response},
    ticket::{
        clamp_ttl_hours, clamp_ttl_seconds, encrypted_client_ip, insert_owned_pending, mint_ticket,
        public_urls_for, reject_blocked_filename, ticket_ttl_secs, verify_ticket_and_ownership,
    },
};
use crate::{db::FileRecord, error::AppError, routes::UserId, state::AppState};

/// Earlier parts may be a byte larger; the parts sum exactly.
pub(crate) fn direct_part_sizes(total: u64, n: usize) -> Vec<u64> {
    let step = total.div_ceil(n.max(1) as u64);
    (0..n)
        .map(|i| total.saturating_sub(i as u64 * step).min(step))
        .collect()
}

/// Kept below the edge proxy's body limit so a part is never rejected early.
pub(crate) const DIRECT_MAX_PART_BYTES: u64 = 96 * 1024 * 1024;
/// More parts buys no throughput and multiplies overhead.
pub(crate) const DIRECT_MAX_PARTS: usize = 128;

// Compile-time guard; the build fails if the constant is raised.
const _: () = assert!(DIRECT_MAX_PART_BYTES < 100 * 1024 * 1024);

#[derive(serde::Deserialize, ToSchema)]
pub struct DirectParallelReserveRequest {
    pub filename: String,
    pub mime_type: String,
    pub file_size: u64,
    pub ttl_hours: Option<f64>,
    pub num_parts: Option<usize>,
    pub host: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct DirectParallelPart {
    pub part_index: usize,
    pub part_id: String,
    pub part_size: u64,
    pub ticket: String,
    pub upload_url: String,
}

#[derive(Serialize, ToSchema)]
pub struct DirectParallelReserveResponse {
    pub ticket: String,
    pub file_id: String,
    pub url: String,
    pub raw_url: String,
    pub download_url: String,
    pub expires_at: i64,
    pub parts: Vec<DirectParallelPart>,
    pub delete_token: String,
}

#[derive(serde::Deserialize, ToSchema)]
pub struct DirectParallelCompleteRequest {
    pub file_id: String,
    pub ticket: String,
    pub part_ids: Vec<String>,

    /// Optional whole-file SHA-256 for dedup registration.
    #[serde(default)]
    pub sha256: Option<String>,
}

#[utoipa::path(
    post,
    path = "/upload/direct/parallel/reserve",
    request_body = DirectParallelReserveRequest,
    responses(
        (status = 200, description = "Parallel direct upload tickets issued; the response carries the caller's delete token for the parent file", body = DirectParallelReserveResponse),
        (status = 400, description = "Invalid request"),
        (status = 413, description = "File or part size exceeds limits, or the per-user storage quota was exceeded (`QUOTA_EXCEEDED`)"),
    ),
    tag = "Uploads",
)]
#[tracing::instrument(skip_all)]
pub async fn direct_parallel_reserve_handler(
    State(state): State<Arc<AppState>>,
    UserId(user_id): UserId,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<DirectParallelReserveRequest>,
) -> Result<Json<DirectParallelReserveResponse>, AppError> {
    let jh = state.juicehost_config_or_refresh().await?;
    let default_ttl = jh.default_ttl_hours;
    let allowed_ttl = jh.allowed_ttl_hours.clone();
    let danger = jh.danger_level;
    let public_juicehost_url = state.config.public_juicehost_url.clone();
    let default_storage_host = state.config.default_storage_host.clone();
    let ttl_hours = clamp_ttl_hours(&allowed_ttl, default_ttl, body.ttl_hours);
    let max_file_size = jh.max_file_size_for_ttl(ttl_hours);

    if body.file_size == 0 || body.file_size > max_file_size {
        return Err(AppError::PayloadTooLarge);
    }
    reject_blocked_filename(&body.filename, danger)?;

    let min_parts = usize::try_from(body.file_size.div_ceil(DIRECT_MAX_PART_BYTES))
        .map_err(|_| AppError::PayloadTooLarge)?
        .max(2);
    if min_parts > DIRECT_MAX_PARTS {
        return Err(AppError::PayloadTooLarge);
    }
    let mut num_parts = match body.num_parts {
        Some(parts) => parts,
        None => usize::try_from(body.file_size.div_ceil(32 * 1024 * 1024))
            .map_err(|_| AppError::PayloadTooLarge)?
            .clamp(2, 32),
    };
    num_parts = num_parts.clamp(2, DIRECT_MAX_PARTS).max(min_parts);
    if num_parts > DIRECT_MAX_PARTS {
        return Err(AppError::PayloadTooLarge);
    }
    let part_sizes = direct_part_sizes(body.file_size, num_parts);

    enforce_mint_limit(&state, &headers, addr)?;

    let now = chrono::Utc::now().timestamp();
    let ttl_secs = ticket_ttl_secs(&state, body.file_size, 900);
    let ttl_seconds = clamp_ttl_seconds(&allowed_ttl, default_ttl, body.ttl_hours);
    let file_id = nanoid::nanoid!(8);
    let delete_token = uuid::Uuid::new_v4().to_string();
    let encrypted_ip = encrypted_client_ip(&state, &headers, addr);

    let selected_host = match body
        .host
        .as_deref()
        .map(str::trim)
        .filter(|host| !host.is_empty())
    {
        Some(host) => Some(
            crate::storage_client::check_storage_host(host, state.config.allow_private_fetch)
                .await
                .map_err(|e| AppError::BadRequest(e.to_string()))?,
        ),
        None => None,
    };
    let region_juicehost = region_host(&state, &headers, addr);
    let candidate_host = selected_host.or(region_juicehost).or(default_storage_host);
    let storage_host = crate::storage_client::resolve_capacity_host(
        &state,
        candidate_host.as_deref(),
        body.file_size,
        Some(ttl_hours),
    )
    .await?;
    let record = FileRecord::new(
        file_id.clone(),
        body.filename.clone(),
        body.mime_type.clone(),
        body.file_size as i64,
        delete_token.clone(),
        now,
        now + ttl_seconds,
        encrypted_ip,
        storage_host.clone(),
    );
    let record =
        insert_owned_pending(&state, &user_id, record, "own_direct_parallel_upload").await?;

    let upload_base = storage_host
        .as_deref()
        .unwrap_or_else(|| public_juicehost_url.trim_end_matches('/'));
    let mut parts = Vec::with_capacity(num_parts);
    let mut live_parts = Vec::with_capacity(num_parts);
    let mut reserved_parts = Vec::with_capacity(num_parts);
    let mut part_offset = 0u64;
    for (i, part_size) in part_sizes.iter().enumerate() {
        let part_id = nanoid::nanoid!(8);
        live_parts.push((part_id.clone(), part_offset, *part_size));
        reserved_parts.push(crate::db::ParallelUploadPart {
            part_index: i,
            part_id: part_id.clone(),
            part_size: *part_size,
        });
        part_offset = part_offset.saturating_add(*part_size);
        let ticket = mint_ticket(
            &state,
            "browser",
            &user_id,
            &part_id,
            &body.filename,
            &body.mime_type,
            *part_size,
            &delete_token,
            now,
            ttl_secs,
            storage_host.as_deref(),
        )?;
        parts.push(DirectParallelPart {
            part_index: i,
            part_id: part_id.clone(),
            part_size: *part_size,
            ticket,
            upload_url: format!("{upload_base}/internal/file/upload/{part_id}"),
        });
    }

    let parent_ticket = mint_ticket(
        &state,
        "browser",
        &user_id,
        &file_id,
        &body.filename,
        &body.mime_type,
        body.file_size,
        &delete_token,
        now,
        ttl_secs,
        storage_host.as_deref(),
    )?;

    // Persist the issued set before returning it: completion trusts only this
    // row set, never the caller's part list.
    let parent_id = file_id.clone();
    state
        .db_call("insert_parallel_upload_parts", move |db| {
            crate::db::insert_parallel_parts(db, &parent_id, &reserved_parts)
        })
        .await?;

    if let Err(error) = crate::storage_client::register_live_upload(
        &state,
        &file_id,
        &body.filename,
        &body.mime_type,
        body.file_size,
        &live_parts,
        storage_host.as_deref(),
        None,
    )
    .await
    {
        tracing::warn!("direct parallel live preview unavailable for {file_id}: {error}");
    }

    let (public_url, raw_url, download_url) = public_urls_for(&state, &record);
    Ok(Json(DirectParallelReserveResponse {
        ticket: parent_ticket,
        file_id,
        url: public_url,
        raw_url,
        download_url,
        expires_at: record.expires_at,
        parts,
        delete_token,
    }))
}

/// Idempotent: a retry finds the target already the right size or a completed
/// file.
#[utoipa::path(
    post,
    path = "/upload/direct/parallel/complete",
    request_body = DirectParallelCompleteRequest,
    responses(
        (status = 200, description = "Parallel direct upload completed", body = UploadResponse),
        (status = 401, description = "Invalid upload ticket"),
        (status = 409, description = "Parts missing or size mismatch"),
    ),
    tag = "Uploads",
)]
#[tracing::instrument(skip_all)]
pub async fn direct_parallel_complete_handler(
    State(state): State<Arc<AppState>>,
    UserId(user_id): UserId,
    headers: HeaderMap,
    Json(body): Json<DirectParallelCompleteRequest>,
) -> Result<Response, AppError> {
    let content_sha256 = super::ticket::requested_content_sha256(&headers, body.sha256.as_deref())?;
    let file = verify_ticket_and_ownership(
        &state,
        &body.ticket,
        &body.file_id,
        &user_id,
        "get_direct_parallel_upload",
        "verify_direct_parallel_upload_owner",
    )
    .await?;

    let file_id = body.file_id;
    if file.status != FileRecord::STATUS_UPLOADING {
        let cleanup_id = file_id.clone();
        let completed = crate::reservation::finish(
            &state,
            crate::reservation::FinishRequest {
                id: file_id,
                delete_token: file.delete_token.clone(),
                filename: file.filename.clone(),
                mime_type: file.mime_type.clone(),
                size_bytes: file.size_bytes,
                uploader_ip: None,
            },
            crate::reservation::FinishPolicy::Idempotent,
        )
        .await?;
        cleanup_parallel_parts(&state, cleanup_id).await;
        if let Some(sha256) = content_sha256.as_deref() {
            crate::db::record_owned_content_index_best_effort(
                &state,
                &user_id,
                sha256,
                &completed.id,
            )
            .await;
        }
        return Ok(upload_json_response(&state, &completed, true, &headers));
    }

    if body.part_ids.len() < 2
        || body.part_ids.len() > DIRECT_MAX_PARTS
        || body
            .part_ids
            .iter()
            .any(|id| !crate::utils::is_valid_id(id))
    {
        return Err(AppError::BadRequest("invalid part list".into()));
    }
    let mut seen = std::collections::HashSet::new();
    if body.part_ids.iter().any(|id| !seen.insert(id)) {
        return Err(AppError::BadRequest("duplicate part id".into()));
    }

    // The reservation is the only authority for which parts belong to this
    // upload. The submitted list is matched against it (order-insensitive) but
    // is never used as the concat input.
    let reserved = {
        let lookup = file_id.clone();
        state
            .db_call("get_parallel_upload_parts", move |db| {
                crate::db::get_parallel_parts(db, &lookup)
            })
            .await?
    };
    if reserved.len() < 2 {
        return Err(AppError::BadRequest("upload has no reserved parts".into()));
    }
    let mut submitted = body.part_ids.clone();
    submitted.sort_unstable();
    let mut reserved_ids: Vec<String> = reserved.iter().map(|part| part.part_id.clone()).collect();
    reserved_ids.sort_unstable();
    if submitted != reserved_ids {
        return Err(AppError::BadRequest(
            "part list does not match the reservation".into(),
        ));
    }

    let expected_size = file.size_bytes as u64;
    let reserved_size: u64 = reserved.iter().map(|part| part.part_size).sum();
    if reserved_size != expected_size {
        return Err(AppError::BadRequest(
            "reserved parts do not match the file size".into(),
        ));
    }
    let mut merged = stat_target_size(&state, &file).await? == Some(expected_size);

    if !merged {
        let mut checked: Vec<String> = Vec::with_capacity(reserved.len());
        for part in &reserved {
            let part_id = &part.part_id;
            let want = part.part_size;
            match crate::storage_client::stat_file_on_juicehost(
                &state,
                part_id,
                file.storage_host.as_deref(),
                Some(&file.delete_token),
            )
            .await
            .map_err(AppError::JuicehostUnreachable)?
            {
                Some(stored) if stored == want => checked.push(part_id.clone()),
                Some(stored) => {
                    return Err(AppError::Conflict(format!(
                        "part {part_id} size mismatch: expected {want} bytes, got {stored}"
                    )));
                }
                None => {
                    // Another request may have merged; if the size is correct now, treat it as
                    // complete.
                    if stat_target_size(&state, &file).await? == Some(expected_size) {
                        merged = true;
                        break;
                    }
                    return Err(AppError::Conflict(format!(
                        "part {part_id} has not been uploaded yet"
                    )));
                }
            }
        }

        if !merged {
            crate::storage_client::concat_files(
                &state,
                &file_id,
                &file.filename,
                &checked,
                file.storage_host.as_deref(),
                Some(&file.delete_token),
            )
            .await
            .map_err(|e| AppError::Internal(format!("concat failed: {e}")))?;
        }
    }

    let cleanup_id = file_id.clone();
    let completed = crate::reservation::finish(
        &state,
        crate::reservation::FinishRequest {
            id: file_id,
            delete_token: file.delete_token.clone(),
            filename: file.filename.clone(),
            mime_type: file.mime_type.clone(),
            size_bytes: file.size_bytes,
            uploader_ip: None,
        },
        crate::reservation::FinishPolicy::Idempotent,
    )
    .await?;
    cleanup_parallel_parts(&state, cleanup_id).await;

    if let Some(sha256) = content_sha256.as_deref() {
        crate::db::record_owned_content_index_best_effort(&state, &user_id, sha256, &completed.id)
            .await;
    }

    crate::quota::notify_quota_updated(&state, &user_id);
    Ok(upload_json_response(&state, &completed, true, &headers))
}

/// Rows are only needed while the upload is pending; a failure here is not
/// worth failing a completed upload over.
async fn cleanup_parallel_parts(state: &Arc<AppState>, file_id: String) {
    let _ = state
        .db_call("delete_parallel_upload_parts", move |db| {
            crate::db::delete_parallel_parts(db, &file_id)
        })
        .await;
}

async fn stat_target_size(
    state: &Arc<AppState>,
    file: &FileRecord,
) -> Result<Option<u64>, AppError> {
    crate::storage_client::stat_file_on_juicehost(
        state,
        &file.id,
        file.storage_host.as_deref(),
        Some(&file.delete_token),
    )
    .await
    .map_err(AppError::JuicehostUnreachable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn part_sizes_cover_file_exactly() {
        for (total, n) in [(100, 3), (1, 2), (64 * 1024 * 1024, 2), (500, 64)] {
            let sizes = direct_part_sizes(total, n);
            assert_eq!(sizes.len(), n);
            assert_eq!(sizes.iter().sum::<u64>(), total);
        }
    }

    #[test]
    fn part_sizes_last_part_takes_remainder() {
        assert_eq!(direct_part_sizes(100, 3), vec![34, 34, 32]);
    }

    #[test]
    fn part_sizes_single_part() {
        assert_eq!(direct_part_sizes(7, 1), vec![7]);
    }

    #[test]
    fn part_sizes_stay_under_edge_body_limit() {
        let max = 10 * 1024 * 1024 * 1024_u64;
        let parts = (max.div_ceil(DIRECT_MAX_PART_BYTES) as usize).max(2);
        assert!(
            parts <= DIRECT_MAX_PARTS,
            "10 GiB needs {parts} parts, cap is {DIRECT_MAX_PARTS}"
        );
        for size in direct_part_sizes(max, parts) {
            assert!(size <= DIRECT_MAX_PART_BYTES, "part of {size} bytes");
        }
    }
}
