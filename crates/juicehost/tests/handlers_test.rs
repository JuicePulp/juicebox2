use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use bytes::Bytes;
use juicehost::{
    config::{AudioEmbedFile, AudioEmbedSettings, Config},
    server::build_router,
    state::AppState,
    storage::{LocalBackend, StorageBackend},
};
use tower::ServiceExt;

fn test_config(ticket_secret: &str, frontend_url: Option<String>) -> Config {
    Config {
        public_host: "127.0.0.1".into(),
        public_port: 6402,
        quic_host: "127.0.0.1".into(),
        quic_port: 6403,
        quic_cert_path: None,
        quic_max_connections: 256,
        quic_max_requests: 256,
        quic_handshake_seconds: 10,
        quic_idle_seconds: 30,
        quic_request_total_seconds: 600,
        worker_threads: 2,
        files_dir: "unused".into(),
        backend_url: None,
        frontend_url,
        api_key: "test-api-key".into(),
        allow_no_auth: false,
        allowed_origins: vec![],
        danger_level: juiceutils::file_validation::ProtectionLevel::High,
        trusted_proxy_cidrs: vec![],
        s3_bucket: None,
        s3_region: None,
        s3_endpoint: None,
        s3_allow_http: false,
        s3_access_key: None,
        s3_secret_key: None,
        r2_bucket: None,
        r2_endpoint: None,
        r2_region: "auto".into(),
        r2_access_key: None,
        r2_secret_key: None,
        min_free_space_bytes: 0,
        max_file_size_bytes: 10 * 1024 * 1024,
        max_file_size_by_ttl_hours: std::collections::BTreeMap::new(),
        max_range_response_bytes: 16 * 1024 * 1024,
        max_concurrent_uploads: 16,
        max_concurrent_downloads: 64,
        max_concat_parts: 128,
        tcp_body_inactivity_seconds: 30,
        tcp_request_total_seconds: 600,
        tcp_max_concurrent_requests: 512,
        quick_link: false,
        custom_id: false,
        file_cache_enabled: false,
        file_cache_max_age_secs: 3600,
        default_ttl_hours: 24.0,
        allowed_ttl_hours: vec![1.0, 24.0, 168.0],
        ticket_jwt_secret: ticket_secret.into(),
        ip_pepper: String::new(),
        ban_list_file: None,
        audio_embed: AudioEmbedSettings::load(&AudioEmbedFile::default())
            .expect("default audio embed settings"),
        sentry: juiceutils::config::SentrySettings::default(),
    }
}

async fn test_state(dir: &std::path::Path) -> Arc<AppState> {
    let backend = Arc::new(LocalBackend::new(dir.to_path_buf(), 0).unwrap());
    backend.init_cache().await.unwrap();
    let mut cfg = test_config("", None);

    // `allow_no_auth` bypasses the API key, so auth-specific tests build their own
    // config.
    cfg.allow_no_auth = true;
    Arc::new(AppState::new(&cfg, backend))
}

async fn frontend_state(dir: &std::path::Path) -> Arc<AppState> {
    let backend = Arc::new(LocalBackend::new(dir.to_path_buf(), 0).unwrap());
    backend.init_cache().await.unwrap();
    Arc::new(AppState::new(
        &test_config("", Some("https://juicefront.example".into())),
        backend,
    ))
}

const fn api_key_header() -> (&'static str, &'static str) {
    ("x-juicehost-api-key", "test-api-key")
}

fn ticket(file_id: &str, filename: &str, file_size: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as usize;
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &serde_json::json!({
            "sub": "dev-1", "user_id": "user-1", "iss": "juiceback-ticket",
            "file_id": file_id, "filename": filename, "mime_type": "text/plain",
            "file_size": file_size, "file_capability": "cap-1",
            "iat": now, "exp": now + 300,
        }),
        &jsonwebtoken::EncodingKey::from_secret(b"test-ticket-secret"),
    )
    .unwrap()
}

async fn ticket_state(dir: &std::path::Path) -> Arc<AppState> {
    Arc::new(AppState::new(
        &test_config("test-ticket-secret", None),
        Arc::new(LocalBackend::new(dir.to_path_buf(), 0).unwrap()),
    ))
}

#[tokio::test]
async fn health_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["status"], "ok");
}

#[tokio::test]
async fn store_and_serve() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let boundary = "----TestBoundary";
    let body_str = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"id\"\r\n\r\n\
         my-file\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"filename\"\r\n\r\n\
         test.txt\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"test.txt\"\r\n\
         Content-Type: text/plain\r\n\r\n\
         hello world\r\n\
         --{boundary}--\r\n"
    );

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .header(api_key_header().0, api_key_header().1)
                .body(Body::from(body_str))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let app = test_state(dir.path()).await;
    let app = build_router(app);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/f/my-file")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(body.as_ref(), b"hello world");
}

