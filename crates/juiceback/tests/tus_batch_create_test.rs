//! Server-side batch part creation: one `POST /api/tus` with
//! `batch_lengths` metadata creates a TUS session per part.

mod common;

use std::sync::{Arc, atomic::Ordering};

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use juiceback::state::AppState;
use serde_json::Value;
use tower::ServiceExt;

fn b64(value: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(value)
}

fn tus_meta(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{key} {}", b64(value)))
        .collect::<Vec<_>>()
        .join(",")
}

struct CreateResult {
    status: StatusCode,
    location: Option<String>,
    cookie: Option<String>,
    json: Value,
}

async fn tus_create(
    app: &axum::Router,
    metadata: &str,
    upload_length: Option<u64>,
    cookie: Option<&str>,
) -> CreateResult {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api/tus")
        .header("Tus-Resumable", "1.0.0")
        .header("Upload-Metadata", metadata);
    if let Some(length) = upload_length {
        builder = builder.header("Upload-Length", length.to_string());
    }
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let location = response
        .headers()
        .get("location")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    // A real client sends this cookie back on later requests; without it every
    // request gets a fresh anonymous identity.
    let cookie = response
        .headers()
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::to_string);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    CreateResult {
        status,
        location,
        cookie,
        json,
    }
}

fn batch_metadata(session_id: &str, total_parts: usize, lengths: &str) -> String {
    tus_meta(&[
        ("filename", "big.bin"),
        ("mimetype", "application/octet-stream"),
        ("ttl", "24"),
        ("session_id", session_id),
        ("total_parts", &total_parts.to_string()),
        ("batch_lengths", lengths),
    ])
}

#[tokio::test]
async fn single_part_create_keeps_the_location_contract() {
    let state = common::test_state();
    let app = common::mock_router(state);
    let metadata = tus_meta(&[
        ("filename", "one.bin"),
        ("mimetype", "application/octet-stream"),
    ]);

    let result = tus_create(&app, &metadata, Some(42), None).await;
    assert_eq!(result.status, StatusCode::CREATED);
    assert!(
        result
            .location
            .as_deref()
            .is_some_and(|location| location.starts_with("/api/tus/")),
        "single-part create must keep the Location header"
    );
    assert!(result.json.get("parts").is_none());
}

#[tokio::test]
async fn batch_create_registers_every_part() {
    let state = common::test_state();
    let app = common::mock_router(Arc::clone(&state));

    // No Upload-Length: a batch may carry all sizes in metadata.
    let result = tus_create(
        &app,
        &batch_metadata("batch-session", 3, "10,20,30"),
        None,
        None,
    )
    .await;
    assert_eq!(result.status, StatusCode::CREATED, "{:?}", result.json);
    assert!(
        result.location.is_none(),
        "a batch response must use JSON, not the single-part Location header"
    );

    let parts = result.json["parts"].as_array().expect("parts array");
    assert_eq!(parts.len(), 3);
    let expected = [10_u64, 20, 30];
    for (index, part) in parts.iter().enumerate() {
        assert_eq!(part["part_index"], index);
        assert_eq!(part["length"], expected[index]);
        assert_eq!(
            part["location"],
            format!("/api/tus/{}", part["id"].as_str().unwrap())
        );
    }

    assert_eq!(state.tus.len(), 3);
    let session = state
        .part_sessions
        .get("batch-session")
        .expect("part session");
    assert_eq!(session.total_parts, 3);
    assert_eq!(session.declared_size.load(Ordering::SeqCst), 60);
    assert_eq!(session.part_ids.len(), 3);

    for (index, part) in parts.iter().enumerate() {
        let upload = state.tus.get(part["id"].as_str().unwrap()).expect("part");
        assert_eq!(upload.part_index, Some(index));
        assert_eq!(upload.session_id.as_deref(), Some("batch-session"));
        assert_eq!(upload.total_length, expected[index]);
        assert_eq!(upload.offset, 0);
    }
}

