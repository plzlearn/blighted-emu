// SPDX-License-Identifier: AGPL-3.0-or-later
//! `config/old-client-bot.toml` with `NW_BOT_` overrides (M3 spec section 8, M4 spec
//! section 9, M5 spec section 11).

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use nw_common::config::{ConfigError, load_config_apart};
use nw_protocol::names::CHARACTER_NAME_MAX_LEN;
use nw_rep_client::creation::bot_creation_params;
use serde::Deserialize;

use crate::fleet::{FleetSettings, MAX_BOTS, NAME_SUFFIX_LETTERS};
use crate::gather::{GatherNode, GatherSettings};
use crate::hunt::{HuntSettings, MAX_BOTS_PER_START};
use crate::route::{Route, RouteError};
use crate::swarm::SwarmSettings;
use crate::walk::host_overrides;

/// Environment prefix of overrides.
pub const BOT_ENV_PREFIX: &str = "NW_BOT_";
/// The bad connection switch of the link ([`nw_rep_client::udp::LINK_FAULTS_ENV`]), which starts
/// with [`BOT_ENV_PREFIX`] too but is no config key.
const BOT_FOREIGN_ENV: &[&str] = &[nw_rep_client::udp::LINK_FAULTS_ENV];
/// Environment variable with the account password.
pub const PASSWORD_ENV: &str = "NW_SECRET_BOT_PASSWORD";
/// Environment variable with the password of the second account (`pair`).
pub const SECOND_PASSWORD_ENV: &str = "NW_SECRET_BOT_PASSWORD_B";
/// Environment variable with the password of every bot account (`swarm`).
pub const SWARM_PASSWORD_ENV: &str = "NW_SECRET_BOT_SWARM_PASSWORD";

/// The whole client bot configuration.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotConfig {
    /// `https://login.<domain>`.
    pub login_url: String,
    /// `https://game.<domain>`.
    pub game_url: String,
    /// The address the hosts of `login_url` and `game_url` are sent to instead of their DNS
    /// address: for bots on a server whose public names point to another machine (a game
    /// server behind a relay). Left out: the DNS address.
    #[serde(default)]
    pub connect_address: Option<IpAddr>,
    /// Account name; registered when it is new.
    pub account: String,
    /// Character created when the account has none.
    pub character_name: String,
    /// The second account of `pair`.
    pub second_account: String,
    /// The character of the second account.
    pub second_character_name: String,
    /// The gateway's certificate; the client trusts only this file.
    pub certificate_file: PathBuf,
    /// DTLS MTU.
    pub mtu: u32,
    /// Seconds to stay connected after registration.
    pub hold_seconds: u64,
    /// Seconds to wait for the registration response.
    pub registration_timeout_seconds: u64,
    /// Largest distance in the ground plane between the saved position and the next login, in
    /// metres (`pair`).
    pub position_tolerance_m: f32,
    /// The walk of `pair`: points east and north of where the first client stands, in metres.
    pub route_m: Vec<[f32; 2]>,
    /// Walking speed of `pair`, in metres per second.
    pub route_speed_mps: f32,
    /// The far move of `pair` after the walk, east, in metres; the world must refuse it.
    pub jump_m: f32,
    /// Largest distance of a seen position from the route, in metres (`pair` and `swarm`).
    pub path_tolerance_m: f32,
    /// `[swarm]`: the bots of the M5 exit test.
    pub swarm: SwarmConfig,
    /// `[hunt]`: the bots of the M6-B exit test.
    pub hunt: HuntConfig,
    /// `[gather]`: the bots that gather the level's nodes.
    pub gather: GatherConfig,
}

/// `[gather]`. The sockets, speed and ground are those of `[swarm]`; the bots appear at the
/// director's `start_positions` and gather the nodes near them.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatherConfig {
    /// Bots to run.
    pub bots: usize,
    /// Account names are this and five digits; not the swarm's or the hunt's.
    pub account_prefix: String,
    /// Character names are this and three letters; letters only.
    pub character_prefix: String,
    /// New bots per second.
    pub bots_per_second: u32,
    /// The archetype pick of a new bot character (`Archetype_Mystic`): its starter kit.
    pub backstory: String,
    /// The tradeskills whose nodes the bots gather with their tools (the sim's `start_tools`).
    pub tradeskills: Vec<String>,
    /// A bot gathers the nodes within this distance of where it appeared, in metres.
    pub search_m: f32,
    /// A bot gathers a node within this distance, in metres.
    pub reach_m: f32,
    /// Longest wait for the server's answer to a gather, in milliseconds.
    pub answer_wait_ms: u64,
    /// Longest wait for the end of a taken gather, in milliseconds.
    pub gather_wait_ms: u64,
    /// Seconds in the world per bot.
    pub duration_seconds: u64,
    /// Longest gap between two own bundles, in milliseconds.
    pub max_bundle_gap_ms: u64,
    /// The metrics URL of every sim.
    pub metrics_urls: Vec<String>,
}

