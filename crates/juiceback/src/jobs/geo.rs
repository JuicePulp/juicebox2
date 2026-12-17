use std::{sync::Arc, time::Duration};

use crate::{db, state::AppState};

/// The free tiers that support HTTPS are per-address; keep each sweep small so
/// the provider's monthly quota lasts.
const SWEEP_MAX_TARGETS: usize = 20;
/// Override with `GEO_IP_ENDPOINT`; only HTTPS endpoints are used.
const DEFAULT_GEO_ENDPOINT: &str = "https://ipwho.is";
const LOOKUP_TIMEOUT_SECS: u64 = 10;

/// Returns `None` for missing, malformed, or plaintext endpoints: decrypted IPs
/// must never be sent in the clear.
fn geo_endpoint() -> Option<String> {
    let raw = std::env::var("GEO_IP_ENDPOINT")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_GEO_ENDPOINT.to_string());
    let endpoint = raw.trim().trim_end_matches('/');
    match reqwest::Url::parse(endpoint) {
        Ok(url) if url.scheme() == "https" => Some(endpoint.to_string()),
        Ok(url) => {
            tracing::error!(
                "geo: refusing non-HTTPS endpoint {endpoint} (scheme {}); geolocation disabled",
                url.scheme()
            );
            None
        }
        Err(e) => {
            tracing::error!("geo: invalid GEO_IP_ENDPOINT {endpoint}: {e}; geolocation disabled");
            None
        }
    }
}

pub async fn run_geo_loop(state: Arc<AppState>) {
    let Some(endpoint) = geo_endpoint() else {
        return;
    };
    geo_sweep_once(&state, &endpoint).await;
    let mut ticker = tokio::time::interval(Duration::from_secs(60));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        geo_sweep_once(&state, &endpoint).await;
    }
}

struct Target {
    queue_id: Option<i64>,
    ip: String,
    ip_hash: String,
}

struct Location {
    country: String,
    region: String,
    city: String,
    lat: f64,
    lon: f64,
}

/// Only public addresses are sent to the third-party service.
fn is_routable(ip: &str) -> bool {
    match ip.parse::<std::net::IpAddr>() {
        Ok(addr) => crate::storage_client::is_public_ip(addr),
        Err(_) => false,
    }
}

