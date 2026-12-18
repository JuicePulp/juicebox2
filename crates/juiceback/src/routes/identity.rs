use std::sync::Arc;

use axum::{
    body::Body,
    extract::{FromRequestParts, MatchedPath},
    http::{HeaderValue, Method, Request, Response, header, request::Parts},
    middleware,
    response::IntoResponse,
};

use crate::{db, error::AppError, mint_limiter::MintLimiter, state::AppState, utils::ClientIp};

/// Extraction fails when the middleware did not install it: a wiring bug, not a
/// client error.
#[derive(Clone)]
pub struct UserId(pub String);

#[derive(Debug)]
pub struct UserIdMissing;

impl IntoResponse for UserIdMissing {
    fn into_response(self) -> Response<Body> {
        (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "UserId not set by middleware",
        )
            .into_response()
    }
}

impl<S: Send + Sync> FromRequestParts<S> for UserId {
    type Rejection = UserIdMissing;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts.extensions.get::<Self>().cloned().ok_or(UserIdMissing)
    }
}

/// Browsers only mint once (the cookie carries the identity afterwards), so
/// these bounds exist to cap cookie-less floods, not ordinary traffic.
pub(crate) const SESSION_MINT_LIMIT: u32 = 10;
pub(crate) const SESSION_MINT_WINDOW_SECS: u64 = 60;
pub(crate) const SESSION_MINT_BURST: u32 = 3;

/// Matched routes whose handlers read `UserId` for identity or ownership.
/// Everything else - 404s, public pages, internal/admin calls - never gets a
/// session row minted for it.
#[must_use]
pub(crate) fn needs_session_db(path: &str) -> bool {
    // Internal calls use the juicehost API key and admin routes their own JWT.
    if path.starts_with("/internal/") || path.starts_with("/api/admin/") {
        return false;
    }
    if path == "/upload"
        || path.starts_with("/upload/")
        || path == "/api/tus"
        || path.starts_with("/api/tus/")
        || path == "/api/quota"
    {
        return true;
    }
    if path.starts_with("/api/preflight")
        || path == "/api/presence"
        || path.starts_with("/api/device")
        || path.starts_with("/api/pair")
        || path == "/api/owned-files"
        || path.starts_with("/api/client-files")
    {
        return true;
    }
    if path.starts_with("/api/fetch") {
        // The public provider list is read before any identity exists.
        return path != "/api/fetch/services";
    }
    if path.starts_with("/file/") {
        // Share-page endpoints: info, unlock form and content downloads.
        return !(path.ends_with("/info")
            || path.ends_with("/unlock")
            || path.ends_with("/content"));
    }
    false
}

pub(crate) async fn user_identity_middleware(
    state: Arc<AppState>,
    session_limiter: Arc<MintLimiter>,
    mut req: Request<Body>,
    next: middleware::Next,
) -> Response<Body> {
    // Unmatched paths (404 fallback, static assets) have no MatchedPath and no
    // handler that could read `UserId`, so they must not write to the DB.
    if req.extensions().get::<MatchedPath>().is_none() {
        return next.run(req).await;
    }
    if req.method() == Method::OPTIONS || !needs_session_db(req.uri().path()) {
        // Still provide an id so handlers never special-case its absence, but
        // do not persist anything for public routes.
        req.extensions_mut()
            .insert(UserId(uuid::Uuid::new_v4().to_string()));
        return next.run(req).await;
    }

    let now = chrono::Utc::now().timestamp();
    let session_token = crate::cookies::value(req.headers(), crate::auth::SESSION_COOKIE_NAME);
    let user_id = if let Some(token) = session_token.as_ref() {
        let hash = crate::auth::session_token_hash(token);
        state
            .db_call("resolve_session", move |db| {
                db::resolve_session(db, &hash, now)
            })
            .await
            .ok()
            .flatten()
            .map(|(user_id, _)| user_id)
    } else {
        None
    };

    let mut new_token = None;
    let user_id = if let Some(user_id) = user_id {
        user_id
    } else {
        let ip = req
            .extensions()
            .get::<ClientIp>()
            .map_or_else(|| "unknown".to_string(), |ip| ip.0.to_string());
        if !session_limiter.allow(&ip) {
            tracing::debug!("session mint rate-limited for {ip}");
            let mut resp = AppError::RateLimited.into_response();
            resp.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
            return resp;
        }

        let user_id = uuid::Uuid::new_v4().to_string();
        let token = crate::auth::new_session_token();
        let hash = crate::auth::session_token_hash(&token);
        let uid = user_id.clone();
        match state
            .db_call("create_session", move |db| {
                db::create_session(
                    db,
                    &hash,
                    &uid,
                    now,
                    now + crate::auth::SESSION_MAX_AGE_SECS,
                )
            })
            .await
        {
            Ok(()) => new_token = Some(token),
            Err(err) => {
                // Serving on with a throwaway id would make every later
                // reserve/complete fail with 401; fail closed so the browser
                // retries bootstrap instead.
                tracing::error!("session bootstrap failed: {err}");
                let mut resp = AppError::DbPoolError(
                    "session initialization temporarily unavailable - please retry".into(),
                )
                .into_response();
                if !resp.headers().contains_key(header::RETRY_AFTER) {
                    resp.headers_mut()
                        .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
                }
                return resp;
            }
        }
        user_id
    };

    req.extensions_mut().insert(UserId(user_id));

    let mut response = next.run(req).await;

    if let Some(token) = new_token {
        let cookie_val = crate::auth::create_session_cookie(&token, state.config.secure_cookies);
        if let Ok(header_val) = HeaderValue::from_str(&cookie_val) {
            response
                .headers_mut()
                .append(header::SET_COOKIE, header_val);
        }
    }

    response
}

#[cfg(test)]
mod tests {
    use super::needs_session_db;

    #[test]
    fn identity_routes_keep_session_db() {
        for path in [
            "/upload",
            "/upload/",
            "/upload/reserve",
            "/upload/direct/complete",
            "/api/quota",
            "/api/tus",
            "/api/tus/abc123",
            "/api/preflight",
            "/api/preflight/register",
            "/api/presence",
            "/api/device/ping",
            "/api/device/connected",
            "/api/pair/generate",
            "/api/owned-files",
            "/api/client-files",
            "/api/client-files/migrate",
            "/api/fetch",
            "/api/fetch/job-1",
            "/file/abc123",
            "/file/abc123/renew",
            "/file/abc123/delete",
            "/file/abc123/rename",
        ] {
            assert!(needs_session_db(path), "{path} must keep session DB");
        }
    }

    #[test]
    fn public_routes_skip_session_db() {
        for path in [
            "/",
            "/api/health",
            "/api/config",
            "/api/ip",
            "/api/openapi.json",
            "/api/announcement",
            "/api/ban-status",
            "/api/fetch/services",
            "/api/validate-host",
            "/api/register",
            "/api/report",
            "/api/gateway/params/abc",
            "/file/abc123/info",
            "/file/abc123/unlock",
            "/file/abc123/content",
            "/internal/file/abc/status",
            "/internal/alias/old",
            "/internal/ban-snapshot",
            "/api/admin/login",
            "/api/admin/files",
            "/static/app.js",
            "/definitely-not-a-route",
        ] {
            assert!(!needs_session_db(path), "{path} should skip session DB");
        }
    }
}
