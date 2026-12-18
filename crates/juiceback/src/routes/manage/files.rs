use std::sync::Arc;

use axum::{
    Form, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    auth::InternalApiKey,
    db,
    db::FileRecord,
    error::AppError,
    routes::{UserId, noscript, upload::sanitize_filename},
    state::AppState,
    utils::constant_time_eq,
};

/// `token` is accepted but ownership comes from the session.
#[derive(Deserialize)]
pub struct RenameForm {
    pub token: String,
    pub custom_id: String,
    #[serde(default)]
    pub filename: Option<String>,
}

fn requested_filename(raw: Option<String>) -> Option<String> {
    raw.map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .map(|name| sanitize_filename(&name))
}

/// `delete_token` only for proven owners; timestamps in Unix seconds.
#[derive(Serialize, ToSchema)]
pub struct FileInfoResponse {
    pub id: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub uploaded_at: i64,
    pub expires_at: i64,
    pub url: String,
    pub raw_url: String,
    pub download_url: String,
    #[serde(default)]
    pub delete_token: String,
    pub storage_host: Option<String>,
    pub status: String,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub is_encrypted: bool,
}

impl FileInfoResponse {
    #[must_use]
    pub fn from_record(
        record: FileRecord,
        config: &crate::config::Config,
        include_token: bool,
    ) -> Self {
        let (url, raw_url, download_url) = crate::utils::share_links(
            config,
            record.storage_host.as_deref(),
            &record.id,
            &record.filename,
        );
        let protected = record.is_protected();
        let is_encrypted = record.is_encrypted;
        let delete_token = if include_token {
            record.delete_token.clone()
        } else {
            String::new()
        };
        Self {
            id: record.id,
            filename: record.filename,
            size_bytes: record.size_bytes,
            mime_type: record.mime_type,
            uploaded_at: record.uploaded_at,
            expires_at: record.expires_at,
            url,
            raw_url,
            download_url,
            delete_token,
            storage_host: record.storage_host,
            status: record.status,
            protected,
            is_encrypted,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct RenewResponse {
    pub id: String,
    pub url: String,
    pub raw_url: String,
    pub download_url: String,
    pub filename: String,
    pub expires_at: i64,
    pub custom: bool,
}

/// Omitted or empty means a random 8-character id. `filename` keeps the
/// current name when omitted or blank.
#[derive(Deserialize, ToSchema, Default)]
pub struct RenewRequest {
    pub custom_id: Option<String>,
    pub filename: Option<String>,
}

#[utoipa::path(
    get,
    path = "/file/{id}/info",
    params(
        ("id" = String, Path, description = "The file ID"),
    ),
    responses(
        (status = 200, description = "File metadata", body = FileInfoResponse),
        (status = 404, description = "File not found"),
        (status = 410, description = "File has expired"),
    ),
    tag = "Files",
)]
/// Resolves aliases so a retired id still answers; never returns the delete
/// token.
#[tracing::instrument(skip_all)]
pub async fn file_info_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(HeaderMap, Json<FileInfoResponse>), AppError> {
    let id2 = id.clone();
    let record = state
        .db_call("resolve_file_info", move |db| {
            let resolved = db::resolve_alias(db, &id2)?.unwrap_or_else(|| id2.clone());
            db::get_file(db, &resolved)
        })
        .await?
        .ok_or(AppError::NotFound)?;

    let now = chrono::Utc::now().timestamp();
    if record.expires_at < now {
        return Err(AppError::Gone);
    }

    let mut headers = HeaderMap::new();
    headers.insert(
        "cache-control",
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok((
        headers,
        Json(FileInfoResponse::from_record(record, &state.config, false)),
    ))
}

#[utoipa::path(
    post,
    path = "/file/{id}/delete",
    params(
        ("id" = String, Path, description = "The file ID"),
    ),
    request_body(content_type = "application/x-www-form-urlencoded", description = "Form with a 'token' field containing the delete token"),
    responses(
        (status = 302, description = "Redirects to /files?deleted={id}"),
        (status = 403, description = "Invalid delete token"),
        (status = 404, description = "File not found"),
    ),
    tag = "Files",
)]
/// Authorization is session ownership only.
pub async fn delete_file_form_handler(
    State(state): State<Arc<AppState>>,
    UserId(user_id): UserId,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(_params): Form<noscript::DeleteRequest>,
) -> Result<Response, AppError> {
    delete_file_inner(&state, &user_id, &id, None).await?;
    crate::quota::notify_quota_updated(&state, &user_id);
    let mut response = Redirect::to(&format!("/files?deleted={id}")).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        noscript::remove_file_cookie_header(&headers, &id),
    );
    Ok(response)
}