/// Parses the ipwho.is response shape; `None` on failure or `success: false`.
fn parse_location(body: &serde_json::Value) -> Option<Location> {
    if body.get("success").and_then(serde_json::Value::as_bool) != Some(true) {
        return None;
    }
    let text = |key: &str| {
        body.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let coord = |key: &str| body.get(key).and_then(serde_json::Value::as_f64);
    Some(Location {
        country: text("country"),
        region: text("region"),
        city: text("city"),
        lat: coord("latitude")?,
        lon: coord("longitude")?,
    })
}

async fn lookup_ip(http: &reqwest::Client, endpoint: &str, ip: &str) -> Option<Location> {
    let response = http
        .get(format!("{endpoint}/{ip}"))
        .timeout(Duration::from_secs(LOOKUP_TIMEOUT_SECS))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: serde_json::Value = response.json().await.ok()?;
    parse_location(&body)
}

async fn geo_sweep_once(state: &Arc<AppState>, endpoint: &str) {
    let mut targets: Vec<Target> = Vec::new();

    let queued = state
        .db_call("geo_dequeue", move |db| {
            db::geo::dequeue_geo_batch(db, SWEEP_MAX_TARGETS as i64)
        })
        .await
        .unwrap_or_default();
    for row in queued {
        let plain = juiceutils::ip_crypt::decrypt_ip(&row.enc_ip, &state.config.ip_encryption_key);
        match plain {
            Some(ip) if is_routable(&ip) => targets.push(Target {
                queue_id: Some(row.id),
                ip,
                ip_hash: row.ip_hash,
            }),
            _ => {
                let id = row.id;
                let _ = state
                    .db_call("geo_drop", move |db| db::geo::delete_geo_queue(db, &[id]))
                    .await;
            }
        }
        if targets.len() >= SWEEP_MAX_TARGETS {
            break;
        }
    }

    if targets.len() < SWEEP_MAX_TARGETS {
        let enc_ips = state
            .db_call("geo_uploader_sample", move |db| {
                db::geo::uploader_ips_sample(db, 200)
            })
            .await
            .unwrap_or_default();
        let mut hashes: Vec<String> = Vec::new();
        let mut decoded: Vec<(String, String)> = Vec::new();
        for enc in enc_ips {
            if let Some(ip) =
                juiceutils::ip_crypt::decrypt_ip(&enc, &state.config.ip_encryption_key)
            {
                if !is_routable(&ip) {
                    continue;
                }
                let hash = juiceutils::ban::hash_ip_for_ban(&ip, &state.config.ip_pepper);
                hashes.push(hash.clone());
                decoded.push((ip, hash));
            }
        }
        let known = state
            .db_call("geo_known", move |db| {
                db::geo::known_geo_hashes(db, &hashes)
            })
            .await
            .unwrap_or_default();
        for (ip, hash) in decoded {
            if targets.len() >= SWEEP_MAX_TARGETS {
                break;
            }
            if known.contains(&hash) || targets.iter().any(|t| t.ip_hash == hash) {
                continue;
            }
            targets.push(Target {
                queue_id: None,
                ip,
                ip_hash: hash,
            });
        }
    }

    if targets.is_empty() {
        return;
    }
    tracing::info!("geo: resolving {} addresses", targets.len());

    let now = chrono::Utc::now().timestamp();
    let mut done_ids: Vec<i64> = Vec::new();
    let mut retry_ids: Vec<i64> = Vec::new();
    let mut resolved = 0usize;

    for t in &targets {
        let Some(location) = lookup_ip(&state.http, endpoint, &t.ip).await else {
            if let Some(id) = t.queue_id {
                retry_ids.push(id);
            }
            continue;
        };
        let hash = t.ip_hash.clone();
        let stored = state
            .db_call("geo_upsert", move |db| {
                db::geo::upsert_ip_location(
                    db,
                    &hash,
                    &location.country,
                    &location.region,
                    &location.city,
                    location.lat,
                    location.lon,
                    now,
                )
            })
            .await;
        match stored {
            Ok(()) => {
                resolved += 1;
                if let Some(id) = t.queue_id {
                    done_ids.push(id);
                }
            }
            Err(_) => {
                if let Some(id) = t.queue_id {
                    retry_ids.push(id);
                }
            }
        }
    }

    tracing::info!(
        "geo: sweep done: {resolved} resolved, {} retrying",
        retry_ids.len()
    );
    if !done_ids.is_empty() {
        let _ = state
            .db_call("geo_delete_done", move |db| {
                db::geo::delete_geo_queue(db, &done_ids)
            })
            .await;
    }
    if !retry_ids.is_empty() {
        let _ = state
            .db_call("geo_bump", move |db| {
                db::geo::bump_geo_attempts(db, &retry_ids)
            })
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ipwho_response() {
        let body = serde_json::json!({
            "ip": "8.8.8.8",
            "success": true,
            "country": "United States",
            "region": "California",
            "city": "San Jose",
            "latitude": 37.3393939,
            "longitude": -121.8949553
        });
        let location = parse_location(&body).unwrap();
        assert_eq!(location.country, "United States");
        assert_eq!(location.region, "California");
        assert_eq!(location.city, "San Jose");
        assert!((location.lat - 37.3393939).abs() < f64::EPSILON);
        assert!((location.lon + 121.8949553).abs() < f64::EPSILON);
    }

    #[test]
    fn rejects_failed_or_incomplete_response() {
        let failed = serde_json::json!({"success": false, "message": "reserved range"});
        assert!(parse_location(&failed).is_none());

        let missing_coords = serde_json::json!({"success": true, "country": "US"});
        assert!(parse_location(&missing_coords).is_none());
    }
}
