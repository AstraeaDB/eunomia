//! API-key authentication and namespace resolution (PRD 6.2).
//!
//! A request presents an API key; the key maps to exactly one [`Namespace`].
//! A key with no mapping is unauthorized — there is no ambient/default access,
//! so sessions cannot reach a namespace they were not granted.

use std::collections::HashMap;

use eunomia_core::Namespace;

/// Maps API keys to the single namespace each may access.
#[derive(Default)]
pub struct Auth {
    keys: HashMap<String, Namespace>,
}

impl Auth {
    pub fn new() -> Self {
        Self::default()
    }

    /// Grant `api_key` access to `namespace`.
    pub fn insert(&mut self, api_key: impl Into<String>, namespace: Namespace) {
        self.keys.insert(api_key.into(), namespace);
    }

    /// Resolve an API key to its namespace, or `None` if unauthorized.
    pub fn resolve(&self, api_key: &str) -> Option<&Namespace> {
        self.keys.get(api_key)
    }
}
