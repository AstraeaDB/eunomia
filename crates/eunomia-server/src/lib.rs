//! `eunomia-server` — the API gateway and binary.
//!
//! Phase B (this crate) hosts a [`Store`](eunomia_core::Store) per namespace and
//! exposes the cache tool surface through a transport-agnostic [`Handler`]. The
//! MCP / gRPC / REST transports (B2) all route through that handler. AstraeaDB
//! tiering is wired only behind the `astraea` feature (Phase C).

pub mod auth;
pub mod config;
pub mod grpc;
pub mod handler;
pub mod mcp;
pub mod rest;
pub mod state;
pub mod tiering;

pub use config::{Config, NamespaceSpec, ServerConfig, TierBackend, TieringConfig};
pub use handler::{spawn_ttl_sweeper, Handler, HandlerError};
pub use tiering::Tiering;

use eunomia_core::{Namespace, NamespaceConfig};

use crate::auth::Auth;
use crate::state::Namespaces;

/// Build a [`Handler`] from a [`ServerConfig`] with no tiering (standalone).
pub fn build(config: ServerConfig) -> Handler {
    build_with_tiering(config, None)
}

/// Build a [`Handler`] from a [`ServerConfig`], optionally with write-behind
/// [`Tiering`]: create each configured namespace (pinning its dimension) and
/// grant its API key access.
pub fn build_with_tiering(config: ServerConfig, tiering: Option<Tiering>) -> Handler {
    let namespaces = Namespaces::new();
    let mut auth = Auth::new();
    for spec in config.namespaces {
        let namespace = Namespace::new(&spec.name);
        namespaces.create(NamespaceConfig::new(namespace.clone(), spec.dim));
        auth.insert(spec.api_key, namespace);
    }
    Handler::new(namespaces, auth, tiering)
}
