//! `eunomia` — the Eunomia server binary.
//!
//! Builds the namespace registry + auth from a [`Config`] (loaded from a TOML
//! file, or a built-in demo config), spawns the background TTL sweeper, then
//! serves one transport:
//!   cargo run -p eunomia-server               # REST gateway (axum)
//!   cargo run -p eunomia-server -- mcp         # MCP server over stdio (rmcp)
//!   cargo run -p eunomia-server -- grpc        # gRPC gateway (tonic)
//!   cargo run -p eunomia-server -- --config eunomia.toml
//!
//! AstraeaDB tiering is gated behind the `astraea` Cargo feature; the on-disk
//! (`durable`) tier backend additionally requires the `durable` feature.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, ValueEnum};
use eunomia_server::{build_with_tiering, grpc, mcp, rest, spawn_ttl_sweeper, Config};

/// Eunomia — a low-latency semantic working-memory cache.
#[derive(Parser)]
#[command(name = "eunomia", version, about)]
struct Cli {
    /// Transport to serve.
    #[arg(value_enum, default_value = "rest")]
    mode: Mode,

    /// Path to a TOML config file. If omitted, uses `eunomia.toml` in the
    /// working directory when present, otherwise a built-in demo config.
    #[arg(long, short, env = "EUNOMIA_CONFIG")]
    config: Option<PathBuf>,

    /// Override the REST bind address from config.
    #[arg(long)]
    rest_addr: Option<String>,

    /// Override the gRPC bind address from config.
    #[arg(long)]
    grpc_addr: Option<String>,

    /// Override the TTL-sweep interval (seconds; 0 disables the sweeper).
    #[arg(long)]
    ttl_sweep_secs: Option<u64>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    Rest,
    Mcp,
    Grpc,
}

/// Resolve the config source: explicit `--config`, else `eunomia.toml` in the
/// working directory when present, else the built-in demo config.
fn load_config(path: Option<&Path>) -> anyhow::Result<Config> {
    if let Some(path) = path {
        return Config::from_file(path);
    }
    let default = Path::new("eunomia.toml");
    if default.exists() {
        Config::from_file(default)
    } else {
        Ok(Config::demo())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let mut config = load_config(cli.config.as_deref())?;
    // CLI flags override file/demo values.
    if let Some(addr) = cli.rest_addr {
        config.rest_addr = addr;
    }
    if let Some(addr) = cli.grpc_addr {
        config.grpc_addr = addr;
    }
    if let Some(secs) = cli.ttl_sweep_secs {
        config.ttl_sweep_secs = secs;
    }
    if config.namespaces.is_empty() {
        eprintln!("eunomia: warning — no namespaces configured; every request will be unauthorized");
    }

    // Wire write-behind tiering only when built with the `astraea` feature; the
    // backend (in-memory vs durable) comes from config.
    #[cfg(feature = "astraea")]
    let tiering = {
        use eunomia_astraea::AstraeaBridge;
        use eunomia_server::TierBackend;
        let bridge = match config.tiering.backend {
            TierBackend::InMemory => AstraeaBridge::in_memory(),
            #[cfg(feature = "durable")]
            TierBackend::Durable => {
                let dir = config.tiering.data_dir.clone().ok_or_else(|| {
                    anyhow::anyhow!("tiering.data_dir is required when backend = \"durable\"")
                })?;
                AstraeaBridge::durable(dir)?
            }
            #[cfg(not(feature = "durable"))]
            TierBackend::Durable => anyhow::bail!(
                "config requests durable tiering, but this binary was built without it \
                 (rebuild with --features durable)"
            ),
        };
        Some(eunomia_server::Tiering::spawn(Arc::new(bridge)))
    };
    #[cfg(not(feature = "astraea"))]
    let tiering: Option<eunomia_server::Tiering> = None;

    let handler = Arc::new(build_with_tiering(config.server_config(), tiering));

    // Background TTL eviction, off the request path. `0` disables it.
    if config.ttl_sweep_secs > 0 {
        spawn_ttl_sweeper(
            Arc::clone(&handler),
            Duration::from_secs(config.ttl_sweep_secs),
        );
        println!(
            "eunomia: TTL sweeper active (every {}s)",
            config.ttl_sweep_secs
        );
    } else {
        println!("eunomia: TTL sweep disabled (ttl_sweep_secs = 0)");
    }

    match cli.mode {
        // MCP speaks JSON-RPC over stdout, so all logging must go to stderr.
        Mode::Mcp => {
            let api_key = std::env::var("EUNOMIA_API_KEY").unwrap_or_else(|_| "dev-key".into());
            eprintln!(
                "eunomia: MCP stdio gateway online ({} namespace(s))",
                handler.namespace_count()
            );
            mcp::serve_stdio(handler, api_key).await
        }
        Mode::Grpc => {
            let addr: std::net::SocketAddr = config
                .grpc_addr
                .parse()
                .with_context(|| format!("parsing grpc_addr '{}'", config.grpc_addr))?;
            println!(
                "eunomia: gRPC gateway listening on {addr} ({} namespace(s))",
                handler.namespace_count()
            );
            grpc::serve(handler, addr).await
        }
        Mode::Rest => {
            println!(
                "eunomia: working-memory cache online ({} namespace(s))",
                handler.namespace_count()
            );
            #[cfg(feature = "astraea")]
            println!("eunomia: AstraeaDB bridge ENABLED (long-term tiering active)");
            #[cfg(not(feature = "astraea"))]
            println!("eunomia: standalone mode (no AstraeaDB bridge)");

            let app = rest::router(handler);
            let listener = tokio::net::TcpListener::bind(&config.rest_addr)
                .await
                .with_context(|| format!("binding REST address '{}'", config.rest_addr))?;
            println!("eunomia: REST gateway listening on http://{}", config.rest_addr);
            axum::serve(listener, app).await?;
            Ok(())
        }
    }
}