#[tokio::test]
async fn embed_fallback_art_is_served() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    for uri in ["/embed/expired.png", "/embed/too-large.png"] {
        let (status, headers, body) = get_public(&app, uri, None).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(headers["content-type"], "image/png", "{uri}");
        assert!(body.starts_with(b"\x89PNG\r\n\x1a\n"), "{uri} is not a PNG");
    }
}

#[tokio::test]
async fn serve_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    // Link-preview crawlers get a 200 with the expired-file fallback embed so
    // Discord can unfurl it; ordinary clients keep the 404 below.
    for uri in ["/f/nonexistent", "/v/nonexistent.mp4"] {
        let (status, headers, body) = get_bare(&app, uri, Some("Discordbot/2.0")).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(headers["cache-control"], "no-store", "{uri}");
        let page = String::from_utf8_lossy(&body);
        assert!(page.contains("og:image"), "{uri}");
        assert!(page.contains("discord:component-embed"), "{uri}");
    }

    for uri in ["/f/nonexistent", "/v/nonexistent.mp4"] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(resp.headers()["cache-control"], "no-store", "{uri}");
    }
}

#[tokio::test]
async fn index_redirects_to_frontend_url() {
    let dir = tempfile::tempdir().unwrap();
    let state = frontend_state(dir.path()).await;
    let app = build_router(state);

    let resp = app
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PERMANENT_REDIRECT);
    assert_eq!(
        resp.headers().get("location").unwrap(),
        "https://juicefront.example"
    );
}

#[tokio::test]
async fn index_404_without_frontend_url() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let resp = app
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn serve_etag_304() {
    let dir = tempfile::tempdir().unwrap();
    let backend = LocalBackend::new(dir.path().to_path_buf(), 0).unwrap();
    backend
        .put("etag1", "test.txt", Bytes::from("data"), None)
        .await
        .unwrap();

    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let resp = app
        .oneshot(
            Request::builder()
                .uri("/f/etag1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["cache-control"], "no-store");
    let etag = resp.headers().get("etag").unwrap().clone();

    let app = test_state(dir.path()).await;
    let app = build_router(app);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/f/etag1")
                .header("if-none-match", etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(resp.headers()["cache-control"], "no-store");
}

#[tokio::test]
async fn ranges_clamp_and_return_416() {
    let dir = tempfile::tempdir().unwrap();
    let backend = LocalBackend::new(dir.path().to_path_buf(), 0).unwrap();
    backend
        .put("range", "file.txt", Bytes::from_static(b"0123456789"), None)
        .await
        .unwrap();

    let app = build_router(test_state(dir.path()).await);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/f/range")
                .header("range", "bytes=7-99")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["content-range"], "bytes 7-9/10");
    assert_eq!(
        axum::body::to_bytes(response.into_body(), 32)
            .await
            .unwrap()
            .as_ref(),
        b"789"
    );

    let response = app
        .oneshot(
            Request::builder()
                .uri("/f/range")
                .header("range", "bytes=10-")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["content-range"], "bytes */10");
}

#[tokio::test]
async fn ticket_enforces_content_length_and_actual_size() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(ticket_state(dir.path()).await);
    let token = ticket("short", "file.txt", 5);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/upload/short")
                .header("authorization", format!("Bearer {token}"))
                .header("content-length", "4")
                .body(Body::from("data"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let token = ticket("short", "file.txt", 5);
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/upload/short")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from("data"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(!dir.path().join("short.txt").exists());
}

#[tokio::test]
async fn ticket_is_not_reusable_for_an_existing_logical_id() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(ticket_state(dir.path()).await);
    let token = ticket("once", "file.txt", 4);
    let request = || {
        Request::builder()
            .method("POST")
            .uri("/internal/file/upload/once")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from("data"))
            .unwrap()
    };
    assert_eq!(
        app.clone().oneshot(request()).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        app.oneshot(request()).await.unwrap().status(),
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn concat_rejects_invalid_and_duplicate_parts() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(test_state(dir.path()).await);
    for parts in [
        serde_json::json!(["ok", "bad/id"]),
        serde_json::json!(["same", "same"]),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/internal/file/concat")
                    .header(api_key_header().0, api_key_header().1)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({"target_id":"target","filename":"x.txt","parts":parts})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn delete_file() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let boundary = "----TestBoundary";
    let body_str = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"id\"\r\n\r\n\
         del-me\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"filename\"\r\n\r\n\
         f.txt\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"f.txt\"\r\n\
         Content-Type: text/plain\r\n\r\n\
         data\r\n\
         --{boundary}--\r\n"
    );

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .header(api_key_header().0, api_key_header().1)
                .body(Body::from(body_str))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let app = test_state(dir.path()).await;
    let app = build_router(app);
    let resp = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/internal/file/del-me")
                .header(api_key_header().0, api_key_header().1)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn rename_file() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let boundary = "----TestBoundary";
    let body_str = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"id\"\r\n\r\n\
         old-id\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"filename\"\r\n\r\n\
         f.txt\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"f.txt\"\r\n\
         Content-Type: text/plain\r\n\r\n\
         content\r\n\
         --{boundary}--\r\n"
    );

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .header(api_key_header().0, api_key_header().1)
                .body(Body::from(body_str))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let app = test_state(dir.path()).await;
    let app = build_router(app);
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/old-id/rename")
                .header(api_key_header().0, api_key_header().1)
                .header("content-type", "application/json")
                .body(Body::from(r#"{"new_id":"new-id"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn api_key_required() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let boundary = "----TestBoundary";
    let body_str = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"id\"\r\n\r\n\
         x\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"filename\"\r\n\r\n\
         f.txt\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"f.txt\"\r\n\
         Content-Type: text/plain\r\n\r\n\
         data\r\n\
         --{boundary}--\r\n"
    );

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body_str))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn invalid_api_key() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let boundary = "----TestBoundary";
    let body_str = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"id\"\r\n\r\n\
         x\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"filename\"\r\n\r\n\
         f.txt\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"f.txt\"\r\n\
         Content-Type: text/plain\r\n\r\n\
         data\r\n\
         --{boundary}--\r\n"
    );

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .header("x-juicehost-api-key", "wrong-key")
                .body(Body::from(body_str))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn storage_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/storage")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let metrics: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let total = metrics["total_bytes"].as_u64().unwrap();
    let used = metrics["used_bytes"].as_u64().unwrap();
    let free = metrics["free_bytes"].as_u64().unwrap();
    assert!(total > 0);
    assert_eq!(used + free, total);
    assert_eq!(metrics["min_free_bytes"], 0);
    assert_eq!(metrics["out_of_space"], false);
}