/// `[hunt]` (M6-B spec section 11). The sockets, speed and ground are those of `[swarm]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HuntConfig {
    /// Bots to run.
    pub bots: usize,
    /// Account names are this and five digits; not the swarm's, whose bots stand elsewhere.
    pub account_prefix: String,
    /// Character names are this and three letters; letters only.
    pub character_prefix: String,
    /// New bots per second.
    pub bots_per_second: u32,
    /// The archetype pick of a new bot character (`Archetype_Soldier`): its starter kit.
    pub backstory: String,
    /// The hunt starts, east and north, in metres.
    pub starts_m: Vec<[f32; 2]>,
    /// A bot attacks a mob within this distance, in metres.
    pub reach_m: f32,
    /// Time between two attacks of a bot, in milliseconds.
    pub attack_interval_ms: u64,
    /// Time from a 4299 to the bot's 1938, in milliseconds.
    pub respawn_wait_ms: u64,
    /// Seconds in the world per bot.
    pub duration_seconds: u64,
    /// Longest gap between two own bundles, in milliseconds.
    pub max_bundle_gap_ms: u64,
    /// The metrics URL of every sim.
    pub metrics_urls: Vec<String>,
}

/// `[swarm]` (M5 spec section 11).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwarmConfig {
    /// Bots to run.
    pub bots: usize,
    /// world-director's `start_positions`, east and north, in metres; their x must be sim
    /// borders.
    pub starts_m: Vec<[f32; 2]>,
    /// Receive and send buffer of each bot socket, in bytes.
    pub udp_buffer_bytes: usize,
    /// Account names are this and five digits.
    pub account_prefix: String,
    /// Character names are this and three letters; letters only.
    pub character_prefix: String,
    /// New bots per second.
    pub bots_per_second: u32,
    /// The archetype pick of a new bot character (`Archetype_Soldier`): its starter kit.
    pub backstory: String,
    /// Lanes are spread this far north and south of the start, in metres.
    pub lane_spread_m: f32,
    /// Bots walk this far east and west of the start line, in metres.
    pub swing_m: f32,
    /// Walking speed, in metres per second.
    pub speed_mps: f32,
    /// Seconds in the world per bot.
    pub duration_seconds: u64,
    /// Fewest crossings of the start line per bot.
    pub min_crossings: u32,
    /// Longest gap between two own bundles, in milliseconds.
    pub max_bundle_gap_ms: u64,
    /// Each bot changes its block this often, in milliseconds, and the run measures how fast the
    /// others see it; absent: no block changes.
    #[serde(default)]
    pub block_toggle_ms: Option<u64>,
    /// The longest p99 action-to-visible delay, in milliseconds.
    pub max_sync_latency_ms: u64,
    /// The metrics URL of every sim.
    pub metrics_urls: Vec<String>,
    /// The pinned client build file.
    pub client_build_config: PathBuf,
    /// The open map level.
    pub level: String,
}

/// A `[swarm]` or `[hunt]` value that is not allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("config value `{key}` is not valid: {reason}")]
pub struct ScenarioConfigError {
    /// Key.
    pub key: &'static str,
    /// Why.
    pub reason: &'static str,
}

impl BotConfig {
    /// The host overrides of [`Self::connect_address`]: the host of `login_url` and of
    /// `game_url`, each with that address and the URL's port. Empty without a connect address.
    ///
    /// # Errors
    ///
    /// Returns the URL and the reason when a URL has no host or no port.
    pub fn host_overrides(&self) -> Result<Vec<(String, SocketAddr)>, String> {
        self.connect_address.map_or_else(
            || Ok(Vec::new()),
            |address| host_overrides(&[&self.login_url, &self.game_url], address),
        )
    }

    /// The walk of `pair`.
    ///
    /// # Errors
    ///
    /// Returns [`RouteError`] when the points or the speed cannot be walked.
    pub fn route(&self) -> Result<Route, RouteError> {
        Route::new(self.route_m.clone(), self.route_speed_mps)
    }

