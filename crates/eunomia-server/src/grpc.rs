//! gRPC transport (`tonic`) over the shared [`Handler`].
//!
//! The API key travels in request metadata (`x-api-key`), mirroring REST.
//! Arbitrary JSON values cross the wire as serialized strings (`value_json` /
//! `entry_json`). [`HandlerError`] maps to a gRPC [`Status`].

use std::net::SocketAddr;
use std::sync::Arc;

use eunomia_core::{Filter, StoreError};
use tonic::{Request, Response, Status};

use crate::handler::{Handler, HandlerError};

/// Generated protobuf types + service scaffolding (`proto/eunomia.proto`).
pub mod proto {
    tonic::include_proto!("eunomia.v1");
}

use proto::cache_server::{Cache, CacheServer};
use proto::{
    ForgetRequest, ForgetResponse, GetRequest, GetResponse, PromoteRequest, PromoteResponse,
    RecallRequest, RecallResponse, ScoredEntry, StoreRequest, StoreResponse,
};

fn to_status(err: HandlerError) -> Status {
    match &err {
        HandlerError::Unauthorized => Status::unauthenticated(err.to_string()),
        HandlerError::NamespaceNotFound(_) => Status::not_found(err.to_string()),
        HandlerError::TieringUnavailable => Status::unimplemented(err.to_string()),
        HandlerError::Store(StoreError::DimensionMismatch { .. }) => {
            Status::invalid_argument(err.to_string())
        }
        HandlerError::Store(StoreError::NotFound(_)) => Status::not_found(err.to_string()),
        HandlerError::Tier(_) => Status::internal(err.to_string()),
    }
}

fn api_key<T>(request: &Request<T>) -> Result<&str, Status> {
    request
        .metadata()
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| Status::unauthenticated("missing x-api-key metadata"))
}

/// The gRPC service: a thin adapter from protobuf messages to the [`Handler`].
pub struct CacheService {
    handler: Arc<Handler>,
}

#[tonic::async_trait]
impl Cache for CacheService {
    async fn store_working_memory(
        &self,
        request: Request<StoreRequest>,
    ) -> Result<Response<StoreResponse>, Status> {
        let key = api_key(&request)?.to_string();
        let r = request.into_inner();
        let embedding = (!r.embedding.is_empty()).then_some(r.embedding);
        // ttl_secs == 0 means "no TTL" on the wire (proto3 has no optional here).
        let ttl_secs = (r.ttl_secs != 0).then_some(r.ttl_secs);
        let value: serde_json::Value = serde_json::from_str(&r.value_json)
            .map_err(|e| Status::invalid_argument(format!("value_json: {e}")))?;
        self.handler
            .store_working_memory(&key, r.id, embedding, value, ttl_secs, r.tags)
            .map_err(to_status)?;
        Ok(Response::new(StoreResponse {}))
    }

    async fn recall_nearest_concept(
        &self,
        request: Request<RecallRequest>,
    ) -> Result<Response<RecallResponse>, Status> {
        let key = api_key(&request)?.to_string();
        let r = request.into_inner();
        let filter = if r.tags.is_empty() && !r.exclude_expired {
            None
        } else {
            Some(Filter {
                tags: r.tags,
                exclude_expired: r.exclude_expired,
            })
        };
        let hits = self
            .handler
            .recall_nearest_concept(&key, r.embedding, r.k as usize, filter)
            .map_err(to_status)?;
        let hits = hits
            .into_iter()
            .map(|h| ScoredEntry {
                entry_json: serde_json::to_string(&h.entry).unwrap_or_default(),
                score: h.score,
            })
            .collect();
        Ok(Response::new(RecallResponse { hits }))
    }

    async fn get(&self, request: Request<GetRequest>) -> Result<Response<GetResponse>, Status> {
        let key = api_key(&request)?.to_string();
        let r = request.into_inner();
        let (found, entry_json) = match self.handler.get(&key, &r.id).map_err(to_status)? {
            Some(entry) => (true, serde_json::to_string(&entry).unwrap_or_default()),
            None => (false, String::new()),
        };
        Ok(Response::new(GetResponse { found, entry_json }))
    }

    async fn forget(
        &self,
        request: Request<ForgetRequest>,
    ) -> Result<Response<ForgetResponse>, Status> {
        let key = api_key(&request)?.to_string();
        let r = request.into_inner();
        let removed = self.handler.forget(&key, &r.id).map_err(to_status)?;
        Ok(Response::new(ForgetResponse { removed }))
    }

    async fn promote(
        &self,
        request: Request<PromoteRequest>,
    ) -> Result<Response<PromoteResponse>, Status> {
        let key = api_key(&request)?.to_string();
        let r = request.into_inner();
        self.handler.promote(&key, &r.id).map_err(to_status)?;
        Ok(Response::new(PromoteResponse {}))
    }
}

/// Serve the gRPC `Cache` service on `addr`. Blocks until shutdown.
pub async fn serve(handler: Arc<Handler>, addr: SocketAddr) -> anyhow::Result<()> {
    let service = CacheServer::new(CacheService { handler });
    tonic::transport::Server::builder()
        .add_service(service)
        .serve(addr)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build, NamespaceSpec, ServerConfig};

    fn service() -> CacheService {
        let handler = build(ServerConfig {
            namespaces: vec![NamespaceSpec {
                name: "a".into(),
                dim: 3,
                api_key: "k".into(),
            }],
        });
        CacheService {
            handler: Arc::new(handler),
        }
    }

    fn keyed<T>(msg: T) -> Request<T> {
        let mut req = Request::new(msg);
        req.metadata_mut().insert("x-api-key", "k".parse().unwrap());
        req
    }

    #[tokio::test]
    async fn store_then_recall() {
        let svc = service();
        svc.store_working_memory(keyed(StoreRequest {
            id: "rust".into(),
            embedding: vec![1.0, 0.0, 0.0],
            value_json: "\"rust\"".into(),
            ttl_secs: 0,
            tags: vec![],
        }))
        .await
        .unwrap();

        let resp = svc
            .recall_nearest_concept(keyed(RecallRequest {
                embedding: vec![1.0, 0.0, 0.0],
                k: 1,
                tags: vec![],
                exclude_expired: false,
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(resp.hits.len(), 1);
        let entry: serde_json::Value = serde_json::from_str(&resp.hits[0].entry_json).unwrap();
        assert_eq!(entry["key"]["id"], "rust");
    }

    #[tokio::test]
    async fn missing_key_is_unauthenticated() {
        let svc = service();
        let status = svc
            .get(Request::new(GetRequest { id: "x".into() }))
            .await
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::Unauthenticated);
    }

    #[tokio::test]
    async fn wrong_dimension_is_invalid_argument() {
        let svc = service();
        let status = svc
            .store_working_memory(keyed(StoreRequest {
                id: "x".into(),
                embedding: vec![1.0, 2.0, 3.0, 4.0],
                value_json: "null".into(),
                ttl_secs: 0,
                tags: vec![],
            }))
            .await
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::InvalidArgument);
    }

    #[tokio::test]
    async fn promote_is_unimplemented() {
        let svc = service();
        let status = svc
            .promote(keyed(PromoteRequest { id: "x".into() }))
            .await
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::Unimplemented);
    }
}
