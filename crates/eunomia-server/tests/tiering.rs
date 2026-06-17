//! C4 — end-to-end tiering through the server wiring.
//!
//! Uses a capturing mock `Tier` (implementing the `eunomia_core::Tier` seam) so
//! the full path is exercised — `promote` enqueues off the hot path, the
//! background flusher drains and calls `Tier::flush`, and `resolve` reads the
//! tiered value back — without needing the `astraea` feature. The real bridge's
//! flush/resolve round-trip is covered separately in `eunomia-astraea`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eunomia_core::{Entry, Tier};
use eunomia_server::{
    build_with_tiering, spawn_ttl_sweeper, Handler, NamespaceSpec, ServerConfig, Tiering,
};
use serde_json::{json, Value};

/// A `Tier` that records flushed entries in a shared map, keyed by Eunomia id.
#[derive(Default)]
struct MockTier {
    flushed: Arc<Mutex<HashMap<String, Value>>>,
}

impl Tier for MockTier {
    fn flush(&self, entry: &Entry) -> anyhow::Result<String> {
        self.flushed
            .lock()
            .unwrap()
            .insert(entry.key.id.clone(), entry.value.clone());
        Ok(format!("astraea://node/{}", entry.key.id))
    }

    fn resolve(&self, reference: &str) -> anyhow::Result<Option<Value>> {
        let id = reference.strip_prefix("astraea://node/").unwrap_or(reference);
        Ok(self.flushed.lock().unwrap().get(id).cloned())
    }
}

fn config() -> ServerConfig {
    ServerConfig {
        namespaces: vec![NamespaceSpec {
            name: "a".into(),
            dim: 3,
            api_key: "k".into(),
        }],
    }
}