#[tokio::test]
async fn batch_create_is_all_or_nothing_on_existing_parts() {
    let state = common::test_state();
    let app = common::mock_router(Arc::clone(&state));
    let metadata = batch_metadata("dup-session", 3, "10,20,30");

    let first = tus_create(&app, &metadata, None, None).await;
    assert_eq!(first.status, StatusCode::CREATED);

    let retry = tus_create(&app, &metadata, None, first.cookie.as_deref()).await;
    assert_eq!(retry.status, StatusCode::CONFLICT);
    assert!(
        retry.location.is_some(),
        "a live duplicate should point at the existing part"
    );
    assert_eq!(state.tus.len(), 3, "a rejected batch must not add sessions");
}

#[tokio::test]
async fn batch_create_rejects_invalid_lists() {
    let state = common::test_state();
    let app = common::mock_router(state);

    let too_many = vec!["1"; juiceback::constants::MAX_TUS_PARALLEL_PARTS + 1].join(",");
    for lengths in ["", "10,,20", "x", too_many.as_str()] {
        let metadata = batch_metadata("invalid-session", 1, lengths);
        let result = tus_create(&app, &metadata, None, None).await;
        assert_eq!(result.status, StatusCode::BAD_REQUEST, "{lengths:?}");
    }
}

#[tokio::test]
async fn batch_create_requires_session_total_and_no_part_index() {
    let state = common::test_state();
    let app = common::mock_router(state);

    let cases = [
        // Missing session_id.
        tus_meta(&[("total_parts", "2"), ("batch_lengths", "1,1")]),
        // Missing total_parts.
        tus_meta(&[("session_id", "s"), ("batch_lengths", "1,1")]),
        // Batch has more parts than the declared total.
        tus_meta(&[
            ("session_id", "s"),
            ("total_parts", "1"),
            ("batch_lengths", "1,1"),
        ]),
        // A batch defines its own part indices.
        tus_meta(&[
            ("session_id", "s"),
            ("total_parts", "2"),
            ("part_index", "0"),
            ("batch_lengths", "1,1"),
        ]),
    ];
    for metadata in cases {
        let result = tus_create(&app, &metadata, None, None).await;
        assert_eq!(result.status, StatusCode::BAD_REQUEST, "{metadata}");
    }
}

#[tokio::test]
async fn batch_create_cannot_attach_to_another_users_session() {
    let state = common::test_state();
    let app = common::mock_router(Arc::clone(&state));
    let metadata = batch_metadata("shared-session", 1, "5");

    let first = tus_create(&app, &metadata, None, None).await;
    assert_eq!(first.status, StatusCode::CREATED);

    // The same user retrying sees their own existing part.
    let retry = tus_create(&app, &metadata, None, first.cookie.as_deref()).await;
    assert_eq!(retry.status, StatusCode::CONFLICT);

    // A different user must not see or extend it.
    let other = tus_create(&app, &metadata, None, None).await;
    assert_eq!(other.status, StatusCode::FORBIDDEN);
    assert!(other.json.get("parts").is_none());
}

