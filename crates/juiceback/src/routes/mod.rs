use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    body::Body,
    extract::DefaultBodyLimit,
    http::{HeaderValue, Method, Request, Response, StatusCode, header},
    middleware,
    response::IntoResponse,
    routing::{delete, get, post},
};
use futures::StreamExt;
use sentry::integrations::tower::NewSentryLayer;
use tower_governor::{GovernorLayer, governor::GovernorConfigBuilder};
use tower_http::{cors::CorsLayer, trace::TraceLayer};

use crate::{
    ban::middleware as ban_check_middleware,
    error::AppError,
    state::AppState,
    utils::{TrustedClientIpKeyExtractor, client_ip_middleware},
};

pub mod admin;
pub mod api_doc;
pub mod api_keys;
pub mod fetch;
pub mod gateway;
pub mod health;
pub mod identity;
pub mod manage;
pub mod noscript;
pub mod pairing;
pub mod peer;
pub mod preflight;
pub mod presence;
pub mod register;
pub mod stats;
pub mod tus;
pub mod unlock;
pub mod upload;

pub(crate) use health::openapi_json_handler;
pub use health::{
    announcement_handler, ban_snapshot_handler, ban_status_handler, config_handler, health_handler,
    ip_handler, validate_host_handler,
};
pub use identity::{UserId, UserIdMissing};

#[cfg(feature = "quic")]
async fn add_security_headers(req: Request<Body>, next: middleware::Next) -> impl IntoResponse {
    juiceutils::add_security_headers(req, next).await
}

#[cfg(not(feature = "quic"))]
async fn add_security_headers(req: Request<Body>, next: middleware::Next) -> impl IntoResponse {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();

    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; frame-ancestors 'none'",
        ),
    );
    headers.insert(
        "referrer-policy",
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(
        "permissions-policy",
        HeaderValue::from_static("geolocation=(), microphone=(), camera=()"),
    );

    response
}

/// Bodies are guarded against stalls, not against being slow-but-alive: a
/// client that keeps sending gets at least `declared / MIN_SUPPORTED_RATE`
/// seconds (up to `MAX_TOTAL`) to finish a part. The inactivity window is what
/// aborts a dead connection.
const BODY_INACTIVITY: Duration = Duration::from_secs(60);
const BODY_BASE_TOTAL: Duration = Duration::from_secs(600);
const BODY_MIN_SUPPORTED_RATE_BPS: u64 = 2 * 1024;
const BODY_MAX_TOTAL: Duration = Duration::from_secs(24 * 60 * 60);

fn body_total_deadline(declared_bytes: Option<u64>) -> Duration {
    let needed = declared_bytes
        .filter(|bytes| *bytes > 0)
        .map(|bytes| Duration::from_secs(bytes.div_ceil(BODY_MIN_SUPPORTED_RATE_BPS)))
        .unwrap_or_default()
        .min(BODY_MAX_TOTAL);
    BODY_BASE_TOTAL.max(needed)
}

fn deadline_body(body: Body, inactivity: Duration, total: Duration) -> Body {
    let deadline = tokio::time::Instant::now() + total;
    let stream = futures::stream::unfold(Some(body.into_data_stream()), move |state| async move {
        let mut stream = state?;
        let wait = inactivity.min(deadline.saturating_duration_since(tokio::time::Instant::now()));
        if wait.is_zero() {
            return Some((
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "request body total deadline exceeded",
                )),
                None,
            ));
        }
        match tokio::time::timeout(wait, stream.next()).await {
            Ok(Some(Ok(chunk))) => Some((Ok(chunk), Some(stream))),
            Ok(Some(Err(error))) => Some((Err(std::io::Error::other(error)), None)),
            Ok(None) => None,
            Err(_) => Some((
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "request body inactivity deadline exceeded",
                )),
                None,
            )),
        }
    })
    .fuse();
    Body::from_stream(stream)
}

async fn body_deadline(req: Request<Body>, next: middleware::Next) -> Response<Body> {
    let declared = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let total = body_total_deadline(declared);
    let (parts, body) = req.into_parts();
    let body = deadline_body(body, BODY_INACTIVITY, total);
    next.run(Request::from_parts(parts, body)).await
}

async fn rate_limit_error_mapper(req: Request<Body>, next: middleware::Next) -> Response<Body> {
    let response = next.run(req).await;
    if response.status() != StatusCode::TOO_MANY_REQUESTS {
        return response;
    }
    let mut mapped = AppError::RateLimited.into_response();
    if let Some(after) = response.headers().get("x-ratelimit-after").cloned() {
        mapped
            .headers_mut()
            .insert("x-ratelimit-after", after.clone());
        mapped.headers_mut().insert(header::RETRY_AFTER, after);
    }
    mapped
}

