//! MCP transport (`rmcp`) over the shared [`Handler`] (Decision 7635 — the
//! official Rust MCP SDK, not `astraea-mcp`).
//!
//! Unlike REST, a stdio MCP server is launched per agent session, so it is
//! bound to a **single namespace + API key at construction** — there is no
//! per-call key. The tool surface mirrors the cache operations.
//!
//! Tool business logic lives in the private `*_impl` methods (unit-tested
//! below); the `#[tool]` methods are thin adapters that map [`HandlerError`] to
//! [`ErrorData`] and wrap results in a [`CallToolResult`].

use std::sync::Arc;

use eunomia_core::{Entry, Filter, Hit, StoreError};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, Content, ServerCapabilities, ServerInfo};
use rmcp::transport::io::stdio;
use rmcp::{tool, tool_handler, tool_router, ErrorData, ServerHandler, ServiceExt};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::handler::{Handler, HandlerError};

/// Map a handler error to an MCP error with an appropriate JSON-RPC code.
fn to_mcp(err: HandlerError) -> ErrorData {
    match &err {
        HandlerError::Unauthorized => ErrorData::invalid_request(err.to_string(), None),
        HandlerError::Store(StoreError::DimensionMismatch { .. }) => {
            ErrorData::invalid_params(err.to_string(), None)
        }
        _ => ErrorData::internal_error(err.to_string(), None),
    }
}

#[derive(Deserialize, JsonSchema)]
struct StoreArgs {
    /// Exact key for the entry.
    id: String,
    /// Optional semantic embedding (must match the namespace dimension).
    #[serde(default)]
    embedding: Option<Vec<f32>>,
    /// Arbitrary JSON value to store.
    value: serde_json::Value,
    /// Optional time-to-live in seconds.
    #[serde(default)]
    ttl_secs: Option<u64>,
    /// Optional tags for hybrid filtering.
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
struct RecallArgs {
    /// Query embedding.
    embedding: Vec<f32>,
    /// Number of nearest neighbours to return.
    k: usize,
    /// If non-empty, only entries carrying all these tags match.
    #[serde(default)]
    tags: Vec<String>,
    /// If true, drop entries past their TTL.
    #[serde(default)]
    exclude_expired: bool,
}

#[derive(Deserialize, JsonSchema)]
struct IdArg {
    /// Entry id.
    id: String,
}

/// An MCP server bound to one namespace (via the API key it was launched with).
pub struct McpServer {
    handler: Arc<Handler>,
    api_key: String,
}

impl McpServer {
    pub fn new(handler: Arc<Handler>, api_key: impl Into<String>) -> Self {
        Self {
            handler,
            api_key: api_key.into(),
        }
    }

    // --- testable business logic (transport-free) ---

    fn store_impl(&self, a: StoreArgs) -> Result<(), HandlerError> {
        self.handler
            .store_working_memory(&self.api_key, a.id, a.embedding, a.value, a.ttl_secs, a.tags)
    }

    fn recall_impl(&self, a: RecallArgs) -> Result<Vec<Hit>, HandlerError> {
        let filter = if a.tags.is_empty() && !a.exclude_expired {
            None
        } else {
            Some(Filter {
                tags: a.tags,
                exclude_expired: a.exclude_expired,
            })
        };
        self.handler
            .recall_nearest_concept(&self.api_key, a.embedding, a.k, filter)
    }

    fn get_impl(&self, id: &str) -> Result<Option<Entry>, HandlerError> {
        self.handler.get(&self.api_key, id)
    }

    fn forget_impl(&self, id: &str) -> Result<bool, HandlerError> {
        self.handler.forget(&self.api_key, id)
    }

