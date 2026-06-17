# Eunomia — semantic caching layer for agentic AI.
#
# By default everything builds WITHOUT AstraeaDB (default-members =
# eunomia-core + eunomia-server). The `*-astraea` recipes pull in the optional
# bridge crate and compile against the local AstraeaDB checkout.

# Build the independent workspace (no AstraeaDB compiled).
build:
    cargo build

# Build the server with the AstraeaDB bridge enabled.
build-astraea:
    cargo build -p eunomia-server --features astraea

# Run the server, standalone.
run *ARGS:
    cargo run -p eunomia-server -- {{ARGS}}

# Run the server with the AstraeaDB bridge.
run-astraea *ARGS:
    cargo run -p eunomia-server --features astraea -- {{ARGS}}

# Test the independent workspace (fast; no AstraeaDB).
test:
    cargo test

# Test everything, including the eunomia-astraea bridge crate.
test-all:
    cargo test --workspace --features astraea

# Format and lint.
fmt:
    cargo fmt --all

clippy:
    cargo clippy --workspace --all-targets

clean:
    cargo clean
