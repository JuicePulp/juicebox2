use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use juiceutils::host::normalize_host;
use serde::{Deserialize, Serialize};

use crate::state::AppState;

const NODE_CACHE_TTL: Duration = Duration::from_secs(30);
const NODE_FETCH_TIMEOUT: Duration = Duration::from_secs(2);

/// Cached node list keyed by backend URL.
pub type HostNodesCache = Mutex<HashMap<String, (Vec<HostNode>, Instant)>>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostNode {
    pub name: String,
    pub url: String,
    pub region: String,
    #[serde(default = "default_host_kind")]
    pub kind: String,
    /// First-party node; false for community-run nodes.
    #[serde(default)]
    pub official: bool,
}

fn default_host_kind() -> String {
    String::from("storage")
}

const OFFICIAL_DEFAULTS: &[(&str, &str, &str, &str)] = &[
    ("Europe-1", "https://f-eu1.juicey.dev", "Europe", "storage"),
    ("Europe-2", "https://f-eu2.juicey.dev", "Europe", "storage"),
    (
        "US-1",
        "https://f-us1.juicey.dev",
        "United States",
        "storage",
    ),
];

// Entries are comma-separated `name|url|region|kind`; bad URLs are dropped.
fn parse_env_list(raw: Option<String>, official: bool) -> Vec<HostNode> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in raw.split(',') {
        let mut parts = entry.split('|').map(str::trim);
        let name = parts.next().unwrap_or("");
        let url = parts.next().unwrap_or("");
        let region = parts.next().unwrap_or("").to_owned();
        let kind = parts.next().unwrap_or("").to_owned();
        let Some(base) = normalize_host(url) else {
            continue;
        };
        out.push(HostNode {
            name: if name.is_empty() {
                base.clone()
            } else {
                name.to_owned()
            },
            url: base,
            region,
            kind: if kind == "router" {
                kind
            } else {
                default_host_kind()
            },
            official,
        });
    }
    out
}

// Dedupe by URL so env-supplied hosts cannot shadow built-ins.
fn merge_nodes(base: Vec<HostNode>, extra: Vec<HostNode>) -> Vec<HostNode> {
    let mut seen: Vec<String> = base.iter().map(|node| node.url.clone()).collect();
    let mut out = base;
    for node in extra {
        if seen.iter().any(|url| url == &node.url) {
            continue;
        }
        seen.push(node.url.clone());
        out.push(node);
    }
    out
}

pub fn official_nodes() -> Vec<HostNode> {
    let base: Vec<HostNode> = OFFICIAL_DEFAULTS
        .iter()
        .map(|(name, url, region, kind)| HostNode {
            name: (*name).to_owned(),
            url: (*url).to_owned(),
            region: (*region).to_owned(),
            kind: (*kind).to_owned(),
            official: true,
        })
        .collect();
    let extra = juiceutils::config::optional_secret("PUBLIC_OFFICIAL_HOSTS")
        .or_else(|| juiceutils::config::optional_secret("JUICEFRONT_OFFICIAL_HOSTS"));
    merge_nodes(base, parse_env_list(extra, true))
}

pub fn unofficial_nodes() -> Vec<HostNode> {
    let extra = juiceutils::config::optional_secret("PUBLIC_UNOFFICIAL_HOSTS")
        .or_else(|| juiceutils::config::optional_secret("JUICEFRONT_UNOFFICIAL_HOSTS"));
    merge_nodes(Vec::new(), parse_env_list(extra, false))
}

/// Admin-managed list from juiceback's `/api/hosts`, cached for 30s.
/// `None` means the backend was unreachable, so callers fall back to the
/// built-in defaults plus env overrides.
pub async fn fetch_nodes(state: &AppState) -> Option<Vec<HostNode>> {
    let key = state.config.juiceback_url.clone();
    if let Ok(cache) = state.host_nodes_cache.lock()
        && let Some((cached, at)) = cache.get(&key)
        && at.elapsed() < NODE_CACHE_TTL
    {
        return Some(cached.clone());
    }

    let fetched = async {
        let response = tokio::time::timeout(
            NODE_FETCH_TIMEOUT,
            state
                .http
                .get(format!("{}/api/hosts", state.config.juiceback_url))
                .send(),
        )
        .await
        .ok()?
        .ok()?;
        if !response.status().is_success() {
            return None;
        }
        tokio::time::timeout(NODE_FETCH_TIMEOUT, response.json::<Vec<HostNode>>())
            .await
            .ok()?
            .ok()
    }
    .await;

    match fetched {
        Some(nodes) => {
            if let Ok(mut cache) = state.host_nodes_cache.lock() {
                cache.insert(key, (nodes.clone(), Instant::now()));
            }
            Some(nodes)
        }
        None => state
            .host_nodes_cache
            .lock()
            .ok()
            .and_then(|cache| cache.get(&key).map(|(nodes, _)| nodes.clone())),
    }
}
