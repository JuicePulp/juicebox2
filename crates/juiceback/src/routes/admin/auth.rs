use std::sync::Arc;

use axum::{
    Form,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Json, Response},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::common::{ADMIN_COOKIE_NAME, AdminUser};
use crate::{auth, db, error::AppError, state::AppState, utils::ClientIp};

/// Failed attempts per `(username, client IP hash)` before a `LOCKOUT_SECS`
/// lockout.
const MAX_FAILURES: u32 = 5;
const LOCKOUT_SECS: i64 = 600;

/// A precomputed Argon2id hash with the same parameters as real admin hashes.
/// Used for unknown usernames so verification always costs the same amount of
/// time; otherwise a missing account returns noticeably faster and reveals
/// which admin names exist.
fn dummy_hash() -> &'static str {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DUMMY.get_or_init(|| {
        auth::hash_password("juicebox-login-timing-equalization-dummy-password")
            .expect("dummy Argon2 hash must be valid")
    })
}

#[derive(Deserialize, ToSchema)]
pub struct LoginRequest {
    pub username: String,

    pub password: String,
}

#[derive(Serialize, ToSchema)]
pub struct LoginResponse {
    pub username: String,
}

#[derive(Serialize, ToSchema)]
pub struct CheckResponse {
    pub ok: bool,

    pub username: String,
}

#[utoipa::path(
    get,
    post,
    path = "/api/admin/logout",
    responses(
        (status = 302, description = "Redirects to /admin/login and clears the JWT cookie"),
    ),
    security(),
    tag = "Admin",
)]
pub async fn logout_handler(State(state): State<Arc<AppState>>) -> Response {
    let cookie =
        crate::cookies::header(ADMIN_COOKIE_NAME, "", 0, true, state.config.secure_cookies);
    (
        StatusCode::FOUND,
        [
            (header::LOCATION, "/admin/login"),
            (header::SET_COOKIE, cookie.as_str()),
        ],
    )
        .into_response()
}

/// Lockout and delay do not reveal whether the account exists.
#[utoipa::path(
    post,
    path = "/api/admin/login",
    request_body(content_type = "application/x-www-form-urlencoded", content = inline(LoginRequest), description = "Admin username and password"),
    responses(
        (status = 200, description = "Login successful, sets JWT cookie", body = LoginResponse),
        (status = 401, description = "Invalid credentials"),
        (status = 429, description = "Rate limit exceeded"),
    ),
    tag = "Admin",
)]
pub async fn login_handler(
    State(state): State<Arc<AppState>>,
    axum::extract::Extension(client_ip): axum::extract::Extension<ClientIp>,
    Form(form): Form<LoginRequest>,
) -> Result<Response, AppError> {
    let username = form.username.trim().to_lowercase();
    if username.is_empty() || form.password.is_empty() {
        return Err(AppError::BadRequest(
            "username and password are required".into(),
        ));
    }

    let username_for_lockout = username.clone();
    let ip_hash = crate::utils::hash_ip_for_ban(&client_ip.0.to_string(), &state.config.ip_pepper);
    let ip_hash_for_lockout = ip_hash.clone();
    let failed_count = state
        .db_call("count_failed_logins", move |db| {
            db::count_failed_logins_for_ip(
                db,
                &username_for_lockout,
                &ip_hash_for_lockout,
                LOCKOUT_SECS,
            )
        })
        .await
        // Fail open on a failed count read; the credential check still gates.
        .unwrap_or(0);

    if failed_count >= MAX_FAILURES {
        tracing::warn!(
            "admin login: account (username len={}) is locked out ({failed_count} failures in {LOCKOUT_SECS}s)",
            username.len()
        );
        return Err(AppError::TooManyRequests(
            "account temporarily locked due to too many failed attempts".into(),
        ));
    }
    if failed_count > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(
            200_u64.saturating_mul(1_u64 << failed_count.min(4)),
        ))
        .await;
    }

    let username_for_db = username.clone();
    let user = state
        .db_call("get_admin_by_username", move |db| {
            db::get_admin_by_username(db, &username_for_db)
        })
        .await?;
    // Always run an Argon2 verification, even for an unknown username, so
    // timing does not reveal which accounts exist. Record failures for unknown
    // users too, so lockout behaves identically for both cases.
    let hash = user
        .as_ref()
        .map(|user| user.password_hash.clone())
        .unwrap_or_else(|| dummy_hash().to_owned());
    let password = form.password.clone();
    let valid = tokio::task::spawn_blocking(move || auth::verify_password(&password, &hash))
        .await
        .map_err(|_| AppError::Internal("password verification task panicked".into()))?
        .map_err(AppError::Internal)?;
    let valid = user.is_some() && valid;

    if !valid {
        let uname = username.clone();
        let failed_ip_hash = ip_hash.clone();
        state
            .db_call("insert_failed_login", move |db| {
                db::insert_failed_login_for_ip(db, &uname, &failed_ip_hash)
            })
            .await?;
        return Err(AppError::Unauthorized("invalid credentials".into()));
    }
    // `valid` is false when the account was missing, so a successful login
    // always has a user here.
    let user = user.expect("valid login implies an existing admin user");

    let uname = username.clone();
    let success_ip_hash = ip_hash.clone();
    state
        .db_call("delete_failed_logins", move |db| {
            db::delete_failed_logins_for_ip(db, &uname, &success_ip_hash)
        })
        .await?;

    let username2 = user.username.clone();
    let secret = state.config.jwt_secret.clone();
    let token = tokio::task::spawn_blocking(move || auth::create_jwt(&username2, &secret))
        .await
        .map_err(|_| AppError::Internal("jwt signing task panicked".into()))?
        .map_err(AppError::Internal)?;

    let cookie = crate::cookies::header(
        ADMIN_COOKIE_NAME,
        &token,
        crate::constants::ADMIN_JWT_COOKIE_MAX_AGE_SECS,
        true,
        state.config.secure_cookies,
    );

    let body = Json(LoginResponse {
        username: user.username,
    });

    Ok((StatusCode::OK, [(header::SET_COOKIE, cookie)], body).into_response())
}

#[utoipa::path(
    get,
    path = "/api/admin/check",
    responses(
        (status = 200, description = "JWT is valid", body = CheckResponse),
        (status = 401, description = "Not authenticated or invalid token"),
    ),
    security(),
    tag = "Admin",
)]
pub async fn check_handler(admin: AdminUser) -> Result<Json<CheckResponse>, AppError> {
    Ok(Json(CheckResponse {
        ok: true,
        username: admin.claims.sub,
    }))
}
