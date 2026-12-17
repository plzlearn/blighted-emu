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
/// Shortest scrape interval of the performance dashboard.
const MIN_SCRAPE_INTERVAL_MS: u64 = 500;
/// Longest history of the performance dashboard, in minutes.
const MAX_HISTORY_MINUTES: u64 = 24 * 60;
const MAX_RETENTION_DAYS: u64 = 3650;

fn default_sample_interval_ms() -> u64 {
    1_000
}

fn default_scrape_interval_ms() -> u64 {
    2_000
}

fn default_history_minutes() -> u64 {
    60
}

fn default_retention_days() -> u64 {
    30
}

fn default_heartbeat_interval_ms() -> u64 {
    1_000
}

fn default_heartbeat_misses() -> u32 {
    3
}

fn default_require_totp() -> bool {
    true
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
    /// Every user signs in with an authenticator-app code too, and sets one up at the first
    /// login. On by default. `hosts` are taken as the public address: through it, a user without
    /// an authenticator who logged in before cannot set one up (an owner resets it first).
    #[serde(default = "default_require_totp")]
    pub require_totp: bool,
    /// The global database; the panel keeps its users in its `np_panel` schema.
    pub global_database: DatabaseConfig,
    /// The variable with the global database password.
    pub global_database_password_env: String,
    /// The server console; leave it out and the console is off.
    #[serde(default)]
    pub console: Option<ConsoleConfig>,
    /// The performance dashboard; leave it out and it is off.
    #[serde(default)]
    pub performance: Option<PerformanceConfig>,
    /// The Players page; leave it out and it is off.
    #[serde(default)]
    pub players: Option<PlayersConfig>,
    /// The world chat log; needs `[players]` (its bus and world). Leave it out and it is off.
    #[serde(default)]
    pub chat: Option<ChatConfig>,
    /// The Items page: the catalog and the builder. Leave it out and it is off.
    #[serde(default)]
    pub items: Option<ItemsConfig>,
    /// The Bots page: test bot batches; needs `[players]`. Leave it out and it is off.
    #[serde(default)]
    pub bots: Option<BotsConfig>,
    /// The News page: the launcher news and the message of the day. Leave it out and it is off.
    #[serde(default)]
    pub news: Option<NewsConfig>,
}

/// The News page's settings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewsConfig {
    /// The news folder: the same folder as `[launcher] news_dir` of the edge config, which
    /// edge-http serves to players.
    pub dir: PathBuf,
    /// The public address edge-http serves that folder at, with no trailing `/`, for example
    /// `https://login.example.org/news`: the post pictures' addresses in the feed start with it.
    pub public_url: String,
}

/// Why `news` cannot be used, or `None`.
fn news_problem(news: &NewsConfig) -> Option<&'static str> {
    let url = news.public_url.as_str();
    let loopback = ["http://127.0.0.1", "http://localhost"]
        .iter()
        .any(|start| url.starts_with(start));
    if !(url.starts_with("https://") || loopback) {
        return Some("must start with https:// (or http:// to this computer)");
    }
    if url.ends_with('/') {
        return Some("must not end with /");
    }
    None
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
    /// The edge config of the stack (`local-data/edge-http/edge.toml`), whose seasonal events
    /// the console switches; left out, the switch is off.
    #[serde(default)]
    pub edge_config: Option<PathBuf>,
}

/// The performance dashboard's settings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PerformanceConfig {
    /// How often every metrics page is read, in ms (500 or more).
    #[serde(default = "default_scrape_interval_ms")]
    pub scrape_interval_ms: u64,
    /// How much history the charts keep, in minutes (1 to 1440).
    #[serde(default = "default_history_minutes")]
    pub history_minutes: u64,
    /// The metrics pages, one per server.
    #[serde(default)]
    pub targets: Vec<MetricsTarget>,
}

/// The metrics page of one server.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsTarget {
    /// The server's name in the stack (edge, director, social, sim-1, gateway, ...), so its
    /// CPU and memory from the console join its metrics.
    pub name: String,
    /// The URL of its Prometheus page.
    pub url: String,
}