#[tokio::test]
async fn multipart_blocks_exe() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let boundary = "----TestBoundary";
    let mut body_bytes = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"id\"\r\n\r\n\
         evil1\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"filename\"\r\n\r\n\
         malware.exe\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"malware.exe\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body_bytes.extend_from_slice(b"MZ\x90\x00\x03\x00\x00\x00");
    body_bytes.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .header(api_key_header().0, api_key_header().1)
                .body(Body::from(body_bytes))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error"], "BLOCKED_FILE_TYPE");
}

#[tokio::test]
async fn streaming_blocks_exe_extension() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/stream/evil2/malware.exe")
                .header(api_key_header().0, api_key_header().1)
                .body(Body::from(b"MZ\x90\x00\x03\x00\x00\x00".as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error"], "BLOCKED_FILE_TYPE");
}

#[tokio::test]
async fn streaming_allows_safe_file() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/stream/good1/photo.jpg")
                .header(api_key_header().0, api_key_header().1)
                .body(Body::from(b"\xFF\xD8\xFF\xE0jpeg data".as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn streaming_serves_mime_from_magic_bytes_not_extension() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let png_magic: &[u8] = b"\x89PNG\r\n\x1a\n";
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/stream/pngtxt/notes.txt")
                .header(api_key_header().0, api_key_header().1)
                .body(Body::from(png_magic))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let app = build_router(test_state(dir.path()).await);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/f/pngtxt")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap(),
        "image/png"
    );
}

#[tokio::test]
async fn streaming_plain_text_without_magic_keeps_original_extension() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/stream/plaintxt/notes.txt")
                .header(api_key_header().0, api_key_header().1)
                .body(Body::from(b"just some plain text".as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let app = build_router(test_state(dir.path()).await);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/f/plaintxt")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap(),
        "text/plain; charset=utf-8"
    );
}

#[tokio::test]
async fn internal_endpoints_open_when_no_api_key_configured() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config("", None);
    config.api_key = String::new();

    config.allow_no_auth = true;
    let backend = Arc::new(LocalBackend::new(dir.path().to_path_buf(), 0).unwrap());
    backend.init_cache().await.unwrap();
    let app = build_router(Arc::new(AppState::new(&config, backend)));

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/stream/open1/notes.txt")
                .body(Body::from(b"open data".as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app
        .oneshot(
            Request::builder()
                .uri("/f/open1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn freeze_unfreeze_accept_key_or_capability() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(LocalBackend::new(dir.path().to_path_buf(), 0).unwrap());
    backend
        .put(
            "frz-key",
            "f.txt",
            Bytes::from_static(b"data"),
            Some("cap-key"),
        )
        .await
        .unwrap();
    backend
        .put(
            "frz-cap",
            "f.txt",
            Bytes::from_static(b"data"),
            Some("cap-only"),
        )
        .await
        .unwrap();

    let post = |uri: &'static str| {
        Request::builder()
            .method("POST")
            .uri(uri)
            .body(Body::empty())
            .unwrap()
    };

    // With a shared key the freeze routes are reachable and the handler sees the
    // key (its capability branch would otherwise be dead behind require_api_key).
    let app = build_router(Arc::new(AppState::new(
        &test_config("", None),
        Arc::clone(&backend) as Arc<dyn juicehost::storage::StorageBackend>,
    )));
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/frz-key/freeze")
                .header(api_key_header().0, api_key_header().1)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/frz-key/unfreeze")
                .header(api_key_header().0, api_key_header().1)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // With no shared key, a file capability must work on the same routes.
    let app = build_router(capability_state(dir.path()).await);
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/frz-cap/freeze")
                .header("x-juicehost-file-capability", "cap-only")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = app
        .clone()
        .oneshot(post("/internal/file/frz-cap/unfreeze"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/frz-cap/unfreeze")
                .header("x-juicehost-file-capability", "cap-only")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

async fn capability_state(dir: &std::path::Path) -> Arc<AppState> {
    let mut config = test_config("", None);
    config.api_key.clear();
    let backend = Arc::new(LocalBackend::new(dir.to_path_buf(), 0).unwrap());
    backend.init_cache().await.unwrap();
    Arc::new(AppState::new(&config, backend))
}

#[tokio::test]
async fn unpaired_host_requires_file_capability_for_delete() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(capability_state(dir.path()).await);
    let upload = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/stream/cap-delete/file.txt")
                .header("x-juicehost-file-capability", "owner-secret")
                .body(Body::from("data"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::OK);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/internal/file/cap-delete")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/internal/file/cap-delete")
                .header("x-juicehost-file-capability", "wrong-secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/internal/file/cap-delete")
                .header("x-juicehost-file-capability", "owner-secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn file_capability_survives_rename() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(capability_state(dir.path()).await);
    let upload = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/stream/cap-old/file.txt")
                .header("x-juicehost-file-capability", "rename-secret")
                .body(Body::from("data"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::OK);

    let rename = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/cap-old/rename")
                .header("content-type", "application/json")
                .header("x-juicehost-file-capability", "rename-secret")
                .body(Body::from(r#"{"new_id":"cap-new"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rename.status(), StatusCode::OK);

    let delete = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/internal/file/cap-new")
                .header("x-juicehost-file-capability", "rename-secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(delete.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn concat_requires_shared_part_capability() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(capability_state(dir.path()).await);
    for (id, body) in [("cap-part-a", "a"), ("cap-part-b", "b")] {
        let upload = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/internal/file/stream/{id}/file.txt"))
                    .header("x-juicehost-file-capability", "concat-secret")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(upload.status(), StatusCode::OK);
    }

    let request_body =
        r#"{"target_id":"cap-merged","filename":"file.txt","parts":["cap-part-a","cap-part-b"]}"#;
    let rejected = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/concat")
                .header("content-type", "application/json")
                .header("x-juicehost-file-capability", "wrong-secret")
                .body(Body::from(request_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::FORBIDDEN);

    let accepted = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/concat")
                .header("content-type", "application/json")
                .header("x-juicehost-file-capability", "concat-secret")
                .body(Body::from(request_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(accepted.status(), StatusCode::OK);

    let delete = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/internal/file/cap-merged")
                .header("x-juicehost-file-capability", "concat-secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(delete.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn streaming_blocks_magic_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/stream/evil3/renamed.txt")
                .header(api_key_header().0, api_key_header().1)
                .body(Body::from(b"MZ\x90\x00\x03\x00\x00\x00".as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error"], "BLOCKED_FILE_TYPE");
}

#[tokio::test]
async fn ticket_upload_uses_signed_filename_extension() {
    let dir = tempfile::tempdir().unwrap();
    let secret = "test-ticket-secret".to_string();
    let state = Arc::new(AppState::new(
        &test_config(&secret, None),
        Arc::new(LocalBackend::new(dir.path().to_path_buf(), 0).unwrap()),
    ));
    state
        .storage
        .put("_", "seed.txt", Bytes::from("x"), None)
        .await
        .unwrap();
    let app = build_router(state);

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as usize;
    let claims = serde_json::json!({
        "sub": "dev-1",
        "user_id": "user-1",
        "iss": "juiceback-ticket",
        "file_id": "tic-good",
        "filename": "report.pdf",
        "mime_type": "application/octet-stream",
        "file_size": 13,
        "file_capability": "cap-1",
        "iat": now,
        "exp": now + 300,
    });
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(b"test-ticket-secret"),
    )
    .unwrap();

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/upload/tic-good")
                .header("authorization", format!("Bearer {token}"))
                .header("x-juicebox-file-name", "wrong.txt")
                .body(Body::from("%PDF-1.4 data"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let app = test_state(dir.path()).await;
    let app = build_router(app);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/f/tic-good")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let content_type = resp
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(content_type.starts_with("application/pdf"));
}

#[tokio::test]
async fn banned_ip_blocked_from_file_serving() {
    let dir = tempfile::tempdir().unwrap();
    let banned_ip = "203.0.113.9";
    let mut config = test_config("", None);
    config.ip_pepper = "test-pepper".into();
    // Trusting every proxy lets the test set `x-forwarded-for` directly.
    config.trusted_proxy_cidrs = juiceutils::proxy::parse_trusted_proxy_cidrs("0.0.0.0/0").unwrap();
    let state = Arc::new(juicehost::state::AppState::new(
        &config,
        Arc::new(LocalBackend::new(dir.path().to_path_buf(), 0).unwrap()),
    ));
    state
        .ban_list
        .merge_hashes([juiceutils::ban::hash_ip_for_ban(banned_ip, "test-pepper")]);
    let app = build_router(state);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/f/some-file")
                .header("x-forwarded-for", banned_ip)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let resp = app
        .oneshot(
            Request::builder()
                .uri("/f/some-file")
                .header("x-forwarded-for", "198.51.100.7")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_ne!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn empty_api_key_fails_closed_without_explicit_opt_out() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(LocalBackend::new(dir.path().to_path_buf(), 0).unwrap());
    backend.init_cache().await.unwrap();

    let mut cfg = test_config("", None);
    cfg.api_key = String::new();
    cfg.allow_no_auth = false;
    let state = Arc::new(AppState::new(&cfg, backend.clone()));
    let app = build_router(state);
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/someid/rename")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"new_id":"other"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let mut cfg = test_config("", None);
    cfg.api_key = String::new();
    cfg.allow_no_auth = true;
    let state = Arc::new(AppState::new(&cfg, backend));
    let app = build_router(state);
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/stream/optout1/notes.txt")
                .body(Body::from(b"open data".as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

async fn mock_backend(status_code: u16, body: serde_json::Value) -> String {
    let app = axum::Router::new().route(
        "/internal/file/{id}/status",
        axum::routing::get(move || {
            let body = body.clone();
            async move {
                (
                    axum::http::StatusCode::from_u16(status_code).unwrap(),
                    axum::Json(body),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

async fn mock_resolve_backend(resolve: serde_json::Value) -> String {
    let app = axum::Router::new().route(
        "/internal/resolve/{id}",
        axum::routing::get(move || {
            let body = resolve.clone();
            async move { (StatusCode::OK, axum::Json(body)) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

async fn backend_state(dir: &std::path::Path, backend_url: Option<String>) -> Arc<AppState> {
    let backend = Arc::new(LocalBackend::new(dir.to_path_buf(), 0).unwrap());
    backend.init_cache().await.unwrap();
    let mut cfg = test_config("", None);
    cfg.allow_no_auth = true;
    cfg.backend_url = backend_url;
    Arc::new(AppState::new(&cfg, backend))
}

#[tokio::test]
async fn missing_file_redirects_to_remote_storage_host_for_preview() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_resolve_backend(serde_json::json!({
        "id": "rem00001",
        "status": "ready",
        "storage_host": "https://f-eu2.example",
        "tier": "cold",
        "r2_url": null,
        "r2_key": "",
        "filename": "clip.mp4",
    }))
    .await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);

    let (status, headers, _) = get_public(&app, "/v/rem00001.mp4", None).await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(
        headers.get("location").and_then(|v| v.to_str().ok()),
        Some("https://f-eu2.example/v/rem00001.mp4")
    );
    assert_eq!(
        headers.get("cache-control").and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
}

#[tokio::test]
async fn missing_file_redirects_to_remote_storage_host_for_raw() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_resolve_backend(serde_json::json!({
        "id": "rem00002",
        "status": "ready",
        "storage_host": "https://f-us1.example/",
        "tier": "cold",
        "r2_url": null,
        "r2_key": "",
        "filename": "clip.mp4",
    }))
    .await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);

    let (status, headers, _) = get_public(&app, "/f/rem00002.mp4", None).await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(
        headers.get("location").and_then(|v| v.to_str().ok()),
        Some("https://f-us1.example/f/rem00002.mp4")
    );
}

#[tokio::test]
async fn hot_file_redirects_to_r2_instead_of_storage_host() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_resolve_backend(serde_json::json!({
        "id": "hot00001",
        "status": "ready",
        "storage_host": "https://f-eu2.example",
        "tier": "hot",
        "r2_url": "https://r.example/hot/hot00001.mp4",
        "r2_key": "hot/hot00001.mp4",
        "filename": "clip.mp4",
    }))
    .await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);

    let (status, headers, _) = get_public(&app, "/f/hot00001.mp4", None).await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(
        headers.get("location").and_then(|v| v.to_str().ok()),
        Some("https://r.example/hot/hot00001.mp4")
    );
}

#[tokio::test]
async fn uploading_file_is_not_redirected() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_resolve_backend(serde_json::json!({
        "id": "upl00001",
        "status": "uploading",
        "storage_host": null,
        "tier": "cold",
        "r2_url": null,
        "r2_key": "",
        "filename": "clip.mp4",
    }))
    .await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);

    let (status, headers, _) = get_public(&app, "/v/upl00001.mp4", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(headers.get("location").is_none());
}

async fn store_bytes(app: &axum::Router, id: &str, bytes: &[u8]) {
    let boundary = "----GateBoundary";
    let mut body = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"id\"\r\n\r\n\
         {id}\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"filename\"\r\n\r\n\
         test.txt\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"test.txt\"\r\n\
         Content-Type: text/plain\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let (key, val) = api_key_header();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file")
                .header(key, val)
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

async fn get_public(
    app: &axum::Router,
    uri: &str,
    range: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut builder = Request::builder()
        .method("GET")
        .uri(uri)
        .header("user-agent", "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126 Safari/537.36")
        .header("accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");
    if let Some(range) = range {
        builder = builder.header("range", range);
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, headers, bytes)
}

async fn get_bare(
    app: &axum::Router,
    uri: &str,
    ua: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method("GET").uri(uri);
    if let Some(ua) = ua {
        builder = builder.header("user-agent", ua);
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, headers, bytes)
}

#[tokio::test]
async fn protected_file_serves_unlock_shell() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_backend(
        200,
        serde_json::json!({
            "protected": true,
            "is_encrypted": true,
            "filename": "secret.txt",
            "key_version": 1,
            "gateway_origin": "https://box.example",
        }),
    )
    .await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);
    store_bytes(&app, "abc12345", b"ciphertext-bytes").await;

    let (status, headers, body) = get_public(&app, "/f/abc12345.txt", None).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("v1View"));
    assert!(page.contains("renderNative"));
    assert!(!page.contains("location.href = URL.createObjectURL"));
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("password-protected"));
    assert!(page.contains("/f/abc12345?inline=1"));
    assert!(page.contains("href=\"/f/abc12345?inline=1\">show anyways</a>"));
    assert!(
        page.contains("https://box.example/api/gateway/unlock")
            || page.contains("https://box.example")
    );
    assert!(page.contains("ciphertext only") || page.contains("ciphertext"));

    let (status, headers, body) = get_public(&app, "/f/abc12345?inline=1", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"ciphertext-bytes");
    // Ciphertext is served as opaque bytes so proxies leave ranges untouched.
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/octet-stream")
    );
    assert_eq!(
        headers
            .get("content-disposition")
            .and_then(|v| v.to_str().ok()),
        Some("inline")
    );

    let (status, headers, body) = get_public(&app, "/f/abc12345?inline=1", Some("bytes=0-9")).await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(body, b"ciphertext");
    assert_eq!(
        headers.get("content-range").and_then(|v| v.to_str().ok()),
        Some("bytes 0-9/16")
    );

    let (status, headers, body) = get_bare(&app, "/f/abc12345", Some("curl/8.5.0")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"ciphertext-bytes");
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/octet-stream")
    );
}

#[tokio::test]
async fn protected_shell_needs_no_unlock_url() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_backend(200, serde_json::json!({ "protected": true })).await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);
    store_bytes(&app, "lockedfile", b"ciphertext-bytes").await;

    let (status, _, body) = get_public(&app, "/f/lockedfile", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("password-protected"));
}

#[tokio::test]
async fn unprotected_file_serves_normally_with_backend() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_backend(
        200,
        serde_json::json!({ "protected": false, "expires_at": 9_999_999_999i64 }),
    )
    .await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);
    store_bytes(&app, "openfile", b"hello world").await;

    let (status, _, body) = get_public(&app, "/f/openfile.txt", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"hello world");
}

#[tokio::test]
async fn unknown_backend_status_serves_legacy_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_backend(404, serde_json::json!({})).await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);
    store_bytes(&app, "legacy01", b"legacy bytes").await;

    let (status, _, body) = get_public(&app, "/f/legacy01", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"legacy bytes");
}

#[tokio::test]
async fn unreachable_backend_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let state = backend_state(dir.path(), Some("http://127.0.0.1:1".into())).await;
    let app = build_router(state);
    store_bytes(&app, "somefile", b"bytes").await;

    let (status, _, _) = get_public(&app, "/f/somefile", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn internal_ciphertext_endpoint_serves_ranges() {
    let dir = tempfile::tempdir().unwrap();
    let state = backend_state(dir.path(), None).await;
    let app = build_router(state);
    store_bytes(&app, "cipher01", b"0123456789abcdef").await;
    let (key, val) = api_key_header();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/internal/file/cipher01/ciphertext")
                .header(key, val)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/octet-stream")
    );
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), b"0123456789abcdef");

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/internal/file/cipher01/ciphertext")
                .header(key, val)
                .header("range", "bytes=4-7")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp.headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok()),
        Some("bytes 4-7/16")
    );
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), b"4567");

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/internal/file/cipher01/ciphertext")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn download_forces_attachment_with_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let state = backend_state(dir.path(), None).await;
    let app = build_router(state);
    store_bytes(&app, "dlfile01", b"download me").await;

    let (status, headers, body) = get_public(&app, "/d/dlfile01.txt", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"download me");
    assert_eq!(
        headers
            .get("content-disposition")
            .and_then(|v| v.to_str().ok()),
        Some("attachment; filename=\"dlfile01.txt\"")
    );

    let (status, headers, _) = get_public(&app, "/f/dlfile01.txt", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get("content-disposition")
            .and_then(|v| v.to_str().ok()),
        Some("inline; filename=\"dlfile01.txt\"")
    );
}

#[tokio::test]
async fn download_uses_original_filename() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_backend(
        200,
        serde_json::json!({
            "protected": false,
            "filename": "My Report (final).pdf",
            "tier": "standard",
        }),
    )
    .await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);
    store_named(&app, "orig0001", "My Report (final).pdf", b"report").await;

    let (status, headers, body) = get_public(&app, "/d/orig0001.pdf", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"report");
    assert_eq!(
        headers
            .get("content-disposition")
            .and_then(|v| v.to_str().ok()),
        Some("attachment; filename=\"My Report (final).pdf\"")
    );
}

#[tokio::test]
async fn download_uses_rfc5987_for_unicode_filename() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_backend(
        200,
        serde_json::json!({
            "protected": false,
            "filename": "café menu.txt",
            "tier": "standard",
        }),
    )
    .await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);
    store_named(&app, "orig0002", "café menu.txt", b"menu").await;

    let (status, headers, _) = get_public(&app, "/d/orig0002.txt", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get("content-disposition")
            .and_then(|v| v.to_str().ok()),
        Some("attachment; filename=\"caf_ menu.txt\"; filename*=UTF-8''caf%C3%A9%20menu.txt")
    );
}

#[tokio::test]
async fn download_supports_ranges() {
    let dir = tempfile::tempdir().unwrap();
    let state = backend_state(dir.path(), None).await;
    let app = build_router(state);
    store_bytes(&app, "dlrange01", b"0123456789abcdef").await;

    let (status, headers, body) = get_public(&app, "/d/dlrange01.txt", Some("bytes=4-7")).await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(body, b"4567");
    assert_eq!(
        headers
            .get("content-disposition")
            .and_then(|v| v.to_str().ok()),
        Some("attachment; filename=\"dlrange01.txt\"")
    );
}

#[tokio::test]
async fn download_serves_unlock_shell_for_protected() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_backend(
        200,
        serde_json::json!({
            "protected": true,
            "is_encrypted": true,
            "filename": "abc12345.txt",
            "key_version": 1,
            "gateway_origin": "https://box.example",
        }),
    )
    .await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);
    store_bytes(&app, "abc12345", b"ciphertext-bytes").await;

    let (status, _, body) = get_public(&app, "/d/abc12345.txt", None).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("password-protected"));
    assert!(page.contains("mode: \"download\""));
    assert!(page.contains("href=\"/f/abc12345?inline=1\">show anyways</a>"));
}