    /// The swarm settings with the bot password `password`.
    ///
    /// # Errors
    ///
    /// Returns [`ScenarioConfigError`] for a `[swarm]` value that is not allowed.
    pub fn swarm_settings(&self, password: String) -> Result<SwarmSettings, ScenarioConfigError> {
        let swarm = &self.swarm;
        let fleet = self.fleet_settings(
            Fleet {
                bots: swarm.bots,
                account_prefix: &swarm.account_prefix,
                character_prefix: &swarm.character_prefix,
                bots_per_second: swarm.bots_per_second,
                duration_seconds: swarm.duration_seconds,
                metrics_urls: &swarm.metrics_urls,
                creation_params: archetype_pick(&swarm.backstory)?,
            },
            password,
        )?;
        if swarm.min_crossings == 0 {
            return invalid("min_crossings", "must be at least 1");
        }
        valid_starts(&swarm.starts_m)?;
        if !(positive(swarm.swing_m) && positive(swarm.speed_mps)) {
            return invalid("swing_m", "swing and speed must be finite numbers above 0");
        }
        if !(swarm.lane_spread_m.is_finite() && swarm.lane_spread_m >= 0.0) {
            return invalid("lane_spread_m", "must be a finite number of at least 0");
        }
        Ok(SwarmSettings {
            fleet,
            lane_spread_m: swarm.lane_spread_m,
            swing_m: swarm.swing_m,
            speed_mps: swarm.speed_mps,
            min_crossings: swarm.min_crossings,
            max_bundle_gap: Duration::from_millis(swarm.max_bundle_gap_ms),
            path_tolerance_m: self.path_tolerance_m,
            starts: swarm.starts_m.clone(),
            block_toggle: swarm.block_toggle_ms.map(Duration::from_millis),
            max_sync_latency: Duration::from_millis(swarm.max_sync_latency_ms),
        })
    }

    /// The hunt settings with the bot password `password`. The sockets, the walking speed and
    /// the ground come from `[swarm]`.
    ///
    /// # Errors
    ///
    /// Returns [`ScenarioConfigError`] for a `[hunt]` or `[swarm]` value that is not allowed.
    pub fn hunt_settings(&self, password: String) -> Result<HuntSettings, ScenarioConfigError> {
        let hunt = &self.hunt;
        if hunt.account_prefix == self.swarm.account_prefix {
            return invalid(
                "account_prefix",
                "the hunt needs its own accounts: swarm runs move the swarm's bots",
            );
        }
        let fleet = self.fleet_settings(
            Fleet {
                bots: hunt.bots,
                account_prefix: &hunt.account_prefix,
                character_prefix: &hunt.character_prefix,
                bots_per_second: hunt.bots_per_second,
                duration_seconds: hunt.duration_seconds,
                metrics_urls: &hunt.metrics_urls,
                creation_params: archetype_pick(&hunt.backstory)?,
            },
            password,
        )?;
        valid_starts(&hunt.starts_m)?;
        if hunt.bots > hunt.starts_m.len() * MAX_BOTS_PER_START {
            return invalid("bots", "at most 30 bots per start: more see only bots");
        }
        if !positive(hunt.reach_m) {
            return invalid("reach_m", "the reach must be a finite number above 0");
        }
        if hunt.attack_interval_ms == 0 || hunt.respawn_wait_ms == 0 {
            return invalid(
                "attack_interval_ms",
                "the attack and respawn waits must be above 0",
            );
        }
        Ok(HuntSettings {
            fleet,
            starts: hunt.starts_m.clone(),
            reach_m: hunt.reach_m,
            attack_interval: Duration::from_millis(hunt.attack_interval_ms),
            respawn_wait: Duration::from_millis(hunt.respawn_wait_ms),
            max_bundle_gap: Duration::from_millis(hunt.max_bundle_gap_ms),
            // The caller fills them in from the starter kits of the content tables.
            arms: Vec::new(),
        })
    }