/// Session ownership or matching token.
async fn delete_file_inner(
    state: &Arc<AppState>,
    user_id: &str,
    id: &str,
    compatibility_token: Option<&str>,
) -> Result<(), AppError> {
    let id2 = id.to_string();
    let record = state
        .db_call("get_file", move |db| db::get_file(db, &id2))
        .await?
        .ok_or(AppError::NotFound)?;

    let uid = user_id.to_string();
    let owned_id = id.to_string();
    let owned = state
        .db_call("client_owns_file", move |db| {
            db::client_owns_file(db, &uid, &owned_id)
        })
        .await?;
    let token_valid =
        compatibility_token.is_some_and(|token| constant_time_eq(&record.delete_token, token));
    if !owned && !token_valid {
        return Err(AppError::Forbidden(
            "file is not owned by this session".into(),
        ));
    }

    if !super::lifecycle::delete_file_everywhere(state, &record, "manage").await? {
        return Err(AppError::NotFound);
    }

    Ok(())
}

#[utoipa::path(
    delete,
    path = "/file/{id}",
    params(
        ("id" = String, Path, description = "The file ID"),
    ),
    request_body(content_type = "application/json", content = inline(serde_json::Value), description = "Set the x-delete-token header instead of a body"),
    responses(
        (status = 204, description = "File deleted"),
        (status = 403, description = "Invalid delete token"),
        (status = 404, description = "File not found"),
    ),
    tag = "Files",
)]
/// Session ownership or the `x-delete-token` header.
pub async fn delete_file_handler(
    State(state): State<Arc<AppState>>,
    UserId(user_id): UserId,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<(HeaderMap, StatusCode), AppError> {
    let token = headers
        .get(juiceproto::headers::DELETE_TOKEN)
        .and_then(|v| v.to_str().ok());

    delete_file_inner(&state, &user_id, &id, token).await?;
    crate::quota::notify_quota_updated(&state, &user_id);

    let mut out = HeaderMap::new();
    out.insert(
        axum::http::header::SET_COOKIE,
        crate::routes::noscript::remove_file_cookie_header(&headers, &id),
    );
    Ok((out, StatusCode::NO_CONTENT))
}

#[utoipa::path(
    post,
    path = "/file/{id}/renew",
    params(
        ("id" = String, Path, description = "The current file ID"),
    ),
    request_body(content = RenewRequest, description = "Optional custom_id, filename, and x-delete-token header"),
    responses(
        (status = 200, description = "File ID renewed", body = RenewResponse),
        (status = 400, description = "Invalid custom ID"),
        (status = 403, description = "Invalid delete token"),
        (status = 404, description = "File not found"),
        (status = 409, description = "Custom ID already taken"),
        (status = 410, description = "File has expired"),
    ),
    tag = "Files",
)]
/// A failed host rename rolls the db swap back.
pub async fn renew_file_id_handler(
    State(state): State<Arc<AppState>>,
    UserId(user_id): UserId,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<RenewRequest>>,
) -> Result<(HeaderMap, Json<RenewResponse>), AppError> {
    let token = headers
        .get(juiceproto::headers::DELETE_TOKEN)
        .and_then(|v| v.to_str().ok());
    let id2 = id.clone();
    let record = state
        .db_call("get_file", move |db| db::get_file(db, &id2))
        .await?
        .ok_or(AppError::NotFound)?;

    let now = chrono::Utc::now().timestamp();
    if record.expires_at < now {
        return Err(AppError::Gone);
    }

    let owner = user_id.clone();
    let owner_file = id.clone();
    let owned = state
        .db_call("client_owns_file", move |db| {
            db::client_owns_file(db, &owner, &owner_file)
        })
        .await?;
    let token_valid = token.is_some_and(|token| constant_time_eq(&record.delete_token, token));
    if !owned && !token_valid {
        return Err(AppError::Forbidden(
            "file is not owned by this session".into(),
        ));
    }

    let request = body.map(|Json(request)| request).unwrap_or_default();
    let filename = requested_filename(request.filename);
    let effective_filename = filename.clone().unwrap_or_else(|| record.filename.clone());
    let custom_id_raw = request.custom_id.unwrap_or_default();

    let (new_id, is_custom) = super::lifecycle::pick_new_id(&state, &custom_id_raw, &id).await?;

    if new_id == id {
        if let Some(name) = filename {
            let file_id = id.clone();
            let renamed = state
                .db_call("set_filename", move |db| {
                    db::set_filename(db, &file_id, &name)
                })
                .await?;
            if !renamed {
                return Err(AppError::NotFound);
            }
        }
    } else {
        let updated = super::lifecycle::swap_ids_transactional(
            &state,
            &user_id,
            &id,
            &new_id,
            filename.clone(),
        )
        .await?;

        if !updated {
            return Err(AppError::NotFound);
        }

        super::lifecycle::rename_on_host_with_rollback(
            &state,
            &id,
            &new_id,
            record.storage_host.as_deref(),
            &record.delete_token,
            &record.filename,
        )
        .await?;
    }

    let (url, raw_url, download_url) = crate::utils::share_links(
        &state.config,
        record.storage_host.as_deref(),
        &new_id,
        &effective_filename,
    );

    crate::cloudflare::purge_file(&state.config, &record);

    tracing::info!(
        "renew: old_id={} new_id={} custom={} renamed={}",
        id,
        new_id,
        is_custom,
        effective_filename != record.filename
    );

    let mut headers_out = HeaderMap::new();
    headers_out.insert(
        header::SET_COOKIE,
        noscript::rename_file_cookie_header(&headers, &id, &new_id, &record.delete_token),
    );
    Ok((
        headers_out,
        Json(RenewResponse {
            id: new_id,
            url,
            raw_url,
            download_url,
            filename: effective_filename,
            expires_at: record.expires_at,
            custom: is_custom,
        }),
    ))
}

