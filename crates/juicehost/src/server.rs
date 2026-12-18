use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Router,
    body::Body,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    http::{HeaderMap, Request, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use juiceutils::{add_security_headers, shutdown_signal};
use sentry::integrations::tower::NewSentryLayer;
use tower_http::{cors::CorsLayer, services::ServeDir, timeout::TimeoutLayer, trace::TraceLayer};
use utoipa::OpenApi;

use crate::{api_doc::ApiDoc, config::Config, error::JuicehostError, handlers, state::AppState};

pub const BANNER_ART: &str = r"
 ▄▄ ▄▄ ▄▄ ▄▄  ▄▄▄▄  ▄▄▄▄ ▄▄ ▄▄  ▄▄▄   ▄▄▄▄ ▄▄▄▄▄
 ██ ██ ██ ▄▄ ██▀██ ▄█▀▀▀ ██▄▄█ ▄█▀██ ▒█▀▀▀ ▀██▀▀
▄▄█ ▓▓ █▀ ▓▓ ██ ▀▀ ▓▓▀▀  █▀▀██ ▓▓ ▓▓ ▀▀▓▓▄  ▒▒
▀▀▀ ▀▀▀▀  ▀▀ ▀▀▀▀▀ ▀▀▀▀▀ ▀▀ ▀▀  ▀▀▀  ▀▀▀▀▀  ▀▀
";

async fn fallback_404() -> impl IntoResponse {
    crate::error::not_found_html()
}

async fn ban_check_middleware(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    req: Request<Body>,
    next: middleware::Next,
) -> Response {
    if state.ban_list.enabled() {
        let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map_or(
            std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
            |ci| ci.0.ip(),
        );
        let ip = juiceutils::proxy::client_ip(&headers, peer, &state.trusted_proxy_cidrs);
        if state.ban_list.is_banned(&ip.to_string()) {
            tracing::info!("banned ip blocked from file serving");
            return JuicehostError::Forbidden.into_response();
        }
    }
    next.run(req).await
}

async fn require_api_key(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
    next: middleware::Next,
) -> Response {
    if !state.api_key_configured() {
        if state.allow_no_auth {
            return next.run(req).await;
        }
        tracing::warn!("auth: rejected request - JUICEHOST_API_KEY is not configured");
        return JuicehostError::Unauthorized.into_response();
    }

    let provided_key = req
        .headers()
        .get(juiceproto::headers::HOST_API_KEY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    if !state.api_key_valid(provided_key) {
        tracing::warn!("auth: invalid api key attempt from [redacted]");
        return JuicehostError::Unauthorized.into_response();
    }

    if !state.allowed_origins.is_empty() {
        let origin = req
            .headers()
            .get(juiceproto::headers::BACKEND_ORIGIN)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !state.allowed_origins.iter().any(|a| a == origin) {
            tracing::warn!(
                "auth: rejected origin '{origin}' from [redacted] (allowed: {allowed:?})",
                allowed = state.allowed_origins,
            );
            return JuicehostError::Forbidden.into_response();
        }
    }

    next.run(req).await
}

async fn require_api_key_or_capability(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
    next: middleware::Next,
) -> Response {
    if !state.api_key_configured() {
        // with no shared key, the header's presence is the only credential here;
        // handlers verify the capability
        let has_capability = req
            .headers()
            .get(juiceproto::headers::FILE_CAPABILITY)
            .is_some_and(|v| !v.is_empty());
        if state.allow_no_auth || has_capability {
            return next.run(req).await;
        }
        tracing::warn!("auth: rejected request - JUICEHOST_API_KEY is not configured");
        return JuicehostError::Unauthorized.into_response();
    }

    require_api_key(State(state), req, next).await
}

async fn require_api_key_or_ticket(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
    next: middleware::Next,
) -> impl IntoResponse {
    if state.api_key_configured()
        && let Some(provided_key) = req
            .headers()
            .get(juiceproto::headers::HOST_API_KEY)
            .and_then(|v| v.to_str().ok())
        && state.api_key_valid(provided_key)
    {
        return next.run(req).await;
    }

    // ticket uploads are exempt from the origin allowlist enforced in
    // require_api_key
    if let Some(token) = juiceutils::extract_bearer_token(req.headers())
        && juiceproto::ticket::verify(token, &state.ticket_jwt_secret).is_ok()
    {
        return next.run(req).await;
    }

    tracing::warn!("auth: rejected request (no valid API key or ticket JWT)");
    JuicehostError::Unauthorized.into_response()
}

async fn request_body_deadline(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
    next: middleware::Next,
) -> Response {
    // deadlines must fire while the body streams, not only on total request time
    let (parts, body) = req.into_parts();
    let body = handlers::deadline_body(body, state.tcp_body_inactivity, state.tcp_request_total);
    next.run(Request::from_parts(parts, body)).await
}

async fn openapi_json_handler() -> (axum::http::header::HeaderMap, String) {
    let json = serde_json::to_string_pretty(&ApiDoc::openapi()).unwrap_or_default();
    let mut headers = axum::http::header::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    (headers, json)
}

/// Served from the deployment's `static/juiceplayer` next to `bin/`.
fn player_assets_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("JUICEHOST_PLAYER_DIR") {
        return PathBuf::from(dir);
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf))
        .and_then(|bin| {
            bin.parent()
                .map(|root| root.join("static").join("juiceplayer"))
        })
        .unwrap_or_else(|| PathBuf::from("static/juiceplayer"))
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let player_assets =
        Router::new().nest_service("/api/player", ServeDir::new(player_assets_dir()));

    let concat = Router::new()
        .route("/internal/file/concat", post(handlers::concat_files))
        .layer(DefaultBodyLimit::max(64 * 1024));

    let capability_internal = Router::new()
        .route("/internal/file", post(handlers::store_file))
        .route(
            "/internal/file/stream/{id}/{filename}",
            post(handlers::store_file_streaming),
        )
        // Freeze/unfreeze accept either a shared key or a file capability; they
        // must use the same middleware as delete/rename so both auth modes work.
        .route("/internal/file/{id}/freeze", post(handlers::freeze_file))
        .route(
            "/internal/file/{id}/unfreeze",
            post(handlers::unfreeze_file),
        )
        .route("/internal/file/{id}", delete(handlers::delete_file))
        .route("/internal/file/{id}/rename", post(handlers::rename_file))
        .merge(concat)
        .layer(DefaultBodyLimit::max(
            usize::try_from(state.max_file_size_bytes).unwrap_or(usize::MAX),
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_api_key_or_capability,
        ));

    let internal = Router::new()
        .route("/internal/file/{id}/stat", get(handlers::stat_file))
        .route(
            "/internal/file/{id}/ciphertext",
            get(handlers::ciphertext_file),
        )
        .route("/internal/bans/ban", post(handlers::push_ban))
        .route("/internal/bans/unban", post(handlers::push_unban))
        .route("/internal/bans/snapshot", post(handlers::push_snapshot))
        .route("/internal/file/{id}/promote", post(handlers::promote_file))
        .route("/internal/file/{id}/demote", post(handlers::demote_file))
        .route(
            "/internal/live/{id}/register",
            post(handlers::register_live_upload),
        )
        .route("/internal/live/part/{id}", get(handlers::live_part_status))
        .route("/internal/live/{id}", delete(handlers::remove_live_upload))
        .layer(DefaultBodyLimit::max(
            usize::try_from(state.max_file_size_bytes).unwrap_or(usize::MAX),
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_api_key,
        ));

    let ticket_upload = Router::new()
        .route(
            "/internal/file/upload/{id}",
            post(handlers::store_file_ticket),
        )
        .layer(DefaultBodyLimit::max(
            usize::try_from(state.max_file_size_bytes).unwrap_or(usize::MAX),
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_api_key_or_ticket,
        ));

    let files_router = Router::new()
        .route("/api/zipentry/{id}", get(handlers::zip_entry_file))
        .route("/api/zipindex/{id}", get(handlers::zip_index_json))
        .route("/f/{*path}", get(handlers::serve_file_wildcard))
        .route("/d/{*path}", get(handlers::serve_file_download))
        .route("/v/{*path}", get(handlers::preview_file_wildcard))
        .route("/e/{*path}", get(handlers::audio_embed_media))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            handlers::viewer_ip_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            ban_check_middleware,
        ));

    let public = Router::new()
        .route("/favicon.ico", get(handlers::favicon))
        .route("/embed/expired.png", get(handlers::embed_expired))
        .route("/embed/too-large.png", get(handlers::embed_too_large))
        .route("/api/health", get(handlers::health))
        .route("/api/ip", get(handlers::ip_handler))
        .route("/api/storage", get(handlers::storage_handler))
        .route("/api/config", get(handlers::config_handler))
        .route("/api/upload-progress/{id}", get(handlers::upload_progress))
        .route("/api/openapi.json", get(openapi_json_handler))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(300),
        ));

    Router::new()
        .route("/", get(handlers::index_handler))
        .merge(public)
        .merge(files_router)
        .merge(player_assets)
        .merge(internal)
        .merge(capability_internal)
        .merge(ticket_upload)
        .fallback(fallback_404)
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            state.tcp_request_total,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            request_body_deadline,
        ))
        .layer({
            // an empty allowlist intentionally opens CORS for public file serving
            if state.allowed_origins.is_empty() {
                CorsLayer::permissive()
            } else {
                let origins: Vec<axum::http::HeaderValue> = state
                    .allowed_origins
                    .iter()
                    .filter_map(|o| o.parse().ok())
                    .collect();
                CorsLayer::new()
                    .allow_origin(origins)
                    .allow_methods([
                        axum::http::Method::GET,
                        axum::http::Method::POST,
                        axum::http::Method::DELETE,
                        axum::http::Method::OPTIONS,
                    ])
                    .allow_headers([
                        axum::http::header::CONTENT_TYPE,
                        axum::http::header::AUTHORIZATION,
                        axum::http::header::RANGE,
                        axum::http::header::HeaderName::from_static(
                            juiceproto::headers::HOST_API_KEY,
                        ),
                        axum::http::header::HeaderName::from_static(
                            juiceproto::headers::BACKEND_ORIGIN,
                        ),
                        axum::http::header::HeaderName::from_static(juiceproto::headers::MIME_TYPE),
                        axum::http::header::HeaderName::from_static(
                            juiceproto::headers::LIVE_TOTAL,
                        ),
                        axum::http::header::HeaderName::from_static(
                            juiceproto::headers::FILE_ENCODING,
                        ),
                        axum::http::header::HeaderName::from_static(
                            juiceproto::headers::DELETE_TOKEN,
                        ),
                        axum::http::header::HeaderName::from_static(
                            juiceproto::headers::FILE_CAPABILITY,
                        ),
                        axum::http::header::HeaderName::from_static(
                            juiceproto::headers::UPLOAD_OFFSET,
                        ),
                        axum::http::header::HeaderName::from_static(
                            juiceproto::headers::TUS_RESUMABLE,
                        ),
                        axum::http::header::HeaderName::from_static(
                            juiceproto::headers::CONTENT_SHA256,
                        ),
                    ])
            }
        })
        .layer(middleware::from_fn(add_security_headers))
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &Request<Body>| {
                if juiceutils::is_noisy_http_path(request.uri().path()) {
                    tracing::Span::none()
                } else {
                    tracing::info_span!(
                        "http.request",
                        method = %request.method(),
                        path = request.uri().path(),
                        version = ?request.version(),
                    )
                }
            }),
        )
        .layer(NewSentryLayer::<Request<Body>>::new_from_top())
        .with_state(state)
}

