//! Concurrency safety: many readers + writers hammering one `Store` behind a
//! `parking_lot::RwLock` (the wrapping `eunomia-server` uses per namespace).
//! Asserts the engine is `Send + Sync`, never panics under contention, and ends
//! in a consistent state.

use std::sync::Arc;
use std::thread;

use eunomia_core::{Entry, Key, Namespace, Store};
use parking_lot::RwLock;
use serde_json::json;

const DIM: usize = 8;
const SEED: usize = 200;
const WRITERS: usize = 4;
const PER_WRITER: usize = 200;
const READERS: usize = 8;

fn embedding(seed: usize) -> Vec<f32> {
    (0..DIM).map(|j| ((seed + j) as f32).sin()).collect()
}

#[test]
fn concurrent_readers_and_writers() {
    let store = Arc::new(RwLock::new(Store::new(Namespace::new("concurrent"), DIM)));

    // Seed the store.
    {
        let mut s = store.write();
        for i in 0..SEED {
            s.put(Entry {
                key: Key::with_embedding(format!("seed-{i}"), embedding(i)),
                value: json!(i),
                metadata: Default::default(),
            })
            .unwrap();
        }
    }

    let mut handles = Vec::new();

    for w in 0..WRITERS {
        let store = Arc::clone(&store);
        handles.push(thread::spawn(move || {
            for i in 0..PER_WRITER {
                let mut s = store.write();
                s.put(Entry {
                    key: Key::with_embedding(format!("w{w}-{i}"), embedding(w * 10_000 + i)),
                    value: json!({ "w": w, "i": i }),
                    metadata: Default::default(),
                })
                .unwrap();
            }
        }));
    }

    for _ in 0..READERS {
        let store = Arc::clone(&store);
        handles.push(thread::spawn(move || {
            let q = vec![0.5f32; DIM];
            for _ in 0..500 {
                let s = store.read();
                let _ = s.get("seed-0");
                // nearest must never error or panic mid-mutation.
                let hits = s.nearest(&q, 5).unwrap();
                assert!(hits.len() <= 5);
            }
        }));
    }

    for h in handles {
        h.join().expect("worker thread panicked");
    }

    let s = store.read();
    assert_eq!(s.len(), SEED + WRITERS * PER_WRITER, "no lost or duplicated writes");
    assert!(s.get("seed-199").is_some(), "seed data intact");
    assert!(s.get("w3-199").is_some(), "last writer's last entry present");
}
