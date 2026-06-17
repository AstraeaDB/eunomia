//! Latency benchmarks for the store engine, against the PRD targets:
//! exact K/V lookups < 1ms and HNSW nearest-neighbor search < 10ms (in-store).
//! Run with `cargo bench -p eunomia-core` (release).

use std::hint::black_box;

use criterion::{criterion_group, criterion_main, Criterion};
use eunomia_core::{Entry, Key, Namespace, Store};
use serde_json::json;

const DIM: usize = 128;
const N: usize = 5_000;

fn embedding(seed: usize) -> Vec<f32> {
    (0..DIM).map(|j| ((seed * 31 + j * 7) as f32).sin()).collect()
}

fn populated_store() -> Store {
    let mut store = Store::new(Namespace::new("bench"), DIM);
    for i in 0..N {
        store
            .put(Entry {
                key: Key::with_embedding(format!("k-{i}"), embedding(i)),
                value: json!({ "i": i }),
                metadata: Default::default(),
            })
            .unwrap();
    }
    store
}

fn bench_store(c: &mut Criterion) {
    let store = populated_store();

    // Exact K/V lookup (target < 1ms).
    c.bench_function("kv_get", |b| {
        b.iter(|| black_box(store.get(black_box("k-2500"))))
    });

    // HNSW nearest-neighbor search, k=10 over N vectors (target < 10ms).
    let query = embedding(123_456);
    c.bench_function("nearest_k10", |b| {
        b.iter(|| black_box(store.nearest(black_box(&query), 10).unwrap()))
    });

    // Insert throughput (K/V + index update).
    c.bench_function("put", |b| {
        let mut s = Store::new(Namespace::new("bench-put"), DIM);
        let emb = embedding(7);
        let mut n: u64 = 0;
        b.iter(|| {
            n += 1;
            s.put(Entry {
                key: Key::with_embedding(format!("p-{n}"), emb.clone()),
                value: json!(n),
                metadata: Default::default(),
            })
            .unwrap();
        })
    });
}

criterion_group!(benches, bench_store);
criterion_main!(benches);
