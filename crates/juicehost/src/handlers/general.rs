use std::{net::SocketAddr, sync::Arc};

use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Json, Redirect, Response},
};
use juiceproto::config::HostConfigResponse;
use serde_json::json;

use super::common::{
    BackendStatus, ByteResponseHeaders, RangeResult, apply_byte_response_headers, parse_range,
};
use crate::{
    error::{JuicehostError, StorageError, not_found_html},
    state::AppState,
    storage,
    storage::{R2Store, valid_component as is_valid_id},
};

#[utoipa::path(
    get,
    path = "/",
    responses(
        (status = 308, description = "Permanent redirect to FRONTEND_URL"),
        (status = 404, description = "No frontend configured"),
    ),
    tag = "General",
)]
pub async fn index_handler(State(state): State<Arc<AppState>>) -> Response {
    match &state.frontend_url {
        Some(url) => Redirect::permanent(url).into_response(),
        None => not_found_html().into_response(),
    }
}

pub async fn favicon() -> Response {
    const ICON: &[u8] = include_bytes!("../templates/favicon.png");
    png_response(ICON)
}

/// Art for link-preview fallbacks, served next to the embeds that reference it.
pub async fn embed_expired() -> Response {
    const ART: &[u8] = include_bytes!("../templates/embed_expired.png");
    png_response(ART)
}

pub async fn embed_too_large() -> Response {
    const ART: &[u8] = include_bytes!("../templates/embed_too_large.png");
    png_response(ART)
}

fn png_response(bytes: &'static [u8]) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/png")
        .header(header::CACHE_CONTROL, "public, max-age=86400")
        .body(Body::from(bytes))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

#[utoipa::path(
    get,
    path = "/api/health",
    responses(
        (status = 200, description = "Health status. Storage metrics live at /api/storage", body = serde_json::Value),
    ),
    tag = "General",
)]
/// Liveness only: probes no storage or backend; capacity lives at
/// `/api/storage`.
pub async fn health() -> Response {
    let body = serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "juicehost": "ok",
    });

    let mut resp = Response::new(Body::from(serde_json::to_string(&body).unwrap_or_default()));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    resp
}

#[utoipa::path(
    get,
    path = "/api/ip",
    responses(
        (status = 200, description = "Client IP address and version", body = serde_json::Value),
    ),
    tag = "General",
)]
/// Uses proxy headers only when the peer is a trusted proxy, so forwarded
/// values cannot be spoofed.
pub async fn ip_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
) -> Json<serde_json::Value> {
    let ip = juiceutils::proxy::client_ip(&headers, peer.ip(), &state.trusted_proxy_cidrs);
    Json(json!({
        "ip": ip.to_string(),
        "version": if ip.is_ipv6() { "ipv6" } else { "ipv4" },
    }))
}

#[utoipa::path(
    get,
    path = "/api/storage",
    responses(
        (status = 200, description = "Storage metrics", body = storage::StorageMetrics),
    ),
    tag = "General",
)]
pub async fn storage_handler(State(state): State<Arc<AppState>>) -> Json<storage::StorageMetrics> {
    Json(state.storage.storage_metrics(state.min_free_space_bytes))
}

#[utoipa::path(
    get,
    path = "/api/config",
    responses(
        (status = 200, description = "Instance configuration", body = serde_json::Value),
    ),
    tag = "General",
)]
pub async fn config_handler(State(state): State<Arc<AppState>>) -> Json<HostConfigResponse> {
    let default_max_file_size_bytes = state
        .max_file_size_by_ttl_hours
        .get(&juiceutils::size_scale::ttl_key(state.default_ttl_hours))
        .copied()
        .unwrap_or(state.max_file_size_bytes);
    Json(HostConfigResponse {
        version: Some(env!("CARGO_PKG_VERSION").to_owned()),
        max_file_size_bytes: Some(default_max_file_size_bytes),
        max_file_size_hard_bytes: Some(state.max_file_size_bytes),
        max_file_size_by_ttl_hours: Some(state.max_file_size_by_ttl_hours.clone()),
        default_ttl_hours: Some(state.default_ttl_hours),
        allowed_ttl_hours: Some(state.allowed_ttl_hours.clone()),
        danger_level: Some(state.danger_level.as_str().to_owned()),
        quick_link: Some(state.quick_link),
        custom_id: Some(state.custom_id),
        backend_url: state.backend_url.clone(),
        frontend_url: state.frontend_url.clone(),
        password_links: Some(true),
        at_rest_via_juiceback: Some(true),
        encrypted: Some(true),
        ..Default::default()
    })
}

