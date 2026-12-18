mod common;

use std::{sync::Arc, time::Duration};

use axum::{
    body::Body,
    http::{HeaderMap, Request, StatusCode},
};
use futures::StreamExt;
use juiceback::{config::Config, state::AppState};
use serde_json::{Value, json};
use tower::ServiceExt;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path_regex},
};

struct Reply {
    status: StatusCode,
    body: Value,
    headers: HeaderMap,
    cookie: Option<String>,
}

fn session_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| {
            let pair = value.split(';').next()?.trim();
            pair.starts_with("box_session=").then(|| pair.to_string())
        })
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
    let headers = response.headers().clone();
    let cookie = session_cookie(&headers);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Reply {
        status,
        body,
        headers,
        cookie,
    }
}

fn state_with_quota(limit_bytes: u64) -> Arc<AppState> {
    let mut config: Config = common::test_config();
    config.storage_quota_bytes = limit_bytes;
    common::state_from_config(config)
}

fn reserve_body(file_size: u64) -> Value {
    json!({
        "filename": "a.bin",
        "mime_type": "application/octet-stream",
        "file_size": file_size,
    })
}

#[tokio::test]
async fn quota_endpoint_reports_usage_and_limit() {
    let limit = 10 * 1024 * 1024 * 1024;
    let state = state_with_quota(limit);
    let app = common::mock_router(Arc::clone(&state));

    let initial = send(&app, "GET", "/api/quota", None, None).await;
    assert_eq!(initial.status, StatusCode::OK, "{:?}", initial.body);
    assert_eq!(initial.body["used_bytes"], 0);
    assert_eq!(initial.body["limit_bytes"], limit);
    assert_eq!(initial.body["remaining_bytes"], limit);
    assert!(
        initial
            .headers
            .get("cache-control")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("no-store"))
    );

    let cookie = initial.cookie.expect("quota endpoint sets a session cookie");
    let reserved = send(
        &app,
        "POST",
        "/upload/reserve",
        Some(reserve_body(512)),
        Some(&cookie),
    )
    .await;
    assert_eq!(reserved.status, StatusCode::OK, "{:?}", reserved.body);

    let after = send(&app, "GET", "/api/quota", None, Some(&cookie)).await;
    assert_eq!(after.status, StatusCode::OK, "{:?}", after.body);
    assert_eq!(after.body["used_bytes"], 512);
    assert_eq!(after.body["limit_bytes"], limit);
    assert_eq!(after.body["remaining_bytes"], limit - 512);
}

