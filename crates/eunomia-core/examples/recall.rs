//! Recall@k harness — measures the approximate-nearest-neighbor **accuracy** of
//! whichever vector backend `eunomia-core` is compiled with, complementing the
//! `latency` bench (which only measures speed).
//!
//! The two backends are mutually exclusive at compile time (`ActiveIndex` is
//! cfg-selected), so to compare them, run this once per backend and read off
//! the printed `recall@k`:
//!
//! ```bash
//! cargo run -p eunomia-core --release --example recall                      # hnsw_rs (default)
//! cargo run -p eunomia-core --release --example recall --features vector-astraea  # astraea-vector
//! ```
//!
//! It builds a clustered dataset (so nearest neighbours are meaningful, as
//! topical embeddings would be), then for each query compares the index's
//! top-k against the exact brute-force top-k by cosine similarity:
//! `recall@k = mean(|ANN_topk ∩ exact_topk| / k)`. Parameters are env-tunable:
//! `RECALL_N`, `RECALL_DIM`, `RECALL_K`, `RECALL_QUERIES`, `RECALL_CLUSTERS`,
//! `RECALL_NOISE`, `RECALL_SEED`.

use std::collections::HashSet;
use std::time::Instant;

use eunomia_core::{Entry, Key, Namespace, Store};

/// Minimal deterministic PRNG (xorshift64*) so runs are reproducible across
/// backends without pulling in a `rand` dependency.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        // State must be non-zero.
        Rng(seed ^ 0x9E37_79B9_7F4A_7C15 | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform in `[0, 1)`.
    fn unit(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }

    /// Approximately-standard-normal via the central limit theorem (sum of 6
    /// uniforms; mean 0, std ≈ 0.707). Good enough for synthetic clusters.
    fn gauss(&mut self) -> f32 {
        let mut s = 0.0f32;
        for _ in 0..6 {
            s += self.unit() - 0.5;
        }
        s
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

fn env_usize(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn env_f32(key: &str, default: f32) -> f32 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for i in 0..a.len() {
        dot += a[i] * b[i];
        na += a[i] * a[i];
        nb += b[i] * b[i];
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom == 0.0 {
        0.0
    } else {
        dot / denom
    }
}

/// Exact top-`k` ids by cosine similarity (ground truth).
fn exact_topk(points: &[(String, Vec<f32>)], query: &[f32], k: usize) -> HashSet<String> {
    let mut scored: Vec<(f32, &str)> = points
        .iter()
        .map(|(id, v)| (cosine(query, v), id.as_str()))
        .collect();
    scored.sort_unstable_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    scored.into_iter().take(k).map(|(_, id)| id.to_string()).collect()
}

fn main() {
    let n = env_usize("RECALL_N", 10_000);
    let dim = env_usize("RECALL_DIM", 128);
    let k = env_usize("RECALL_K", 10);
    let queries = env_usize("RECALL_QUERIES", 500);
    let clusters = env_usize("RECALL_CLUSTERS", 100);
    let noise = env_f32("RECALL_NOISE", 0.55);
    let seed = env_usize("RECALL_SEED", 42) as u64;

    let backend = if cfg!(feature = "vector-astraea") {
        "astraea-vector"
    } else {
        "hnsw_rs"
    };

    let mut rng = Rng::new(seed);

    // Cluster centers, each a random unit-ish vector.
    let centers: Vec<Vec<f32>> = (0..clusters)
        .map(|_| (0..dim).map(|_| rng.gauss()).collect())
        .collect();

    // Points: a cluster center plus per-component gaussian noise. Keep our own
    // copy of every vector to compute exact ground truth.
    let mut store = Store::new(Namespace::new("recall"), dim);
    let mut points: Vec<(String, Vec<f32>)> = Vec::with_capacity(n);
    for i in 0..n {
        let c = rng.below(clusters);
        let v: Vec<f32> = (0..dim).map(|d| centers[c][d] + noise * rng.gauss()).collect();
        let id = format!("p{i}");
        store
            .put(Entry {
                key: Key::with_embedding(id.clone(), v.clone()),
                value: serde_json::Value::Null,
                metadata: Default::default(),
            })
            .expect("dimension matches namespace");
        points.push((id, v));
    }

    // Queries: independent draws from random clusters (held-out perturbations).
    let mut recall_sum = 0.0f64;
    let mut returned_sum = 0usize;
    let mut elapsed = std::time::Duration::ZERO;
    for _ in 0..queries {
        let c = rng.below(clusters);
        let q: Vec<f32> = (0..dim).map(|d| centers[c][d] + noise * rng.gauss()).collect();

        let truth = exact_topk(&points, &q, k);

        let start = Instant::now();
        let hits = store.nearest(&q, k).expect("query dim matches");
        elapsed += start.elapsed();

        returned_sum += hits.len();
        let found = hits
            .iter()
            .filter(|h| truth.contains(&h.entry.key.id))
            .count();
        recall_sum += found as f64 / k as f64;
    }

    let recall = recall_sum / queries as f64;
    let avg_returned = returned_sum as f64 / queries as f64;
    let avg_us = elapsed.as_secs_f64() * 1e6 / queries as f64;

    println!("eunomia recall@k harness");
    println!("  backend:     {backend}");
    println!("  vectors:     {n}   dim: {dim}   clusters: {clusters}   noise: {noise}");
    println!("  queries:     {queries}   k: {k}   seed: {seed}");
    println!("  recall@{k}:   {recall:.4}");
    println!("  avg returned: {avg_returned:.2} / {k}");
    println!("  avg query:   {avg_us:.2} µs");
}