    /// The gather settings with the bot password `password` and the level's gather nodes
    /// `nodes`. The sockets and the walking speed come from `[swarm]`.
    ///
    /// # Errors
    ///
    /// Returns [`ScenarioConfigError`] for a `[gather]` value that is not allowed.
    pub fn gather_settings(
        &self,
        password: String,
        nodes: Arc<[GatherNode]>,
    ) -> Result<GatherSettings, ScenarioConfigError> {
        let gather = &self.gather;
        if [&self.swarm.account_prefix, &self.hunt.account_prefix].contains(&&gather.account_prefix)
        {
            return invalid(
                "account_prefix",
                "the gather needs its own accounts: swarm and hunt runs move their bots",
            );
        }
        let creation_params = archetype_pick(&gather.backstory)?;
        let fleet = self.fleet_settings(
            Fleet {
                bots: gather.bots,
                account_prefix: &gather.account_prefix,
                character_prefix: &gather.character_prefix,
                bots_per_second: gather.bots_per_second,
                duration_seconds: gather.duration_seconds,
                metrics_urls: &gather.metrics_urls,
                creation_params,
            },
            password,
        )?;
        if !(positive(gather.search_m) && positive(gather.reach_m)) {
            return invalid(
                "search_m",
                "search and reach must be finite numbers above 0",
            );
        }
        if gather.answer_wait_ms == 0 || gather.gather_wait_ms == 0 {
            return invalid(
                "answer_wait_ms",
                "the answer and gather waits must be above 0",
            );
        }
        Ok(GatherSettings {
            fleet,
            nodes,
            search_m: gather.search_m,
            reach_m: gather.reach_m,
            answer_wait: Duration::from_millis(gather.answer_wait_ms),
            gather_wait: Duration::from_millis(gather.gather_wait_ms),
            max_bundle_gap: Duration::from_millis(gather.max_bundle_gap_ms),
        })
    }

    /// The bots of a scenario, with the sockets of `[swarm]`.
    fn fleet_settings(
        &self,
        fleet: Fleet<'_>,
        password: String,
    ) -> Result<FleetSettings, ScenarioConfigError> {
        let swarm = &self.swarm;
        if !(1..=MAX_BOTS).contains(&fleet.bots) {
            return invalid("bots", "must be 1 to 17576");
        }
        let name_length = fleet.character_prefix.len() + NAME_SUFFIX_LETTERS as usize;
        let letters = fleet
            .character_prefix
            .bytes()
            .all(|byte| byte.is_ascii_alphabetic());
        if !letters || name_length > CHARACTER_NAME_MAX_LEN {
            return invalid(
                "character_prefix",
                "must be letters only, at most 13 of them",
            );
        }
        if swarm.udp_buffer_bytes == 0 {
            return invalid("udp_buffer_bytes", "must be above 0");
        }
        if fleet.bots_per_second == 0 {
            return invalid("bots_per_second", "must be above 0");
        }
        Ok(FleetSettings {
            bots: fleet.bots,
            account_prefix: fleet.account_prefix.to_owned(),
            character_prefix: fleet.character_prefix.to_owned(),
            creation_params: fleet.creation_params,
            password,
            login_url: self.login_url.clone(),
            game_url: self.game_url.clone(),
            bots_per_second: fleet.bots_per_second,
            // 0 is "until stopped".
            duration: (fleet.duration_seconds != 0)
                .then(|| Duration::from_secs(fleet.duration_seconds)),
            registration_timeout: Duration::from_secs(self.registration_timeout_seconds),
            metrics_urls: fleet.metrics_urls.to_vec(),
            udp_buffer_bytes: swarm.udp_buffer_bytes,
            // the old bot ends a run when the server closes it
            reconnect: false,
        })
    }
}

/// The values of a scenario section that make its fleet.
struct Fleet<'a> {
    bots: usize,
    account_prefix: &'a str,
    character_prefix: &'a str,
    bots_per_second: u32,
    duration_seconds: u64,
    metrics_urls: &'a [String],
    creation_params: String,
}

fn invalid<T>(key: &'static str, reason: &'static str) -> Result<T, ScenarioConfigError> {
    Err(ScenarioConfigError { key, reason })
}

/// The creation settings of a new bot character that picks the archetype `backstory`: it starts
/// with that archetype's starter kit, as a player does. Without a pick the sim gives no kit
/// (`Gear::starter`), and the bot fights with bare fists in white clothes.
fn archetype_pick(backstory: &str) -> Result<String, ScenarioConfigError> {
    bot_creation_params(backstory).map_or_else(
        || invalid("backstory", "the creation settings do not write"),
        Ok,
    )
}

fn positive(value: f32) -> bool {
    value.is_finite() && value > 0.0
}

/// At least one start, every one finite.
fn valid_starts(starts: &[[f32; 2]]) -> Result<(), ScenarioConfigError> {
    let finite = |start: &[f32; 2]| start.iter().all(|value| value.is_finite());
    if starts.is_empty() || !starts.iter().all(finite) {
        return invalid("starts_m", "must hold at least one finite position");
    }
    Ok(())
}

