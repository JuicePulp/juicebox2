use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::Json,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::common::AdminUser;
use crate::{db, error::AppError, state::AppState};

#[derive(Serialize, ToSchema)]
pub struct AdminHostNodesResponse {
    pub items: Vec<db::HostNodeRecord>,
}

#[derive(Deserialize, ToSchema)]
pub struct HostNodeRequest {
    pub name: String,
    pub url: String,

    #[serde(default)]
    pub region: String,

    #[serde(default = "default_kind")]
    pub kind: String,

    #[serde(default)]
    pub official: bool,

    #[serde(default = "default_enabled")]
    pub enabled: bool,

    /// Optional outbound API key for this remote host. Omitted or blank on
    /// update keeps the existing key.
    #[serde(default)]
    pub api_key: Option<String>,
}

const fn default_enabled() -> bool {
    true
}

fn default_kind() -> String {
    "storage".to_string()
}

struct ValidatedNode {
    name: String,
    url: String,
    region: String,
    kind: String,
    official: bool,
    enabled: bool,
    api_key: Option<String>,
}

/// Trims and validates every field, normalizing the URL to `scheme://host`.
fn validate(payload: HostNodeRequest) -> Result<ValidatedNode, AppError> {
    let name = payload.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::BadRequest("name is required".into()));
    }
    if name.len() > 64 {
        return Err(AppError::BadRequest(
            "name must be 64 characters or fewer".into(),
        ));
    }

    let Some(url) = juiceutils::host::normalize_host(&payload.url) else {
        return Err(AppError::BadRequest(
            "url must be a valid http:// or https:// address".into(),
        ));
    };

    let region = payload.region.trim().to_string();
    if region.len() > 64 {
        return Err(AppError::BadRequest(
            "region must be 64 characters or fewer".into(),
        ));
    }

    let kind = payload.kind.trim().to_ascii_lowercase();
    let kind = if kind.is_empty() {
        default_kind()
    } else if kind == "storage" || kind == "router" {
        kind
    } else {
        return Err(AppError::BadRequest(
            "kind must be 'storage' or 'router'".into(),
        ));
    };

    let api_key = payload
        .api_key
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty());
    if let Some(key) = &api_key {
        if key.len() > 512 {
            return Err(AppError::BadRequest(
                "api_key must be 512 characters or fewer".into(),
            ));
        }
        if reqwest::header::HeaderValue::from_str(key).is_err() {
            return Err(AppError::BadRequest(
                "api_key contains invalid header characters".into(),
            ));
        }
    }

    Ok(ValidatedNode {
        name,
        url,
        region,
        kind,
        official: payload.official,
        enabled: payload.enabled,
        api_key,
    })
}

async fn ensure_url_available(
    state: &Arc<AppState>,
    url: &str,
    exclude_id: Option<i64>,
) -> Result<(), AppError> {
    let url = url.to_string();
    let exists = state
        .db_call("host_node_url_exists", move |db| {
            db::host_node_url_exists(db, &url, exclude_id)
        })
        .await?;
    if exists {
        return Err(AppError::Conflict(
            "a node with this URL already exists".into(),
        ));
    }
    Ok(())
}

#[utoipa::path(
    get,
    path = "/api/admin/host-nodes",
    responses(
        (status = 200, description = "All configured upload-picker nodes", body = AdminHostNodesResponse),
        (status = 401, description = "Not authenticated"),
    ),
    security(),
    tag = "Admin",
)]
pub async fn list_host_nodes_handler(
    _admin: AdminUser,
    State(state): State<Arc<AppState>>,
) -> Result<Json<AdminHostNodesResponse>, AppError> {
    let items = state
        .db_call("list_host_nodes", db::list_host_nodes)
        .await?;
    Ok(Json(AdminHostNodesResponse { items }))
}

