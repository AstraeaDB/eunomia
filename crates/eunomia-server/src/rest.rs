//! REST transport (axum) over the shared [`Handler`].
//!
//! Endpoints map 1:1 to the cache tool surface; the API key is taken from the
//! `x-api-key` header. [`HandlerError`] is mapped to HTTP status codes here so
//! the handler stays transport-agnostic.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use eunomia_core::{Filter, StoreError};
use serde::Deserialize;
use serde_json::json;

use crate::handler::{Handler, HandlerError};

type Shared = Arc<Handler>;

const API_KEY_HEADER: &str = "x-api-key";

fn api_key(headers: &HeaderMap) -> Result<&str, HandlerError> {
    headers
        .get(API_KEY_HEADER)
        .and_then(|v| v.to_str().ok())
        .ok_or(HandlerError::Unauthorized)
}

impl IntoResponse for HandlerError {
    fn into_response(self) -> Response {
        let status = match &self {
            HandlerError::Unauthorized => StatusCode::UNAUTHORIZED,
            HandlerError::NamespaceNotFound(_) => StatusCode::NOT_FOUND,
            HandlerError::TieringUnavailable => StatusCode::NOT_IMPLEMENTED,
            HandlerError::Store(StoreError::DimensionMismatch { .. }) => StatusCode::BAD_REQUEST,
            HandlerError::Store(StoreError::NotFound(_)) => StatusCode::NOT_FOUND,
            HandlerError::Tier(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, Json(json!({ "error": self.to_string() }))).into_response()
    }
}

#[derive(Deserialize)]
struct StoreRequest {
    id: String,
    #[serde(default)]
    embedding: Option<Vec<f32>>,
    value: serde_json::Value,
    #[serde(default)]
    ttl_secs: Option<u64>,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
struct RecallRequest {
    embedding: Vec<f32>,
    k: usize,
    #[serde(default)]
    filter: Option<Filter>,
}

async fn store(
    State(h): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<StoreRequest>,
) -> Result<StatusCode, HandlerError> {
    let key = api_key(&headers)?;
    h.store_working_memory(key, req.id, req.embedding, req.value, req.ttl_secs, req.tags)?;
    Ok(StatusCode::CREATED)
}

async fn recall(
    State(h): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<RecallRequest>,
) -> Result<impl IntoResponse, HandlerError> {
    let key = api_key(&headers)?;
    let hits = h.recall_nearest_concept(key, req.embedding, req.k, req.filter)?;
    Ok(Json(hits))
}

async fn get_entry(
    State(h): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, HandlerError> {
    let key = api_key(&headers)?;
    match h.get(key, &id)? {
        Some(entry) => Ok(Json(entry).into_response()),
        None => Ok(StatusCode::NOT_FOUND.into_response()),
    }
}

async fn forget(
    State(h): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, HandlerError> {
    let key = api_key(&headers)?;
    let removed = h.forget(key, &id)?;
    Ok(Json(json!({ "removed": removed })))
}

async fn promote(
    State(h): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, HandlerError> {
    let key = api_key(&headers)?;
    h.promote(key, &id)?;
    Ok(StatusCode::OK)
}

/// Build the REST router wrapping a shared [`Handler`].
pub fn router(handler: Shared) -> Router {
    Router::new()
        .route("/v1/memory", post(store))
        .route("/v1/recall", post(recall))
        .route("/v1/memory/{id}", get(get_entry).delete(forget))
        .route("/v1/memory/{id}/promote", post(promote))
        .with_state(handler)
}