/// Advertises the QUIC listener to browsers on the TCP listener: without
/// `Alt-Svc` there is no way to discover HTTP/3. Only call this when the QUIC
/// server is actually started.
#[cfg(feature = "quic")]
pub fn with_alt_svc(app: Router, quic_port: u16) -> Router {
    let alt_svc = axum::http::HeaderValue::from_str(&format!("h3=\":{quic_port}\"; ma=86400"))
        .expect("valid Alt-Svc header value");
    app.layer(tower_http::set_header::SetResponseHeaderLayer::overriding(
        axum::http::HeaderName::from_static("alt-svc"),
        alt_svc,
    ))
}

/// Binds `addr` and serves until shutdown; panics on bind failure, and caps
/// in-flight requests globally.
pub async fn start_server(app: Router, addr: SocketAddr, max_concurrent_requests: usize) {
    let socket = if addr.is_ipv4() {
        tokio::net::TcpSocket::new_v4()
    } else {
        tokio::net::TcpSocket::new_v6()
    }
    .expect("could not create a TCP socket");
    socket
        .set_reuseaddr(true)
        .expect("could not set SO_REUSEADDR on the listener");
    socket
        .set_nodelay(true)
        .expect("could not set TCP_NODELAY on the listener");
    socket
        .bind(addr)
        .unwrap_or_else(|e| panic!("cannot bind juicehost to {addr}: {e}"));
    let listener = socket
        .listen(1024)
        .unwrap_or_else(|e| panic!("cannot listen on {addr}: {e}"));

    tracing::info!("juicehost listening on {addr}");

    axum::serve(
        listener,
        app.layer(tower::limit::ConcurrencyLimitLayer::new(
            max_concurrent_requests,
        ))
        .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal("juicehost"))
    .await
    .expect("juicehost HTTP server failed");
}

pub fn print_startup_banner(config: &Config) {
    println!("{BANNER_ART}");
    if config.api_key.is_empty() {
        tracing::warn!(
            "JUICEHOST_API_KEY is not set: internal API authentication is disabled; use per-file capabilities for destructive operations"
        );
    }
    if config.is_s3_mode() {
        tracing::info!(
            "storage: S3 (bucket={})",
            config.s3_bucket.as_deref().unwrap_or("?")
        );
    } else {
        tracing::info!("storage: local files at {}", config.files_dir.display());
    }
    if let Some(ref backend) = config.backend_url {
        tracing::info!("backend: {backend}");
    } else {
        tracing::warn!(
            "backend: none (backendless mode) - password gates are DISABLED and protected files serve as-is"
        );
    }
    if config.min_free_space_bytes == 0 {
        tracing::info!("min free space: no minimum");
    } else {
        let min_gb = config.min_free_space_bytes / (1024 * 1024 * 1024);
        tracing::info!("min free space: {min_gb} GB");
    }
    if !config.allowed_origins.is_empty() {
        tracing::info!("allowed origins: {:?}", config.allowed_origins);
    }
}