#[tokio::test]
async fn reserve_rejects_uploads_past_quota() {
    let state = state_with_quota(1000);
    let app = common::mock_router(Arc::clone(&state));

    let first = send(
        &app,
        "POST",
        "/upload/reserve",
        Some(reserve_body(600)),
        None,
    )
    .await;
    assert_eq!(first.status, StatusCode::OK, "{:?}", first.body);
    let cookie = first.cookie.expect("reserve response sets a session");

    let exact = send(
        &app,
        "POST",
        "/upload/reserve",
        Some(reserve_body(400)),
        Some(&cookie),
    )
    .await;
    assert_eq!(exact.status, StatusCode::OK, "{:?}", exact.body);

    let over = send(
        &app,
        "POST",
        "/upload/reserve",
        Some(reserve_body(1)),
        Some(&cookie),
    )
    .await;
    assert_eq!(over.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(over.body["error"], "QUOTA_EXCEEDED");
    assert!(
        over.body["message"]
            .as_str()
            .is_some_and(|message| message.contains("0 B remaining"))
    );

    let snapshot = send(&app, "GET", "/api/quota", None, Some(&cookie)).await;
    assert_eq!(snapshot.body["used_bytes"], 1000);
    assert_eq!(snapshot.body["remaining_bytes"], 0);
}

#[tokio::test]
async fn expired_files_do_not_count_toward_quota() {
    let state = state_with_quota(1000);
    let app = common::mock_router(Arc::clone(&state));

    let first = send(
        &app,
        "POST",
        "/upload/reserve",
        Some(reserve_body(800)),
        None,
    )
    .await;
    assert_eq!(first.status, StatusCode::OK, "{:?}", first.body);
    let cookie = first.cookie.expect("reserve response sets a session");

    let used = state
        .db
        .get()
        .unwrap()
        .execute("UPDATE files SET expires_at = 1", [])
        .unwrap();
    assert_eq!(used, 1);

    let snapshot = send(&app, "GET", "/api/quota", None, Some(&cookie)).await;
    assert_eq!(snapshot.body["used_bytes"], 0);
    assert_eq!(snapshot.body["remaining_bytes"], 1000);

    let second = send(
        &app,
        "POST",
        "/upload/reserve",
        Some(reserve_body(800)),
        Some(&cookie),
    )
    .await;
    assert_eq!(second.status, StatusCode::OK, "{:?}", second.body);
}

#[tokio::test]
async fn quota_disabled_allows_reservations_without_limits() {
    let state = state_with_quota(0);
    let app = common::mock_router(Arc::clone(&state));

    let first = send(
        &app,
        "POST",
        "/upload/reserve",
        Some(reserve_body(10)),
        None,
    )
    .await;
    assert_eq!(first.status, StatusCode::OK, "{:?}", first.body);
    let cookie = first.cookie.expect("reserve response sets a session");

    let second = send(
        &app,
        "POST",
        "/upload/reserve",
        Some(reserve_body(10)),
        Some(&cookie),
    )
    .await;
    assert_eq!(second.status, StatusCode::OK, "{:?}", second.body);

    let snapshot = send(&app, "GET", "/api/quota", None, Some(&cookie)).await;
    assert_eq!(snapshot.body["limit_bytes"], 0);
    assert_eq!(snapshot.body["used_bytes"], 20);
}

async fn read_until<S>(stream: &mut S, buf: &mut String, ready: impl Fn(&str) -> bool) -> String
where
    S: futures::Stream<Item = Result<bytes::Bytes, axum::Error>> + Unpin,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if ready(buf) {
            return buf.clone();
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let chunk = tokio::time::timeout(remaining, stream.next())
            .await
            .expect("timed out waiting for SSE event");
        match chunk {
            Some(Ok(bytes)) => buf.push_str(&String::from_utf8_lossy(&bytes)),
            Some(Err(error)) => panic!("SSE stream error: {error}"),
            None => panic!("SSE stream ended early: {buf}"),
        }
    }
}

#[tokio::test]
async fn presence_stream_pushes_live_quota_updates() {
    let state = state_with_quota(1000);
    let app = common::mock_router(Arc::clone(&state));

    let initial = send(&app, "GET", "/api/quota", None, None).await;
    let cookie = initial.cookie.expect("quota endpoint sets a session cookie");
    let request = Request::builder()
        .uri("/api/presence")
        .header("cookie", cookie.as_str())
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();
    let mut buffer = String::new();

    read_until(&mut stream, &mut buffer, |body| {
        body.contains("\"quota_updated\"") && body.contains("\"used_bytes\":0")
    })
    .await;

    let reserved = send(
        &app,
        "POST",
        "/upload/reserve",
        Some(reserve_body(300)),
        Some(&cookie),
    )
    .await;
    assert_eq!(reserved.status, StatusCode::OK, "{:?}", reserved.body);

    let updated = read_until(&mut stream, &mut buffer, |body| {
        body.contains("\"quota_updated\"") && body.contains("\"used_bytes\":300")
    })
    .await;
    assert!(
        updated.contains("\"remaining_bytes\":700"),
        "missing remaining bytes in {updated}"
    );
}

fn tus_meta(pairs: &[(&str, &str)]) -> String {
    use base64::Engine as _;
    pairs
        .iter()
        .map(|(key, value)| {
            format!(
                "{key} {}",
                base64::engine::general_purpose::STANDARD.encode(value)
            )
        })
        .collect::<Vec<_>>()
        .join(",")
}