async fn store_named(app: &axum::Router, id: &str, filename: &str, bytes: &[u8]) {
    let boundary = "----PrevBoundary";
    let mut body = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"id\"\r\n\r\n\
         {id}\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"filename\"\r\n\r\n\
         {filename}\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let (key, val) = api_key_header();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file")
                .header(key, val)
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn preview_renders_by_media_kind() {
    let dir = tempfile::tempdir().unwrap();
    let state = backend_state(dir.path(), None).await;
    let app = build_router(state);
    store_named(&app, "vid00001", "clip.mp4", b"fake-video").await;
    store_named(&app, "aud00001", "song.mp3", b"fake-audio").await;
    store_named(&app, "img00001", "pic.png", b"fake-image").await;
    store_named(&app, "txt00001", "notes.txt", b"hello text preview").await;
    store_named(&app, "zip00001", "archive.zip", b"fake-zip").await;

    let (status, _, body) = get_public(&app, "/v/vid00001.mp4", None).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("<video") && page.contains("/f/vid00001.mp4"));
    assert!(page.contains("og:video"));

    let (status, _, body) = get_public(&app, "/v/aud00001.mp3", None).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("<audio") && page.contains("/f/aud00001.mp3"));

    let (status, _, body) = get_public(&app, "/v/img00001.png", None).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("<img") && page.contains("og:image"));

    let (status, _, body) = get_public(&app, "/v/txt00001.txt", None).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("textview") && page.contains("/f/txt00001.txt"));

    let (status, _, body) = get_public(&app, "/v/zip00001.zip", None).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("/d/zip00001.zip") && page.contains("Download"));
    assert!(!page.contains("preview-card"));
    assert!(page.contains("discord:component-embed"));
}

