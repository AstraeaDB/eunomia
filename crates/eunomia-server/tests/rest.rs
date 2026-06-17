//! REST transport integration tests, driven in-process via `oneshot` (no port).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use eunomia_server::{build, rest, NamespaceSpec, ServerConfig};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt; // for `oneshot`

fn app() -> axum::Router {
    let handler = build(ServerConfig {
        namespaces: vec![NamespaceSpec {
            name: "a".into(),
            dim: 3,
            api_key: "k".into(),
        }],
    });
    rest::router(Arc::new(handler))
}

fn post(uri: &str, key: Option<&str>, body: Value) -> Request<Body> {
    let mut b = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(k) = key {
        b = b.header("x-api-key", k);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

async fn body_json(resp: axum::response::Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn store_then_recall_over_http() {
    let app = app();

    let resp = app
        .clone()
        .oneshot(post(
            "/v1/memory",
            Some("k"),
            json!({"id": "rust", "embedding": [1.0, 0.0, 0.0], "value": "rust"}),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    app.clone()
        .oneshot(post(
            "/v1/memory",
            Some("k"),
            json!({"id": "python", "embedding": [0.0, 1.0, 0.0], "value": "python"}),
        ))
        .await
        .unwrap();

    let resp = app
        .clone()
        .oneshot(post(
            "/v1/recall",
            Some("k"),
            json!({"embedding": [1.0, 0.0, 0.0], "k": 1}),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let hits = body_json(resp).await;
    assert_eq!(hits[0]["entry"]["key"]["id"], "rust");
}

#[tokio::test]
async fn missing_api_key_is_unauthorized() {
    let resp = app()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v1/memory/x")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn wrong_dimension_is_bad_request() {
    let resp = app()
        .oneshot(post(
            "/v1/memory",
            Some("k"),
            json!({"id": "x", "embedding": [1.0, 2.0, 3.0, 4.0], "value": 1}),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn get_and_forget_lifecycle() {
    let app = app();
    app.clone()
        .oneshot(post("/v1/memory", Some("k"), json!({"id": "x", "value": 42})))
        .await
        .unwrap();

    // get present
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/memory/x")
                .header("x-api-key", "k")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await["value"], json!(42));

    // delete
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/v1/memory/x")
                .header("x-api-key", "k")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await["removed"], json!(true));

    // get now 404
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/v1/memory/x")
                .header("x-api-key", "k")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn promote_is_not_implemented_without_tiering() {
    let resp = app()
        .oneshot(post("/v1/memory/x/promote", Some("k"), json!({})))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED);
}
