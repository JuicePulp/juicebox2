mod common;

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use juiceback::{routes::build_router, state::AppState, utils::hash_ip_for_ban};
use tower::ServiceExt;

fn session_count(state: &Arc<AppState>) -> i64 {
    let conn = state.db.get().unwrap();
    conn.query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
        .unwrap()
}

fn request(method: &str, uri: &str) -> Request<Body> {
    common::with_connect_info(
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap(),
    )
}

#[tokio::test]
async fn unmatched_path_does_not_create_a_session() {
    let state = common::test_state();
    let app = build_router(Arc::clone(&state));

    let resp = app
        .oneshot(request("GET", "/definitely-not-a-route"))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(session_count(&state), 0);
}

#[tokio::test]
async fn public_route_does_not_create_a_session() {
    let state = common::test_state();
    let app = build_router(Arc::clone(&state));

    let resp = app.oneshot(request("GET", "/api/health")).await.unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(session_count(&state), 0);
}

#[tokio::test]
async fn identity_route_mints_once_and_the_cookie_is_reused() {
    let state = common::test_state();
    let app = build_router(Arc::clone(&state));

    let resp = app
        .clone()
        .oneshot(request("POST", "/api/device/ping"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let set_cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .expect("first identity request must set the session cookie")
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.starts_with("box_session="));
    assert_eq!(session_count(&state), 1);

    let cookie = set_cookie.split(';').next().unwrap().to_string();
    let resp = app
        .oneshot(common::with_connect_info(
            Request::builder()
                .method("POST")
                .uri("/api/device/ping")
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers().get(header::SET_COOKIE).is_none(),
        "an existing session must not be re-minted"
    );
    assert_eq!(session_count(&state), 1);
}

#[tokio::test]
async fn banned_ip_is_rejected_without_a_session_insert() {
    let state = common::test_state_with_proxies();
    let hashed = hash_ip_for_ban("192.168.1.100", &state.config.ip_pepper);
    state.banned_ips.insert(hashed, ());
    let app = build_router(Arc::clone(&state));

    let resp = app
        .oneshot(common::with_connect_info(
            Request::builder()
                .method("POST")
                .uri("/api/device/ping")
                .header("x-forwarded-for", "192.168.1.100")
                .body(Body::empty())
                .unwrap(),
        ))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(session_count(&state), 0);
}

#[tokio::test]
async fn session_minting_is_rate_limited_per_ip() {
    let state = common::test_state();
    let app = build_router(Arc::clone(&state));

    let mut minted = 0;
    let mut limited = 0;
    for _ in 0..20 {
        let resp = app
            .clone()
            .oneshot(request("POST", "/api/device/ping"))
            .await
            .unwrap();
        match resp.status() {
            StatusCode::OK => minted += 1,
            StatusCode::TOO_MANY_REQUESTS => limited += 1,
            other => panic!("unexpected status {other}"),
        }
    }

    assert!(limited > 0, "cookie-less loop must hit the limiter");
    assert!(minted < 20, "the limiter must cap session creation");
    assert_eq!(session_count(&state), minted);
}
