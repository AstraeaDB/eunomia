# Eunomia

**A high-performance, Rust semantic caching layer for agentic AI systems.**

Eunomia is the low-latency "working memory" companion to
[AstraeaDB](https://github.com/AstraeaDB). Where AstraeaDB handles deep,
permanent graph relationships and large-scale storage, Eunomia provides the
fast, in-memory cache where agents store, search, and update their immediate
context — a "scratchpad" that survives across turns of a long-running task
without forcing every piece of ephemeral state into a persistent graph.

It speaks three transports over the same cache surface — **REST**, **gRPC**,
and the **Model Context Protocol (MCP)** — so it drops into Claude, OpenAI, and
standard agent frameworks natively.

> **Runtime-independent by design.** A default build compiles and runs with
> **zero** AstraeaDB code. The AstraeaDB integration lives entirely in the
> optional `eunomia-astraea` bridge crate and is only pulled in behind a Cargo
> feature flag. You can run Eunomia as a standalone cache today and add
> long-term tiering into AstraeaDB later.

---

## Features

- **Hybrid data model.** Composite keys (a string id *plus* an optional
  high-dimensional embedding) mapped to arbitrary nested JSON values.
- **Semantic recall.** Approximate nearest-neighbor (ANN) search over
  embeddings via HNSW indexing (`hnsw_rs`), returning cosine-scored hits.
- **Exact K/V lookups.** O(1) retrieval by id, Redis-style.
- **Hybrid queries.** Combine semantic proximity with exact tag filters and
  TTL/expiry constraints in one recall.
- **TTL & eviction.** Per-entry time-to-live with a background sweep for
  automated context decay.
- **Crash resiliency.** Append-only write-ahead logging plus snapshotting for
  fast cold-starts (`eunomia-core::persistence`).
- **Namespaces.** Multiple isolated caches in one server, each with its own
  embedding dimension and API key.
- **Optional AstraeaDB tiering.** Promote cold/valuable entries into AstraeaDB's
  persistent graph — opt-in, behind the `astraea` / `durable` features.

---

## Workspace layout

| Crate | Role | AstraeaDB-linked? |
|-------|------|-------------------|
| `eunomia-core` | The independent engine: data model, store, query planner, vector index, persistence. | No |
| `eunomia-server` | API gateway and `eunomia` binary — REST, gRPC, and MCP transports. | No (default) |
| `eunomia-astraea` | The bridge crate: long-term tiering into AstraeaDB. | Yes (opt-in only) |

`default-members` is `eunomia-core` + `eunomia-server`, so `cargo build` and
`cargo test` never compile AstraeaDB code.

---

## Quick start

Requires a recent stable Rust toolchain (edition 2021). The repo ships a
[`justfile`](justfile) with the common workflows.

```sh
# Build the standalone workspace (no AstraeaDB).
cargo build            # or: just build

# Run the server with the built-in demo config
# (one `default` namespace, dim 768, api key `dev-key`).
cargo run -p eunomia-server     # or: just run

# Run the test suite (fast; no AstraeaDB).
cargo test             # or: just test
```

By default the server binds REST on `127.0.0.1:8080` and gRPC on
`127.0.0.1:50051`.

### Configuration

Copy [`eunomia.example.toml`](eunomia.example.toml) and point the server at it:

```sh
cargo run -p eunomia-server -- --config eunomia.toml
# or: EUNOMIA_CONFIG=/path/to/eunomia.toml cargo run -p eunomia-server
```

Every top-level key is optional except `[[namespaces]]`; CLI flags
(`--rest-addr`, `--grpc-addr`, `--ttl-sweep-secs`) override the file. With no
config present the binary falls back to the built-in demo config.

> The live config may hold real API keys, so `eunomia.toml` is git-ignored —
> commit `eunomia.example.toml` instead.

---

## API surface

All three transports expose the same five operations. Authentication is by API
key, scoped to a namespace.

| Operation | REST | gRPC (`eunomia.v1.Cache`) | MCP tool |
|-----------|------|---------------------------|----------|
| Store working memory | `POST /v1/memory` | `StoreWorkingMemory` | `store_working_memory` |
| Recall nearest concept | `POST /v1/recall` | `RecallNearestConcept` | `recall_nearest_concept` |
| Get by id | `GET /v1/memory/{id}` | `Get` | `get` |
| Forget by id | `DELETE /v1/memory/{id}` | `Forget` | `forget` |
| Promote to AstraeaDB | `POST /v1/memory/{id}/promote` | `Promote` | `promote` |

- **Store** takes an `id`, an optional `embedding` (empty ⇒ pure K/V), a JSON
  `value`, an optional `ttl_secs` (0 ⇒ never expires), and optional `tags`.
- **Recall** takes a query `embedding`, a `k`, optional `tags` for a hybrid
  filter, and an `exclude_expired` flag; it returns cosine-scored hits.

The gRPC contract is defined in
[`crates/eunomia-server/proto/eunomia.proto`](crates/eunomia-server/proto/eunomia.proto).

### MCP

The MCP tool surface is served over stdio, bound to the API key's namespace,
so an MCP-capable agent (e.g. Claude) can manage its own working memory
directly. See `crates/eunomia-server/src/mcp.rs`.

---

## AstraeaDB integration (optional)

The bridge enables pushing cold or high-value entries out of the cache and into
AstraeaDB's persistent graph for long-term storage.

```sh
# Build/run the server with the bridge enabled.
cargo build -p eunomia-server --features astraea     # or: just build-astraea
cargo run   -p eunomia-server --features astraea     # or: just run-astraea

# Durable on-disk tiering (implies `astraea`).
cargo run   -p eunomia-server --features durable
```

With `--features astraea` the `[tiering]` section of the config is honored;
`backend = "durable"` additionally requires building with `--features durable`
and a `data_dir`.

> **Building the bridge requires a local AstraeaDB checkout.** The
> `eunomia-astraea` crate depends on AstraeaDB library crates via **path
> dependencies** declared in the root `Cargo.toml`. Those paths point at a
> local AstraeaDB clone; update them to match your environment before building
> any AstraeaDB-enabled target (`--features astraea`, `--features durable`, or
> `cargo build --workspace`). The default build does not touch them.

---

## Development

```sh
just fmt        # cargo fmt --all
just clippy     # cargo clippy --workspace --all-targets
just test       # standalone tests
just test-all   # everything, including the eunomia-astraea bridge
```

Benchmarks (recall latency) live in `crates/eunomia-core/benches/latency.rs`;
a runnable recall example is in `crates/eunomia-core/examples/recall.rs`.

---

## License

Licensed under the [MIT License](LICENSE). © 2026 James E. Harris, Jr.
