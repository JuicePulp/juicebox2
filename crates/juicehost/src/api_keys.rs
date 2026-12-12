//! Runtime refresh of the API keys managed in juiceback.
//!
//! juicehost keeps `JUICEHOST_API_KEY` as a bootstrap/fallback secret, but the
//! admin-managed list in juiceback overrides it whenever it is non-empty. The
//! list is fetched with the bootstrap key over the internal API.

use std::{sync::Arc, time::Duration};

use crate::state::AppState;

/// How often the override list is re-fetched; revocation takes effect within
/// one interval.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(30);

#[derive(serde::Deserialize)]
struct ApiKeysResponse {
    #[serde(default)]
    hashes: Vec<String>,
}

/// Starts the background refresher when a backend URL and a bootstrap key are
/// configured; otherwise juicehost keeps using its static key.
pub fn spawn_refresher(state: Arc<AppState>) {
    if state.backend_url.is_none() || state.api_key.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(REFRESH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            refresh_once(&state).await;
        }
    });
}

/// Fetches the active key hashes once. Failures keep the previous snapshot.
pub async fn refresh_once(state: &AppState) {
    let Some(backend_url) = state.backend_url.as_deref() else {
        return;
    };
    if state.api_key.is_empty() {
        return;
    }
    let url = format!("{}/internal/api-keys", backend_url.trim_end_matches('/'));
    let request = state
        .backend_client
        .get(url)
        .header(juiceproto::headers::HOST_API_KEY, &state.api_key);
    match request.send().await {
        Ok(response) if response.status().is_success() => {
            match response.json::<ApiKeysResponse>().await {
                Ok(body) => {
                    let count = body.hashes.len();
                    state.set_api_key_hashes(body.hashes);
                    tracing::debug!("api keys: refreshed {count} active key(s) from juiceback");
                }
                Err(error) => tracing::warn!("api keys: invalid refresh response: {error}"),
            }
        }
        Ok(response) => {
            tracing::warn!(status = %response.status(), "api keys: refresh rejected");
        }
        Err(error) => tracing::debug!("api keys: refresh failed: {error}"),
    }
}