#[tokio::test]
async fn preview_bots_get_raw_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let state = backend_state(dir.path(), None).await;
    let app = build_router(state);
    store_named(&app, "bot00001", "notes.txt", b"hello bots").await;

    let (status, headers, body) = get_bare(&app, "/v/bot00001.txt", Some("curl/8.5.0")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_slice(), b"hello bots");
    assert_eq!(
        headers.get("cache-control").and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    let (status, _, body) = get_bare(&app, "/v/bot00001.txt", Some("computercraft/1.109.2")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_slice(), b"hello bots");

    let (status, _, body) = get_bare(&app, "/v/bot00001.txt", Some("some-lua-client/1.0")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_slice(), b"hello bots");

    let (status, _, body) = get_bare(&app, "/v/bot00001.txt", Some("Discordbot/2.0")).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("discord:component-embed"));
    assert!(page.contains("og:title"));
    assert!(
        page.contains("NOT the raw file"),
        "preview must tell non-browser clients where the raw bytes are"
    );

    let (status, _, body) = get_public(&app, "/v/bot00001.txt", None).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("data:image/webp;base64,"));
    assert!(page.contains("preview, NOT the raw file"));
    assert!(!page.contains("fsbtn"));
    assert!(!page.contains("requestFullscreen"));
    assert!(!page.contains("Truncated preview"));
    assert!(page.contains("IntersectionObserver"));
}

