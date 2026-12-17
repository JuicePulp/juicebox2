mod common;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use juiceback::{auth, db, state::AppState};
use serde_json::{Value, json};
use tower::ServiceExt;

fn session_cookie(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| {
            let pair = value.split(';').next()?.trim();
            pair.starts_with("box_session=").then(|| pair.to_string())
        })
}

struct Reply {
    status: StatusCode,
    body: Value,
    cookie: Option<String>,
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    cookie: Option<&str>,
) -> Reply {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    let request = builder
        .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let cookie = session_cookie(response.headers());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    Reply {
        status,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        cookie,
    }
}

fn user_id_for_cookie(state: &AppState, cookie: &str) -> String {
    let token = cookie.trim_start_matches("box_session=");
    let hash = auth::session_token_hash(token);
    let conn = state.db.get().unwrap();
    conn.query_row(
        "SELECT user_id FROM sessions WHERE token_hash = ?1",
        [hash],
        |row| row.get(0),
    )
    .unwrap()
}

fn insert_ready_file(state: &AppState, owner: Option<&str>, size: i64) -> db::FileRecord {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let id = format!("pf{size}x{}", NEXT_ID.fetch_add(1, Ordering::Relaxed));
    let record = db::FileRecord::new(
        id,
        "preflight.bin".into(),
        "application/octet-stream".into(),
        size,
        format!("tok-{size}"),
        now,
        now + 3600,
        None,
        None,
    );
    let conn = state.db.get().unwrap();
    db::insert_file(&conn, &record).unwrap();
    if let Some(owner) = owner {
        db::add_client_file(&conn, owner, &record).unwrap();
    }
    record
}

const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[tokio::test]
async fn preflight_returns_only_same_users_live_file() {
    let state = common::test_state();
    let app = common::mock_router(std::sync::Arc::clone(&state));

    let first = send(
        &app,
        "POST",
        "/api/preflight",
        Some(json!({"sha256": HASH, "size": 1234})),
        None,
    )
    .await;
    assert_eq!(first.status, StatusCode::OK, "{:?}", first.body);
    assert_eq!(first.body["exists"], false);
    let cookie = first.cookie.expect("preflight bootstraps a session");
    let user = user_id_for_cookie(&state, &cookie);

    let record = insert_ready_file(&state, Some(&user), 1234);

    let register = send(
        &app,
        "POST",
        "/api/preflight/register",
        Some(json!({"sha256": HASH, "size": 1234, "id": record.id})),
        Some(&cookie),
    )
    .await;
    assert_eq!(register.status, StatusCode::OK, "{:?}", register.body);
    assert_eq!(register.body["recorded"], true);

    let hit = send(
        &app,
        "POST",
        "/api/preflight",
        Some(json!({"sha256": HASH, "size": 1234})),
        Some(&cookie),
    )
    .await;
    assert_eq!(hit.status, StatusCode::OK);
    assert_eq!(hit.body["exists"], true);
    assert_eq!(hit.body["id"], record.id);
    assert_eq!(hit.body["expires_at"], record.expires_at);
    assert_eq!(hit.body["protected"], false);
    assert!(hit.body["url"].as_str().is_some_and(|url| !url.is_empty()));
    assert!(
        hit.body["raw_url"]
            .as_str()
            .is_some_and(|url| !url.is_empty())
    );
    assert!(
        hit.body["download_url"]
            .as_str()
            .is_some_and(|url| !url.is_empty())
    );

    // A different session/user must never see the match.
    let other = send(
        &app,
        "POST",
        "/api/preflight",
        Some(json!({"sha256": HASH, "size": 1234})),
        None,
    )
    .await;
    assert_eq!(other.status, StatusCode::OK);
    assert_eq!(other.body["exists"], false);
    assert_ne!(other.cookie.as_deref(), Some(cookie.as_str()));

    // Size and hash are part of the key.
    let wrong_size = send(
        &app,
        "POST",
        "/api/preflight",
        Some(json!({"sha256": HASH, "size": 1235})),
        Some(&cookie),
    )
    .await;
    assert_eq!(wrong_size.body["exists"], false);
}

