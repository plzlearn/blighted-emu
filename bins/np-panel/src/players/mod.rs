// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Players page (server panel plan, feature 7): find players, see their accounts, change
//! their admin rank, kick, ban and unban them, and teleport them to a town, shrine or outpost or
//! to typed coordinates.
//!
//! Who is online comes from the world's bus, read into blighted-admin's live state (sim
//! heartbeats and snapshots). Snapshots name players but carry no character id, so an online
//! player is joined to its character by name (names are unique in a world). Accounts live in
//! the global database, characters in the world database. Kicks and teleports are admin commands
//! to the sims, as blighted-admin's GM pages send them: a kick goes to every sim (the one that
//! has the account answers), a teleport to the sim that owns the player.

pub mod api;
pub mod map;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::http::StatusCode;
use blighted_admin::config::SimSilence;
use blighted_admin::gm::{Commands, SendError};
use blighted_admin::live::state::{LiveState, LiveView, PlayerView};
use blighted_admin::live::{SharedState, lock};
use blighted_admin::places::{Place, places_of_bundle};
use nw_bus::{AdminAction, AdminCommand, AdminReply, BusId, Point, StaffHolds};
use nw_content::ContentBundle;
use nw_content::client_build::load_client_build;
use nw_content::layout::{ContentLayout, MAP_FOLDER, content_dir};
use nw_db::{AdminRank, PlayerAccountRow, PlayerCharacterRow};
use nw_world::WorldFile;
use serde::Serialize;
use sqlx::PgPool;
use tokio::sync::watch;
use uuid::Uuid;

use crate::auth::Role;
use crate::config::PlayersConfig;

/// Longest temporary ban, in hours (a year).
pub const MAX_BAN_HOURS: u32 = 365 * 24;
/// Results of a search at most.
pub const SEARCH_LIMIT: i64 = 100;
/// How often silent sims are let go from the live state.
const EXPIRE_EVERY: Duration = Duration::from_secs(1);
const MS_PER_HOUR: u64 = 60 * 60 * 1_000;
const MS_PER_MINUTE: u64 = 60 * 1_000;

/// An online player, as the live state has it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Online {
    /// Its entity number on its sim.
    pub entity: u64,
    /// The sim.
    pub sim: String,
    /// Where it is, in meters.
    pub position: [f32; 3],
    /// Dead.
    pub dead: bool,
    /// Health.
    pub health: u32,
    /// Most health.
    pub max_health: u32,
    /// A test bot.
    pub bot: bool,
}

impl Online {
    fn of(player: &PlayerView) -> Self {
        Self {
            entity: player.entity,
            sim: player.sim.clone(),
            position: [player.x, player.y, player.z],
            dead: player.dead,
            health: player.health,
            max_health: player.max_health,
            bot: player.bot,
        }
    }
}

/// One row of the players list: a character, its account, and where it is if online.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlayerSummary {
    /// The character.
    pub character: PlayerCharacterRow,
    /// Its account (`None` when the global database has none).
    pub account: Option<PlayerAccountRow>,
    /// Online right now.
    pub online: Option<Online>,
}

/// Joins characters with their accounts and the online players (by name, any case). Online
/// players come first, then by name.
pub fn summaries(
    characters: Vec<PlayerCharacterRow>,
    accounts: &[PlayerAccountRow],
    online: &[PlayerView],
) -> Vec<PlayerSummary> {
    let accounts: HashMap<Uuid, &PlayerAccountRow> = accounts
        .iter()
        .map(|account| (account.account_id, account))
        .collect();
    let online: HashMap<String, &PlayerView> = online
        .iter()
        .map(|player| (player.name.to_lowercase(), player))
        .collect();
    let mut rows: Vec<PlayerSummary> = characters
        .into_iter()
        .map(|character| PlayerSummary {
            account: accounts
                .get(&character.account_id)
                .map(|row| (*row).clone()),
            online: online
                .get(&character.name.to_lowercase())
                .map(|player| Online::of(player)),
            character,
        })
        .collect();
    rows.sort_by(|a, b| {
        b.online.is_some().cmp(&a.online.is_some()).then_with(|| {
            a.character
                .name
                .to_lowercase()
                .cmp(&b.character.name.to_lowercase())
        })
    });
    rows
}