/// No token fallback; requires session ownership.
pub async fn rename_file_form_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    UserId(user_id): UserId,
    Path(id): Path<String>,
    Form(form): Form<RenameForm>,
) -> Result<Response, AppError> {
    let id2 = id.clone();
    let record = state
        .db_call("get_file", move |db| db::get_file(db, &id2))
        .await?
        .ok_or(AppError::NotFound)?;

    let now = chrono::Utc::now().timestamp();
    if record.expires_at < now {
        return Err(AppError::Gone);
    }

    let owner = user_id.clone();
    let owner_file = id.clone();
    let owned = state
        .db_call("client_owns_file", move |db| {
            db::client_owns_file(db, &owner, &owner_file)
        })
        .await?;
    if !owned {
        return Err(AppError::Forbidden(
            "file is not owned by this session".into(),
        ));
    }

    let RenameForm {
        custom_id,
        filename,
        ..
    } = form;
    let filename = requested_filename(filename);
    let (new_id, _) = super::lifecycle::pick_new_id(&state, &custom_id, &id).await?;

    if new_id == id {
        if let Some(name) = filename {
            let file_id = id.clone();
            let renamed = state
                .db_call("set_filename", move |db| {
                    db::set_filename(db, &file_id, &name)
                })
                .await?;
            if !renamed {
                return Err(AppError::NotFound);
            }
        }
    } else {
        let updated = super::lifecycle::swap_ids_transactional(
            &state,
            &user_id,
            &id,
            &new_id,
            filename.clone(),
        )
        .await?;

        if !updated {
            return Err(AppError::NotFound);
        }

        super::lifecycle::rename_on_host_with_rollback(
            &state,
            &id,
            &new_id,
            record.storage_host.as_deref(),
            &record.delete_token,
            &record.filename,
        )
        .await?;
    }

    let cookie_hdr =
        noscript::rename_file_cookie_header(&headers, &id, &new_id, &record.delete_token);

    tracing::info!("renamed {id} -> {new_id} via rename form");
    let mut response = Redirect::to("/files?renamed=1").into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, cookie_hdr);
    Ok(response)
}

pub async fn resolve_alias_handler(
    State(state): State<Arc<AppState>>,
    _key: InternalApiKey,
    Path(old_id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    let old_id2 = old_id.clone();
    let resolved = state
        .db_call("resolve_alias", move |db| db::resolve_alias(db, &old_id2))
        .await?;

    match resolved {
        Some(new_id) if new_id != old_id => {
            let id = new_id.clone();
            let record = state
                .db_call("get_file", move |db| db::get_file(db, &id))
                .await?;
            if let Some(rec) = record {
                let (url, raw_url, download_url) = crate::utils::share_links(
                    &state.config,
                    rec.storage_host.as_deref(),
                    &new_id,
                    &rec.filename,
                );
                Ok(Json(serde_json::json!({
                    "new_id": new_id,
                    "url": url,
                    "raw_url": raw_url,
                    "download_url": download_url,
                })))
            } else {
                Err(AppError::NotFound)
            }
        }
        _ => Err(AppError::NotFound),
    }
}
