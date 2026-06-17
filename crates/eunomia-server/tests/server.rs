//! B1 acceptance: namespace isolation, API-key auth, and config-driven dims.

use eunomia_server::{build, Handler, NamespaceSpec, ServerConfig};
use serde_json::json;

fn handler() -> Handler {
    build(ServerConfig {
        namespaces: vec![
            NamespaceSpec {
                name: "alice".into(),
                dim: 3,
                api_key: "key-a".into(),
            },
            NamespaceSpec {
                name: "bob".into(),
                dim: 4,
                api_key: "key-b".into(),
            },
        ],
    })
}

#[test]
fn namespaces_isolated_by_api_key() {
    let h = handler();
    h.store_working_memory("key-a", "x".into(), None, json!(1), None, vec![])
        .unwrap();

    // alice sees her own entry...
    assert!(h.get("key-a", "x").unwrap().is_some());
    // ...but bob's namespace does not contain it.
    assert!(h.get("key-b", "x").unwrap().is_none());
    // an unknown key is unauthorized (error, not empty).
    assert!(h.get("key-unknown", "x").is_err());
}

#[test]
fn namespace_dim_comes_from_config() {
    let h = handler();
    // alice = dim 3.
    assert!(h
        .store_working_memory("key-a", "ok".into(), Some(vec![1.0, 0.0, 0.0]), json!(1), None, vec![])
        .is_ok());
    assert!(h
        .store_working_memory("key-a", "bad".into(), Some(vec![1.0, 0.0, 0.0, 0.0]), json!(1), None, vec![])
        .is_err());
    // bob = dim 4.
    assert!(h
        .store_working_memory("key-b", "ok".into(), Some(vec![1.0, 0.0, 0.0, 0.0]), json!(1), None, vec![])
        .is_ok());
}

#[test]
fn store_then_recall_round_trips() {
    let h = handler();
    h.store_working_memory("key-a", "rust".into(), Some(vec![1.0, 0.0, 0.0]), json!("rust"), None, vec![])
        .unwrap();
    h.store_working_memory("key-a", "python".into(), Some(vec![0.0, 1.0, 0.0]), json!("python"), None, vec![])
        .unwrap();

    let hits = h
        .recall_nearest_concept("key-a", vec![1.0, 0.0, 0.0], 1, None)
        .unwrap();
    assert_eq!(hits[0].entry.key.id, "rust");
}

#[test]
fn forget_removes_and_promote_is_unavailable() {
    let h = handler();
    h.store_working_memory("key-a", "x".into(), None, json!(1), None, vec![])
        .unwrap();
    assert!(h.forget("key-a", "x").unwrap());
    assert!(!h.forget("key-a", "x").unwrap(), "second forget is a no-op");
    // promote is gated until Phase C (astraea feature).
    assert!(h.promote("key-a", "x").is_err());
}