/// The end of a ban of `hours` from `now_ms`; `None` for a ban for good.
///
/// # Errors
///
/// When `hours` is 0 or over [`MAX_BAN_HOURS`].
pub fn ban_until(hours: Option<u32>, now_ms: u64) -> Result<Option<u64>, &'static str> {
    match hours {
        None => Ok(None),
        Some(hours) if (1..=MAX_BAN_HOURS).contains(&hours) => {
            Ok(Some(now_ms + u64::from(hours) * MS_PER_HOUR))
        }
        Some(_) => Err("a ban lasts 1 to 8760 hours, or leave hours out for a ban for good"),
    }
}

/// Longest chat mute, in minutes (30 days, as the admin site).
pub const MAX_MUTE_MINUTES: u32 = 30 * 24 * 60;

/// The end of a chat mute of `minutes` from `now_ms`; `None` (lift it) for 0.
///
/// # Errors
///
/// When `minutes` is over [`MAX_MUTE_MINUTES`].
pub fn mute_until(minutes: u32, now_ms: u64) -> Result<Option<u64>, &'static str> {
    match minutes {
        0 => Ok(None),
        minutes if minutes <= MAX_MUTE_MINUTES => {
            Ok(Some(now_ms + u64::from(minutes) * MS_PER_MINUTE))
        }
        _ => Err("a mute or jail lasts 1 to 43200 minutes (30 days), or 0 to lift it"),
    }
}

/// The panel role that may change an account's game rank from `current` to `wanted`: owners for
/// anything that gives or takes head admin, admins for the rest.
pub fn role_for_rank(current: Option<AdminRank>, wanted: Option<AdminRank>) -> Role {
    if current == Some(AdminRank::HeadAdmin) || wanted == Some(AdminRank::HeadAdmin) {
        Role::Owner
    } else {
        Role::Admin
    }
}

/// A teleport target that the sims take: finite numbers.
///
/// # Errors
///
/// When a coordinate is not a finite number.
pub fn point_of(x: f64, y: f64, z: f64) -> Result<Point, &'static str> {
    if [x, y, z].iter().all(|value| value.is_finite()) {
        #[allow(clippy::cast_possible_truncation)]
        Ok(Point {
            x: x as f32,
            y: y as f32,
            z: z as f32,
        })
    } else {
        Err("x, y and z must be numbers")
    }
}

/// The answer to give and the result to audit for a sim's reply.
pub fn reply_answer(reply: &Result<AdminReply, SendError>) -> (StatusCode, String) {
    match reply {
        Ok(AdminReply::Done | AdminReply::Spawned { .. } | AdminReply::Events { .. }) => {
            (StatusCode::OK, "done".to_owned())
        }
        Ok(AdminReply::NotMine) => (
            StatusCode::CONFLICT,
            "the player moved to another sim or logged out; try again".to_owned(),
        ),
        Ok(AdminReply::Failed { reason }) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("failed: {reason}"),
        ),
        Err(SendError::Timeout) => (
            StatusCode::GATEWAY_TIMEOUT,
            "the sim did not answer in time".to_owned(),
        ),
        Err(SendError::Bus(error)) => (StatusCode::BAD_GATEWAY, format!("bus: {error}")),
    }
}

/// What a kick sent to every sim did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KickOutcome {
    /// Sims that had the account and closed it.
    pub kicked_on: Vec<String>,
    /// Sims that could not be asked, with why.
    pub failed: Vec<(String, String)>,
}

