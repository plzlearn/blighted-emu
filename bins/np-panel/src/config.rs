// SPDX-License-Identifier: AGPL-3.0-or-later
//! `config/np-panel.toml` with `NP_PANEL_` overrides (join section keys with `__`, for example
//! `NP_PANEL_CONSOLE__LOGS_DIR`).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use nw_common::config::{ConfigError, load_config};
use nw_db::DatabaseConfig;
use serde::Deserialize;

/// The prefix of the environment overrides.
pub const PANEL_ENV_PREFIX: &str = "NP_PANEL_";
/// Shortest sample interval of the console.
const MIN_SAMPLE_INTERVAL_MS: u64 = 250;

fn default_sample_interval_ms() -> u64 {
    1_000
}

/// The panel's settings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelConfig {
    /// The address of the panel: a loopback address (the panel serves plain HTTP).
    pub listen: SocketAddr,
    /// How much it logs.
    pub log_filter: String,
    /// More `Host` values the panel answers for, besides the listen address and
    /// `localhost:<port>`.
    #[serde(default)]
    pub hosts: Vec<String>,
    /// Marks the session cookie `Secure`: only behind an HTTPS proxy.
    #[serde(default)]
    pub secure_cookie: bool,
    /// The global database; the panel keeps its users in its `np_panel` schema.
    pub global_database: DatabaseConfig,
    /// The variable with the global database password.
    pub global_database_password_env: String,
    /// The server console; leave it out and the console is off.
    #[serde(default)]
    pub console: Option<ConsoleConfig>,
}

/// The server console's settings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsoleConfig {
    /// The log folder of `scripts/live-stack.sh` (its control FIFO and state file are there).
    pub logs_dir: PathBuf,
    /// How often the server state is read, in ms (250 or more).
    #[serde(default = "default_sample_interval_ms")]
    pub sample_interval_ms: u64,
}

/// The configuration cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum PanelConfigError {
    /// The file cannot be read or parsed.
    #[error(transparent)]
    Load(#[from] ConfigError),
    /// `listen` is not a loopback address.
    #[error("listen address {0} is not a loopback address: the panel serves plain HTTP")]
    NotLoopback(SocketAddr),
    /// A value is out of range.
    #[error("config value `{key}` is not valid: {reason}")]
    Invalid {
        /// Key.
        key: &'static str,
        /// Why.
        reason: &'static str,
    },
}

impl PanelConfig {
    /// The `Host` values the panel answers for.
    pub fn hosts(&self) -> Vec<String> {
        let port = self.listen.port();
        let mut hosts = vec![self.listen.to_string(), format!("localhost:{port}")];
        hosts.extend(self.hosts.iter().cloned());
        hosts
    }

    /// Checks the values.
    ///
    /// # Errors
    ///
    /// [`PanelConfigError`] for a value that is not allowed.
    pub fn check(&self) -> Result<(), PanelConfigError> {
        if !self.listen.ip().is_loopback() {
            return Err(PanelConfigError::NotLoopback(self.listen));
        }
        if self
            .console
            .as_ref()
            .is_some_and(|console| console.sample_interval_ms < MIN_SAMPLE_INTERVAL_MS)
        {
            return Err(PanelConfigError::Invalid {
                key: "console.sample_interval_ms",
                reason: "must be 250 or more",
            });
        }
        Ok(())
    }
}

/// Reads and checks `path` with `NP_PANEL_` overrides.
///
/// # Errors
///
/// [`PanelConfigError`] when the file cannot be read or a value is not allowed.
pub fn load_panel_config(path: &Path) -> Result<PanelConfig, PanelConfigError> {
    let config: PanelConfig = load_config(path, PANEL_ENV_PREFIX)?;
    config.check()?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../config/np-panel.toml");

    #[test]
    fn the_committed_example_loads() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("np-panel.toml");
        std::fs::write(&path, EXAMPLE).expect("write");
        let config = load_panel_config(&path).expect("config");
        assert!(config.listen.ip().is_loopback());
        assert_eq!(
            config.hosts()[1],
            format!("localhost:{}", config.listen.port())
        );
        assert!(config.console.is_some());
    }

    #[test]
    fn an_open_address_and_a_fast_sampler_are_refused() {
        let mut config: PanelConfig = toml_of(EXAMPLE);
        config.listen = "0.0.0.0:9200".parse().expect("address");
        assert!(matches!(
            config.check(),
            Err(PanelConfigError::NotLoopback(_))
        ));
        let mut config: PanelConfig = toml_of(EXAMPLE);
        if let Some(console) = config.console.as_mut() {
            console.sample_interval_ms = 10;
        }
        assert!(config.check().is_err());
    }

    fn toml_of(text: &str) -> PanelConfig {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("panel.toml");
        std::fs::write(&path, text).expect("write");
        load_config(&path, "NP_PANEL_TEST_UNUSED_").expect("parse")
    }
}
