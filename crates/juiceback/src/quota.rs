use std::sync::Arc;

use serde::Serialize;
use utoipa::ToSchema;

use crate::{db, error::AppError, state::AppState, state::PresenceEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub struct QuotaSnapshot {
    /// Bytes currently stored for this user, including in-flight uploads.
    pub used_bytes: u64,
    /// Configured per-user limit in bytes. Zero when quota enforcement is disabled.
    pub limit_bytes: u64,
    /// Bytes left before new uploads are rejected. Zero when the quota is full or disabled.
    pub remaining_bytes: u64,
}

/// Unreserved in-flight TUS uploads owned by `user_id`.
///
/// Reserved TUS uploads already hold a `files` row (and `client_files` link), so
/// skipping them here avoids double-counting.
#[must_use]
pub fn in_flight_tus_bytes(state: &AppState, user_id: &str) -> u64 {
    state
        .tus
        .iter()
        .filter(|entry| entry.user_id == user_id && entry.reserve_id.is_none())
        .fold(0_u64, |acc, entry| acc.saturating_add(entry.total_length))
}

#[must_use]
pub fn quota_exceeded_error(remaining_bytes: u64, limit_bytes: u64) -> AppError {
    let remaining = juiceutils::size::format_size(
        remaining_bytes,
        juiceutils::size::SizeStyle::Compact,
    );
    let limit = juiceutils::size::format_size(limit_bytes, juiceutils::size::SizeStyle::Compact);
    let message = if remaining_bytes == 0 {
        format!(
            "Your storage quota is full (0 B remaining of {limit}). Delete some files before uploading again."
        )
    } else {
        format!(
            "This upload would exceed your storage quota. You have {remaining} remaining of {limit}."
        )
    };
    AppError::QuotaExceeded(message)
}

/// Returns the used, limit, and remaining bytes for one user.
///
/// # Errors
///
/// Returns an error when the database query fails.
pub async fn user_quota_snapshot(
    state: &Arc<AppState>,
    user_id: &str,
    exclude_file_id: Option<&str>,
) -> Result<QuotaSnapshot, AppError> {
    let limit_bytes = state.config.storage_quota_bytes;
    let uid = user_id.to_owned();
    let exclude = exclude_file_id.map(str::to_owned);
    let now = chrono::Utc::now().timestamp();
    let db_used = state
        .db_call("user_used_bytes", move |db| {
            db::user_used_bytes(db, &uid, now, exclude.as_deref())
        })
        .await?;
    let used_bytes = db_used.saturating_add(in_flight_tus_bytes(state, user_id));
    let remaining_bytes = limit_bytes.saturating_sub(used_bytes);
    Ok(QuotaSnapshot {
        used_bytes,
        limit_bytes,
        remaining_bytes,
    })
}

/// Returns `Ok(None)` when quota enforcement is disabled
/// (`storage_quota_bytes == 0`).
///
/// # Errors
///
/// Returns a quota error when no space remains, or a database error.
pub async fn remaining_quota_for_upload(
    state: &Arc<AppState>,
    user_id: &str,
    exclude_file_id: Option<&str>,
) -> Result<Option<u64>, AppError> {
    if state.config.storage_quota_bytes == 0 {
        return Ok(None);
    }
    let snap = user_quota_snapshot(state, user_id, exclude_file_id).await?;
    if snap.remaining_bytes == 0 {
        return Err(quota_exceeded_error(0, snap.limit_bytes));
    }
    Ok(Some(snap.remaining_bytes))
}

/// Rejects the upload when it would push the user past the quota.
///
/// # Errors
///
/// Returns a quota error when the size exceeds the remaining quota, or a
/// database error.
pub async fn check_quota_for_size(
    state: &Arc<AppState>,
    user_id: &str,
    additional_bytes: u64,
    exclude_file_id: Option<&str>,
) -> Result<(), AppError> {
    if state.config.storage_quota_bytes == 0 {
        return Ok(());
    }
    let snap = user_quota_snapshot(state, user_id, exclude_file_id).await?;
    let exceeds = if additional_bytes == 0 {
        snap.used_bytes >= snap.limit_bytes
    } else {
        snap.used_bytes.saturating_add(additional_bytes) > snap.limit_bytes
    };
    if exceeds {
        return Err(quota_exceeded_error(snap.remaining_bytes, snap.limit_bytes));
    }
    Ok(())
}

/// Looks up the users linked to `file_ids` so callers can notify them after
/// deleting files. Empty when quota enforcement is off.
pub async fn quota_users_for_file_ids(state: &Arc<AppState>, file_ids: &[String]) -> Vec<String> {
    if state.config.storage_quota_bytes == 0 || file_ids.is_empty() {
        return Vec::new();
    }
    let ids = file_ids.to_vec();
    state
        .db_call("client_keys_for_files", move |db| {
            db::client_keys_for_files(db, &ids)
        })
        .await
        .unwrap_or_default()
}

pub fn notify_quota_updated_users(state: &Arc<AppState>, users: &[String]) {
    for user_id in users {
        notify_quota_updated(state, user_id);
    }
}

/// Pushes a live `quota_updated` SSE event when the user has an active presence
/// listener; no-ops otherwise so mutations without open tabs incur no DB cost.
pub fn notify_quota_updated(state: &Arc<AppState>, user_id: &str) {
    if state.config.storage_quota_bytes == 0 || !state.presence_listeners.contains_key(user_id) {
        return;
    }
    let state = Arc::clone(state);
    let uid = user_id.to_owned();
    tokio::spawn(async move {
        let Ok(snap) = user_quota_snapshot(&state, &uid, None).await else {
            return;
        };
        if let Some(tx) = state.presence_listeners.get(&uid) {
            let _ = tx.send(PresenceEvent::QuotaUpdated {
                used_bytes: snap.used_bytes,
                limit_bytes: snap.limit_bytes,
                remaining_bytes: snap.remaining_bytes,
            });
        }
    });
}