#[utoipa::path(
    get,
    path = "/internal/file/{id}/stat",
    params(("id" = String, Path, description = "The file ID")),
    responses(
        (status = 200, description = "File status", body = serde_json::Value),
        (status = 400, description = "Invalid file ID"),
        (status = 401, description = "Missing or invalid credentials"),
    ),
    tag = "Internal",
)]
/// Never 404s for a well-formed id; `exists: false` and `frozen: true` are
/// distinct.
#[tracing::instrument(skip_all)]
pub async fn stat_file(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, JuicehostError> {
    if !is_valid_id(&id) {
        return Err(JuicehostError::BadRequest);
    }

    match state.storage.stat(&id).await {
        Ok(meta) => Ok(Json(serde_json::json!({
            "exists": true,
            "id": id,
            "size_bytes": meta.size,
            "extension": meta.extension,
        }))),

        Err(StorageError::Frozen) => Ok(Json(serde_json::json!({
            "exists": true,
            "frozen": true,
            "id": id,
        }))),
        Err(StorageError::NotFound) => Ok(Json(serde_json::json!({
            "exists": false,
            "id": id,
        }))),
        Err(_) => Err(JuicehostError::Internal),
    }
}

#[utoipa::path(
    get,
    path = "/internal/file/{id}/ciphertext",
    params(("id" = String, Path, description = "File ID")),
    responses(
        (status = 200, description = "Stored ciphertext bytes"),
        (status = 206, description = "Ciphertext byte range"),
        (status = 400, description = "Invalid file ID"),
        (status = 401, description = "Missing or invalid credentials"),
        (status = 404, description = "File not found"),
        (status = 416, description = "Range not satisfiable"),
    ),
    tag = "Internal",
)]
#[tracing::instrument(skip_all)]
/// Returns the stored ciphertext verbatim; decryption happens at the caller.
pub async fn ciphertext_file(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response<Body>, JuicehostError> {
    // The backend decrypts ciphertext for `/file/{id}/content`; it must receive
    // every requested byte even when the public range-response cap is smaller.
    serve_stored_bytes_with_limit(&state, &headers, &id, u64::MAX).await
}

pub(crate) async fn serve_stored_bytes_inline(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    id: &str,
) -> Result<Response<Body>, JuicehostError> {
    let mut response = serve_stored_bytes(state, headers, id).await?;
    // Keep the ciphertext as opaque bytes: a `text/plain` label makes Caddy's
    // encoder collapse range responses into a compressed 200.
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        header::HeaderValue::from_static("inline"),
    );
    Ok(response)
}

pub(crate) async fn serve_stored_bytes(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    id: &str,
) -> Result<Response<Body>, JuicehostError> {
    serve_stored_bytes_with_limit(state, headers, id, state.max_range_response_bytes).await
}