/// Reads the configuration.
///
/// # Errors
///
/// Returns [`ConfigError`] when the file is missing or has a wrong key or type.
pub fn load_bot_config(path: &Path) -> Result<BotConfig, ConfigError> {
    load_config_apart(path, BOT_ENV_PREFIX, BOT_FOREIGN_ENV)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::walk::CHARACTER_CREATION_PARAMS;

    const COMMITTED_CONFIG: &str = "../../config/old-client-bot.toml";
    const HOLD_SECONDS: u64 = 60;
    /// M4 spec section 1.2 criterion 3.5.
    const SPEC_TOLERANCE_M: f32 = 0.1;
    /// M4 spec section 1.2 criterion 3.3 (`path_tolerance_m`, default 1.0).
    const SPEC_PATH_TOLERANCE_M: f32 = 1.0;
    /// M5 spec section 1.2 criterion 2.2.
    const M5_BOTS: usize = 1000;
    const M5_BUNDLE_GAP_MS: u64 = 250;
    /// One start (M6-B spec section 14, amendment 5).
    const M6B_BOTS: usize = 30;
    /// M6-B spec section 9.2 (F7).
    const M6B_RESPAWN_WAIT_MS: u64 = 2500;

    #[test]
    fn committed_example_config_loads() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(COMMITTED_CONFIG);
        let config = load_bot_config(&path).expect("config");
        assert_eq!(config.hold_seconds, HOLD_SECONDS);
        assert_ne!(config.second_account, config.account);
        assert!((config.position_tolerance_m - SPEC_TOLERANCE_M).abs() < f32::EPSILON);
        assert!((config.path_tolerance_m - SPEC_PATH_TOLERANCE_M).abs() < f32::EPSILON);
        let route = config.route().expect("route");
        assert!(route.length() > 0.0);
        assert!(config.jump_m > 0.0);
        let swarm = config.swarm_settings(String::new()).expect("swarm");
        assert_eq!(swarm.fleet.bots, M5_BOTS);
        let hunt = config.hunt_settings(String::new()).expect("hunt");
        assert_eq!(hunt.fleet.bots, M6B_BOTS);
        assert_eq!(
            hunt.respawn_wait,
            Duration::from_millis(M6B_RESPAWN_WAIT_MS)
        );
        assert_eq!(
            swarm.max_bundle_gap,
            Duration::from_millis(M5_BUNDLE_GAP_MS)
        );
    }

    #[test]
    fn a_connect_address_sends_both_hosts_there() {
        const LOGIN_URL: &str = "https://login.example.org:8444";
        const GAME_URL: &str = "https://game.example.org";
        const HTTPS_PORT: u16 = 443;
        const BOT_EDGE_PORT: u16 = 8444;
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(COMMITTED_CONFIG);
        let mut config = load_bot_config(&path).expect("config");
        assert_eq!(config.connect_address, None, "the example leaves it out");
        assert_eq!(config.host_overrides(), Ok(Vec::new()));
        let loopback = IpAddr::from([127, 0, 0, 1]);
        config.connect_address = Some(loopback);
        config.login_url = LOGIN_URL.to_owned();
        config.game_url = GAME_URL.to_owned();
        assert_eq!(
            config.host_overrides(),
            Ok(vec![
                (
                    "login.example.org".to_owned(),
                    SocketAddr::new(loopback, BOT_EDGE_PORT)
                ),
                (
                    "game.example.org".to_owned(),
                    SocketAddr::new(loopback, HTTPS_PORT)
                ),
            ])
        );
        config.game_url = "not a url".to_owned();
        assert!(config.host_overrides().is_err());
    }

    #[test]
    fn bad_swarm_values_are_refused() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(COMMITTED_CONFIG);
        let config = load_bot_config(&path).expect("config");
        let refused = |change: fn(&mut SwarmConfig)| {
            let mut bad = config.clone();
            change(&mut bad.swarm);
            bad.swarm_settings(String::new()).is_err()
        };
        assert!(refused(|swarm| swarm.bots = 0));
        assert!(refused(|swarm| swarm.bots = MAX_BOTS + 1));
        assert!(refused(|swarm| swarm.character_prefix = "Bot1".to_owned()));
        assert!(refused(|swarm| swarm.swing_m = 0.0));
        assert!(refused(|swarm| swarm.speed_mps = f32::NAN));
        assert!(refused(|swarm| swarm.lane_spread_m = -1.0));
        assert!(refused(|swarm| swarm.bots_per_second = 0));
        assert!(refused(|swarm| swarm.min_crossings = 0));
        assert!(refused(
            |swarm| swarm.character_prefix = "Abcdefghijklmn".to_owned()
        ));
        assert!(refused(|swarm| swarm.starts_m = vec![[f32::NAN, 0.0]]));
        assert!(refused(|swarm| swarm.starts_m.clear()));
        assert!(refused(|swarm| swarm.udp_buffer_bytes = 0));
    }

    #[test]
    fn a_zero_duration_means_until_stopped() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(COMMITTED_CONFIG);
        let mut config = load_bot_config(&path).expect("config");
        config.swarm.duration_seconds = 0;
        config.hunt.duration_seconds = 0;
        let swarm = config.swarm_settings(String::new()).expect("swarm");
        assert_eq!(swarm.fleet.duration, None);
        let hunt = config.hunt_settings(String::new()).expect("hunt");
        assert_eq!(hunt.fleet.duration, None);
    }

    #[test]
    fn swarm_settings_keep_the_other_checks() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(COMMITTED_CONFIG);
        let mut config = load_bot_config(&path).expect("config");
        config.swarm.duration_seconds = 0;
        config.swarm.bots_per_second = 0;
        assert!(config.swarm_settings(String::new()).is_err());
    }

    #[test]
    fn swarm_and_hunt_bots_pick_an_archetype() {
        // Live 2026-12-10: hunt and swarm bots made with no pick fought with bare fists in white
        // clothes; the sim gives no starter kit without one.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(COMMITTED_CONFIG);
        let config = load_bot_config(&path).expect("config");
        let swarm = config.swarm_settings(String::new()).expect("swarm");
        let hunt = config.hunt_settings(String::new()).expect("hunt");
        for (fleet, picked) in [
            ("swarm", swarm.fleet.creation_params),
            ("hunt", hunt.fleet.creation_params),
        ] {
            assert_ne!(
                picked, CHARACTER_CREATION_PARAMS,
                "a {fleet} bot picks an archetype"
            );
        }
    }

    #[test]
    fn gather_bots_pick_an_archetype_and_bad_values_are_refused() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(COMMITTED_CONFIG);
        let config = load_bot_config(&path).expect("config");
        let nodes: Arc<[GatherNode]> = Arc::from([]);
        let gather = config
            .gather_settings(String::new(), Arc::clone(&nodes))
            .expect("gather");
        assert_ne!(
            gather.fleet.creation_params, CHARACTER_CREATION_PARAMS,
            "a gather bot picks an archetype"
        );
        let refused = |change: fn(&mut BotConfig)| {
            let mut bad = config.clone();
            change(&mut bad);
            bad.gather_settings(String::new(), Arc::clone(&nodes))
                .is_err()
        };
        assert!(refused(
            |bad| bad.gather.account_prefix = bad.hunt.account_prefix.clone()
        ));
        assert!(refused(|bad| bad.gather.search_m = 0.0));
        assert!(refused(|bad| bad.gather.answer_wait_ms = 0));
        assert!(refused(|bad| bad.gather.bots = 0));
    }

    #[test]
    fn bad_hunt_values_are_refused() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(COMMITTED_CONFIG);
        let config = load_bot_config(&path).expect("config");
        let refused = |change: fn(&mut BotConfig)| {
            let mut bad = config.clone();
            change(&mut bad);
            bad.hunt_settings(String::new()).is_err()
        };
        assert!(refused(|bad| bad.hunt.bots = 0));
        assert!(refused(|bad| bad.hunt.bots_per_second = 0));
        assert!(refused(|bad| bad.hunt.starts_m.clear()));
        assert!(refused(|bad| bad.hunt.reach_m = 0.0));
        assert!(refused(|bad| bad.hunt.attack_interval_ms = 0));
        assert!(refused(|bad| bad.hunt.respawn_wait_ms = 0));
        assert!(refused(|bad| bad.hunt.character_prefix = "Hunt1".to_owned()));
        assert!(refused(
            |bad| bad.hunt.account_prefix = bad.swarm.account_prefix.clone()
        ));
        assert!(
            refused(|bad| bad.hunt.bots = MAX_BOTS_PER_START + 1),
            "a crowd at one start sees only bots"
        );
    }
}
