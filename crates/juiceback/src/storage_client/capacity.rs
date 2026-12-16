//! Capacity-aware upload host selection.
//!
//! Reserve endpoints must not hand out tickets for a host that is already at
//! its reserve, otherwise clients push bytes directly and get a 507 halfway
//! through. When the requested/default host cannot fit the upload, ask the
//! router for another healthy node that can.

use std::{sync::Arc, time::Duration};

use juiceproto::config::HostConfigResponse;

use super::check_storage_host;
use crate::{error::AppError, state::AppState};

const PROBE_TIMEOUT_MS: u64 = 1_500;

/// Returns true when `host` can hold both the upload parts and the concat
/// target. Community hosts are left alone; we can only reliably probe hosts
/// owned by this deployment.
pub(crate) async fn host_fits(
    state: &Arc<AppState>,
    host: &str,
    size_bytes: u64,
    ttl_hours: Option<f64>,
) -> bool {
    if !state.is_official_host(host) {
        return true;
    }
    let base = host.trim_end_matches('/');
    let timeout = Duration::from_millis(PROBE_TIMEOUT_MS);

    let Ok(storage_response) = state
        .http
        .get(format!("{base}/api/storage"))
        .timeout(timeout)
        .send()
        .await
    else {
        return false;
    };
    if !storage_response.status().is_success() {
        return false;
    }
    let Ok(storage) = storage_response.json::<serde_json::Value>().await else {
        return false;
    };
    let free = storage
        .get("free_bytes")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let min_free = storage
        .get("min_free_bytes")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let usable = free.saturating_sub(min_free);
    if u128::from(size_bytes).saturating_mul(2) > u128::from(usable) {
        return false;
    }

    if let Ok(config_response) = state
        .http
        .get(format!("{base}/api/config"))
        .timeout(timeout)
        .send()
        .await
        && config_response.status().is_success()
        && let Ok(config) = config_response.json::<HostConfigResponse>().await
    {
        let hard_cap = config
            .max_file_size_hard_bytes
            .or(config.max_file_size_bytes);
        if hard_cap.is_some_and(|cap| size_bytes > cap) {
            return false;
        }
        if let (Some(ttl), Some(caps)) = (ttl_hours, config.max_file_size_by_ttl_hours)
            && let Some(cap) = caps.get(&juiceutils::size_scale::ttl_key(ttl))
            && size_bytes > *cap
        {
            return false;
        }
    }

    true
}

/// Picks a host that can actually hold the upload. If the requested/default
/// host is full, tries the router's upload target before giving up.
pub(crate) async fn resolve_capacity_host(
    state: &Arc<AppState>,
    requested: Option<&str>,
    size_bytes: u64,
    ttl_hours: Option<f64>,
) -> Result<Option<String>, AppError> {
    let requested = requested.map(str::trim).filter(|host| !host.is_empty());
    if let Some(host) = requested
        && host_fits(state, host, size_bytes, ttl_hours).await
    {
        return Ok(Some(host.to_owned()));
    }

    let mut router_bases: Vec<String> = Vec::new();
    if let Some(router) = state
        .config
        .router_base_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
    {
        let router = router.trim_end_matches('/');
        router_bases.push(format!("{router}/upload-target"));
        router_bases.push(format!("{router}/router/upload-target"));
    }
    let backend_origin = state.config.juiceback_origin.trim().trim_end_matches('/');
    if !backend_origin.is_empty() {
        router_bases.push(format!("{backend_origin}/router/upload-target"));
    }
    let public_base = state.config.public_base_url.trim().trim_end_matches('/');
    if !public_base.is_empty() {
        router_bases.push(format!("{public_base}/router/upload-target"));
    }

    for base in router_bases {
        let mut url = base;
        let mut params = Vec::new();
        if size_bytes > 0 {
            params.push(format!("size={size_bytes}"));
        }
        if let Some(ttl) = ttl_hours.filter(|ttl| *ttl > 0.0) {
            params.push(format!("ttl_hours={ttl}"));
        }
        if !params.is_empty() {
            url.push('?');
            url.push_str(&params.join("&"));
        }

        if let Ok(response) = state
            .http
            .get(url)
            .timeout(Duration::from_millis(PROBE_TIMEOUT_MS))
            .send()
            .await
            && response.status().is_success()
            && let Ok(data) = response.json::<serde_json::Value>().await
            && let Some(target) = data.get("url").and_then(serde_json::Value::as_str)
            && let Ok(checked) = check_storage_host(target, state.config.allow_private_fetch).await
            && host_fits(state, &checked, size_bytes, ttl_hours).await
        {
            return Ok(Some(checked));
        }
    }

    // No host was selected and the router offered no alternative; keep the
    // legacy default-host behavior instead of rejecting the upload.
    if requested.is_none() {
        return Ok(None);
    }
    Err(AppError::InsufficientStorage(
        "no storage host has room for this upload; try again later".into(),
    ))
}