// The ciphertext endpoint keeps its own opaque-byte headers and permit
// handling; only the 416 path uses the shared `ByteResponseHeaders` helper.
async fn serve_stored_bytes_with_limit(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    id: &str,
    max_range_bytes: u64,
) -> Result<Response<Body>, JuicehostError> {
    use futures::StreamExt as _;

    if !is_valid_id(id) {
        return Err(JuicehostError::BadRequest);
    }
    let status = super::common::backend_file_status(state, id).await;
    let meta = state.storage.stat(id).await.map_err(|e| match e {
        StorageError::NotFound => JuicehostError::NotFound,
        StorageError::Frozen => JuicehostError::Frozen,
        _ => JuicehostError::Internal,
    })?;
    let total_size = meta.size;
    // cloned into the stream so the download slot is held until the last chunk is
    // sent
    let permit = std::sync::Arc::new(
        Arc::clone(&state.download_semaphore)
            .try_acquire_owned()
            .map_err(|_| JuicehostError::ServiceUnavailable)?,
    );

    // only objects the backend recorded as hot copies under `hot/` may be read from
    // R2
    if let BackendStatus::Known(body) = &status
        && body.get("tier").and_then(|v| v.as_str()) == Some("hot")
        && let Some(key) = body.get("r2_key").and_then(|v| v.as_str())
        && key.starts_with("hot/")
        && R2Store::valid_hot_key(key)
        && let Some(r2) = state.r2.as_ref()
    {
        if let Some(range_header) = headers.get(axum::http::header::RANGE)
            && let Ok(range_val) = range_header.to_str()
        {
            match parse_range(range_val, total_size, max_range_bytes) {
                RangeResult::Satisfiable(start, end) => {
                    if let Ok(stream) = r2.get_range_stream(key, start, end).await {
                        return Response::builder()
                            .status(axum::http::StatusCode::PARTIAL_CONTENT)
                            .header(axum::http::header::CONTENT_TYPE, "application/octet-stream")
                            .header(axum::http::header::CONTENT_LENGTH, end - start + 1)
                            .header(
                                axum::http::header::CONTENT_RANGE,
                                format!("bytes {start}-{end}/{total_size}"),
                            )
                            .header(axum::http::header::ACCEPT_RANGES, "bytes")
                            .header(axum::http::header::CACHE_CONTROL, juiceutils::web::NO_STORE)
                            .body(Body::from_stream(stream.map(move |item| {
                                let _permit = std::sync::Arc::clone(&permit);
                                item.map_err(|_| {
                                    axum::Error::new(std::io::Error::other(
                                        "ciphertext stream failed",
                                    ))
                                })
                            })))
                            .map_err(|_| JuicehostError::Internal);
                    }
                }
                RangeResult::Unsatisfiable => {
                    let mut builder = Response::builder().status(StatusCode::RANGE_NOT_SATISFIABLE);
                    apply_byte_response_headers(
                        &mut builder,
                        ByteResponseHeaders {
                            csp_mime: Some("application/octet-stream"),
                            etag: Some(meta.etag.as_str()),
                            content_range: Some(format!("bytes */{total_size}")),
                            content_length: None,
                            accept_ranges: true,
                        },
                    );
                    return builder
                        .body(Body::empty())
                        .map_err(|_| JuicehostError::Internal);
                }
                RangeResult::Ignore => {}
            }
        }
        if let Ok(stream) = r2.get_stream(key).await {
            return Response::builder()
                .status(axum::http::StatusCode::OK)
                .header(axum::http::header::CONTENT_TYPE, "application/octet-stream")
                .header(axum::http::header::CONTENT_LENGTH, total_size)
                .header(axum::http::header::ACCEPT_RANGES, "bytes")
                .header(axum::http::header::CACHE_CONTROL, juiceutils::web::NO_STORE)
                .body(Body::from_stream(stream.map(move |item| {
                    let _permit = std::sync::Arc::clone(&permit);
                    item.map_err(|_| {
                        axum::Error::new(std::io::Error::other("ciphertext stream failed"))
                    })
                })))
                .map_err(|_| JuicehostError::Internal);
        }
    }
    if let Some(range_header) = headers.get(axum::http::header::RANGE)
        && let Ok(range_val) = range_header.to_str()
    {
        match parse_range(range_val, total_size, max_range_bytes) {
            RangeResult::Satisfiable(start, end) => {
                let stream = state
                    .storage
                    .get_range_stream(id, start, end)
                    .await
                    .map_err(|e| match e {
                        StorageError::Frozen => JuicehostError::Frozen,
                        _ => JuicehostError::Internal,
                    })?;
                return Response::builder()
                    .status(axum::http::StatusCode::PARTIAL_CONTENT)
                    .header(axum::http::header::CONTENT_TYPE, "application/octet-stream")
                    .header(axum::http::header::CONTENT_LENGTH, end - start + 1)
                    .header(
                        axum::http::header::CONTENT_RANGE,
                        format!("bytes {start}-{end}/{total_size}"),
                    )
                    .header(axum::http::header::ACCEPT_RANGES, "bytes")
                    .header(axum::http::header::CACHE_CONTROL, juiceutils::web::NO_STORE)
                    .body(Body::from_stream(stream.map(move |item| {
                        let _permit = std::sync::Arc::clone(&permit);
                        item.map_err(|_| {
                            axum::Error::new(std::io::Error::other("ciphertext stream failed"))
                        })
                    })))
                    .map_err(|_| JuicehostError::Internal);
            }
            RangeResult::Unsatisfiable => {
                let mut builder = Response::builder().status(StatusCode::RANGE_NOT_SATISFIABLE);
                apply_byte_response_headers(
                    &mut builder,
                    ByteResponseHeaders {
                        csp_mime: Some("application/octet-stream"),
                        etag: Some(meta.etag.as_str()),
                        content_range: Some(format!("bytes */{total_size}")),
                        content_length: None,
                        accept_ranges: true,
                    },
                );
                return builder
                    .body(Body::empty())
                    .map_err(|_| JuicehostError::Internal);
            }
            RangeResult::Ignore => {}
        }
    }

    let stream = state.storage.get_stream(id).await.map_err(|e| match e {
        StorageError::Frozen => JuicehostError::Frozen,
        _ => JuicehostError::Internal,
    })?;
    Response::builder()
        .status(axum::http::StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, "application/octet-stream")
        .header(axum::http::header::CONTENT_LENGTH, total_size)
        .header(axum::http::header::ACCEPT_RANGES, "bytes")
        .header(axum::http::header::CACHE_CONTROL, juiceutils::web::NO_STORE)
        .body(Body::from_stream(stream.map(move |item| {
            let _permit = std::sync::Arc::clone(&permit);
            item.map_err(|_| axum::Error::new(std::io::Error::other("ciphertext stream failed")))
        })))
        .map_err(|_| JuicehostError::Internal)
}
