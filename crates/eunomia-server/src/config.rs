//! Server configuration: the namespaces to create at startup, the API key that
//! grants access to each, plus deployment knobs (bind addresses, TTL-sweep
//! interval, tier backend). Deserializable from TOML so deployment is
//! config-driven (Decision 7637); the binary loads a [`Config`] from a file or
//! falls back to [`Config::demo`].

use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::Deserialize;

/// Default REST bind address when none is configured.
pub const DEFAULT_REST_ADDR: &str = "127.0.0.1:8080";
/// Default gRPC bind address when none is configured.
pub const DEFAULT_GRPC_ADDR: &str = "127.0.0.1:50051";
/// Default TTL-sweep interval (seconds); `0` disables the background sweeper.
pub const DEFAULT_TTL_SWEEP_SECS: u64 = 60;

/// One namespace's startup spec: its name, pinned embedding dimension, and the
/// API key authorized to use it.
#[derive(Clone, Debug, Deserialize)]
pub struct NamespaceSpec {
    pub name: String,
    pub dim: usize,
    pub api_key: String,
}

/// Engine-level config consumed by [`build_with_tiering`](crate::build_with_tiering):
/// just the namespaces to create. Kept separate from [`Config`] so the build
/// API stays independent of the binary's deployment knobs.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ServerConfig {
    #[serde(default)]
    pub namespaces: Vec<NamespaceSpec>,
}

/// Which long-term tier backend the bridge uses (only meaningful with the
/// `astraea` feature). `durable` additionally requires building with the
/// `durable` feature.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TierBackend {
    /// Non-durable in-memory graph (default; no extra deps).
    #[default]
    InMemory,
    /// On-disk graph via `astraea-storage` (survives restarts).
    Durable,
}

/// Tiering configuration. `data_dir` is required when `backend = "durable"`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct TieringConfig {
    pub backend: TierBackend,
    pub data_dir: Option<PathBuf>,
}

/// Full binary configuration, loadable from a TOML file. Every field has a
/// default, so a minimal file need only declare `[[namespaces]]`.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Config {
    /// REST gateway bind address.
    pub rest_addr: String,
    /// gRPC gateway bind address.
    pub grpc_addr: String,
    /// Background TTL-eviction sweep interval, in seconds; `0` disables it.
    pub ttl_sweep_secs: u64,
    /// Namespaces to create at startup (each with its API key + dimension).
    pub namespaces: Vec<NamespaceSpec>,
    /// Long-term tiering backend (used only with the `astraea` feature).
    pub tiering: TieringConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            rest_addr: DEFAULT_REST_ADDR.to_string(),
            grpc_addr: DEFAULT_GRPC_ADDR.to_string(),
            ttl_sweep_secs: DEFAULT_TTL_SWEEP_SECS,
            namespaces: Vec::new(),
            tiering: TieringConfig::default(),
        }
    }
}

impl Config {
    /// The built-in demo config used when no file is supplied: one `default`
    /// namespace (dim 768, api key `dev-key`) at the default addresses.
    pub fn demo() -> Self {
        Self {
            namespaces: vec![NamespaceSpec {
                name: "default".to_string(),
                dim: 768,
                api_key: "dev-key".to_string(),
            }],
            ..Self::default()
        }
    }

    /// Load and parse a TOML config file.
    pub fn from_file(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config file {}", path.display()))?;
        let config: Config = toml::from_str(&text)
            .with_context(|| format!("parsing config file {}", path.display()))?;
        Ok(config)
    }

    /// The engine-level [`ServerConfig`] (namespaces) for `build_with_tiering`.
    pub fn server_config(&self) -> ServerConfig {
        ServerConfig {
            namespaces: self.namespaces.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_config_parses() {
        let toml = r#"
            rest_addr = "0.0.0.0:9000"
            grpc_addr = "0.0.0.0:9001"
            ttl_sweep_secs = 30

            [[namespaces]]
            name = "agents"
            dim = 1536
            api_key = "secret"

            [[namespaces]]
            name = "tools"
            dim = 768
            api_key = "other"

            [tiering]
            backend = "durable"
            data_dir = "/var/lib/eunomia"
        "#;
        let cfg = toml::from_str::<Config>(toml).unwrap();
        assert_eq!(cfg.rest_addr, "0.0.0.0:9000");
        assert_eq!(cfg.grpc_addr, "0.0.0.0:9001");
        assert_eq!(cfg.ttl_sweep_secs, 30);
        assert_eq!(cfg.namespaces.len(), 2);
        assert_eq!(cfg.namespaces[0].name, "agents");
        assert_eq!(cfg.namespaces[0].dim, 1536);
        assert_eq!(cfg.tiering.backend, TierBackend::Durable);
        assert_eq!(cfg.tiering.data_dir.as_deref(), Some(Path::new("/var/lib/eunomia")));
    }

    #[test]
    fn minimal_config_uses_defaults() {
        // Only namespaces declared -> everything else falls back to defaults.
        let toml = r#"
            [[namespaces]]
            name = "default"
            dim = 768
            api_key = "dev-key"
        "#;
        let cfg = toml::from_str::<Config>(toml).unwrap();
        assert_eq!(cfg.rest_addr, DEFAULT_REST_ADDR);
        assert_eq!(cfg.grpc_addr, DEFAULT_GRPC_ADDR);
        assert_eq!(cfg.ttl_sweep_secs, DEFAULT_TTL_SWEEP_SECS);
        assert_eq!(cfg.namespaces.len(), 1);
        // tiering defaults to in-memory with no data dir.
        assert_eq!(cfg.tiering.backend, TierBackend::InMemory);
        assert!(cfg.tiering.data_dir.is_none());
    }

    #[test]
    fn empty_config_is_all_defaults() {
        let cfg = toml::from_str::<Config>("").unwrap();
        assert_eq!(cfg.rest_addr, DEFAULT_REST_ADDR);
        assert!(cfg.namespaces.is_empty());
        assert_eq!(cfg.tiering.backend, TierBackend::InMemory);
    }

    #[test]
    fn demo_has_one_default_namespace() {
        let cfg = Config::demo();
        assert_eq!(cfg.namespaces.len(), 1);
        assert_eq!(cfg.namespaces[0].name, "default");
        assert_eq!(cfg.server_config().namespaces.len(), 1);
    }
}
