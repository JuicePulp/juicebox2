mod common;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use juiceback::routes::build_router;
use tower::ServiceExt;

#[tokio::test]
async fn admin_login_wrong_password() {
    let state = common::test_state();
    let hash = juiceback::auth::hash_password("correct-horse").unwrap();
    {
        let conn = state.db.get().unwrap();
        conn.execute(
            "INSERT INTO admins (username, password_hash) VALUES (?1, ?2)",
            rusqlite::params!["admin", hash],
        )
        .unwrap();
    }
    let app = build_router(state);

    let resp = app
        .clone()
        .oneshot(common::with_connect_info(
            Request::builder()
                .method("POST")
                .uri("/api/admin/login")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from("username=admin&password=wrong"))
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // The correct password proves the account exists, so the 401 above came
    // from the real password-verification branch and not the unknown-user path.
    let resp = app
        .oneshot(common::with_connect_info(
            Request::builder()
                .method("POST")
                .uri("/api/admin/login")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from("username=admin&password=correct-horse"))
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn admin_login_no_user() {
    let state = common::test_state();
    let app = build_router(state);

    let resp = app
        .oneshot(common::with_connect_info(
            Request::builder()
                .method("POST")
                .uri("/api/admin/login")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from("username=nonexistent&password=pass"))
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn admin_api_key_lifecycle() {
    use sha2::{Digest, Sha256};

    let state = common::test_state();
    let hash = juiceback::auth::hash_password("correct-horse").unwrap();
    {
        let conn = state.db.get().unwrap();
        conn.execute(
            "INSERT INTO admins (username, password_hash) VALUES (?1, ?2)",
            rusqlite::params!["admin", hash],
        )
        .unwrap();
    }
    let app = build_router(state);

    let resp = app
        .clone()
        .oneshot(common::with_connect_info(
            Request::builder()
                .method("POST")
                .uri("/api/admin/login")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from("username=admin&password=correct-horse"))
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let cookie = resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .trim()
        .to_owned();

    let resp = app
        .clone()
        .oneshot(common::with_connect_info(
            Request::builder()
                .method("POST")
                .uri("/api/admin/api-keys")
                .header("cookie", &cookie)
                .header("content-type", "application/json")
                .body(Body::from(r#"{"label":"ci"}"#))
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let created: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let key = created["key"].as_str().unwrap();
    let id = created["id"].as_i64().unwrap();
    assert!(key.starts_with("jbk_"));

    let resp = app
        .clone()
        .oneshot(common::with_connect_info(
            Request::builder()
                .uri("/internal/api-keys")
                .header("x-juicehost-api-key", "test-key")
                .body(Body::empty())
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let internal: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let expected = hex::encode(Sha256::digest(key.as_bytes()));
    assert_eq!(internal["hashes"], serde_json::json!([expected]));

    let resp = app
        .clone()
        .oneshot(common::with_connect_info(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/admin/api-keys/{id}"))
                .header("cookie", &cookie)
                .body(Body::empty())
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let resp = app
        .oneshot(common::with_connect_info(
            Request::builder()
                .uri("/internal/api-keys")
                .header("x-juicehost-api-key", "test-key")
                .body(Body::empty())
                .unwrap(),
        ))
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let internal: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(internal["hashes"], serde_json::json!([]));
}