#[tokio::test]
async fn preview_protected_bot_gets_raw_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_backend(
        200,
        serde_json::json!({
            "protected": true,
            "is_encrypted": true,
            "filename": "secret.txt",
            "key_version": 1,
            "gateway_origin": "https://box.example",
        }),
    )
    .await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);
    store_bytes(&app, "protbot01", b"ciphertext").await;

    let (status, _, body) = get_bare(&app, "/v/protbot01.txt", Some("curl/8.5.0")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_slice(), b"ciphertext");
}

#[tokio::test]
async fn preview_page_csp_allows_brand_font() {
    let dir = tempfile::tempdir().unwrap();
    let state = backend_state(dir.path(), None).await;
    let app = build_router(state);
    store_named(&app, "font0001", "notes.txt", b"hi").await;

    let (status, headers, _) = get_public(&app, "/v/font0001.txt", None).await;
    assert_eq!(status, StatusCode::OK);
    let csp = headers
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(csp.contains("font-src"), "{csp}");
    assert!(csp.contains("data:"), "{csp}");
}

#[tokio::test]
async fn preview_missing_and_protected() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_backend(
        200,
        serde_json::json!({
            "protected": true,
            "is_encrypted": true,
            "filename": "secret.mp4",
            "key_version": 1,
            "gateway_origin": "https://box.example",
        }),
    )
    .await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);
    store_named(&app, "prot0001", "secret.mp4", b"ciphertext").await;

    let (status, headers, body) = get_public(&app, "/v/prot0001.mp4", None).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("password-protected"));
    assert!(page.contains("mode: \"preview\""));
    assert!(page.contains("href=\"/f/prot0001?inline=1\">show anyways</a>"));

    assert!(page.contains("id=\"topdl\""));
    assert!(page.contains("id=\"topraw\""));
    assert!(page.contains("dl-hero"));
    assert!(page.contains("renderDlHero"));
    let csp = headers
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(csp.contains("frame-src blob:"), "{csp}");

    let (status, _, _) = get_public(&app, "/v/nosuchid.mp4", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn hot_file_serves_via_f_without_hot_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_backend(
        200,
        serde_json::json!({
            "protected": false,
            "filename": "hot.txt",
            "tier": "hot",
            "r2_key": "hot/hot00001.txt",
            "r2_url": "https://r.example/hot/hot00001.txt",
        }),
    )
    .await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);
    store_bytes(&app, "hot00001", b"local-bytes").await;

    let (status, headers, body) = get_public(&app, "/f/hot00001.txt", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"local-bytes");
    let location = headers
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        !location.contains("/hot/"),
        "must not redirect to /hot/, got: {location}"
    );
}