#[tokio::test]
async fn batch_create_respects_the_file_size_cap() {
    let state = common::test_state();
    let app = common::mock_router(state);
    let max = common::test_jh_config().max_file_size_bytes;
    let lengths = format!("{max},1");
    let metadata = batch_metadata("too-big", 2, &lengths);

    let result = tus_create(&app, &metadata, None, None).await;
    assert_eq!(result.status, StatusCode::PAYLOAD_TOO_LARGE);

    // Upload-Length may describe the whole file; the largest reading is capped.
    let metadata = batch_metadata("too-big-total", 1, "1");
    let result = tus_create(&app, &metadata, Some(max + 1), None).await;
    assert_eq!(result.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn batch_parts_count_toward_the_per_ip_cap() {
    let state = common::test_state();
    let app = common::mock_router(Arc::clone(&state));
    let lengths = vec!["1"; juiceback::constants::MAX_TUS_PARALLEL_PARTS].join(",");

    // Two different anonymous owners on the same IP fill the per-IP cap.
    for session in ["cap-a", "cap-b"] {
        let metadata = batch_metadata(
            session,
            juiceback::constants::MAX_TUS_PARALLEL_PARTS,
            &lengths,
        );
        let result = tus_create(&app, &metadata, None, None).await;
        assert_eq!(
            result.status,
            StatusCode::CREATED,
            "{session}: {:?}",
            result.json
        );
    }
    assert_eq!(
        state.tus.len(),
        2 * juiceback::constants::MAX_TUS_PARALLEL_PARTS
    );

    // One more session from a third anonymous owner is over the cap.
    let metadata = tus_meta(&[("filename", "one-more.bin")]);
    let result = tus_create(&app, &metadata, Some(1), None).await;
    assert_eq!(result.status, StatusCode::TOO_MANY_REQUESTS);
}

async fn seed_reservation(state: &Arc<AppState>, id: &str, token: &str, size: i64) {
    let now = chrono::Utc::now().timestamp();
    let record = juiceback::db::FileRecord::new(
        id.to_string(),
        "big.bin".to_string(),
        "application/octet-stream".to_string(),
        size,
        token.to_string(),
        now,
        now + 3600,
        None,
        None,
    );
    juiceback::db::insert_pending_file(state, record)
        .await
        .expect("seed reservation");
}

fn reserved_metadata(
    session_id: &str,
    lengths: &str,
    reserve_id: &str,
    token: &str,
    file_size: Option<u64>,
) -> String {
    let total_parts = lengths.split(',').count().to_string();
    let mut pairs = vec![
        ("filename", "big.bin"),
        ("session_id", session_id),
        ("total_parts", total_parts.as_str()),
        ("batch_lengths", lengths),
        ("reserve_id", reserve_id),
        ("delete_token", token),
    ];
    let file_size = file_size.map(|size| size.to_string());
    if let Some(ref file_size) = file_size {
        pairs.push(("file_size", file_size.as_str()));
    }
    tus_meta(&pairs)
}

#[tokio::test]
async fn batch_with_reserve_rejects_an_unknown_layout() {
    let state = common::test_state();
    let app = common::mock_router(Arc::clone(&state));
    seed_reservation(&state, "reserve01", "reserve-token", 0).await;

    let metadata = reserved_metadata(
        "reserved-unknown",
        "10,10",
        "reserve01",
        "reserve-token",
        None,
    );
    let result = tus_create(&app, &metadata, None, None).await;
    assert_eq!(result.status, StatusCode::BAD_REQUEST, "{:?}", result.json);
}

#[tokio::test]
async fn batch_with_reserve_rejects_parts_beyond_the_reserved_size() {
    let state = common::test_state();
    let app = common::mock_router(Arc::clone(&state));
    seed_reservation(&state, "reserve02", "reserve-token-2", 100).await;

    let metadata = reserved_metadata(
        "reserved-oversize",
        "60,60",
        "reserve02",
        "reserve-token-2",
        Some(100),
    );
    let result = tus_create(&app, &metadata, None, None).await;
    assert_eq!(result.status, StatusCode::BAD_REQUEST, "{:?}", result.json);
}

#[tokio::test]
async fn batch_with_reserve_registers_each_part() {
    let state = common::test_state();
    let app = common::mock_router(Arc::clone(&state));
    seed_reservation(&state, "reserve03", "reserve-token-3", 100).await;

    let metadata = reserved_metadata(
        "reserved-ok",
        "50,50",
        "reserve03",
        "reserve-token-3",
        Some(100),
    );
    let result = tus_create(&app, &metadata, None, None).await;
    assert_eq!(result.status, StatusCode::CREATED, "{:?}", result.json);
    let parts = result.json["parts"].as_array().expect("parts array");
    assert_eq!(parts.len(), 2);
    for part in parts {
        let upload = state.tus.get(part["id"].as_str().unwrap()).expect("part");
        assert_eq!(upload.reserve_id.as_deref(), Some("reserve03"));
        assert_eq!(upload.reservation_token.as_deref(), Some("reserve-token-3"));
        assert_eq!(upload.capability, "reserve-token-3");
    }
}
