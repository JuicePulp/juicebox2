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

/// One owner may legitimately hold a TUS session per parallel part (up to
/// `MAX_TUS_PARALLEL_PARTS` per upload), so the per-IP cap alone rejects a user
/// running two multi-part uploads. Owners are bounded separately, well below
/// `MAX_TUS_SESSIONS`, while the per-IP cap keeps guarding everyone else on the
/// same address (cookie-less clients get a fresh owner per request).
const MAX_TUS_PER_USER: usize = 512;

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
    request_body(content_type = "application/json", description = "Empty body. File metadata is sent via headers: Upload-Length (optional for batches), Upload-Metadata (base64-encoded pairs). A `batch_lengths` pair creates one TUS session per listed part and answers with JSON."),
    responses(
        (status = 201, description = "TUS upload session created. Single part: Location header. Batch: JSON {\"parts\":[{\"part_index\",\"id\",\"location\",\"length\"}]}", headers(
            ("Location" = String, description = "URL of the created upload resource (single part only)"),
            ("Tus-Resumable" = String, description = "TUS protocol version"),
        )),
        (status = 400, description = "Invalid metadata, parallel tuple, or batch_lengths"),
        (status = 409, description = "Parallel part already exists (Location or X-Juicebox-Part-Completing)"),
        (status = 413, description = "File too large or the per-user storage quota was exceeded (`QUOTA_EXCEEDED`)"),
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

    let metadata = parse_tus_metadata(headers.get("upload-metadata"));
    let batch_lengths = parse_batch_lengths(&metadata)?;
    let upload_length = headers
        .get("upload-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    // A batch carries its sizes in metadata; Upload-Length is optional and, when
    // present, may be the whole file or one part. The largest reading wins for
    // the limit checks below.
    let batch_total = match batch_lengths.as_ref() {
        Some(lengths) => Some(
            lengths
                .iter()
                .try_fold(0_u64, |sum, length| sum.checked_add(*length))
                .ok_or_else(|| AppError::BadRequest("batch_lengths overflow".into()))?,
        ),
        None => None,
    };
    let total_length = match (upload_length, batch_total) {
        (Some(length), _) => length,
        (None, Some(total)) => total,
        (None, None) => return Err(AppError::TusMissingLength),
    };
    // Each created part is a full TUS session for the caps below.
    let new_parts = batch_lengths.as_ref().map_or(1, Vec::len);

    let jh = state.juicehost_config_or_refresh().await?;
    let default_ttl = jh.default_ttl_hours;
    let allowed_ttl = jh.allowed_ttl_hours.clone();

    // TODO: these limit checks and the final `state.tus.insert` are not atomic;
    // concurrent creates can both pass and exceed MAX_TUS_SESSIONS / the
    // per-owner / per-IP caps. Making it exact needs a counter owned by
    // AppState (sessions are removed from several other modules), so it is left
    // as a best-effort cap.
    if state.tus.len().saturating_add(new_parts) > crate::constants::MAX_TUS_SESSIONS {
        return Err(AppError::RateLimited);
    }

    // One pass for both caps: the owner's own sessions are bounded by the
    // per-user cap, everybody else's by the per-IP cap.
    let mut owner_sessions = 0usize;
    let mut ip_other_sessions = 0usize;
    for entry in state.tus.iter() {
        if entry.user_id == user_id {
            owner_sessions += 1;
        } else if entry.hashed_ip == hashed_ip {
            ip_other_sessions += 1;
        }
    }
    let per_user_cap = MAX_TUS_PER_USER.min(crate::constants::MAX_TUS_SESSIONS);
    if owner_sessions.saturating_add(new_parts) > per_user_cap {
        tracing::warn!(
            "tus: user={} hit per-user session limit ({per_user_cap})",
            crate::utils::truncate_hash(&user_id)
        );
        return Err(AppError::RateLimited);
    }
    if ip_other_sessions.saturating_add(new_parts) > crate::constants::MAX_TUS_PER_IP {
        let ip_preview = crate::utils::truncate_hash(&hashed_ip);
        let per_ip_cap = crate::constants::MAX_TUS_PER_IP;
        tracing::warn!("tus: ip={ip_preview} hit per-IP session limit ({per_ip_cap})");
        return Err(AppError::RateLimited);
    }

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
    let requested_size = match batch_total {
        Some(batch_total) => upload_length
            .unwrap_or(0)
            .max(declared_file_size)
            .max(batch_total),
        None => total_length,
    };
    if requested_size > max_size || declared_file_size > max_size {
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
    let storage_upload_mode =
        find_meta(&metadata, "upload_mode").map_or(UploadMode::Standard, UploadMode::from);

    let session_id = find_meta(&metadata, "session_id").map(ToString::to_string);
    let part_index = parse_parallel_number(find_meta(&metadata, "part_index"))?;
    let total_parts = parse_parallel_number(find_meta(&metadata, "total_parts"))?;
    let batch_parallel = match &batch_lengths {
        Some(lengths) => Some(validate_batch_metadata(
            session_id.as_deref(),
            part_index,
            total_parts,
            lengths.len(),
        )?),
        None => None,
    };
    // A batch has no single part_index, so the single-part validator only runs
    // when batch_lengths is absent.
    let parallel = if batch_lengths.is_some() {
        None
    } else {
        validate_parallel_metadata(session_id.as_deref(), part_index, total_parts)?
    };
    let is_parallel = parallel.is_some() || batch_parallel.is_some();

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
    if password.is_some() && is_parallel {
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
    let mut reservation_bytes = 0_u64;
    if let Some(ref reserve_id) = reserve_id {
        let token = reservation_token
            .as_deref()
            .ok_or_else(|| AppError::Forbidden("reservation delete token required".into()))?;
        let reservation = crate::reservation::verify_by_id(&state, reserve_id, token).await?;
        reservation_bytes = u64::try_from(reservation.size_bytes).unwrap_or(0);
        if reservation.is_protected() {
            if password.is_some() || is_parallel {
                return Err(crate::routes::upload::protected::relay_required());
            }
            reservation_hash = reservation.password_hash.clone();
        }
        // The reservation's host wins over client metadata.
        storage_host = reservation.storage_host;
    }

    // A batch registers every part against the reservation's live preview, which
    // needs a known byte layout. Refuse the whole batch rather than applying the
    // reservation to only some parts.
    let batch_reservation_size = if batch_lengths.is_some() && has_reservation {
        let size = if declared_file_size > 0 {
            declared_file_size
        } else {
            reservation_bytes
        };
        if size == 0 {
            return Err(AppError::BadRequest(
                "batch upload with reserve_id requires a declared file size".into(),
            ));
        }
        if batch_total.unwrap_or(0) > size
            || (reservation_bytes > 0 && batch_total.unwrap_or(0) > reservation_bytes)
        {
            return Err(AppError::BadRequest(
                "batch part lengths exceed the reservation size".into(),
            ));
        }
        size
    } else {
        0
    };

    let desired_size = requested_size;
    if !has_reservation {
        crate::quota::check_quota_for_size(&state, &user_id, desired_size, None).await?;
    } else if desired_size > reservation_bytes {
        crate::quota::check_quota_for_size(
            &state,
            &user_id,
            desired_size - reservation_bytes,
            reserve_id.as_deref(),
        )
        .await?;
    }

    if !has_reservation {
        storage_host = crate::storage_client::resolve_capacity_host(
            &state,
            storage_host.as_deref(),
            requested_size.max(declared_file_size),
            Some(ttl_hours),
        )
        .await?;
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

    if let (Some(lengths), Some((batch_session_id, batch_total_parts))) =
        (batch_lengths.as_ref(), batch_parallel)
    {
        return create_batch_parts(
            BatchCreate {
                state: &state,
                user_id: &user_id,
                hashed_ip: &hashed_ip,
                encrypted_ip: &encrypted_ip,
                filename: &filename,
                mime_type: &mime_type,
                ttl_hours,
                storage_host: &storage_host,
                upload_mode: storage_upload_mode,
                max_size,
                reserve_id: &reserve_id,
                reservation_token: &reservation_token,
                capability: &file_capability,
                session_id: batch_session_id,
                total_parts: batch_total_parts,
                reservation_size: batch_reservation_size,
            },
            lengths,
        )
        .await;
    }

    if let Some((sid, pi, tp)) = parallel {
        let session = ensure_part_session(
            &state,
            &PartSessionSpec {
                session_id: sid,
                total_parts: tp,
                filename: &filename,
                mime_type: &mime_type,
                storage_host: &storage_host,
                ttl_hours,
                reserve_id: &reserve_id,
                reservation_token: &reservation_token,
                capability: &file_capability,
                user_id: &user_id,
                upload_mode: storage_upload_mode,
            },
        )?;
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
                return response
                    .body(axum::body::Body::empty())
                    .map_err(|_| AppError::Internal("response build failed".into()));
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
        user_id: user_id.clone(),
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
    if !has_reservation {
        crate::quota::notify_quota_updated(&state, &user_id);
    }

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
    Response::builder()
        .status(StatusCode::CREATED)
        .header("Location", &location)
        .header("Tus-Resumable", "1.0.0")
        .body(axum::body::Body::empty())
        .map_err(|_| AppError::Internal("response build failed".into()))
}

/// Comma-separated raw part lengths. `None` when the metadata carries no
/// `batch_lengths`; malformed, empty, or oversized lists are client errors.
fn parse_batch_lengths(metadata: &[(String, String)]) -> Result<Option<Vec<u64>>, AppError> {
    let Some(raw) = find_meta(metadata, "batch_lengths") else {
        return Ok(None);
    };
    let mut lengths = Vec::new();
    for value in raw.split(',') {
        let value = value.trim();
        let length = value
            .parse::<u64>()
            .map_err(|_| AppError::BadRequest("invalid batch_lengths".into()))?;
        lengths.push(length);
        if lengths.len() > crate::constants::MAX_TUS_PARALLEL_PARTS {
            return Err(AppError::BadRequest(format!(
                "batch_lengths is limited to {} parts",
                crate::constants::MAX_TUS_PARALLEL_PARTS
            )));
        }
    }
    if lengths.is_empty() {
        return Err(AppError::BadRequest("batch_lengths is empty".into()));
    }
    Ok(Some(lengths))
}

/// A batch is inherently a parallel upload: it needs the session that groups
/// the parts and the total the client reserved, and it defines its own part
/// indices starting at zero.
fn validate_batch_metadata(
    session_id: Option<&str>,
    part_index: Option<usize>,
    total_parts: Option<usize>,
    batch_len: usize,
) -> Result<(&str, usize), AppError> {
    if part_index.is_some() {
        return Err(AppError::BadRequest(
            "batch_lengths cannot be combined with part_index".into(),
        ));
    }
    let session_id = session_id
        .filter(|sid| !sid.is_empty() && sid.len() <= 128)
        .ok_or_else(|| AppError::BadRequest("batch upload requires session_id".into()))?;
    let total_parts = total_parts
        .filter(|total| {
            *total > 0 && *total <= crate::constants::MAX_TUS_PARALLEL_PARTS && *total >= batch_len
        })
        .ok_or_else(|| AppError::BadRequest("invalid batch total_parts".into()))?;
    Ok((session_id, total_parts))
}

struct PartSessionSpec<'a> {
    session_id: &'a str,
    total_parts: usize,
    filename: &'a str,
    mime_type: &'a str,
    storage_host: &'a Option<String>,
    ttl_hours: f64,
    reserve_id: &'a Option<String>,
    reservation_token: &'a Option<String>,
    capability: &'a str,
    user_id: &'a str,
    upload_mode: UploadMode,
}

/// Gets or creates the shared session for a set of parallel parts, enforcing
/// that every part agrees on the metadata and belongs to the same user.
fn ensure_part_session(
    state: &Arc<AppState>,
    spec: &PartSessionSpec<'_>,
) -> Result<Arc<crate::tus::PartSession>, AppError> {
    let session = state
        .part_sessions
        .entry(spec.session_id.to_string())
        .or_insert_with(|| {
            Arc::new(crate::tus::PartSession {
                session_id: spec.session_id.to_string(),
                total_parts: spec.total_parts,
                filename: spec.filename.to_string(),
                mime_type: spec.mime_type.to_string(),
                storage_host: spec.storage_host.clone(),
                ttl_hours: spec.ttl_hours,
                reserve_id: spec.reserve_id.clone(),
                reservation_token: spec.reservation_token.clone(),
                capability: spec.capability.to_string(),
                user_id: spec.user_id.to_string(),
                upload_mode: spec.upload_mode,
                declared_size: std::sync::atomic::AtomicU64::new(0),
                finalized_parts: dashmap::DashMap::new(),
                finalizing: std::sync::atomic::AtomicBool::new(false),
                part_ids: dashmap::DashMap::new(),
                part_lengths: dashmap::DashMap::new(),
                completion_reserve_id: std::sync::Mutex::new(None),
            })
        });
    if session.total_parts != spec.total_parts
        || session.filename != spec.filename
        || session.mime_type != spec.mime_type
        || session.storage_host != *spec.storage_host
        || session.ttl_hours != spec.ttl_hours
        || session.reserve_id != *spec.reserve_id
        || session.reservation_token != *spec.reservation_token
        || session.upload_mode != spec.upload_mode
    {
        return Err(AppError::BadRequest(
            "parallel upload session metadata mismatch".into(),
        ));
    }
    // `session_id` is caller-supplied; never let a different user attach parts
    // to (and ultimately own) someone else's parallel upload.
    if session.user_id.as_str() != spec.user_id {
        return Err(AppError::Forbidden(
            "parallel upload session belongs to another user".into(),
        ));
    }
    Ok(Arc::clone(&session))
}

struct BatchCreate<'a> {
    state: &'a Arc<AppState>,
    user_id: &'a str,
    hashed_ip: &'a str,
    encrypted_ip: &'a str,
    filename: &'a str,
    mime_type: &'a str,
    ttl_hours: f64,
    storage_host: &'a Option<String>,
    upload_mode: UploadMode,
    max_size: u64,
    reserve_id: &'a Option<String>,
    reservation_token: &'a Option<String>,
    capability: &'a str,
    session_id: &'a str,
    total_parts: usize,
    reservation_size: u64,
}

/// Same 409 contract as the single-part path: a live sibling gets a resume
/// location, a completing one gets the marker header.
fn conflict_response(existing_id: &str, live: Option<(u64, u64)>) -> Result<Response, AppError> {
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
    response
        .body(axum::body::Body::empty())
        .map_err(|_| AppError::Internal("response build failed".into()))
}

/// Creates every part of a batch as its own TUS session. All-or-nothing: any
/// rejected part leaves no new session behind.
async fn create_batch_parts(batch: BatchCreate<'_>, lengths: &[u64]) -> Result<Response, AppError> {
    let state = batch.state;
    let session = ensure_part_session(
        state,
        &PartSessionSpec {
            session_id: batch.session_id,
            total_parts: batch.total_parts,
            filename: batch.filename,
            mime_type: batch.mime_type,
            storage_host: batch.storage_host,
            ttl_hours: batch.ttl_hours,
            reserve_id: batch.reserve_id,
            reservation_token: batch.reservation_token,
            capability: batch.capability,
            user_id: batch.user_id,
            upload_mode: batch.upload_mode,
        },
    )?;
    let capability = session.capability.clone();

    // First pass only inspects: stale parts are restarted, live duplicates stop
    // the whole batch before any id is claimed.
    let mut ids = Vec::with_capacity(lengths.len());
    for index in 0..lengths.len() {
        let stale_part = session.part_ids.get(&index).is_some_and(|existing_id| {
            !state.tus.contains_key(existing_id.value())
                && !session.finalized_parts.contains_key(&index)
        });
        if stale_part {
            let old_length = session.part_ids.remove(&index).and_then(|(_, old_id)| {
                tracing::warn!(
                    "batch part {}/{} lost its TUS resource {old_id}; restarting the part",
                    index + 1,
                    batch.total_parts
                );
                session
                    .part_lengths
                    .remove(&index)
                    .map(|(_, length)| length)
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
        if let Some(existing_id) = session.part_ids.get(&index).map(|entry| entry.clone()) {
            let live = state
                .tus
                .get(&existing_id)
                .map(|upload| (upload.offset, upload.total_length));
            return conflict_response(&existing_id, live);
        }
        ids.push(nanoid::nanoid!(8));
    }

    let batch_size = lengths
        .iter()
        .try_fold(0_u64, |sum, length| sum.checked_add(*length))
        .ok_or_else(|| AppError::BadRequest("batch_lengths overflow".into()))?;
    if batch_size > batch.max_size {
        return Err(AppError::PayloadTooLarge);
    }

    // A reserved batch registers every part in the reservation's live view, so
    // each part must have a well-defined slice of the reserved size.
    let mut live_parts = Vec::with_capacity(lengths.len());
    if batch.reserve_id.is_some() {
        let total_parts = u64::try_from(batch.total_parts).unwrap_or(u64::MAX).max(1);
        let step = batch.reservation_size.div_ceil(total_parts);
        for (index, (id, length)) in ids.iter().zip(lengths).enumerate() {
            let offset = u64::try_from(index)
                .unwrap_or(u64::MAX)
                .saturating_mul(step)
                .min(batch.reservation_size);
            let available = batch.reservation_size.saturating_sub(offset);
            if *length > available {
                return Err(AppError::BadRequest(
                    "batch part lengths exceed the reservation size".into(),
                ));
            }
            live_parts.push((id.clone(), offset, *length));
        }
    }

    // Account the whole batch once, so a rejected part cannot leave a partial
    // declared size behind.
    #[expect(
        deprecated,
        reason = "AtomicU64::try_update needs Rust 1.95; workspace MSRV is 1.88"
    )]
    let size_update = session.declared_size.fetch_update(
        std::sync::atomic::Ordering::SeqCst,
        std::sync::atomic::Ordering::SeqCst,
        |size| {
            size.checked_add(batch_size)
                .filter(|sum| *sum <= batch.max_size)
        },
    );
    if size_update.is_err() {
        return Err(AppError::PayloadTooLarge);
    }

    let mut claimed = Vec::with_capacity(ids.len());
    for (index, id) in ids.iter().enumerate() {
        match session.part_ids.entry(index) {
            Entry::Vacant(entry) => {
                entry.insert(id.clone());
                session.part_lengths.insert(index, lengths[index]);
                claimed.push(index);
            }
            Entry::Occupied(entry) => {
                let existing_id = entry.get().clone();
                drop(entry);
                for claimed_index in claimed.drain(..) {
                    session.part_ids.remove(&claimed_index);
                    session.part_lengths.remove(&claimed_index);
                }
                #[expect(
                    deprecated,
                    reason = "AtomicU64::try_update needs Rust 1.95; workspace MSRV is 1.88"
                )]
                let _ = session.declared_size.fetch_update(
                    std::sync::atomic::Ordering::SeqCst,
                    std::sync::atomic::Ordering::SeqCst,
                    |size| Some(size.saturating_sub(batch_size)),
                );
                let live = state
                    .tus
                    .get(&existing_id)
                    .map(|upload| (upload.offset, upload.total_length));
                return conflict_response(&existing_id, live);
            }
        }
    }

    let now = chrono::Utc::now().timestamp();
    let mut parts = Vec::with_capacity(ids.len());
    for (index, (id, length)) in ids.iter().zip(lengths).enumerate() {
        let (tx, rx) =
            mpsc::channel::<Result<Bytes, String>>(crate::constants::STREAM_CHANNEL_CAPACITY);
        let upload = TusUpload {
            id: id.clone(),
            offset: 0,
            total_length: *length,
            filename: batch.filename.to_string(),
            mime_type: batch.mime_type.to_string(),
            ttl_hours: batch.ttl_hours,
            created_at: now,
            last_activity: now,
            delete_token: capability.clone(),
            hashed_ip: batch.hashed_ip.to_string(),
            encrypted_ip: batch.encrypted_ip.to_string(),
            storage_host: batch.storage_host.clone(),
            session_id: Some(batch.session_id.to_string()),
            part_index: Some(index),
            reserve_id: batch.reserve_id.clone(),
            reservation_token: batch.reservation_token.clone(),
            capability: capability.clone(),
            patch_lock: Arc::new(tokio::sync::Mutex::new(())),
            user_id: batch.user_id.to_string(),
            upload_mode: batch.upload_mode,
            push_rx: Some(rx),
            password_hash: None,
            dek: None,
            dek_wrapped: None,
            dek_salt: None,
            dek_escrow: None,
        };
        state.tus.insert(id.clone(), upload);
        state.tus_senders.insert(id.clone(), tx);
        parts.push(serde_json::json!({
            "part_index": index,
            "id": id,
            "location": format!("/api/tus/{id}"),
            "length": length,
        }));
    }

    if let Some(target) = batch.reserve_id.as_deref()
        && let Err(error) = crate::storage_client::register_live_upload(
            state,
            target,
            batch.filename,
            batch.mime_type,
            batch.reservation_size,
            &live_parts,
            batch.storage_host.as_deref(),
            Some(capability.as_str()),
        )
        .await
    {
        // Live preview is best effort; the upload must not fail because of it.
        tracing::warn!("tus live preview unavailable for {target}: {error}");
    }

    if batch.reserve_id.is_none() {
        crate::quota::notify_quota_updated(state, batch.user_id);
    }

    let body = serde_json::json!({ "parts": parts });
    Response::builder()
        .status(StatusCode::CREATED)
        .header("Tus-Resumable", "1.0.0")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .map_err(|_| AppError::Internal("response build failed".into()))
}

#[cfg(test)]
mod tests {
    use super::{metadata_filename, parse_batch_lengths, validate_batch_metadata};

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

    #[test]
    fn batch_lengths_parse_in_order() {
        let metadata = vec![meta("batch_lengths", "10, 20,30")];
        assert_eq!(
            parse_batch_lengths(&metadata).unwrap(),
            Some(vec![10, 20, 30])
        );
        assert_eq!(parse_batch_lengths(&[]).unwrap(), None);
    }

    #[test]
    fn batch_lengths_reject_empty_and_malformed_lists() {
        for raw in ["", ",", "10,,20", "10,x", "-1"] {
            let metadata = vec![meta("batch_lengths", raw)];
            assert!(parse_batch_lengths(&metadata).is_err(), "{raw:?}");
        }
    }

    #[test]
    fn batch_lengths_are_capped_at_the_parallel_part_limit() {
        let at_limit = vec![meta(
            "batch_lengths",
            &vec!["1"; crate::constants::MAX_TUS_PARALLEL_PARTS].join(","),
        )];
        assert!(
            parse_batch_lengths(&at_limit)
                .unwrap()
                .is_some_and(|lengths| lengths.len() == crate::constants::MAX_TUS_PARALLEL_PARTS)
        );

        let over_limit = vec![meta(
            "batch_lengths",
            &vec!["1"; crate::constants::MAX_TUS_PARALLEL_PARTS + 1].join(","),
        )];
        assert!(parse_batch_lengths(&over_limit).is_err());
    }

    #[test]
    fn batch_metadata_needs_session_total_and_no_part_index() {
        assert_eq!(
            validate_batch_metadata(Some("session"), None, Some(3), 2).unwrap(),
            ("session", 3)
        );
        assert!(validate_batch_metadata(None, None, Some(3), 2).is_err());
        assert!(validate_batch_metadata(Some(""), None, Some(3), 2).is_err());
        assert!(validate_batch_metadata(Some("session"), None, None, 2).is_err());
        // The batch cannot have more parts than the total it declares.
        assert!(validate_batch_metadata(Some("session"), None, Some(1), 2).is_err());
        assert!(
            validate_batch_metadata(
                Some("session"),
                None,
                Some(crate::constants::MAX_TUS_PARALLEL_PARTS + 1),
                1,
            )
            .is_err()
        );
        // A batch defines its own indices.
        assert!(validate_batch_metadata(Some("session"), Some(0), Some(3), 2).is_err());
    }
}