#[utoipa::path(
    post,
    path = "/api/admin/host-nodes",
    request_body(content = HostNodeRequest, description = "Node to add"),
    responses(
        (status = 201, description = "Node created", body = db::HostNodeRecord),
        (status = 400, description = "Invalid node"),
        (status = 401, description = "Not authenticated"),
        (status = 409, description = "URL already exists"),
    ),
    security(),
    tag = "Admin",
)]
pub async fn create_host_node_handler(
    admin: AdminUser,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<HostNodeRequest>,
) -> Result<(StatusCode, Json<db::HostNodeRecord>), AppError> {
    let node = validate(payload)?;
    ensure_url_available(&state, &node.url, None).await?;
    let api_key = node.api_key.clone();

    let mut record = state
        .db_call("create_host_node", move |db| {
            db::create_host_node(
                db,
                &node.name,
                &node.url,
                &node.region,
                &node.kind,
                node.official,
                node.enabled,
            )
        })
        .await?;
    if let Some(key) = api_key {
        let id = record.id;
        state
            .db_call("set_host_node_api_key", move |db| {
                db::set_host_node_api_key(db, id, &key)
            })
            .await?;
        record = state
            .db_call("get_host_node", move |db| db::get_host_node(db, id))
            .await?
            .ok_or(AppError::NotFound)?;
    }

    if let Err(error) = state.refresh_trusted_host_nodes().await {
        tracing::warn!("failed to refresh trusted host nodes: {error}");
    }

    tracing::info!(
        "admin created host node id={} url={} by={}",
        record.id,
        record.url,
        admin.claims.sub
    );

    Ok((StatusCode::CREATED, Json(record)))
}

#[utoipa::path(
    put,
    path = "/api/admin/host-nodes/{id}",
    params(("id" = i64, Path, description = "Node id")),
    request_body(content = HostNodeRequest, description = "Replacement node values"),
    responses(
        (status = 200, description = "Node updated", body = db::HostNodeRecord),
        (status = 400, description = "Invalid node"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Node not found"),
        (status = 409, description = "URL already exists"),
    ),
    security(),
    tag = "Admin",
)]
pub async fn update_host_node_handler(
    admin: AdminUser,
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(payload): Json<HostNodeRequest>,
) -> Result<Json<db::HostNodeRecord>, AppError> {
    let node = validate(payload)?;
    ensure_url_available(&state, &node.url, Some(id)).await?;
    let api_key = node.api_key.clone();

    let updated = state
        .db_call("update_host_node", move |db| {
            db::update_host_node(
                db,
                id,
                &node.name,
                &node.url,
                &node.region,
                &node.kind,
                node.official,
                node.enabled,
            )
        })
        .await?;
    if updated.is_none() {
        return Err(AppError::NotFound);
    }
    if let Some(key) = api_key {
        state
            .db_call("set_host_node_api_key", move |db| {
                db::set_host_node_api_key(db, id, &key)
            })
            .await?;
    }
    let record = state
        .db_call("get_host_node", move |db| db::get_host_node(db, id))
        .await?
        .ok_or(AppError::NotFound)?;

    if let Err(error) = state.refresh_trusted_host_nodes().await {
        tracing::warn!("failed to refresh trusted host nodes: {error}");
    }

    tracing::info!(
        "admin updated host node id={id} url={} by={}",
        record.url,
        admin.claims.sub
    );

    Ok(Json(record))
}

#[utoipa::path(
    delete,
    path = "/api/admin/host-nodes/{id}",
    params(("id" = i64, Path, description = "Node id")),
    responses(
        (status = 204, description = "Node deleted"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Node not found"),
    ),
    security(),
    tag = "Admin",
)]
pub async fn delete_host_node_handler(
    admin: AdminUser,
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<StatusCode, AppError> {
    let deleted = state
        .db_call("delete_host_node", move |db| db::delete_host_node(db, id))
        .await?;
    if !deleted {
        return Err(AppError::NotFound);
    }

    if let Err(error) = state.refresh_trusted_host_nodes().await {
        tracing::warn!("failed to refresh trusted host nodes: {error}");
    }

    tracing::info!("admin deleted host node id={id} by={}", admin.claims.sub);

    Ok(StatusCode::NO_CONTENT)
}