#[tokio::test]
async fn cancelling_tus_upload_releases_reservation_and_partial_storage() {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path_regex("/internal/file/.*"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let mut config = common::test_config();
    config.juicehost_url = server.uri();
    config.storage_quota_bytes = 1000;
    let state = common::state_from_config(config);
    let app = common::mock_router(Arc::clone(&state));

    let reserved = send(
        &app,
        "POST",
        "/upload/reserve",
        Some(reserve_body(400)),
        None,
    )
    .await;
    assert_eq!(reserved.status, StatusCode::OK, "{:?}", reserved.body);
    let cookie = reserved.cookie.expect("reserve response sets a session");
    let reserve_id = reserved.body["id"].as_str().unwrap().to_string();
    let delete_token = reserved.body["delete_token"].as_str().unwrap().to_string();

    let create = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/tus")
                .header("cookie", cookie.as_str())
                .header("Tus-Resumable", "1.0.0")
                .header("Upload-Length", "400")
                .header("X-Delete-Token", delete_token.as_str())
                .header(
                    "Upload-Metadata",
                    tus_meta(&[
                        ("filename", "abandoned.bin"),
                        ("mimetype", "application/octet-stream"),
                        ("reserve_id", reserve_id.as_str()),
                        ("delete_token", delete_token.as_str()),
                    ]),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create.status(), StatusCode::CREATED);
    let location = create
        .headers()
        .get("location")
        .and_then(|value| value.to_str().ok())
        .unwrap()
        .to_string();

    let before = send(&app, "GET", "/api/quota", None, Some(&cookie)).await;
    assert_eq!(before.body["used_bytes"], 400);

    let cancelled = send(&app, "DELETE", &location, None, Some(&cookie)).await;
    assert_eq!(cancelled.status, StatusCode::NO_CONTENT);

    let after = send(&app, "GET", "/api/quota", None, Some(&cookie)).await;
    assert_eq!(after.body["used_bytes"], 0);
    assert_eq!(after.body["remaining_bytes"], 1000);
    let rows: i64 = state
        .db
        .get()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM files", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn cleanup_removes_abandoned_uploads_and_storage() {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path_regex("/internal/file/.*"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let mut config = common::test_config();
    config.juicehost_url = server.uri();
    let state = common::state_from_config(config);
    let app = common::mock_router(Arc::clone(&state));

    let reserved = send(
        &app,
        "POST",
        "/upload/reserve",
        Some(reserve_body(700)),
        None,
    )
    .await;
    assert_eq!(reserved.status, StatusCode::OK, "{:?}", reserved.body);
    let cookie = reserved.cookie.expect("reserve response sets a session");
    let before = send(&app, "GET", "/api/quota", None, Some(&cookie)).await;
    assert_eq!(before.body["used_bytes"], 700);

    state
        .db
        .get()
        .unwrap()
        .execute(
            "UPDATE files SET uploaded_at = unixepoch() - ?1",
            [juiceback::constants::STALE_UPLOAD_TIMEOUT_SECS + 60],
        )
        .unwrap();

    juiceback::jobs::cleanup::run_cleanup_once(&state).await;

    let after = send(&app, "GET", "/api/quota", None, Some(&cookie)).await;
    assert_eq!(after.body["used_bytes"], 0);
    let conn = state.db.get().unwrap();
    let files: i64 = conn
        .query_row("SELECT COUNT(*) FROM files", [], |row| row.get(0))
        .unwrap();
    let links: i64 = conn
        .query_row("SELECT COUNT(*) FROM client_files", [], |row| row.get(0))
        .unwrap();
    assert_eq!(files, 0);
    assert_eq!(links, 0);
    let deletes = server
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|request| request.method == "DELETE")
        .count();
    assert!(deletes >= 1, "abandoned upload storage was not deleted");
}
