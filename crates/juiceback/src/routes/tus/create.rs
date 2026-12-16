use std::{net::SocketAddr, sync::Arc};

use axum::{
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use dashmap::mapref::entry::Entry;
use tokio::sync::mpsc;

use super::metadata::{
    find_meta, parse_parallel_number, parse_tus_metadata, validate_parallel_metadata,
};
use crate::{error::AppError, state::AppState, tus::TusUpload, upload_mode::UploadMode};

/// Filenames arrive as base64 TUS metadata and must be sanitized before they
/// reach storage records or share links.
fn metadata_filename(metadata: &[(String, String)]) -> String {
    crate::routes::upload::common::sanitize_filename(
        find_meta(metadata, "filename").unwrap_or("upload"),
    )
}

/// Re-creating an existing parallel part returns `409` with the live sibling or
/// `X-Juicebox-Part-Completing`.
#[utoipa::path(
    post,
    path = "/api/tus",
    request_body(content_type = "application/json", description = "Empty body. File metadata is sent via headers: Upload-Length, Upload-Metadata (base64-encoded pairs)"),
    responses(
        (status = 201, description = "TUS upload session created", headers(
            ("Location" = String, description = "URL of the created upload resource"),
            ("Tus-Resumable" = String, description = "TUS protocol version"),
        )),
        (status = 413, description = "File too large"),
        (status = 429, description = "Rate limit exceeded or too many TUS sessions"),
    ),
    tag = "Uploads",
)]
#[tracing::instrument(skip_all)]
pub async fn create_upload_handler(
    State(state): State<Arc<AppState>>,
    crate::routes::UserId(user_id): crate::routes::UserId,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let raw_ip = crate::utils::client_ip(&headers, addr.ip(), &state).to_string();
    let hashed_ip = crate::utils::hash_ip_for_ban(&raw_ip, &state.config.ip_pepper);
    let encrypted_ip =
        crate::utils::encrypt_ip(&raw_ip, &state.config.ip_encryption_key).unwrap_or_default();

    let total_length = headers
        .get("upload-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or_else(|| AppError::TusMissingLength)?;

    let jh = state.juicehost_config_or_refresh().await?;
    let default_ttl = jh.default_ttl_hours;
    let allowed_ttl = jh.allowed_ttl_hours.clone();

    // TODO: these limit checks and the final `state.tus.insert` are not atomic;
    // concurrent creates can both pass and exceed MAX_TUS_SESSIONS / the per-IP
    // cap. Making it exact needs a counter owned by AppState (sessions are
    // removed from several other modules), so it is left as a best-effort cap.
    if state.tus.len() >= crate::constants::MAX_TUS_SESSIONS {
        return Err(AppError::RateLimited);
    }

    let ip_sessions = state
        .tus
        .iter()
        .filter(|entry| entry.hashed_ip == hashed_ip)
        .count();
    if ip_sessions >= crate::constants::MAX_TUS_PER_IP {
        let ip_preview = crate::utils::truncate_hash(&hashed_ip);
        let per_ip_cap = crate::constants::MAX_TUS_PER_IP;
        tracing::warn!("tus: ip={ip_preview} hit per-IP session limit ({per_ip_cap})");
        return Err(AppError::RateLimited);
    }

    let metadata = parse_tus_metadata(headers.get("upload-metadata"));
    let filename = metadata_filename(&metadata);
    let mime_type = find_meta(&metadata, "mimetype")
        .unwrap_or("application/octet-stream")
        .to_string();
    let ttl_hours = find_meta(&metadata, "ttl")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(default_ttl);
    let ttl_hours = crate::constants::clamp_to_nearest(ttl_hours, &allowed_ttl);
    let declared_file_size = find_meta(&metadata, "file_size")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let max_size = jh.max_file_size_for_ttl(ttl_hours);
    if total_length > max_size || declared_file_size > max_size {
        return Err(AppError::PayloadTooLarge);
    }
    let mut storage_host = match find_meta(&metadata, "host")
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
    {
        Some(h) => Some(
            crate::storage_client::check_storage_host(&h, state.config.allow_private_fetch)
                .await
                .map_err(|e| AppError::BadRequest(e.to_string()))?,
        ),
        None => None,
    };
    let storage_upload_mode = find_meta(&metadata, "upload_mode")
        .map(UploadMode::from)
        .unwrap_or(UploadMode::Standard);

    let session_id = find_meta(&metadata, "session_id").map(ToString::to_string);
    let part_index = parse_parallel_number(find_meta(&metadata, "part_index"))?;
    let total_parts = parse_parallel_number(find_meta(&metadata, "total_parts"))?;
    let parallel = validate_parallel_metadata(session_id.as_deref(), part_index, total_parts)?;

    let password = find_meta(&metadata, "password")
        .filter(|v| !v.is_empty())
        .map(|v| {
            state
                .config
                .check_upload_password(v)
                .map(|()| v.to_string())
                .map_err(|e| AppError::BadRequest(e.to_string()))
        })
        .transpose()?;
    if password.is_some() && parallel.is_some() {
        // Protected uploads cannot use the direct parallel path.
        return Err(crate::routes::upload::protected::relay_required());
    }

    let reserve_id = find_meta(&metadata, "reserve_id")
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);
    let reservation_token = find_meta(&metadata, "delete_token")
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);
    let mut reservation_hash: Option<String> = None;
    let has_reservation = reserve_id.is_some();
    let reservation_size = declared_file_size;
    if let Some(ref reserve_id) = reserve_id {
        let token = reservation_token
            .as_deref()
            .ok_or_else(|| AppError::Forbidden("reservation delete token required".into()))?;
        let reservation = crate::reservation::verify_by_id(&state, reserve_id, token).await?;
        if reservation.is_protected() {
            if password.is_some() || parallel.is_some() {
                return Err(crate::routes::upload::protected::relay_required());
            }
            reservation_hash = reservation.password_hash.clone();
        }
        // The reservation's host wins over client metadata.
        storage_host = reservation.storage_host;
    }

    if !has_reservation {
        storage_host = Some(
            crate::storage_client::resolve_capacity_host(
                &state,
                storage_host.as_deref(),
                total_length.max(declared_file_size),
                Some(ttl_hours),
            )
            .await?,
        );
    }
    if storage_host.is_none() {
        storage_host = crate::routes::upload::region_host(&state, &headers, addr)
            .or_else(|| state.config.default_storage_host.clone());
    }

    let id = nanoid::nanoid!(8);
    let mut file_capability = reservation_token
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    let protection_setup = match reservation_hash {
        Some(_) => None,
        None => match password {
            Some(password) => {
                Some(crate::routes::upload::protected::prepare_protection(&state, &password).await?)
            }
            None => None,
        },
    };

    if let Some((sid, pi, tp)) = parallel {
        let session = state
            .part_sessions
            .entry(sid.to_string())
            .or_insert_with(|| {
                Arc::new(crate::tus::PartSession {
                    session_id: sid.to_string(),
                    total_parts: tp,
                    filename: filename.clone(),
                    mime_type: mime_type.clone(),
                    storage_host: storage_host.clone(),
                    ttl_hours,
                    reserve_id: reserve_id.clone(),
                    reservation_token: reservation_token.clone(),
                    capability: file_capability.clone(),
                    user_id: user_id.clone(),
                    upload_mode: storage_upload_mode,
                    declared_size: std::sync::atomic::AtomicU64::new(0),
                    finalized_parts: dashmap::DashMap::new(),
                    finalizing: std::sync::atomic::AtomicBool::new(false),
                    part_ids: dashmap::DashMap::new(),
                    part_lengths: dashmap::DashMap::new(),
                    completion_reserve_id: std::sync::Mutex::new(None),
                })
            });
        if session.total_parts != tp
            || session.filename != filename
            || session.mime_type != mime_type
            || session.storage_host != storage_host
            || session.ttl_hours != ttl_hours
            || session.reserve_id != reserve_id
            || session.reservation_token != reservation_token
            || session.upload_mode != storage_upload_mode
        {
            return Err(AppError::BadRequest(
                "parallel upload session metadata mismatch".into(),
            ));
        }
        // `session_id` is caller-supplied; never let a different user attach
        // parts to (and ultimately own) someone else's parallel upload.
        if session.user_id.as_str() != user_id.as_str() {
            return Err(AppError::Forbidden(
                "parallel upload session belongs to another user".into(),
            ));
        }
        file_capability = session.capability.clone();
        // A part whose TUS resource expired or was deleted can restart in place.
        let stale_part = session.part_ids.get(&pi).is_some_and(|existing_id| {
            !state.tus.contains_key(existing_id.value())
                && !session.finalized_parts.contains_key(&pi)
        });
        if stale_part {
            let old_length = session.part_ids.remove(&pi).and_then(|(_, old_id)| {
                tracing::warn!(
                    "parallel part {}/{} lost its TUS resource {old_id}; restarting the part",
                    pi + 1,
                    tp
                );
                session.part_lengths.remove(&pi).map(|(_, length)| length)
            });
            if let Some(old_length) = old_length {
                #[expect(
                    deprecated,
                    reason = "AtomicU64::try_update needs Rust 1.95; workspace MSRV is 1.88"
                )]
                let _ = session.declared_size.fetch_update(
                    std::sync::atomic::Ordering::SeqCst,
                    std::sync::atomic::Ordering::SeqCst,
                    |size| Some(size.saturating_sub(old_length)),
                );
            }
        }
        match session.part_ids.entry(pi) {
            Entry::Occupied(entry) => {
                let existing_id = entry.get().clone();
                let live = state
                    .tus
                    .get(&existing_id)
                    .map(|upload| (upload.offset, upload.total_length));
                let mut response = Response::builder()
                    .status(StatusCode::CONFLICT)
                    .header("Tus-Resumable", "1.0.0");
                if let Some((offset, total_length)) = live
                    && offset < total_length
                {
                    response = response
                        .header("Location", format!("/api/tus/{existing_id}"))
                        .header("Upload-Offset", offset.to_string())
                        .header("Upload-Length", total_length.to_string());
                } else {
                    response = response.header("X-Juicebox-Part-Completing", "1");
                }
                return Ok(response
                    .body(axum::body::Body::empty())
                    .map_err(|_| AppError::Internal("response build failed".into()))?);
            }
            Entry::Vacant(entry) => {
                entry.insert(id.clone());
            }
        }
        #[expect(
            deprecated,
            reason = "AtomicU64::try_update needs Rust 1.95; workspace MSRV is 1.88"
        )]
        let size_update = session.declared_size.fetch_update(
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
            |size| {
                size.checked_add(total_length)
                    .filter(|sum| *sum <= max_size)
            },
        );
        if size_update.is_err() {
            session.part_ids.remove(&pi);
            return Err(AppError::PayloadTooLarge);
        }
        session.part_lengths.insert(pi, total_length);
        let part_no = pi + 1;
        tracing::debug!("parallel part registered: session={sid} part={part_no}/{tp} id={id}");
    }

    let (tx, rx) =
        mpsc::channel::<Result<Bytes, String>>(crate::constants::STREAM_CHANNEL_CAPACITY);

    let password_hash = match reservation_hash {
        Some(hash) => Some(hash),
        None => protection_setup
            .as_ref()
            .map(|setup| setup.password_hash.clone()),
    };

    let storage_upload_mode = if password_hash.is_some() && state.config.encrypted_force_relay {
        crate::upload_mode::UploadMode::Standard
    } else {
        storage_upload_mode
    };

    let live_target = reserve_id.clone();
    let live_host = storage_host.clone();
    let live_registration = match (&live_target, reservation_size) {
        (Some(target), size) if size > 0 => {
            let total = total_parts.unwrap_or(1).max(1) as u64;
            let index = part_index.unwrap_or(0) as u64;
            let step = size.div_ceil(total);
            let offset = index.saturating_mul(step).min(size);
            let length = total_length.min(size.saturating_sub(offset));
            (length > 0).then(|| (target.clone(), vec![(id.clone(), offset, length)]))
        }
        _ => None,
    };

    let upload = TusUpload {
        id: id.clone(),
        offset: 0,
        total_length,
        filename: filename.clone(),
        mime_type: mime_type.clone(),
        ttl_hours,
        created_at: chrono::Utc::now().timestamp(),
        last_activity: chrono::Utc::now().timestamp(),
        delete_token: file_capability.clone(),
        hashed_ip,
        encrypted_ip,
        storage_host: storage_host.clone(),
        session_id,
        part_index,
        reserve_id,
        reservation_token,
        capability: file_capability.clone(),
        patch_lock: Arc::new(tokio::sync::Mutex::new(())),
        user_id,
        upload_mode: storage_upload_mode,
        push_rx: Some(rx),
        password_hash,
        dek: protection_setup.as_ref().map(|setup| setup.dek.clone()),
        dek_wrapped: protection_setup
            .as_ref()
            .map(|setup| setup.wrapped_b64.clone()),
        dek_salt: protection_setup
            .as_ref()
            .map(|setup| setup.salt_b64.clone()),
        dek_escrow: protection_setup
            .as_ref()
            .map(|setup| setup.escrow_hex.clone()),
    };

    state.tus.insert(id.clone(), upload);
    state.tus_senders.insert(id.clone(), tx);

    if let Some((target, parts)) = live_registration
        && let Err(error) = crate::storage_client::register_live_upload(
            &state,
            &target,
            &filename,
            &mime_type,
            reservation_size,
            &parts,
            live_host.as_deref(),
            Some(file_capability.as_str()),
        )
        .await
    {
        // Live preview is best effort; the upload must not fail because of it.
        tracing::warn!("tus live preview unavailable for {target}: {error}");
    }

    let location = format!("/api/tus/{id}");
    Ok(Response::builder()
        .status(StatusCode::CREATED)
        .header("Location", &location)
        .header("Tus-Resumable", "1.0.0")
        .body(axum::body::Body::empty())
        .map_err(|_| AppError::Internal("response build failed".into()))?)
}

#[cfg(test)]
mod tests {
    use super::metadata_filename;

    fn meta(key: &str, value: &str) -> (String, String) {
        (key.to_string(), value.to_string())
    }

    #[test]
    fn filename_from_metadata_is_sanitized() {
        let metadata = vec![meta("filename", "../evil\\name.txt")];
        assert_eq!(metadata_filename(&metadata), "evilname.txt");
    }

    #[test]
    fn missing_filename_uses_default() {
        assert_eq!(metadata_filename(&[]), "upload");
    }
}