#[tokio::test]
async fn standard_file_serves_locally() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_backend(
        200,
        serde_json::json!({"protected": false, "filename": "std.txt", "tier": "standard"}),
    )
    .await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);
    store_bytes(&app, "std00001", b"local-bytes").await;

    let (status, _, body) = get_public(&app, "/f/std00001.txt", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"local-bytes");
}

#[tokio::test]
async fn hot_protected_shell_uses_local_ciphertext() {
    let dir = tempfile::tempdir().unwrap();
    let backend = mock_backend(
        200,
        serde_json::json!({
            "protected": true,
            "filename": "secret.mp4",
            "key_version": 1,
            "gateway_origin": "https://box.example",
            "tier": "hot",
            "r2_key": "hot/sec00001.mp4",
            "r2_url": "https://r.example/hot/sec00001.mp4",
        }),
    )
    .await;
    let state = backend_state(dir.path(), Some(backend)).await;
    let app = build_router(state);
    store_named(&app, "sec00001", "secret.mp4", b"ciphertext").await;

    let (status, _, body) = get_public(&app, "/f/sec00001.mp4", None).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("/f/sec00001?inline=1"));
    assert!(!page.contains("https://r.example/hot/"));
}

#[tokio::test]
async fn promote_needs_r2_configured() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let app = build_router(state);
    let (key, val) = api_key_header();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/abc12345/promote")
                .header(key, val)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/abc12345/demote")
                .header(key, val)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["removed"], 0);

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/file/bad!!id/promote")
                .header(key, val)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}