/// The Items page's settings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemsConfig {
    /// The design files (the studio's `content/`); the builder writes `items/<id>.toml` there.
    pub design_dir: PathBuf,
    /// The game build of the content folder (`config/client-build.toml`).
    pub client_build_config: PathBuf,
}

/// The Bots page's settings: the programs that run the batches. The keys at the top are the
/// walking bots (old-client-bot's swarm); `[bots.hunt]` and `[bots.gather]` add the bots that
/// fight mobs and that gather, with the same configuration, secrets and limit.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotsConfig {
    /// The walking bots' program (the key keeps the name of the old test client,
    /// `nw-testclient`): `scripts/np-panel-swarm-bot.sh`.
    pub testclient_bin: PathBuf,
    /// The bots' configuration (`[swarm]`, `[hunt]` and `[gather]`: starts, walking, login rate).
    pub testclient_config: PathBuf,
    /// The `KEY=VALUE` file whose `NW_SECRET_*` lines the batches get.
    pub testclient_env_file: PathBuf,
    /// Account names of the bots start with this (letters and digits); the batch letters follow.
    pub account_prefix: String,
    /// Character names of the bots start with this (letters only); the batch letters follow.
    pub character_prefix: String,
    /// Most bots of all batches together, of every kind (1 to 20,000).
    pub max_bots: u32,
    /// The bots that fight mobs; left out, the page offers none.
    #[serde(default)]
    pub hunt: Option<BotModeConfig>,
    /// The bots that gather; left out, the page offers none.
    #[serde(default)]
    pub gather: Option<BotModeConfig>,
}

impl BotsConfig {
    /// The character name starts of every kind of bot of the page.
    pub fn character_prefixes(&self) -> Vec<String> {
        std::iter::once(&self.character_prefix)
            .chain(self.hunt.iter().map(|mode| &mode.character_prefix))
            .chain(self.gather.iter().map(|mode| &mode.character_prefix))
            .cloned()
            .collect()
    }
}

/// Another kind of bot batch of the Bots page (`[bots.hunt]`, `[bots.gather]`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotModeConfig {
    /// Its program (`scripts/np-panel-hunt-bot.sh`, `scripts/np-panel-gather-bot.sh`).
    pub bin: PathBuf,
    /// Account names of these bots start with this (letters and digits); no other kind's may
    /// start with it or be its start, so that no two batches share names.
    pub account_prefix: String,
    /// Character names of these bots start with this (letters only), apart from the others'.
    pub character_prefix: String,
    /// The most bots one batch of this kind may hold; left out: any batch size. old-client-bot
    /// hunt takes at most 30 bots per hunt start of its config (more see only bots).
    #[serde(default)]
    pub max_batch: Option<u32>,
}

/// Most bots `[bots] max_bots` may allow.
pub const MAX_BOTS_LIMIT: u32 = 20_000;