#[tokio::test]
async fn preflight_rejects_invalid_input_and_skips_dead_or_unowned_files() {
    let state = common::test_state();
    let app = common::mock_router(std::sync::Arc::clone(&state));

    let bad = send(
        &app,
        "POST",
        "/api/preflight",
        Some(json!({"sha256": "not-a-hash", "size": 1})),
        None,
    )
    .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);

    let first = send(
        &app,
        "POST",
        "/api/preflight",
        Some(json!({"sha256": HASH, "size": 99})),
        None,
    )
    .await;
    let cookie = first.cookie.expect("session");
    let user = user_id_for_cookie(&state, &cookie);

    // Not linked to the caller in client_files: registration is refused.
    let unowned = insert_ready_file(&state, None, 99);
    let register = send(
        &app,
        "POST",
        "/api/preflight/register",
        Some(json!({"sha256": HASH, "size": 99, "id": unowned.id})),
        Some(&cookie),
    )
    .await;
    assert_eq!(register.body["recorded"], false);

    // Expired files stop matching even though the index row remains.
    let expired = insert_ready_file(&state, Some(&user), 99);
    let register = send(
        &app,
        "POST",
        "/api/preflight/register",
        Some(json!({"sha256": HASH, "size": 99, "id": expired.id})),
        Some(&cookie),
    )
    .await;
    assert_eq!(register.body["recorded"], true);
    {
        let conn = state.db.get().unwrap();
        conn.execute(
            "UPDATE files SET expires_at = unixepoch() - 1 WHERE id = ?1",
            [&expired.id],
        )
        .unwrap();
    }
    let hit = send(
        &app,
        "POST",
        "/api/preflight",
        Some(json!({"sha256": HASH, "size": 99})),
        Some(&cookie),
    )
    .await;
    assert_eq!(hit.body["exists"], false);

    // Protected files are never handed back without their password.
    let protected = insert_ready_file(&state, Some(&user), 99);
    let register = send(
        &app,
        "POST",
        "/api/preflight/register",
        Some(json!({"sha256": HASH, "size": 99, "id": protected.id})),
        Some(&cookie),
    )
    .await;
    assert_eq!(register.body["recorded"], true);
    {
        let conn = state.db.get().unwrap();
        conn.execute(
            "UPDATE files SET password_hash = '$argon2id$hash' WHERE id = ?1",
            [&protected.id],
        )
        .unwrap();
    }
    let hit = send(
        &app,
        "POST",
        "/api/preflight",
        Some(json!({"sha256": HASH, "size": 99})),
        Some(&cookie),
    )
    .await;
    assert_eq!(hit.body["exists"], false);
}

/// Completing a direct upload with a whole-file hash indexes it server-side,
/// so dedup no longer depends on the client calling /api/preflight/register.
#[tokio::test]
async fn direct_complete_registers_the_supplied_sha256() {
    use std::sync::Arc;

    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path as exact_path},
    };

    let server = MockServer::start().await;
    let mut config = common::test_config();
    config.juicehost_url = server.uri();
    config.public_juicehost_url = server.uri();
    config.direct_upload_enabled = true;
    let state = common::state_from_config(config);
    let app = common::mock_router(Arc::clone(&state));

    let reserve = send(
        &app,
        "POST",
        "/upload/direct/reserve",
        Some(json!({
            "filename": "dedup.bin",
            "mime_type": "application/octet-stream",
            "file_size": 321,
        })),
        None,
    )
    .await;
    assert_eq!(reserve.status, StatusCode::OK, "{:?}", reserve.body);
    let file_id = reserve.body["file_id"].as_str().unwrap().to_string();
    let ticket = reserve.body["ticket"].as_str().unwrap().to_string();
    let cookie = reserve.cookie.expect("reserve sets a session");

    Mock::given(method("GET"))
        .and(exact_path(format!("/internal/file/{file_id}/stat")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"exists": true, "size_bytes": 321})),
        )
        .mount(&server)
        .await;

    // A malformed hash is rejected before the upload is completed.
    let bad = send(
        &app,
        "POST",
        "/upload/direct/complete",
        Some(json!({"file_id": file_id, "ticket": ticket, "sha256": "not-a-hash"})),
        Some(&cookie),
    )
    .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{:?}", bad.body);

    let complete = send(
        &app,
        "POST",
        "/upload/direct/complete",
        Some(json!({"file_id": file_id, "ticket": ticket, "sha256": HASH})),
        Some(&cookie),
    )
    .await;
    assert_eq!(complete.status, StatusCode::OK, "{:?}", complete.body);

    let hit = send(
        &app,
        "POST",
        "/api/preflight",
        Some(json!({"sha256": HASH, "size": 321})),
        Some(&cookie),
    )
    .await;
    assert_eq!(hit.status, StatusCode::OK);
    assert_eq!(hit.body["exists"], true, "{:?}", hit.body);
    assert_eq!(hit.body["id"], file_id);
}