/// Layers apply outermost-last, so CORS, tracing, and identity wrap the rate
/// limiters and handlers.
pub fn build_router(state: Arc<AppState>) -> Router {
    let mut upload_builder = GovernorConfigBuilder::default();
    upload_builder.period(std::time::Duration::from_secs_f64(
        60.0 / f64::from(state.config.rate_limit_per_minute.max(1)),
    ));
    upload_builder.burst_size(state.config.rate_limit_per_minute.max(1));
    let upload_governor_conf = Arc::new(
        upload_builder
            .key_extractor(TrustedClientIpKeyExtractor::new(
                state.config.trusted_proxy_cidrs.clone(),
            ))
            .finish()
            .unwrap(),
    );

    let mut action_builder = GovernorConfigBuilder::default();
    action_builder.period(std::time::Duration::from_secs(6));
    action_builder.burst_size(10);
    let action_governor_conf = Arc::new(
        action_builder
            .key_extractor(TrustedClientIpKeyExtractor::new(
                state.config.trusted_proxy_cidrs.clone(),
            ))
            .finish()
            .unwrap(),
    );
    let mut sse_builder = GovernorConfigBuilder::default();
    sse_builder.period(std::time::Duration::from_secs_f64(
        60.0 / f64::from(crate::constants::MAX_SSE_CONNECTIONS_PER_IP),
    ));
    sse_builder.burst_size(crate::constants::MAX_SSE_CONNECTIONS_PER_IP);
    let sse_governor_conf = Arc::new(
        sse_builder
            .key_extractor(TrustedClientIpKeyExtractor::new(
                state.config.trusted_proxy_cidrs.clone(),
            ))
            .finish()
            .unwrap(),
    );

    let mut fetch_builder = GovernorConfigBuilder::default();
    fetch_builder.period(std::time::Duration::from_secs_f64(
        60.0 / f64::from(crate::constants::COBALT_FETCH_RATE_LIMIT_PER_MINUTE),
    ));
    fetch_builder.burst_size(crate::constants::COBALT_FETCH_RATE_LIMIT_PER_MINUTE);
    let fetch_governor_conf = Arc::new(
        fetch_builder
            .key_extractor(TrustedClientIpKeyExtractor::new(
                state.config.trusted_proxy_cidrs.clone(),
            ))
            .finish()
            .unwrap(),
    );

    let mut tus_data_builder = GovernorConfigBuilder::default();
    tus_data_builder.period(std::time::Duration::from_secs_f64(
        60.0 / f64::from(crate::constants::TUS_DATA_RATE_LIMIT_PER_MINUTE),
    ));
    tus_data_builder.burst_size(crate::constants::TUS_DATA_RATE_LIMIT_PER_MINUTE);
    let tus_data_governor_conf = Arc::new(
        tus_data_builder
            .key_extractor(TrustedClientIpKeyExtractor::new(
                state.config.trusted_proxy_cidrs.clone(),
            ))
            .finish()
            .unwrap(),
    );

    // Session minting is capped per IP so a cookie-less loop cannot grow the
    // sessions table faster than the cleanup sweep drains it.
    let session_limiter = Arc::new(crate::mint_limiter::MintLimiter::new(
        identity::SESSION_MINT_LIMIT,
        identity::SESSION_MINT_WINDOW_SECS,
        identity::SESSION_MINT_BURST,
    ));

    {
        let governors = [
            Arc::clone(&upload_governor_conf),
            Arc::clone(&action_governor_conf),
            Arc::clone(&sse_governor_conf),
            Arc::clone(&fetch_governor_conf),
            Arc::clone(&tus_data_governor_conf),
        ];
        let session_limiter = Arc::clone(&session_limiter);
        // Governors keep a bucket per client IP; sweep periodically to bound memory.
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(120));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                for conf in &governors {
                    conf.limiter().retain_recent();
                }
                session_limiter.prune();
            }
        });
    }

    // Credentials are needed for cookie auth; origins are an explicit allowlist.
    let cors = {
        let origins: Vec<HeaderValue> = state
            .config
            .cors_origins
            .iter()
            .filter_map(|o| {
                if let Ok(v) = o.parse::<HeaderValue>() {
                    Some(v)
                } else {
                    tracing::warn!("invalid CORS origin ignored: {o}");
                    None
                }
            })
            .collect();
        CorsLayer::new()
            .allow_origin(origins)
            .allow_methods([
                Method::GET,
                Method::HEAD,
                Method::POST,
                Method::PATCH,
                Method::DELETE,
                Method::OPTIONS,
            ])
            .allow_credentials(true)
            .allow_headers([
                header::CONTENT_TYPE,
                header::AUTHORIZATION,
                header::HeaderName::from_static(juiceproto::headers::FILE_ENCODING),
                header::HeaderName::from_static("upload-length"),
                header::HeaderName::from_static("upload-offset"),
                header::HeaderName::from_static("upload-metadata"),
                header::HeaderName::from_static("x-reserve-id"),
                header::HeaderName::from_static("tus-resumable"),
                header::HeaderName::from_static(juiceproto::headers::DELETE_TOKEN),
                header::HeaderName::from_static(juiceproto::headers::FILE_PASSWORD),
                header::RANGE,
            ])
    };

    // Fall back to the compiled default until the juicehost config has been
    // fetched.
    let max_size_bytes = state.jh_config.read().unwrap().as_ref().map_or_else(
        || usize::try_from(juiceutils::config::defaults::MAX_FILE_SIZE_BYTES).unwrap_or(usize::MAX),
        |c| c.hard_max_file_size_bytes as usize,
    );

    let preflight_router = Router::new()
        .route("/api/preflight", post(preflight::preflight_handler))
        .route(
            "/api/preflight/register",
            post(preflight::preflight_register_handler),
        )
        .layer(GovernorLayer::new(upload_governor_conf.clone()))
        .layer(middleware::from_fn(rate_limit_error_mapper))
        .layer(DefaultBodyLimit::max(64 * 1024));

    let upload_router = Router::new()
        .route("/", post(upload::upload_handler))
        .route("/reserve", post(upload::reserve_upload_handler))
        .route(
            "/direct/reserve",
            post(upload::direct_upload_reserve_handler),
        )
        .route(
            "/direct/complete",
            post(upload::direct_upload_complete_handler),
        )
        .route(
            "/direct/parallel/reserve",
            post(upload::direct_parallel_reserve_handler),
        )
        .route(
            "/direct/parallel/complete",
            post(upload::direct_parallel_complete_handler),
        )
        .layer(GovernorLayer::new(upload_governor_conf))
        .layer(middleware::from_fn(rate_limit_error_mapper))
        // Headroom for multipart framing on top of the declared file size.
        .layer(DefaultBodyLimit::max(
            max_size_bytes + crate::constants::UPLOAD_SIZE_OVERHEAD_BYTES,
        ));

    let tus_router = tus::tus_create_routes()
        .layer(GovernorLayer::new(tus_data_governor_conf.clone()))
        .layer(middleware::from_fn(rate_limit_error_mapper))
        .layer(DefaultBodyLimit::max(
            max_size_bytes + crate::constants::UPLOAD_SIZE_OVERHEAD_BYTES,
        ));

    let tus_data_router = tus::tus_data_routes()
        .layer(GovernorLayer::new(tus_data_governor_conf))
        .layer(middleware::from_fn(rate_limit_error_mapper))
        .layer(DefaultBodyLimit::max(
            max_size_bytes + crate::constants::UPLOAD_SIZE_OVERHEAD_BYTES,
        ));

    let abuse_routes = Router::new()
        .route("/api/report", post(noscript::report_submit_handler))
        .route("/api/feedback", post(noscript::feedback_submit_handler))
        .route("/api/pair/generate", post(pairing::generate_code_handler))
        .route("/api/pair/verify", post(pairing::verify_code_handler))
        .layer(GovernorLayer::new(action_governor_conf.clone()));

    let small_payload_routes = Router::new()
        .route("/api/owned-files", post(manage::owned_files_handler))
        .route("/api/gateway/params/{id}", get(gateway::params_handler))
        .route("/api/gateway/unlock", post(gateway::unlock_handler))
        .route(
            "/api/client-files",
            get(manage::list_client_files_handler).post(manage::put_client_files_handler),
        )
        .route(
            "/api/client-files/migrate",
            post(manage::put_client_files_handler),
        )
        .route("/api/register", post(register::register_handler))
        .route("/api/peer/register", post(peer::register_handler))
        .route("/api/peer/revoke/{id}", post(peer::revoke_handler))
        .route("/api/peer/heartbeat", post(peer::heartbeat_handler))
        .merge(abuse_routes)
        .layer(DefaultBodyLimit::max(64 * 1024));

    let presence_route = Router::new()
        .route("/api/presence", get(presence::presence_sse_handler))
        .layer(GovernorLayer::new(sse_governor_conf));

    let fetch_start_route = Router::new()
        .route("/api/fetch", post(fetch::fetch_start_handler))
        .layer(GovernorLayer::new(fetch_governor_conf))
        .layer(DefaultBodyLimit::max(64 * 1024));

    let fetch_services_route = Router::new()
        .route("/api/fetch/services", get(fetch::fetch_services_handler))
        .layer(DefaultBodyLimit::max(64 * 1024));

    let validate_routes = Router::new()
        .route("/api/validate-host", post(validate_host_handler))
        .route("/api/ip", get(ip_handler))
        .layer(GovernorLayer::new(action_governor_conf))
        .layer(DefaultBodyLimit::max(64 * 1024));

    Router::new()
        .nest("/upload", upload_router)
        .merge(tus_router)
        .merge(tus_data_router)
        .merge(preflight_router)
        .route("/file/{id}/info", get(manage::file_info_handler))
        .route("/file/{id}/renew", post(manage::renew_file_id_handler))
        .route("/file/{id}", delete(manage::delete_file_handler))
        .route(
            "/file/{id}/unlock",
            get(unlock::unlock_page_handler).post(unlock::unlock_submit_handler),
        )
        .route(
            "/file/{id}/content",
            get(unlock::content_handler).head(unlock::content_handler),
        )
        .route(
            "/internal/file/{id}/status",
            get(upload::file_status_handler),
        )
        .route("/internal/resolve/{id}", get(upload::resolve_file_handler))
        .route("/internal/peer/authorize", post(peer::authorize_handler))
        .route(
            "/internal/alias/{old_id}",
            get(manage::resolve_alias_handler),
        )
        .route("/internal/ban-snapshot", get(ban_snapshot_handler))
        .route(
            "/internal/api-keys",
            get(api_keys::internal_api_keys_handler),
        )
        .route("/internal/stats/hit", post(stats::hit_handler))
        .route("/internal/stats/hit-batch", post(stats::hit_batch_handler))
        .route("/internal/stats/visit", post(stats::visit_handler))
        .route("/file/{id}/delete", post(manage::delete_file_form_handler))
        .route("/file/{id}/rename", post(manage::rename_file_form_handler))
        .merge(small_payload_routes)
        .route("/api/health", get(health_handler))
        .route("/api/config", get(config_handler))
        .route("/api/fetch/{job_id}", get(fetch::fetch_status_handler))
        .route("/api/announcement", get(announcement_handler))
        .route("/api/ban-status", get(ban_status_handler))
        .route("/api/openapi.json", get(openapi_json_handler))
        .route("/api/device", get(pairing::list_devices_handler))
        .route("/api/device/{id}", delete(pairing::unpair_device_handler))
        .route("/api/device/ws", get(presence::device_ws_handler))
        .route("/api/device/status", get(presence::device_status_handler))
        .route(
            "/api/device/connected",
            get(presence::list_connected_devices_handler),
        )
        .route("/api/device/ping", post(presence::ping_device_handler))
        .merge(validate_routes)
        .merge(fetch_start_route)
        .merge(fetch_services_route)
        .merge(presence_route)
        .merge(admin::admin_routes(&state.config.trusted_proxy_cidrs))
        // Layers apply innermost first, so identity is added before the ban
        // check: a banned client is rejected before any session insert.
        .layer(middleware::from_fn({
            let state = Arc::clone(&state);
            let session_limiter = Arc::clone(&session_limiter);
            move |req: Request<Body>, next: middleware::Next| {
                let state = Arc::clone(&state);
                let session_limiter = Arc::clone(&session_limiter);
                async move {
                    identity::user_identity_middleware(state, session_limiter, req, next).await
                }
            }
        }))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            ban_check_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            client_ip_middleware,
        ))
        .layer(middleware::from_fn(add_security_headers))
        .layer(middleware::from_fn(body_deadline))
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
                        client_ip = tracing::field::Empty,
                    )
                }
            }),
        )
        .layer(NewSentryLayer::<Request<Body>>::new_from_top())
        .layer(cors)
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{BODY_BASE_TOTAL, BODY_MAX_TOTAL, body_total_deadline};

    #[test]
    fn unknown_size_keeps_the_base_total() {
        assert_eq!(body_total_deadline(None), BODY_BASE_TOTAL);
        assert_eq!(body_total_deadline(Some(0)), BODY_BASE_TOTAL);
    }

    #[test]
    fn slow_but_alive_bodies_get_more_time() {
        // 96 MiB at the minimum supported rate (~2 KiB/s) needs ~13.6 h.
        let mib96 = 96 * 1024 * 1024;
        assert_eq!(
            body_total_deadline(Some(mib96)),
            Duration::from_secs(mib96 / 2048)
        );
        assert!(body_total_deadline(Some(mib96)) > Duration::from_secs(2 * 60 * 60));
    }

    #[test]
    fn size_derived_total_is_capped() {
        assert_eq!(body_total_deadline(Some(u64::MAX)), BODY_MAX_TOTAL);
        // Tiny JSON bodies keep the baseline.
        assert_eq!(body_total_deadline(Some(1024)), BODY_BASE_TOTAL);
    }
}