/// Checks `[bots]`; `has_players`: `[players]` is there too.
fn check_bots(bots: &BotsConfig, has_players: bool) -> Result<(), PanelConfigError> {
    let invalid = |key, reason| Err(PanelConfigError::Invalid { key, reason });
    if !has_players {
        return invalid("bots", "needs the [players] section (who is online)");
    }
    let kinds = [
        Some((
            "bots.account_prefix",
            "bots.character_prefix",
            &bots.account_prefix,
            &bots.character_prefix,
        )),
        bots.hunt.as_ref().map(|mode| {
            (
                "bots.hunt.account_prefix",
                "bots.hunt.character_prefix",
                &mode.account_prefix,
                &mode.character_prefix,
            )
        }),
        bots.gather.as_ref().map(|mode| {
            (
                "bots.gather.account_prefix",
                "bots.gather.character_prefix",
                &mode.account_prefix,
                &mode.character_prefix,
            )
        }),
    ];
    let kinds: Vec<_> = kinds.into_iter().flatten().collect();
    for (account_key, character_key, account, character) in &kinds {
        if account.is_empty() || !account.chars().all(|c| c.is_ascii_alphanumeric()) {
            return invalid(account_key, "must be letters and digits");
        }
        if character.is_empty() || !character.chars().all(|c| c.is_ascii_alphabetic()) {
            return invalid(character_key, "must be letters only");
        }
    }
    let apart = |a: &str, b: &str| {
        let (a, b) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
        !a.starts_with(&b) && !b.starts_with(&a)
    };
    for (index, (account_key, character_key, account, character)) in kinds.iter().enumerate() {
        for (_, _, other_account, other_character) in &kinds[index + 1..] {
            if !apart(account, other_account) {
                return invalid(
                    account_key,
                    "must not start another kind's or start with it",
                );
            }
            if !apart(character, other_character) {
                return invalid(
                    character_key,
                    "must not start another kind's or start with it",
                );
            }
        }
    }
    if !(1..=MAX_BOTS_LIMIT).contains(&bots.max_bots) {
        return invalid("bots.max_bots", "must be 1 to 20000");
    }
    for (key, kind) in [
        ("bots.hunt.max_batch", &bots.hunt),
        ("bots.gather.max_batch", &bots.gather),
    ] {
        if kind.as_ref().and_then(|kind| kind.max_batch) == Some(0) {
            return invalid(key, "must be above 0");
        }
    }
    Ok(())
}

/// The world chat log's settings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatConfig {
    /// How long lines are kept, in days (1 to 3650).
    #[serde(default = "default_retention_days")]
    pub retention_days: u64,
}

/// The Players page's settings: the world it manages.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayersConfig {
    /// The NATS server of the world: who is online, and commands to the sims.
    pub nats_url: String,
    /// The world.
    pub world_id: uuid::Uuid,
    /// The world database: the characters.
    pub world_database: DatabaseConfig,
    /// The variable with the world database password.
    pub world_database_password_env: String,
    /// Character name starts of test bots, shown as bots.
    #[serde(default)]
    pub bot_prefixes: Vec<String>,
    /// Time between two sim heartbeats, in ms (as the world director has it).
    #[serde(default = "default_heartbeat_interval_ms")]
    pub heartbeat_interval_ms: u64,
    /// Missed heartbeats before a sim counts as gone.
    #[serde(default = "default_heartbeat_misses")]
    pub heartbeat_misses: u32,
    /// The file that names the game client build (for the teleport places).
    pub client_build_config: PathBuf,
    /// The level whose towns, shrines and outposts are the teleport places.
    pub level: String,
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
        if let Some(performance) = &self.performance {
            if performance.scrape_interval_ms < MIN_SCRAPE_INTERVAL_MS {
                return Err(PanelConfigError::Invalid {
                    key: "performance.scrape_interval_ms",
                    reason: "must be 500 or more",
                });
            }
            if !(1..=MAX_HISTORY_MINUTES).contains(&performance.history_minutes) {
                return Err(PanelConfigError::Invalid {
                    key: "performance.history_minutes",
                    reason: "must be 1 to 1440",
                });
            }
        }
        if let Some(chat) = &self.chat {
            if self.players.is_none() {
                return Err(PanelConfigError::Invalid {
                    key: "chat",
                    reason: "needs the [players] section (its bus and world)",
                });
            }
            if !(1..=MAX_RETENTION_DAYS).contains(&chat.retention_days) {
                return Err(PanelConfigError::Invalid {
                    key: "chat.retention_days",
                    reason: "must be 1 to 3650",
                });
            }
        }
        if let Some(bots) = &self.bots {
            check_bots(bots, self.players.is_some())?;
        }
        if let Some(reason) = self.news.as_ref().and_then(news_problem) {
            return Err(PanelConfigError::Invalid {
                key: "news.public_url",
                reason,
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
        assert!(config.players.is_some());
        let performance = config.performance.expect("performance");
        assert!(
            performance
                .targets
                .iter()
                .any(|target| target.name == "sim-1")
        );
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
