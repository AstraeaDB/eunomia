//! Write-behind tiering + read-through resolution (Decision 7628, DESIGN §6).
//!
//! Promote/eviction never block on AstraeaDB: they `try_send` the entry onto a
//! bounded channel and return immediately. A single background task drains the
//! channel, calls [`Tier::flush`], and records the returned opaque reference
//! (e.g. `astraea://node/<id>`) in a per-namespace **reference index**. Because
//! that index outlives the hot-store entry, a later `get` for an *evicted* key
//! can read through: look up the reference, then [`Tier::resolve`] it back to
//! the value.
//!
//! The whole AstraeaDB coupling sits behind the `eunomia_core::Tier` seam — this
//! module never names an `astraea-*` type.

use std::sync::Arc;

use dashmap::DashMap;
use eunomia_core::{Entry, Namespace, Tier};
use tokio::sync::mpsc;

/// Bounded flush-queue capacity. When full, `enqueue` drops the entry from
/// *tiering* (logged) rather than blocking the hot path; the entry remains in
/// the cache (or, for eviction, is simply not tiered).
const FLUSH_QUEUE_CAP: usize = 1024;

/// A unit of write-behind work: an entry to flush, tagged with the namespace it
/// came from so the resulting tier reference can be indexed per namespace.
struct FlushJob {
    namespace: Namespace,
    entry: Entry,
}

/// Reference-index key. Entry ids are only unique *within* a namespace, so the
/// namespace name is part of the key.
type RefKey = (String, String);

/// Handle to the background tier flusher, held by the `Handler`.
pub struct Tiering {
    tx: mpsc::Sender<FlushJob>,
    tier: Arc<dyn Tier>,
    /// `(namespace, id)` → the opaque tier reference returned by [`Tier::flush`],
    /// recorded by the flusher after a successful flush. This survives eviction
    /// of the hot-store entry, which is what makes read-through possible.
    refs: Arc<DashMap<RefKey, String>>,
}

impl Tiering {
    /// Spawn the background flusher draining into `tier`. Must be called within
    /// a Tokio runtime.
    pub fn spawn(tier: Arc<dyn Tier>) -> Self {
        let (tx, mut rx) = mpsc::channel::<FlushJob>(FLUSH_QUEUE_CAP);
        let flush_tier = Arc::clone(&tier);
        let refs: Arc<DashMap<RefKey, String>> = Arc::default();
        let flush_refs = Arc::clone(&refs);
        tokio::spawn(async move {
            while let Some(job) = rx.recv().await {
                match flush_tier.flush(&job.entry) {
                    Ok(reference) => {
                        flush_refs.insert(
                            (job.namespace.to_string(), job.entry.key.id.clone()),
                            reference,
                        );
                    }
                    Err(e) => {
                        eprintln!("eunomia: tier flush failed for '{}': {e}", job.entry.key.id);
                    }
                }
            }
        });
        Self { tx, tier, refs }
    }

    /// Queue an entry for write-behind flushing into `namespace`'s tier.
    /// Non-blocking; returns `false` if the queue is full (entry dropped from
    /// tiering, not from the cache).
    pub fn enqueue(&self, namespace: &Namespace, entry: Entry) -> bool {
        self.tx
            .try_send(FlushJob {
                namespace: namespace.clone(),
                entry,
            })
            .is_ok()
    }

    /// Whether a tier reference has already been recorded for `(namespace, id)`
    /// — i.e. the entry has been flushed at least once. Lets eviction skip a
    /// redundant re-flush (and duplicate node) for an already-tiered entry.
    pub fn has_ref(&self, namespace: &Namespace, id: &str) -> bool {
        self.refs
            .contains_key(&(namespace.to_string(), id.to_string()))
    }

    /// Read-through: resolve an *evicted* entry by `(namespace, id)`. Looks up
    /// the recorded tier reference and resolves it back to its value via the
    /// [`Tier`]. Returns `None` if the entry was never tiered (no recorded
    /// reference, e.g. its flush is still in flight or the queue was full) or
    /// the tier no longer holds it.
    pub fn resolve_evicted(
        &self,
        namespace: &Namespace,
        id: &str,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        let Some(reference) = self
            .refs
            .get(&(namespace.to_string(), id.to_string()))
            .map(|r| r.clone())
        else {
            return Ok(None);
        };
        self.tier.resolve(&reference)
    }

    /// Drop the tier reference for `(namespace, id)`, used when an entry is
    /// explicitly removed via `forget` (as opposed to *evicted*): afterwards a
    /// read-through `get` no longer resolves the value. Returns whether a
    /// reference was present.
    pub fn forget_ref(&self, namespace: &Namespace, id: &str) -> bool {
        self.refs
            .remove(&(namespace.to_string(), id.to_string()))
            .is_some()
    }

    /// Resolve a raw tier reference (e.g. `astraea://node/<id>`) directly to its
    /// value, bypassing the reference index. Used when a reference is already in
    /// hand (e.g. embedded in a cached value).
    pub fn resolve(&self, reference: &str) -> anyhow::Result<Option<serde_json::Value>> {
        self.tier.resolve(reference)
    }
}