async fn wait_for(map: &Arc<Mutex<HashMap<String, Value>>>, id: &str) {
    for _ in 0..200 {
        if map.lock().unwrap().contains_key(id) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("entry '{id}' was never flushed to the tier");
}

/// Poll `get` until it resolves `id` (hot hit *or* read-through), proving the
/// write-behind flush + reference recording have completed.
async fn wait_for_get(handler: &Handler, key: &str, id: &str) -> Entry {
    for _ in 0..200 {
        if let Some(entry) = handler.get(key, id).unwrap() {
            return entry;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("read-through never resolved '{id}'");
}

#[tokio::test]
async fn promote_flushes_off_hot_path_then_resolves() {
    let captured: Arc<Mutex<HashMap<String, Value>>> = Arc::default();
    let tiering = Tiering::spawn(Arc::new(MockTier {
        flushed: Arc::clone(&captured),
    }));
    let handler = build_with_tiering(config(), Some(tiering));

    handler
        .store_working_memory("k", "rust".into(), None, json!({"lang": "rust"}), None, vec![])
        .unwrap();

    // promote returns immediately (write-behind), before the flush completes.
    handler.promote("k", "rust").unwrap();

    // the background flusher eventually tiers the entry...
    wait_for(&captured, "rust").await;
    assert_eq!(
        captured.lock().unwrap().get("rust"),
        Some(&json!({"lang": "rust"}))
    );

    // ...and the reference resolves back to the stored value (via a Tier sharing
    // the same capture map).
    let resolver = MockTier {
        flushed: Arc::clone(&captured),
    };
    let resolved = resolver.resolve("astraea://node/rust").unwrap();
    assert_eq!(resolved, Some(json!({"lang": "rust"})));
}

#[tokio::test]
async fn promote_errors_on_unknown_key_or_missing_entry() {
    let tiering = Tiering::spawn(Arc::new(MockTier::default()));
    let handler = build_with_tiering(config(), Some(tiering));

    // unauthorized api key
    assert!(handler.promote("bogus", "x").is_err());
    // authorized, but the entry doesn't exist
    assert!(handler.promote("k", "missing").is_err());
}

#[tokio::test]
async fn promote_unavailable_without_tiering() {
    // No tiering configured (standalone) -> promote is unavailable.
    let handler = build_with_tiering(config(), None);
    handler
        .store_working_memory("k", "x".into(), None, json!(1), None, vec![])
        .unwrap();
    assert!(handler.promote("k", "x").is_err());
}

#[tokio::test]
async fn evict_then_get_reads_through_promoted_entry() {
    let captured: Arc<Mutex<HashMap<String, Value>>> = Arc::default();
    let tiering = Tiering::spawn(Arc::new(MockTier {
        flushed: Arc::clone(&captured),
    }));
    let handler = build_with_tiering(config(), Some(tiering));

    // Store (with an embedding + tag), then promote -> tiered, ref recorded.
    handler
        .store_working_memory(
            "k",
            "doc".into(),
            Some(vec![1.0, 0.0, 0.0]),
            json!({"text": "hi"}),
            None,
            vec!["topic".into()],
        )
        .unwrap();
    handler.promote("k", "doc").unwrap();
    wait_for(&captured, "doc").await;

    // Evicting removes the entry from the hot store; the cold value remains.
    assert!(handler.evict("k", "doc").unwrap(), "entry was in hot store");

    // get now reads through the tier (the entry is gone from the hot store).
    let entry = wait_for_get(&handler, "k", "doc").await;
    assert_eq!(entry.value, json!({"text": "hi"}));
    // A read-through hit is reconstructed from the value alone (the Tier seam
    // returns no metadata), so tags/embedding are absent — which also proves the
    // hit came from the tier, not a lingering hot-store entry.
    assert!(
        entry.metadata.tags.is_empty(),
        "read-through entry carries default metadata"
    );
    assert!(entry.key.embedding.is_none());
}

#[tokio::test]
async fn evict_flushes_write_behind_then_reads_through() {
    let captured: Arc<Mutex<HashMap<String, Value>>> = Arc::default();
    let tiering = Tiering::spawn(Arc::new(MockTier {
        flushed: Arc::clone(&captured),
    }));
    let handler = build_with_tiering(config(), Some(tiering));

    // Not promoted: eviction itself triggers the write-behind flush.
    handler
        .store_working_memory("k", "doc".into(), None, json!({"text": "cold"}), None, vec![])
        .unwrap();
    assert!(handler.evict("k", "doc").unwrap());

    let entry = wait_for_get(&handler, "k", "doc").await;
    assert_eq!(entry.value, json!({"text": "cold"}));
}

#[tokio::test]
async fn forget_drops_tier_ref_disabling_read_through() {
    let captured: Arc<Mutex<HashMap<String, Value>>> = Arc::default();
    let tiering = Tiering::spawn(Arc::new(MockTier {
        flushed: Arc::clone(&captured),
    }));
    let handler = build_with_tiering(config(), Some(tiering));

    handler
        .store_working_memory("k", "doc".into(), None, json!(1), None, vec![])
        .unwrap();
    handler.evict("k", "doc").unwrap();
    // Read-through works first (this also confirms the reference is recorded).
    wait_for_get(&handler, "k", "doc").await;

    // forget drops both the (already-gone) hot entry and the tier reference.
    assert!(handler.forget("k", "doc").unwrap(), "a reference was removed");
    // The value still sits in the mock tier, but with no recorded reference the
    // read-through path no longer finds it.
    assert!(
        handler.get("k", "doc").unwrap().is_none(),
        "forget disabled read-through"
    );
}

#[tokio::test]
async fn get_miss_without_tiering_is_plain_none() {
    // Standalone (no tier): a hot hit returns; an unknown key is just a miss,
    // with no read-through attempted.
    let handler = build_with_tiering(config(), None);
    handler
        .store_working_memory("k", "present".into(), None, json!(1), None, vec![])
        .unwrap();
    assert!(handler.get("k", "present").unwrap().is_some());
    assert!(handler.get("k", "absent").unwrap().is_none());
}

#[tokio::test]
async fn sweep_evicts_only_expired_then_reads_through() {
    let captured: Arc<Mutex<HashMap<String, Value>>> = Arc::default();
    let tiering = Tiering::spawn(Arc::new(MockTier {
        flushed: Arc::clone(&captured),
    }));
    let handler = build_with_tiering(config(), Some(tiering));

    // A live entry (no TTL) and an expired one (ttl 0 = expired immediately).
    handler
        .store_working_memory("k", "live".into(), None, json!("L"), None, vec![])
        .unwrap();
    handler
        .store_working_memory("k", "stale".into(), None, json!("S"), Some(0), vec![])
        .unwrap();

    assert_eq!(handler.sweep_expired(), 1, "only the expired entry is swept");

    // The live entry is untouched (still a hot hit)...
    assert_eq!(handler.get("k", "live").unwrap().unwrap().value, json!("L"));
    // ...and the swept entry was write-behind flushed, so get reads through.
    let entry = wait_for_get(&handler, "k", "stale").await;
    assert_eq!(entry.value, json!("S"));
}

#[tokio::test]
async fn background_sweeper_evicts_expired_on_tick() {
    let captured: Arc<Mutex<HashMap<String, Value>>> = Arc::default();
    let tiering = Tiering::spawn(Arc::new(MockTier {
        flushed: Arc::clone(&captured),
    }));
    let handler = Arc::new(build_with_tiering(config(), Some(tiering)));

    handler
        .store_working_memory("k", "stale".into(), None, json!("S"), Some(0), vec![])
        .unwrap();

    // The timer-driven sweeper evicts + flushes without any manual sweep call;
    // read-through then resolves the value. Dropping the handle detaches it.
    let _sweeper = spawn_ttl_sweeper(Arc::clone(&handler), Duration::from_millis(10));

    let entry = wait_for_get(&handler, "k", "stale").await;
    assert_eq!(entry.value, json!("S"));
}
