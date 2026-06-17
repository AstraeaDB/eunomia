//! `eunomia-astraea` — the optional bridge between Eunomia and AstraeaDB.
//!
//! This is the **only** Eunomia crate that depends on AstraeaDB. It implements
//! [`eunomia_core::Tier`] over an AstraeaDB [`Graph`], providing write-behind
//! tiering (`flush`) and reference resolution (`resolve`). It is built only
//! when `eunomia-server`'s `astraea` feature is enabled, and is excluded from
//! the workspace's `default-members`, so Eunomia builds and runs with zero
//! AstraeaDB code unless tiering is explicitly requested.
//!
//! Tiered entries become `CacheEntry`-labelled graph nodes whose properties
//! carry the Eunomia id, JSON value, and tags, and whose embedding is the
//! entry's embedding. The returned reference is an `astraea://node/<id>` URI
//! (Decision 7627); `eunomia-core` only ever sees it as an opaque string.

use anyhow::Result;
use astraea_core::traits::GraphOps;
use astraea_core::types::NodeId;
use astraea_graph::Graph;
use eunomia_core::{Entry, Tier};

/// The AstraeaDB node-reference URI scheme Eunomia resolves through (7627).
const URI_PREFIX: &str = "astraea://node/";

/// Write-behind bridge from Eunomia's in-memory store to an AstraeaDB graph.
pub struct AstraeaBridge {
    graph: Graph,
}

impl AstraeaBridge {
    /// Wrap an existing AstraeaDB graph as Eunomia's long-term tier.
    pub fn new(graph: Graph) -> Self {
        Self { graph }
    }

    /// An in-memory (non-durable) bridge — the default backend, used for tests
    /// and ephemeral tiering. Durable tiering (C2) is added behind a `durable`
    /// feature.
    pub fn in_memory() -> Self {
        use astraea_graph::test_utils::InMemoryStorage;
        Self::new(Graph::new(Box::new(InMemoryStorage::default())))
    }

    /// A durable bridge backed by `astraea-storage`'s on-disk engine at
    /// `data_dir` (feature `durable`). On open, the WAL is replayed and the id
    /// allocator resumes past existing nodes (via [`Graph::with_start_ids`]), so
    /// flushed entries survive a restart.
    #[cfg(feature = "durable")]
    pub fn durable(data_dir: impl AsRef<std::path::Path>) -> Result<Self> {
        let (storage, next_node_id, next_edge_id) =
            astraea_storage::DiskStorageEngine::open(data_dir)?;
        Ok(Self::new(Graph::with_start_ids(
            Box::new(storage),
            next_node_id,
            next_edge_id,
        )))
    }

    /// Force buffered writes to disk. Required for the durable backend to
    /// persist before a restart; a no-op-cost call for in-memory.
    pub fn sync(&self) -> Result<()> {
        self.graph.storage().flush()?;
        Ok(())
    }
}

impl Tier for AstraeaBridge {
    /// Flush an entry into the graph as a `CacheEntry` node, returning an
    /// `astraea://node/<id>` reference.
    fn flush(&self, entry: &Entry) -> Result<String> {
        let properties = serde_json::json!({
            "eunomia_id": entry.key.id,
            "value": entry.value,
            "tags": entry.metadata.tags,
        });
        let node_id = self.graph.create_node(
            vec!["CacheEntry".to_string()],
            properties,
            entry.key.embedding.clone(),
        )?;
        Ok(format!("{URI_PREFIX}{}", node_id.0))
    }

    /// Resolve an `astraea://node/<id>` reference back to the stored JSON value.
    /// A reference in any other scheme resolves to `None` (Eunomia passes such
    /// strings through untouched). A well-formed reference to a missing node
    /// also yields `None`.
    fn resolve(&self, reference: &str) -> Result<Option<serde_json::Value>> {
        let Some(id_str) = reference.strip_prefix(URI_PREFIX) else {
            return Ok(None);
        };
        let id: u64 = id_str
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid node id in reference '{reference}'"))?;
        match self.graph.get_node(NodeId(id))? {
            Some(node) => Ok(node.properties.get("value").cloned()),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eunomia_core::Key;

    #[test]
    fn flush_then_resolve_round_trips_value() {
        let bridge = AstraeaBridge::in_memory();
        let entry = Entry {
            key: Key::with_embedding("session:42:summary", vec![0.1, 0.2, 0.3]),
            value: serde_json::json!({"topic": "rust async"}),
            metadata: Default::default(),
        };

        let uri = bridge.flush(&entry).expect("flush into AstraeaDB graph");
        assert!(uri.starts_with("astraea://node/"), "got {uri}");

        let resolved = bridge.resolve(&uri).expect("resolve");
        assert_eq!(resolved, Some(serde_json::json!({"topic": "rust async"})));
    }

    #[test]
    fn resolve_ignores_foreign_refs_and_missing_nodes() {
        let bridge = AstraeaBridge::in_memory();
        // Not an astraea URI -> passes through as None.
        assert_eq!(bridge.resolve("https://example.com/x").unwrap(), None);
        // Well-formed but nonexistent node -> None.
        assert_eq!(bridge.resolve("astraea://node/99999").unwrap(), None);
        // Malformed id -> error.
        assert!(bridge.resolve("astraea://node/not-a-number").is_err());
    }

    #[cfg(feature = "durable")]
    #[test]
    fn durable_flush_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let entry = Entry {
            key: Key::id("session:99"),
            value: serde_json::json!({"persisted": true}),
            metadata: Default::default(),
        };

        // Flush + sync, then drop the bridge (simulating shutdown).
        let uri = {
            let bridge = AstraeaBridge::durable(dir.path()).expect("open durable");
            let uri = bridge.flush(&entry).expect("flush");
            bridge.sync().expect("sync to disk");
            uri
        };

        // Reopen the same data dir and resolve the pre-restart reference.
        let reopened = AstraeaBridge::durable(dir.path()).expect("reopen durable");
        assert_eq!(
            reopened.resolve(&uri).expect("resolve after restart"),
            Some(serde_json::json!({"persisted": true})),
        );
    }
}