impl KickOutcome {
    /// The result for the audit logs.
    pub fn result(&self) -> String {
        match (self.kicked_on.is_empty(), self.failed.is_empty()) {
            (false, true) => "done".to_owned(),
            (true, true) => "not online".to_owned(),
            (_, false) => format!(
                "failed on {}",
                self.failed
                    .iter()
                    .map(|(sim, error)| format!("{sim}: {error}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        }
    }
}

/// The Players page's connections: shared by the routes.
#[derive(Debug, Clone)]
pub struct Players {
    pub(crate) global: PgPool,
    pub(crate) world: PgPool,
    world_id: Uuid,
    live: SharedState,
    commands: Commands,
    places: Arc<RwLock<Places>>,
    ground: Arc<RwLock<Option<Arc<WorldFile>>>>,
    map_dir: PathBuf,
}

/// The teleport places, once read.
#[derive(Debug, Clone, Default)]
pub enum Places {
    /// Still being read.
    #[default]
    Loading,
    /// Read.
    Ready(Vec<Place>),
    /// Could not be read.
    Failed(String),
}

impl Players {
    /// Starts reading the bus of `config` into a live state and the places in the background,
    /// with the databases already open.
    pub fn start(
        config: &PlayersConfig,
        global: PgPool,
        world: PgPool,
        closing: watch::Receiver<bool>,
    ) -> Self {
        let live: SharedState = Arc::new(Mutex::new(LiveState::new(
            config.bot_prefixes.clone(),
            SimSilence::of(config.heartbeat_interval_ms, config.heartbeat_misses),
        )));
        let reader = tokio::spawn(blighted_admin::live::bus::run(
            config.nats_url.clone(),
            config.world_id,
            live.clone(),
        ));
        tokio::spawn(expire(live.clone(), reader, closing));
        let places = Arc::new(RwLock::new(Places::Loading));
        let loading = places.clone();
        let ground = Arc::new(RwLock::new(None));
        let ground_slot = ground.clone();
        let build = config.client_build_config.clone();
        let level = config.level.clone();
        tokio::task::spawn_blocking(move || {
            let read = read_places(&build, &level);
            if let Err(error) = &read {
                tracing::warn!(%error, "teleport places not read");
            }
            let mut places = loading.write().unwrap_or_else(|poison| poison.into_inner());
            *places = match read {
                Ok((read, world)) => {
                    *ground_slot
                        .write()
                        .unwrap_or_else(|poison| poison.into_inner()) = Some(Arc::new(world));
                    Places::Ready(read)
                }
                Err(error) => Places::Failed(error),
            };
        });
        Self {
            global,
            world,
            world_id: config.world_id,
            live,
            commands: Commands::over_bus(&config.nats_url, config.world_id),
            places,
            ground,
            map_dir: content_dir().join(MAP_FOLDER).join(&config.level),
        }
    }

    /// Everything the live state knows: players, mobs, sims.
    pub fn live_view(&self) -> LiveView {
        lock(&self.live).view()
    }

    /// The terrain height at (`x`, `y`), in meters; `None` before the world is read or off the
    /// terrain.
    pub fn ground_at(&self, x: f32, y: f32) -> Option<f32> {
        self.ground
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .as_ref()
            .and_then(|world| world.height_at(x, y))
    }

    /// The folder of the level's map tiles (`content-tool map-tiles`).
    pub fn map_dir(&self) -> &std::path::Path {
        &self.map_dir
    }

    /// The players online now (bots too).
    pub fn online(&self) -> Vec<PlayerView> {
        lock(&self.live).view().players
    }

    /// The online player named `name` (any case).
    pub fn online_named(&self, name: &str) -> Option<PlayerView> {
        let key = name.to_lowercase();
        self.online()
            .into_iter()
            .find(|player| player.name.to_lowercase() == key)
    }

    /// The teleport places.
    pub fn places(&self) -> Places {
        self.places
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// Sends `action` to the sim that owns `entity`, for the panel user `actor`.
    pub async fn send_to_owner(
        &self,
        entity: u64,
        action: AdminAction,
    ) -> Result<AdminReply, SendError> {
        let sim = lock(&self.live).sim_of_player(entity);
        let Some(sim) = sim else {
            return Ok(AdminReply::NotMine);
        };
        self.commands.send(&sim, &command(action)).await
    }

    /// Closes every connection of `account` on every sim.
    pub async fn kick_account(&self, account: Uuid) -> KickOutcome {
        self.tell_every_sim(&AdminAction::KickAccount { account })
            .await
    }

    /// Gives `account` its chat mute and jail `holds` on every sim that has it (a sim that does
    /// not reads them at the next join).
    pub async fn set_holds(&self, account: Uuid, holds: StaffHolds) -> KickOutcome {
        self.tell_every_sim(&AdminAction::SetHolds { account, holds })
            .await
    }

    /// Sends `text` as a staff warning line ("A staff member warns you: ...") to every online
    /// player that is not a bot; how many got it.
    ///
    /// # Errors
    ///
    /// When the world database cannot be read for the characters' ids.
    pub async fn warn_everyone(&self, text: &str) -> Result<usize, nw_db::DbError> {
        let online: Vec<PlayerView> = self
            .online()
            .into_iter()
            .filter(|player| !player.bot)
            .collect();
        let names: Vec<String> = online.iter().map(|player| player.name.clone()).collect();
        let characters = nw_db::panel_characters_named(&self.world, &names).await?;
        let mut told = 0;
        for character in characters {
            let Some(player) = online
                .iter()
                .find(|player| player.name.eq_ignore_ascii_case(&character.name))
            else {
                continue;
            };
            let warning = AdminAction::WarnCharacter {
                character: character.character_id,
                text: text.to_owned(),
            };
            if let Ok(AdminReply::Done) = self.send_to_owner(player.entity, warning).await {
                told += 1;
            }
        }
        Ok(told)
    }

    /// Sends `action` to every live sim; the sims that did it and those that failed.
    async fn tell_every_sim(&self, action: &AdminAction) -> KickOutcome {
        let sims = lock(&self.live).sim_ids();
        let mut outcome = KickOutcome {
            kicked_on: Vec::new(),
            failed: Vec::new(),
        };
        for sim in sims {
            let Ok(id) = BusId::try_from(sim.clone()) else {
                continue;
            };
            match self.commands.send(&id, &command(action.clone())).await {
                Ok(AdminReply::NotMine) => {}
                Ok(AdminReply::Failed { reason }) => outcome.failed.push((sim, reason)),
                Ok(_) => outcome.kicked_on.push(sim),
                Err(error) => outcome.failed.push((sim, error.to_string())),
            }
        }
        outcome
    }

    /// The world.
    pub fn world_id(&self) -> Uuid {
        self.world_id
    }
}

fn command(action: AdminAction) -> AdminCommand {
    AdminCommand {
        request: Uuid::new_v4(),
        actor: None,
        action,
    }
}

/// Lets silent sims go every second until `closing`; stops the bus reader then.
async fn expire(
    live: SharedState,
    reader: tokio::task::JoinHandle<()>,
    mut closing: watch::Receiver<bool>,
) {
    let mut timer = tokio::time::interval(EXPIRE_EVERY);
    loop {
        tokio::select! {
            _ = timer.tick() => lock(&live).expire(nw_common::time::unix_ms()),
            _ = closing.wait_for(|closing| *closing) => {
                reader.abort();
                return;
            }
        }
    }
}

/// The towns, shrines, outposts and other places of `level` in the build of `build_config`, and the
/// level's world file with only what the ground height needs (the level and its regions).
fn read_places(
    build_config: &std::path::Path,
    level: &str,
) -> Result<(Vec<Place>, WorldFile), String> {
    let build = load_client_build(build_config).map_err(|error| error.to_string())?;
    let layout = ContentLayout::open(content_dir(), &build).map_err(|error| error.to_string())?;
    let world = WorldFile::load(&layout, level).map_err(|error| error.to_string())?;
    let bundle = ContentBundle::load(&layout).map_err(|error| error.to_string())?;
    let places = places_of_bundle(&world, &bundle);
    Ok((places, ground_only(world)))
}

/// `world` without its points, spawns and paths: the ground height reads only the level and the
/// regions' height grids.
fn ground_only(mut world: WorldFile) -> WorldFile {
    world.npcs = Vec::new();
    world.vitals = Vec::new();
    world.gatherables = Vec::new();
    world.lore = Vec::new();
    world.landmarks = Vec::new();
    world.encounters = Vec::new();
    world.capitals = Vec::new();
    world.spawned = Vec::new();
    world.stations = Vec::new();
    world.npc_keys = Vec::new();
    world.vitals_keys = Vec::new();
    world.ai_profiles = std::collections::BTreeMap::new();
    world.paths = std::collections::BTreeMap::new();
    world
}

#[cfg(test)]
mod tests {
    use super::*;

    fn character(name: &str, account: Uuid) -> PlayerCharacterRow {
        PlayerCharacterRow {
            character_id: Uuid::new_v4(),
            account_id: account,
            name: name.to_owned(),
            created_ms: 1,
            level: 5,
            level_name: None,
            position: None,
            position_saved_ms: None,
        }
    }

    fn account(id: Uuid) -> PlayerAccountRow {
        PlayerAccountRow {
            account_id: id,
            display_name: "Someone".to_owned(),
            username: Some("someone".to_owned()),
            discord_username: None,
            email: None,
            created_ms: 1,
            last_login_ms: None,
            banned: false,
            banned_until_ms: None,
            chat_muted_until_ms: None,
            jailed_until_ms: None,
            rank: None,
        }
    }

    fn online(name: &str, entity: u64) -> PlayerView {
        PlayerView {
            entity,
            name: name.to_owned(),
            bot: false,
            sim: "sim-1".to_owned(),
            x: 1.0,
            y: 2.0,
            z: 3.0,
            dead: false,
            frozen: false,
            health: 90,
            max_health: 100,
            target_entity: None,
        }
    }

    #[test]
    fn summaries_join_accounts_and_online_players_by_name_online_first() {
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let rows = summaries(
            vec![
                character("Anna", first),
                character("Bert", second),
                character("Cleo", first),
            ],
            &[account(first)],
            &[online("cleo", 42)],
        );
        let names: Vec<&str> = rows.iter().map(|row| row.character.name.as_str()).collect();
        assert_eq!(names, ["Cleo", "Anna", "Bert"]);
        assert_eq!(
            rows[0].online.as_ref().map(|online| online.entity),
            Some(42)
        );
        assert!(rows[0].account.is_some());
        assert!(rows[2].account.is_none(), "Bert's account is missing");
    }

    #[test]
    fn bans_last_a_known_number_of_hours_or_for_good() {
        assert_eq!(ban_until(None, 5), Ok(None));
        assert_eq!(ban_until(Some(2), 1_000), Ok(Some(1_000 + 2 * MS_PER_HOUR)));
        assert!(ban_until(Some(0), 0).is_err());
        assert!(ban_until(Some(MAX_BAN_HOURS + 1), 0).is_err());
    }

    #[test]
    fn a_mute_of_no_minutes_lifts_it() {
        assert_eq!(mute_until(0, 5), Ok(None));
        assert_eq!(mute_until(10, 1_000), Ok(Some(1_000 + 10 * MS_PER_MINUTE)));
        assert!(mute_until(MAX_MUTE_MINUTES + 1, 0).is_err());
    }

    #[test]
    fn head_admin_ranks_are_for_owners() {
        assert_eq!(
            role_for_rank(None, Some(AdminRank::GameMaster)),
            Role::Admin
        );
        assert_eq!(role_for_rank(Some(AdminRank::Csr), None), Role::Admin);
        assert_eq!(role_for_rank(None, Some(AdminRank::HeadAdmin)), Role::Owner);
        assert_eq!(role_for_rank(Some(AdminRank::HeadAdmin), None), Role::Owner);
    }

    #[test]
    fn points_must_be_finite_and_replies_map_to_answers() {
        assert!(point_of(1.0, 2.0, 3.0).is_ok());
        assert!(point_of(f64::NAN, 2.0, 3.0).is_err());
        assert_eq!(reply_answer(&Ok(AdminReply::Done)).0, StatusCode::OK);
        assert_eq!(
            reply_answer(&Ok(AdminReply::NotMine)).0,
            StatusCode::CONFLICT
        );
        let (status, text) = reply_answer(&Ok(AdminReply::Failed {
            reason: "outside the level".to_owned(),
        }));
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(text, "failed: outside the level");
        assert_eq!(
            reply_answer(&Err(SendError::Timeout)).0,
            StatusCode::GATEWAY_TIMEOUT
        );
    }

    #[test]
    fn kick_results_say_where_it_worked_and_failed() {
        let mut outcome = KickOutcome {
            kicked_on: vec!["sim-1".to_owned()],
            failed: Vec::new(),
        };
        assert_eq!(outcome.result(), "done");
        outcome.kicked_on.clear();
        assert_eq!(outcome.result(), "not online");
        outcome
            .failed
            .push(("sim-2".to_owned(), "timeout".to_owned()));
        assert_eq!(outcome.result(), "failed on sim-2: timeout");
    }
}
