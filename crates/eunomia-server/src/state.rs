//! Per-namespace store registry.
//!
//! Each namespace owns its own [`Store`] behind a `parking_lot::RwLock`; the
//! `DashMap` lets requests against *different* namespaces proceed concurrently
//! while reads/writes within one namespace are serialized by its lock. This is
//! the namespace-isolation boundary (PRD 6.2).

use std::sync::Arc;

use dashmap::DashMap;
use eunomia_core::{Namespace, NamespaceConfig, Store};
use parking_lot::RwLock;

/// A handle to one namespace's store.
pub type StoreHandle = Arc<RwLock<Store>>;

/// Registry mapping each namespace to its store.
#[derive(Default)]
pub struct Namespaces {
    map: DashMap<Namespace, StoreHandle>,
}

impl Namespaces {
    pub fn new() -> Self {
        Self {
            map: DashMap::new(),
        }
    }

    /// Create a namespace from `config`, pinning its embedding dimension.
    /// Returns `false` if the namespace already exists (no-op).
    pub fn create(&self, config: NamespaceConfig) -> bool {
        if self.map.contains_key(&config.namespace) {
            return false;
        }
        let namespace = config.namespace.clone();
        self.map
            .insert(namespace, Arc::new(RwLock::new(Store::with_config(config))));
        true
    }

    /// Look up a namespace's store handle.
    pub fn get(&self, namespace: &Namespace) -> Option<StoreHandle> {
        self.map.get(namespace).map(|e| Arc::clone(e.value()))
    }

    /// Snapshot every `(namespace, store)` pair. The TTL sweeper uses this to
    /// scan all namespaces without holding the registry's shard locks while it
    /// evicts (each pair is a cheap `Namespace` + `Arc` clone).
    pub fn snapshot(&self) -> Vec<(Namespace, StoreHandle)> {
        self.map
            .iter()
            .map(|e| (e.key().clone(), Arc::clone(e.value())))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}
