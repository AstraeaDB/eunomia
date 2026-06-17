//! The transport-agnostic request handler — the cache tool surface (PRD 5.4)
//! that the MCP / gRPC / REST gateways (B2) all route through.
//!
//! Every operation takes an API key, resolves it to a namespace via [`Auth`],
//! fetches that namespace's [`StoreHandle`], and performs the operation under
//! the store's lock. AstraeaDB never enters here; tiering (`promote`) is wired
//! in Phase C behind the `astraea` feature. Errors are typed ([`HandlerError`])
//! so each transport can map them to its own status codes.

use eunomia_core::{Entry, Filter, Hit, Key, Namespace, Query, StoreError};
use thiserror::Error;

use crate::auth::Auth;
use crate::state::{Namespaces, StoreHandle};
use crate::tiering::Tiering;

/// Failure modes shared across transports.
#[derive(Debug, Error)]
pub enum HandlerError {
    #[error("unauthorized: unknown API key")]
    Unauthorized,
    #[error("namespace '{0}' not found")]
    NamespaceNotFound(String),
    #[error("promote requires tiering (build with --features astraea); not enabled")]
    TieringUnavailable,
    #[error("tier error: {0}")]
    Tier(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Holds the namespace registry + auth and exposes the cache operations.
pub struct Handler {
    namespaces: Namespaces,
    auth: Auth,
    /// Write-behind tiering, present only when the server is built with the
    /// `astraea` feature and a bridge is configured.
    tiering: Option<Tiering>,
}

impl Handler {
    pub fn new(namespaces: Namespaces, auth: Auth, tiering: Option<Tiering>) -> Self {
        Self {
            namespaces,
            auth,
            tiering,
        }
    }

    pub fn namespace_count(&self) -> usize {
        self.namespaces.len()
    }

    /// Resolve an API key to its namespace and that namespace's store, or error
    /// if the key is unauthorized / the namespace is missing. The borrowed
    /// `&Namespace` is used to scope tier-reference lookups (read-through);
    /// callers that don't need it bind it to `_`.
    fn resolve(&self, api_key: &str) -> Result<(&Namespace, StoreHandle), HandlerError> {
        let namespace = self
            .auth
            .resolve(api_key)
            .ok_or(HandlerError::Unauthorized)?;
        let store = self
            .namespaces
            .get(namespace)
            .ok_or_else(|| HandlerError::NamespaceNotFound(namespace.to_string()))?;
        Ok((namespace, store))
    }

    /// `store_working_memory` — insert/replace an entry in the caller's
    /// namespace.
    pub fn store_working_memory(
        &self,
        api_key: &str,
        id: String,
        embedding: Option<Vec<f32>>,
        value: serde_json::Value,
        ttl_secs: Option<u64>,
        tags: Vec<String>,
    ) -> Result<(), HandlerError> {
        let (_, store) = self.resolve(api_key)?;
        let mut entry = Entry {
            key: Key { id, embedding },
            value,
            metadata: Default::default(),
        };
        entry.metadata.ttl_secs = ttl_secs;
        entry.metadata.tags = tags;
        let mut guard = store.write();
        guard.put(entry)?;
        Ok(())
    }

    /// `recall_nearest_concept` — nearest-neighbor search, optionally filtered.
    pub fn recall_nearest_concept(
        &self,
        api_key: &str,
        query: Vec<f32>,
        k: usize,
        filter: Option<Filter>,
    ) -> Result<Vec<Hit>, HandlerError> {
        let (_, store) = self.resolve(api_key)?;
        let query = match filter {
            Some(filter) => Query::Hybrid {
                embedding: query,
                k,
                filter,
            },
            None => Query::Semantic { embedding: query, k },
        };
        let guard = store.read();
        let hits = guard.execute(&query)?;
        Ok(hits)
    }

    /// `get` — exact key lookup, with **read-through** to the tier on a miss.
    ///
    /// A hot-store hit returns immediately. On a miss, if tiering is configured
    /// and the key was tiered before eviction, its recorded reference is
    /// resolved back through the [`Tier`](eunomia_core::Tier) seam. The seam
    /// returns the value only, so a read-through hit is reconstructed as an
    /// [`Entry`] with the resolved value and *default* metadata (the original
    /// embedding/tags/timestamps are not rehydrated). Standalone (no tiering),
    /// a miss is just `None`.
    pub fn get(&self, api_key: &str, id: &str) -> Result<Option<Entry>, HandlerError> {
        let (namespace, store) = self.resolve(api_key)?;
        if let Some(entry) = store.read().get(id).cloned() {
            return Ok(Some(entry));
        }
        if let Some(tiering) = &self.tiering {
            if let Some(value) = tiering
                .resolve_evicted(namespace, id)
                .map_err(|e| HandlerError::Tier(e.into()))?
            {
                return Ok(Some(Entry {
                    key: Key::id(id),
                    value,
                    metadata: Default::default(),
                }));
            }
        }
        Ok(None)
    }

    /// `forget` — remove an entry entirely: drop it from the hot store **and**
    /// drop any recorded tier reference, so a subsequent read-through `get` will
    /// not resolve it. Returns whether anything was removed (hot store or tier
    /// reference). Contrast with [`Handler::evict`], which preserves the cold
    /// value for read-through.
    pub fn forget(&self, api_key: &str, id: &str) -> Result<bool, HandlerError> {
        let (namespace, store) = self.resolve(api_key)?;
        let removed_hot = store.write().remove(id).is_some();
        let removed_ref = match &self.tiering {
            Some(tiering) => tiering.forget_ref(namespace, id),
            None => false,
        };
        Ok(removed_hot || removed_ref)
    }

    /// `evict` — demote an entry to the cold tier: remove it from the hot store
    /// and (write-behind) flush it so a later `get` can read through to it.
    /// Unlike [`Handler::forget`], the cold value is preserved. If the entry was
    /// already tiered (e.g. via [`Handler::promote`]) its reference is kept and
    /// the redundant re-flush is skipped. Returns whether an entry was present
    /// in the hot store.
    ///
    /// This is an internal lifecycle primitive — the eviction trigger that the
    /// TTL-sweep / capacity evictor drive — not part of the agent tool surface,
    /// so it is not exposed through the REST/MCP/gRPC transports. Without
    /// tiering configured it simply drops the entry.
    pub fn evict(&self, api_key: &str, id: &str) -> Result<bool, HandlerError> {
        let (namespace, store) = self.resolve(api_key)?;
        let Some(entry) = store.write().remove(id) else {
            return Ok(false);
        };
        self.flush_evicted(namespace, entry);
        Ok(true)
    }

    /// Write-behind flush of an entry that just left the hot store into the cold
    /// tier, unless it was already tiered (e.g. via [`promote`](Handler::promote)).
    /// Shared by [`evict`](Handler::evict) and [`sweep_expired`](Handler::sweep_expired).
    /// Without tiering configured this is a no-op and the value is simply dropped.
    fn flush_evicted(&self, namespace: &Namespace, entry: Entry) {
        if let Some(tiering) = &self.tiering {
            if !tiering.has_ref(namespace, &entry.key.id) {
                tiering.enqueue(namespace, entry);
            }
        }
    }

    /// Run one TTL-eviction pass across every namespace: remove entries that
    /// have expired ([`Metadata::is_expired`](eunomia_core::Metadata::is_expired))
    /// and write-behind-flush each to the cold tier so it stays
    /// read-through-resolvable. Returns the number of entries evicted. Driven on
    /// a timer by [`spawn_ttl_sweeper`]; callable directly (e.g. in tests).
    pub fn sweep_expired(&self) -> usize {
        let now = std::time::SystemTime::now();
        let mut evicted = 0;
        for (namespace, store) in self.namespaces.snapshot() {
            for entry in store.write().remove_expired(now) {
                self.flush_evicted(&namespace, entry);
                evicted += 1;
            }
        }
        evicted
    }

    /// `promote` — tier an entry into long-term storage via write-behind. The
    /// entry is queued and flushed off the hot path; this returns as soon as
    /// it's enqueued. Errors if the key is unknown, tiering is not configured
    /// (no `astraea` bridge), or the entry does not exist.
    pub fn promote(&self, api_key: &str, id: &str) -> Result<(), HandlerError> {
        let (namespace, store) = self.resolve(api_key)?;
        let tiering = self
            .tiering
            .as_ref()
            .ok_or(HandlerError::TieringUnavailable)?;
        let entry = store
            .read()
            .get(id)
            .cloned()
            .ok_or_else(|| HandlerError::Store(StoreError::NotFound(id.to_string())))?;
        tiering.enqueue(namespace, entry);
        Ok(())
    }
}

/// Spawn a background task that runs [`Handler::sweep_expired`] every
/// `interval`, evicting TTL-expired entries off the request path. The first
/// pass runs immediately, then once per `interval` (missed ticks are skipped,
/// not bunched). Returns the task's
/// [`JoinHandle`](tokio::task::JoinHandle) — dropping it detaches the sweeper
/// (it stops when the runtime shuts down); `.abort()` stops it sooner. Must be
/// called within a Tokio runtime.
pub fn spawn_ttl_sweeper(
    handler: std::sync::Arc<Handler>,
    interval: std::time::Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            handler.sweep_expired();
        }
    })
}