    fn promote_impl(&self, id: &str) -> Result<(), HandlerError> {
        self.handler.promote(&self.api_key, id)
    }
}

#[tool_router]
impl McpServer {
    #[tool(
        name = "store_working_memory",
        description = "Store a working-memory entry (id, optional embedding, JSON value, optional TTL and tags) in the agent's namespace."
    )]
    async fn store_working_memory(
        &self,
        Parameters(args): Parameters<StoreArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.store_impl(args).map_err(to_mcp)?;
        Ok(CallToolResult::success(vec![Content::text("stored")]))
    }

    #[tool(
        name = "recall_nearest_concept",
        description = "Semantic nearest-neighbour recall over the namespace, with optional tag filter and TTL exclusion. Returns scored hits as JSON."
    )]
    async fn recall_nearest_concept(
        &self,
        Parameters(args): Parameters<RecallArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hits = self.recall_impl(args).map_err(to_mcp)?;
        let json = serde_json::to_string(&hits).unwrap_or_else(|_| "[]".into());
        Ok(CallToolResult::success(vec![Content::text(json)]))
    }

    #[tool(name = "get", description = "Exact key lookup; returns the entry as JSON, or null if absent.")]
    async fn get(&self, Parameters(args): Parameters<IdArg>) -> Result<CallToolResult, ErrorData> {
        let entry = self.get_impl(&args.id).map_err(to_mcp)?;
        let text = match entry {
            Some(e) => serde_json::to_string(&e).unwrap_or_default(),
            None => "null".to_string(),
        };
        Ok(CallToolResult::success(vec![Content::text(text)]))
    }

    #[tool(name = "forget", description = "Remove an entry by id; reports whether it existed.")]
    async fn forget(&self, Parameters(args): Parameters<IdArg>) -> Result<CallToolResult, ErrorData> {
        let removed = self.forget_impl(&args.id).map_err(to_mcp)?;
        Ok(CallToolResult::success(vec![Content::text(format!(
            "removed={removed}"
        ))]))
    }

    #[tool(
        name = "promote",
        description = "Tier an entry into long-term AstraeaDB storage (requires the server be built with --features astraea)."
    )]
    async fn promote(&self, Parameters(args): Parameters<IdArg>) -> Result<CallToolResult, ErrorData> {
        self.promote_impl(&args.id).map_err(to_mcp)?;
        Ok(CallToolResult::success(vec![Content::text("promoted")]))
    }
}

#[tool_handler]
impl ServerHandler for McpServer {
    fn get_info(&self) -> ServerInfo {
        // ServerInfo is #[non_exhaustive]; build from Default and set fields.
        let mut info = ServerInfo::default();
        info.instructions = Some(
            "Eunomia working-memory cache for agents. Tools: store_working_memory, \
             recall_nearest_concept, get, forget, promote."
                .to_string(),
        );
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info
    }
}

/// Serve the MCP tool surface over stdio, bound to `api_key`'s namespace. Blocks
/// until the client disconnects. **Logs to stderr only** — stdout is the MCP
/// channel.
pub async fn serve_stdio(handler: Arc<Handler>, api_key: impl Into<String>) -> anyhow::Result<()> {
    let server = McpServer::new(handler, api_key);
    let service = server
        .serve(stdio())
        .await
        .map_err(|e| anyhow::anyhow!("MCP serve failed: {e}"))?;
    service
        .waiting()
        .await
        .map_err(|e| anyhow::anyhow!("MCP service error: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build, NamespaceSpec, ServerConfig};
    use serde_json::json;

    fn server() -> McpServer {
        let handler = build(ServerConfig {
            namespaces: vec![NamespaceSpec {
                name: "a".into(),
                dim: 3,
                api_key: "k".into(),
            }],
        });
        McpServer::new(Arc::new(handler), "k")
    }

    #[test]
    fn store_recall_get_forget_round_trip() {
        let s = server();
        s.store_impl(StoreArgs {
            id: "rust".into(),
            embedding: Some(vec![1.0, 0.0, 0.0]),
            value: json!("rust"),
            ttl_secs: None,
            tags: vec![],
        })
        .unwrap();
        s.store_impl(StoreArgs {
            id: "py".into(),
            embedding: Some(vec![0.0, 1.0, 0.0]),
            value: json!("py"),
            ttl_secs: None,
            tags: vec![],
        })
        .unwrap();

        let hits = s
            .recall_impl(RecallArgs {
                embedding: vec![1.0, 0.0, 0.0],
                k: 1,
                tags: vec![],
                exclude_expired: false,
            })
            .unwrap();
        assert_eq!(hits[0].entry.key.id, "rust");

        assert!(s.get_impl("rust").unwrap().is_some());
        assert!(s.forget_impl("rust").unwrap());
        assert!(s.get_impl("rust").unwrap().is_none());
    }

    #[test]
    fn error_mapping() {
        let s = server();
        // wrong dimension -> handler error (would map to invalid_params over MCP).
        assert!(s
            .store_impl(StoreArgs {
                id: "x".into(),
                embedding: Some(vec![1.0, 2.0]),
                value: json!(null),
                ttl_secs: None,
                tags: vec![],
            })
            .is_err());
        // promote is unavailable without the astraea feature.
        assert!(s.promote_impl("x").is_err());
    }
}
