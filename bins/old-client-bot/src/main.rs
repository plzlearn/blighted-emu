// SPDX-License-Identifier: AGPL-3.0-or-later
//! `old-client-bot`: logs in over HTTPS like the game, then registers with `rep-gateway`.
//! `registration` (the default) stays connected, then checks that the same ticket is refused a
//! second time. `pair` runs two clients in the world (M4 spec section 9). `swarm` runs many bots
//! across a sim border (M5 spec section 11). `hunt` runs many bots that fight mobs (M6-B spec
//! section 9). `chat` says one line in area chat and waits for the server's answer (system lines
//! for a GM chat command such as `!help` of a game master account, else the line itself). `voice`
//! sets up the voice chat and checks the retail answers (it needs a `[voice]` service in the
//! social service's configuration). `play`
//! plays quests with a game master's bot and writes a report. `expedition` runs game master bots
//! that form a group, enter an expedition and walk its start area. `arena` runs game master
//! bots that queue for the arena and play its match, or (`--duel`) two bots that duel. Prints
//! one line per step; exits with 0 only when every step passed.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::sync::watch;

use clap::{Parser, Subcommand};
use nw_content::bundle::ContentBundle;
use nw_content::client_build::load_client_build;
use nw_content::gathering::{GatherRules, Gatherables};
use nw_content::instances::InstanceCatalog;
use nw_content::invasion_forts::InvasionForts;
use nw_content::layout::{ContentLayout, content_dir};
use nw_content::level_doors::LevelDoors;
use nw_content::poi_tags::PoiTags;
use nw_content::quick_courses::QuickCourseRules;
use nw_content::starter::{EquipSlot, StarterKits};
use nw_content::town_props::TownProps;
use nw_content::town_stations::TownStations;
use nw_content::war_forts::WarForts;
use nw_dtls::DtlsClientConfig;
use nw_messages::paperdoll::slot as paperdoll_slot;
use nw_messages::{InputDevice, WorldPosition};
use nw_reflect::REGISTRATION_STATUS_AUTHORIZED;
use nw_world::WorldFile;
use nw_world::collision::LevelCollision;
use nw_world::collision_index::CollisionIndex;
use nw_world::door_frames::DoorFrames;
use nw_world::quick_courses::QuickCoursePaths;
use old_client_bot::activity::{
    Activity, ActivityData, ActivityKind, CourseRoutes, INVASION_FIGHT_TERRITORY, mount_reward_box,
};
use old_client_bot::arena::{
    ArenaBoard, ArenaSeat, BotRun, DUELISTS, duel_mode, duel_steps, run_markdown,
};
use old_client_bot::chat::{ChatSettings, run_chat};
use old_client_bot::config::{
    BotConfig, PASSWORD_ENV, SECOND_PASSWORD_ENV, SWARM_PASSWORD_ENV, load_bot_config,
};
use old_client_bot::fleet::{NewClient, udp_receive_errors};
use old_client_bot::gather::{GatherNode, run_gather};
use old_client_bot::group::{
    GroupBoard, GroupSeat, LEADER, expedition_steps, floor_lines, quest_group_steps,
};
use old_client_bot::hunt::{StarterArm, run_hunt};
use old_client_bot::pair::{Check, LATE_STATE_GAP, PairReport, PairSettings, RecordWalk, run_pair};
use old_client_bot::play::{PlayData, PlayReport, PlaySettings, Verdict, Walking, run_play};
use old_client_bot::record_walk::{LevelGrounds, WalkGround};
use old_client_bot::rep::{LedgerSlot, RepClient};
use old_client_bot::retail_compare::RetailCards;
use old_client_bot::swarm::run_swarm;
use old_client_bot::systems::{SystemsBoard, SystemsCheck, SystemsData, seat_activities};
use old_client_bot::udp::{Hold, run_rep};
use old_client_bot::voice::{VoiceSettings, run_voice};
use old_client_bot::walk::{CHARACTER_CREATION_PARAMS, WalkSettings, login_token, walk};

/// The allocator of the process: it gives freed memory back to the system (a bot holds the
/// content tables it reads at its start; 1.2 GB a bot process with the system's allocator,
/// measured on the game VM 2026-11-27).
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The committed example configuration.
const DEFAULT_CONFIG: &str = "config/old-client-bot.toml";
/// The line of `chat` without `--line`: the GM command list.
const DEFAULT_CHAT_LINE: &str = "!help";
/// The longest play without `--minutes`.
const DEFAULT_PLAY_MINUTES: u64 = 30;
/// The expedition of `expedition` without `--game-mode`: Amrine Excavation.
const DEFAULT_EXPEDITION: &str = "DungeonAmrine";
/// The longest expedition run without `--minutes`.
const DEFAULT_EXPEDITION_MINUTES: u64 = 10;
/// The longest arena or duel run without `--minutes`: the queue, the 90 s pregame, up to five
/// rounds and the return.
const DEFAULT_ARENA_MINUTES: u64 = 30;
/// The fewest bots of an arena run: two teams of one (the 1v1 arena).
const FEWEST_ARENA_BOTS: usize = 2;
/// The teams of an arena match.
const ARENA_TEAMS: usize = 2;
/// Seconds per minute.
const SECONDS_PER_MINUTE: u64 = 60;
/// The end of a play bot's character name after its account name.
const PLAY_CHARACTER_MARK: &str = "Char";
/// Bytes read from standard input at a time while waiting for its end.
const INPUT_BUFFER_BYTES: usize = 256;
/// The kernel's network counters (Linux).
const SNMP_PATH: &str = "/proc/net/snmp";

#[derive(Parser)]
#[command(
    name = "old-client-bot",
    about = "Client bot of the Blighted New World emulator."
)]
struct Cli {
    /// Configuration file. The password comes from `NW_SECRET_BOT_PASSWORD`.
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
    /// Writes the plain carrier datagrams of the first client to this capture ledger, which
    /// `blighted-admin` opens like a recorded session.
    #[arg(long, global = true)]
    ledger: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// One client: registration, a hold with pings, and the refused second registration
    /// (the default).
    Registration,
    /// Two clients in the world: each sees the other, and the first logs in again at its saved
    /// position. The second password comes from `NW_SECRET_BOT_PASSWORD_B`.
    Pair {
        /// Walk with this device's input records, as the game client does: the server moves the
        /// body by them.
        #[arg(long, value_parser = input_device, default_value = KEYS_INPUT)]
        input: InputDevice,
    },
    /// Many bots across a sim border (`[swarm]`). The bot password comes from
    /// `NW_SECRET_BOT_SWARM_PASSWORD`.
    Swarm {
        /// Bots of this step instead of `[swarm] bots`.
        #[arg(long)]
        bots: Option<usize>,
    },
    /// Many bots that fight mobs (`[hunt]`, with accounts of their own and the sockets of
    /// `[swarm]`). The bot password comes from `NW_SECRET_BOT_SWARM_PASSWORD`.
    Hunt {
        /// Bots of this step instead of `[hunt] bots`.
        #[arg(long)]
        bots: Option<usize>,
    },
    /// Many bots that gather the level's nodes near where they appear (`[gather]`, with
    /// accounts of their own and the sockets of `[swarm]`). The bot password comes from
    /// `NW_SECRET_BOT_SWARM_PASSWORD`.
    Gather {
        /// Bots of this step instead of `[gather] bots`.
        #[arg(long)]
        bots: Option<usize>,
    },
    /// One client (the first account) says a line in area chat and waits for the server's
    /// answer: system lines for a GM chat command of a game master, else the line itself.
    Chat {
        /// The line, as typed in the chat box.
        #[arg(long, default_value = DEFAULT_CHAT_LINE)]
        line: String,
    },
    /// One client (the first account) sets up its voice chat: the service, a login token, the
    /// positional channels and a join token for the first one, each in the retail form.
    Voice,
    /// One client (the first account, which needs the game master rank) plays quests on the
    /// live servers through the client's calls and writes which quests end and where each other
    /// one stops.
    Play {
        /// The quest ids, comma-separated, in the order to try them.
        #[arg(long, value_delimiter = ',')]
        quests: Vec<String>,
        /// The activities to play after the quests, comma-separated.
        #[arg(long, value_delimiter = ',', value_enum)]
        activities: Vec<ActivityKind>,
        /// The report file (Markdown).
        #[arg(long)]
        report: PathBuf,
        /// Longest time in the world, in minutes.
        #[arg(long, default_value_t = DEFAULT_PLAY_MINUTES)]
        minutes: u64,
        /// The bot's account instead of the first account (the same password); a new one is
        /// registered. It needs the game master rank.
        #[arg(long)]
        account: Option<String>,
        /// The archetype pick of a new character (`Archetype_Soldier`): it wears that starter
        /// kit and has a bag.
        #[arg(long)]
        backstory: Option<String>,
        /// The character the bot plays; a new name makes a new character on the account.
        #[arg(long)]
        character: Option<String>,
        /// Quests a game master line starts at the setup, past their requirements, comma-
        /// separated: the start of a test after a chain a player already played live. An entry
        /// that starts with `!` is a game master line sent as it is (`!schedule Admiral2 2`).
        #[arg(long, value_delimiter = ',')]
        gm_start: Vec<String>,
        /// The character of the foe bot of the PvP quest steps (a bot that plays the
        /// `pvp-foe` activity at the same time): the bot kills it for their player kills.
        #[arg(long)]
        pvp_foe: Option<String>,
        /// Play with game master help after the setup (god mode, heals, teleports, items,
        /// spawned mobs): the old mode. Without it the bots play as players after their setup
        /// (`old_client_bot::gm_help`).
        #[arg(long)]
        game_master: bool,
    },
    /// Bots of game master accounts form a group of at least the game mode's `MinGroupSize`,
    /// enter its expedition from afar, walk its start area, and write where the server put each
    /// of them against the level's floor (`old_client_bot::group`). The first account leads; all
    /// take the first account's password.
    Expedition {
        /// The game mode (`GameModeID`).
        #[arg(long, default_value = DEFAULT_EXPEDITION)]
        game_mode: String,
        /// The bots' accounts, comma-separated, the leader first; each needs the game master
        /// rank. A new one is registered.
        #[arg(long, value_delimiter = ',', required = true)]
        accounts: Vec<String>,
        /// The report file (Markdown).
        #[arg(long)]
        report: PathBuf,
        /// Longest time in the world, in minutes.
        #[arg(long, default_value_t = DEFAULT_EXPEDITION_MINUTES)]
        minutes: u64,
        /// Quests the leader plays, comma-separated, once the group is formed (in place of the
        /// walk of the start area): a quest step that needs the expedition enters it with the
        /// group, and the others stay in the group until the leader ends (with `--all-play`
        /// they play the quests too).
        #[arg(long, value_delimiter = ',')]
        quests: Vec<String>,
        /// Quests a game master line starts at the leader's setup, past their requirements.
        #[arg(long, value_delimiter = ',')]
        gm_start: Vec<String>,
        /// Every bot plays the quests and takes their game master starts, not only the leader:
        /// the members accept the invite and then play, so the whole group enters the
        /// expedition and fights its bosses.
        #[arg(long)]
        all_play: bool,
        /// The mutation difficulty of the run (the byte of every bot's 5037): a mutated
        /// expedition of this week's mutation; none for a normal run.
        #[arg(long)]
        mutation: Option<u8>,
        /// Play with game master help after the setup (god mode, heals, teleports, items,
        /// spawned mobs): the old mode. Without it the bots play as players after their setup
        /// (`old_client_bot::gm_help`).
        #[arg(long)]
        game_master: bool,
    },
    /// Bots of game master accounts play PvP through the client's calls (`old_client_bot::arena`):
    /// each queues alone for the 3v3 arena, readies up, fights the other team's bots and leaves
    /// at the match's end (a match takes the world director's `[instances.arena] match_size`
    /// bots: 6 for 3v3, 2 for 1v1); with `--duel` two bots duel in the open world. A new
    /// account is registered; each needs the game master rank and takes the first account's
    /// password.
    Arena {
        /// The bots' accounts, comma-separated: an even number, at least two (two for a duel).
        #[arg(long, value_delimiter = ',', required = true)]
        accounts: Vec<String>,
        /// The report file (Markdown).
        #[arg(long)]
        report: PathBuf,
        /// Longest time in the world, in minutes.
        #[arg(long, default_value_t = DEFAULT_ARENA_MINUTES)]
        minutes: u64,
        /// The first bot invites the second to a duel and both fight it, in place of the arena.
        #[arg(long)]
        duel: bool,
        /// Play with game master help after the setup (god mode, heals, teleports, items,
        /// spawned mobs): the old mode. Without it the bots play as players after their setup
        /// (`old_client_bot::gm_help`).
        #[arg(long)]
        game_master: bool,
    },
    /// Game master bots check one of the server's systems through the client's calls
    /// (`old_client_bot::systems`): saves, the economy, the trading post, social, character
    /// progress, the Group Finder, the random expedition queue, the mobs with a stand-in
    /// behaviour tree, the free-for-all zone and the influence towers. A new account is
    /// registered; each needs the game master rank.
    Systems {
        /// The check.
        #[arg(long, value_enum)]
        check: SystemsCheck,
        /// The bots' accounts, comma-separated, as many as the check takes; the first leads.
        #[arg(long, value_delimiter = ',', required = true)]
        accounts: Vec<String>,
        /// The record file of the save checks: written by `save-record`, read by `save-check`.
        #[arg(long)]
        record: Option<PathBuf>,
        /// The archetype pick of a new character (`Archetype_Soldier`): it wears that starter
        /// kit and has a bag.
        #[arg(long)]
        backstory: Option<String>,
        /// The report file (Markdown).
        #[arg(long)]
        report: PathBuf,
        /// Longest time in the world, in minutes.
        #[arg(long, default_value_t = DEFAULT_PLAY_MINUTES)]
        minutes: u64,
    },
}

fn main() -> ExitCode {
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => finish(runtime, run(Cli::parse())),
        Err(error) => {
            eprintln!("error: runtime failed: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Runs `future` to its end on `runtime`, then drops the runtime without waiting for its
/// blocking tasks: the read of standard input of an until-stopped run ends only with the input,
/// and the program must end after its report.
fn finish<F: Future>(runtime: tokio::runtime::Runtime, future: F) -> F::Output {
    let output = runtime.block_on(future);
    runtime.shutdown_background();
    output
}

async fn run(cli: Cli) -> ExitCode {
    match steps(cli).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn steps(cli: Cli) -> Result<bool, Box<dyn std::error::Error>> {
    let config = load_bot_config(&cli.config)?;
    nw_common::tls::install_crypto_provider();
    let http = config
        .host_overrides()?
        .into_iter()
        .fold(reqwest::Client::builder(), |builder, (host, address)| {
            builder.resolve(&host, address)
        })
        .build()?;
    let trusted = DtlsClientConfig::new(&std::fs::read(&config.certificate_file)?)?;
    let ledger = Arc::new(LedgerSlot::new(match &cli.ledger {
        Some(path) => Some(nw_capture::LedgerWriter::new(
            Box::new(std::io::BufWriter::new(std::fs::File::create(path)?))
                as Box<dyn std::io::Write + Send>,
        )),
        None => None,
    }));
    match cli.command.unwrap_or(Command::Registration) {
        Command::Registration => {
            registration(&config, &http, &trusted, &own(&config)?, &ledger).await
        }
        Command::Pair { input } => {
            pair(&config, &http, &trusted, own(&config)?, &ledger, input).await
        }
        Command::Swarm { bots } => {
            let mut config = config;
            if let Some(bots) = bots {
                config.swarm.bots = bots;
            }
            swarm(&config, &http, trusted, ledger).await
        }
        Command::Hunt { bots } => {
            let mut config = config;
            if let Some(bots) = bots {
                config.hunt.bots = bots;
            }
            hunt(&config, &http, trusted, ledger).await
        }
        Command::Gather { bots } => {
            let mut config = config;
            if let Some(bots) = bots {
                config.gather.bots = bots;
            }
            gather(&config, &http, trusted, ledger).await
        }
        Command::Voice => voice(&config, &http, &trusted, own(&config)?, &ledger).await,
        Command::Chat { line } => {
            chat(&config, &http, &trusted, own(&config)?, line, &ledger).await
        }
        Command::Play {
            quests,
            activities,
            report,
            minutes,
            account,
            backstory,
            character,
            gm_start,
            pvp_foe,
            game_master,
        } => {
            let mut bot = own(&config)?;
            if let Some(account) = account {
                bot.character_name = format!("{}{PLAY_CHARACTER_MARK}", account);
                bot.account = account;
            }
            if let Some(character) = character {
                bot.character_name = character;
            }
            if let Some(backstory) = backstory {
                bot.creation_params = nw_rep_client::creation::bot_creation_params(&backstory)
                    .ok_or("the creation settings of the backstory do not write")?;
            }
            let settings = PlaySettings {
                account: bot,
                quests: listed(quests),
                gm_start,
                pvp_foe,
                hold: Duration::from_secs(minutes * SECONDS_PER_MINUTE),
                registration_timeout: Duration::from_secs(config.registration_timeout_seconds),
                mutation: None,
                game_master,
            };
            play(
                &config,
                &http,
                &trusted,
                &settings,
                &activities,
                &report,
                &ledger,
            )
            .await
        }
        Command::Expedition {
            game_mode,
            accounts,
            report,
            minutes,
            quests,
            gm_start,
            all_play,
            mutation,
            game_master,
        } => {
            let first = own(&config)?;
            let bots = accounts
                .iter()
                .enumerate()
                .map(|(seat, account)| PlaySettings {
                    account: WalkSettings {
                        account: account.clone(),
                        character_name: format!("{account}{PLAY_CHARACTER_MARK}"),
                        ..first.clone()
                    },
                    quests: if seat == LEADER || all_play {
                        listed(quests.clone())
                    } else {
                        Vec::new()
                    },
                    gm_start: if seat == LEADER || all_play {
                        gm_start.clone()
                    } else {
                        Vec::new()
                    },
                    pvp_foe: None,
                    hold: Duration::from_secs(minutes * SECONDS_PER_MINUTE),
                    registration_timeout: Duration::from_secs(config.registration_timeout_seconds),
                    mutation,
                    game_master,
                })
                .collect::<Vec<_>>();
            expedition(
                &config, &http, &trusted, &game_mode, &bots, &report, &ledger,
            )
            .await
        }
        Command::Arena {
            accounts,
            report,
            minutes,
            duel,
            game_master,
        } => {
            let first = own(&config)?;
            let bots = accounts
                .iter()
                .map(|account| PlaySettings {
                    account: WalkSettings {
                        account: account.clone(),
                        character_name: format!("{account}{PLAY_CHARACTER_MARK}"),
                        ..first.clone()
                    },
                    quests: Vec::new(),
                    gm_start: Vec::new(),
                    pvp_foe: None,
                    hold: Duration::from_secs(minutes * SECONDS_PER_MINUTE),
                    registration_timeout: Duration::from_secs(config.registration_timeout_seconds),
                    mutation: None,
                    game_master,
                })
                .collect::<Vec<_>>();
            arena(&config, &http, &trusted, &bots, duel, &report, &ledger).await
        }
        Command::Systems {
            check,
            accounts,
            record,
            backstory,
            report,
            minutes,
        } => {
            let mut first = own(&config)?;
            if let Some(backstory) = backstory {
                first.creation_params = nw_rep_client::creation::bot_creation_params(&backstory)
                    .ok_or("the creation settings of the backstory do not write")?;
            }
            let bots = accounts
                .iter()
                .map(|account| PlaySettings {
                    account: WalkSettings {
                        account: account.clone(),
                        character_name: format!("{account}{PLAY_CHARACTER_MARK}"),
                        ..first.clone()
                    },
                    quests: Vec::new(),
                    gm_start: Vec::new(),
                    pvp_foe: None,
                    hold: Duration::from_secs(minutes * SECONDS_PER_MINUTE),
                    registration_timeout: Duration::from_secs(config.registration_timeout_seconds),
                    mutation: None,
                    game_master: true,
                })
                .collect::<Vec<_>>();
            systems(
                &config, &http, &trusted, check, &bots, record, &report, &ledger,
            )
            .await
        }
    }
}

/// The test account of `registration` and `pair`.
fn own(config: &BotConfig) -> Result<WalkSettings, String> {
    let password = secret(PASSWORD_ENV)?;
    Ok(walk_settings(
        config,
        &config.account,
        &config.character_name,
        password,
    ))
}

async fn swarm(
    config: &BotConfig,
    http: &reqwest::Client,
    trusted: DtlsClientConfig,
    ledger: Arc<LedgerSlot>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let settings = Arc::new(config.swarm_settings(secret(SWARM_PASSWORD_ENV)?)?);
    let (_, ground, new_client) = fleet_parts(config, trusted, ledger)?;
    let errors_before = receive_errors();
    let stop = stop_signal(settings.fleet.duration.is_none());
    let report = run_swarm(
        http,
        Arc::clone(&settings),
        ground,
        new_client,
        stop,
        |line| {
            println!("{line}");
        },
    )
    .await;
    println!("{}", report.summary());
    Ok(print_end(
        report.error_kinds(),
        errors_before,
        &report.checks(&settings),
    ))
}

async fn hunt(
    config: &BotConfig,
    http: &reqwest::Client,
    trusted: DtlsClientConfig,
    ledger: Arc<LedgerSlot>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let mut settings = config.hunt_settings(secret(SWARM_PASSWORD_ENV)?)?;
    settings.arms = starter_arms(config)?;
    println!(
        "starter arms of {}: {} (item index, paperdoll slot) {:?}",
        config.hunt.backstory,
        settings.arms.len(),
        settings
            .arms
            .iter()
            .map(|arm| (arm.item_index, arm.slot))
            .collect::<Vec<_>>()
    );
    let settings = Arc::new(settings);
    let (_, ground, new_client) = fleet_parts(config, trusted, ledger)?;
    let errors_before = receive_errors();
    let stop = stop_signal(settings.fleet.duration.is_none());
    let report = run_hunt(
        http,
        Arc::clone(&settings),
        ground,
        new_client,
        stop,
        |line| {
            println!("{line}");
        },
    )
    .await;
    println!("{}", report.summary());
    Ok(print_end(
        report.error_kinds(),
        errors_before,
        &report.checks(&settings),
    ))
}

/// The weapons of the beach bag of the hunt backstory (`[hunt] backstory`): the first main-hand
/// item and the first off-hand item, in kit order, main hand first. A new character gets them in
/// its bag; the hunt bots equip them (`HuntSettings::arms`).
fn starter_arms(config: &BotConfig) -> Result<Vec<StarterArm>, Box<dyn std::error::Error>> {
    let tables = ContentBundle::load(&level_layout(config)?)?.tables;
    let kits = StarterKits::from_tables(&tables);
    let first = |wanted: EquipSlot, slot: u32| {
        kits.bag(&config.hunt.backstory)
            .iter()
            .find(|item| item.slot == Some(wanted))
            .map(|item| StarterArm {
                item_index: item.item_index,
                slot,
            })
    };
    Ok(
        first(EquipSlot::MainHand, paperdoll_slot::MAIN_HAND_OPTION_1)
            .into_iter()
            .chain(first(EquipSlot::OffHand, paperdoll_slot::OFF_HAND_OPTION_1))
            .collect(),
    )
}

async fn gather(
    config: &BotConfig,
    http: &reqwest::Client,
    trusted: DtlsClientConfig,
    ledger: Arc<LedgerSlot>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let (world, ground, new_client) = fleet_parts(config, trusted, ledger)?;
    let (nodes, gatherables) = gather_nodes(config, &world)?;
    println!("gather nodes in the level: {}", nodes.len());
    let mut by_tradeskill = std::collections::BTreeMap::new();
    for node in nodes.iter() {
        let tradeskill = gatherables
            .get(node.gatherable)
            .and_then(|row| row.tradeskill.clone())
            .unwrap_or_default();
        *by_tradeskill.entry(tradeskill).or_insert(0_usize) += 1;
    }
    println!("gather nodes by tradeskill: {by_tradeskill:?}");
    let settings = Arc::new(config.gather_settings(secret(SWARM_PASSWORD_ENV)?, nodes)?);
    let errors_before = receive_errors();
    let stop = stop_signal(settings.fleet.duration.is_none());
    let report = run_gather(
        http,
        Arc::clone(&settings),
        ground,
        new_client,
        stop,
        |line| {
            println!("{line}");
        },
    )
    .await;
    println!("{}", report.summary());
    let name = |gatherable: u32| {
        gatherables.get(gatherable).map_or(("unknown", "?"), |row| {
            (row.id.as_str(), row.tradeskill.as_deref().unwrap_or("none"))
        })
    };
    for (gatherable, count) in report.kinds() {
        let (id, tradeskill) = name(gatherable);
        println!("gathered {count} x {id} ({tradeskill})");
    }
    for (gatherable, count) in report.refused_kinds() {
        let (id, tradeskill) = name(gatherable);
        println!("refused {count} x {id} ({tradeskill})");
    }
    Ok(print_end(
        report.error_kinds(),
        errors_before,
        &report.checks(&settings),
    ))
}

/// The gather nodes of a level and the gatherables that name their kinds.
type LevelNodes = (Arc<[GatherNode]>, Gatherables);

/// The gather nodes of the `[swarm]` level that a new character with the tools of the
/// `[gather] tradeskills` may gather: the gatherables of the content bundle of one of those
/// tradeskills that are no loot container and ask for no tradeskill rank or item (the level's
/// other gatherables are corpses, doors and quest objects); with the gatherables, which name
/// each node's kind in the report.
fn gather_nodes(
    config: &BotConfig,
    level: &WorldFile,
) -> Result<LevelNodes, Box<dyn std::error::Error>> {
    let tables = ContentBundle::load(&level_layout(config)?)?.tables;
    let gatherables = Gatherables::from_tables(&tables);
    let rules = GatherRules::from_tables(&tables);
    let tradeskills = &config.gather.tradeskills;
    let workable = |crc: u32| {
        let Some(gatherable) = gatherables.get(crc) else {
            return false;
        };
        let rule = rules.of(crc);
        let tool = gatherable.tradeskill.as_ref().is_some_and(|tradeskill| {
            tradeskills
                .iter()
                .any(|own| own.eq_ignore_ascii_case(tradeskill))
        });
        !gatherable.loot_container
            && rule.required_rank == 0
            && rule.required_item.is_none()
            && tool
    };
    let nodes = level
        .gatherables
        .iter()
        .filter(|point| workable(point.gatherable_id))
        .map(|point| GatherNode {
            gatherable: point.gatherable_id,
            at: point.position,
        })
        .collect();
    Ok((nodes, gatherables))
}

/// The stop of a run without a duration: it turns `true` on Ctrl-C or when standard input
/// reaches its end (the admin panel closes it to stop a batch). A timed run never stops early.
fn stop_signal(until_stopped: bool) -> watch::Receiver<bool> {
    let (stop, stopped) = watch::channel(false);
    if until_stopped {
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                () = input_end() => {}
            }
            println!("stopping: every bot closes");
            // The receivers live as long as the run.
            let _ = stop.send(true);
        });
    }
    stopped
}

/// Waits until standard input reaches its end or fails.
async fn input_end() {
    let mut input = tokio::io::stdin();
    let mut buffer = [0_u8; INPUT_BUFFER_BYTES];
    while matches!(input.read(&mut buffer).await, Ok(read) if read > 0) {}
}

/// The content of the `[swarm]` level's client build.
fn level_layout(config: &BotConfig) -> Result<ContentLayout, Box<dyn std::error::Error>> {
    let build = load_client_build(&config.swarm.client_build_config)?;
    Ok(ContentLayout::open(content_dir(), &build)?)
}

/// The ground of the `[swarm]` level and the maker of bot clients.
fn fleet_parts(
    config: &BotConfig,
    trusted: DtlsClientConfig,
    ledger: Arc<LedgerSlot>,
) -> Result<(Arc<WorldFile>, WalkGround, NewClient), Box<dyn std::error::Error>> {
    let layout = level_layout(config)?;
    let world = Arc::new(WorldFile::load(&layout, &config.swarm.level)?);
    let (ground, sea_level_m) = nw_sim_core::player_level_ground(&layout, &config.swarm.level)?;
    let ground: Arc<dyn nw_sim_core::Ground + Send + Sync> = Arc::new(ground);
    let mtu = config.mtu;
    let trusted = Arc::new(trusted);
    let new_client: NewClient = Arc::new(move |token| {
        RepClient::new(&trusted, mtu, token, 0).map(|client| ledger.give(client))
    });
    Ok((world, (ground, sea_level_m), new_client))
}

/// Prints the bot errors, the PC's UDP drops since `errors_before` and the checks; returns
/// whether every check passed.
fn print_end(
    error_kinds: std::collections::BTreeMap<&str, usize>,
    errors_before: Option<u64>,
    checks: &[Check],
) -> bool {
    for (error, bots) in error_kinds {
        println!("{bots} bots failed to start: {error}");
    }
    match (errors_before, receive_errors()) {
        (Some(before), Some(after)) => println!(
            "UDP receive buffer errors of the PC during the step: {}",
            after.saturating_sub(before)
        ),
        _ => println!("UDP receive buffer errors of the PC: Unknown"),
    }
    print_checks(checks)
}

/// Prints each check; returns whether every check passed.
fn print_checks(checks: &[Check]) -> bool {
    for check in checks {
        let result = if check.passed { "pass" } else { "FAIL" };
        println!("{}: {result}", check.name);
    }
    checks.iter().all(|check| check.passed)
}

/// The PC's count of UDP datagrams dropped for a full receive buffer (Linux).
fn receive_errors() -> Option<u64> {
    let snmp = std::fs::read_to_string(SNMP_PATH).ok()?;
    udp_receive_errors(&snmp)
}

fn secret(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("{name} is not set"))
}

fn walk_settings(
    config: &BotConfig,
    account: &str,
    character_name: &str,
    password: String,
) -> WalkSettings {
    WalkSettings {
        login_url: config.login_url.clone(),
        game_url: config.game_url.clone(),
        account: account.to_owned(),
        password,
        character_name: character_name.to_owned(),
        creation_params: CHARACTER_CREATION_PARAMS.to_owned(),
    }
}

async fn pair(
    config: &BotConfig,
    http: &reqwest::Client,
    trusted: &DtlsClientConfig,
    first: WalkSettings,
    ledger: &LedgerSlot,
    device: InputDevice,
) -> Result<bool, Box<dyn std::error::Error>> {
    let records = RecordWalk { device };
    let second = walk_settings(
        config,
        &config.second_account,
        &config.second_character_name,
        secret(SECOND_PASSWORD_ENV)?,
    );
    let settings = PairSettings {
        first,
        second,
        route: config.route()?,
        jump_m: config.jump_m,
        hold: Duration::from_secs(config.hold_seconds),
        registration_timeout: Duration::from_secs(config.registration_timeout_seconds),
    };
    let report = run_pair(
        http,
        &settings,
        &records,
        |token| RepClient::new(trusted, config.mtu, token, 0).map(|client| ledger.give(client)),
        |line| println!("{line}"),
    )
    .await?;
    print_walk_states(&report);
    print_saved_position(&report);
    let tolerances = (config.path_tolerance_m, config.position_tolerance_m);
    Ok(print_checks(&report.checks(tolerances.0, tolerances.1)))
}

/// Prints where the first session of the first client ended (as it saw itself and as the second
/// client saw it) and where its next login started.
fn print_saved_position(report: &PairReport) {
    let place = |position: Option<WorldPosition>| {
        position.map_or_else(
            || "none".to_owned(),
            |at| format!("{:.2} {:.2} {:.2}", at.x, at.y, at.z()),
        )
    };
    let seen = report
        .first
        .view
        .own_number()
        .and_then(|number| report.second.view.position(number));
    println!(
        "first session ended at: {} (seen by the second client at: {}); next login at: {}",
        place(report.first.view.own_position()),
        place(seen),
        place(report.again.view.own_position()),
    );
}

/// Prints how often the second client got the first one's state during the walk.
fn print_walk_states(report: &PairReport) {
    let gaps = report.walk_state_gaps();
    let Some(largest) = gaps.iter().max() else {
        println!("walker states seen during the walk: fewer than two");
        return;
    };
    let total: Duration = gaps.iter().sum();
    let late = gaps.iter().filter(|gap| **gap > LATE_STATE_GAP).count();
    let count = u32::try_from(gaps.len()).unwrap_or(u32::MAX);
    println!(
        "walker states seen during the walk: {}, mean gap {} ms, largest gap {} ms, gaps over {} ms: {late}",
        gaps.len() + 1,
        (total / count).as_millis(),
        largest.as_millis(),
        LATE_STATE_GAP.as_millis(),
    );
}

async fn chat(
    config: &BotConfig,
    http: &reqwest::Client,
    trusted: &DtlsClientConfig,
    account: WalkSettings,
    line: String,
    ledger: &LedgerSlot,
) -> Result<bool, Box<dyn std::error::Error>> {
    let settings = ChatSettings {
        account,
        line,
        hold: Duration::from_secs(config.hold_seconds),
        registration_timeout: Duration::from_secs(config.registration_timeout_seconds),
    };
    let report = run_chat(
        http,
        &settings,
        |token| RepClient::new(trusted, config.mtu, token, 0).map(|client| ledger.give(client)),
        |line| println!("{line}"),
    )
    .await?;
    for answer in &report.answers {
        println!("answer: {answer}");
    }
    if report.echoed {
        println!("the line came back as area chat");
    }
    Ok(print_checks(&report.checks()))
}

async fn voice(
    config: &BotConfig,
    http: &reqwest::Client,
    trusted: &DtlsClientConfig,
    account: WalkSettings,
    ledger: &LedgerSlot,
) -> Result<bool, Box<dyn std::error::Error>> {
    let settings = VoiceSettings {
        account,
        hold: Duration::from_secs(config.hold_seconds),
        registration_timeout: Duration::from_secs(config.registration_timeout_seconds),
    };
    let report = run_voice(
        http,
        &settings,
        |token| RepClient::new(trusted, config.mtu, token, 0).map(|client| ledger.give(client)),
        |line| println!("{line}"),
    )
    .await?;
    if let Some(service) = &report.service {
        println!("voice service: {service}");
    }
    for (name, uri) in &report.channels {
        println!("channel {name}: {uri}");
    }
    Ok(print_checks(&report.checks()))
}

async fn play(
    config: &BotConfig,
    http: &reqwest::Client,
    trusted: &DtlsClientConfig,
    settings: &PlaySettings,
    kinds: &[ActivityKind],
    report_path: &std::path::Path,
    ledger: &LedgerSlot,
) -> Result<bool, Box<dyn std::error::Error>> {
    let content = PlayContent::load(config)?;
    let data = ActivityData {
        world: &content.world,
        tables: &content.tables,
        town_stations: &content.town_stations,
        war_forts: &content.war_forts,
        door_frames: &content.door_frames,
    };
    let activities: Vec<Activity> = kinds
        .iter()
        .map(|kind| Activity::of(*kind, &data))
        .collect();
    let played_activities = activities.len();
    let data = content.play_data(activities, None);
    let report = run_play(
        http,
        settings,
        data,
        |token| RepClient::new(trusted, config.mtu, token, 0).map(|client| ledger.give(client)),
        |line| println!("{line}"),
    )
    .await?;
    std::fs::write(report_path, report.markdown())?;
    for play in report.quests.iter().chain(&report.activities) {
        println!("{}: {:?}", play.quest, play.verdict);
    }
    println!("report in {}", report_path.display());
    Ok(
        report.quests.len() == settings.quests.len()
            && report.activities.len() == played_activities,
    )
}

/// The ids of a comma-separated option without the blank ones: `--quests ''` names no quest.
fn listed(ids: Vec<String>) -> Vec<String> {
    ids.into_iter().filter(|id| !id.trim().is_empty()).collect()
}

/// The sim's own gather nodes of a level's gather `points`, in its order (with the cyclic
/// stones' points).
fn gather_nodes_of(points: &[nw_world::records::GatherablePoint]) -> Arc<[GatherNode]> {
    points
        .iter()
        .map(|point| GatherNode {
            gatherable: point.gatherable_id,
            at: point.position,
        })
        .collect()
}

/// The gather nodes of each instance game mode of `tables` whose map is a level other than
/// `open_level`, by the lowercase game mode id: a trial's quest objects stand on its own level
/// (`99E_Motherwell_MSQ_PlaceStaff` in `nw_ori_eg_questmotherwell`). A level with no world file
/// (the generated catacombs) has no nodes.
fn trial_nodes(
    layout: &ContentLayout,
    tables: &nw_content::Tables,
    open_level: &str,
) -> HashMap<String, Arc<[GatherNode]>> {
    let cyclic = nw_content::gathering::CyclicGatherables::from_tables(tables);
    let mut by_level: HashMap<String, Option<Arc<[GatherNode]>>> = HashMap::new();
    InstanceCatalog::from_tables(tables)
        .modes()
        .filter(|mode| mode.map.folder != open_level)
        .filter_map(|mode| {
            let nodes = by_level
                .entry(mode.map.folder.clone())
                .or_insert_with(|| {
                    WorldFile::load(layout, &mode.map.folder).ok().map(|world| {
                        gather_nodes_of(&nw_world::gather_points::level_gather_points(
                            &world, &cyclic,
                        ))
                    })
                })
                .clone()?;
            Some((mode.id.to_lowercase(), nodes))
        })
        .collect()
}

/// A game mode (lowercase id) of each instance level of `tables` other than `open_level`, by the
/// level's folder; a level of several modes keeps the first in the catalog's order.
fn trial_levels(tables: &nw_content::Tables, open_level: &str) -> HashMap<String, String> {
    let mut levels = HashMap::new();
    for mode in InstanceCatalog::from_tables(tables).modes() {
        if mode.map.folder != open_level {
            levels
                .entry(mode.map.folder.clone())
                .or_insert_with(|| mode.id.to_lowercase());
        }
    }
    levels
}

/// What a play bot reads of the content: the `[swarm]` level's world file, the tables and the
/// settlements' station slots.
struct PlayContent {
    layout: ContentLayout,
    world: WorldFile,
    tables: nw_content::Tables,
    town_stations: TownStations,
    /// The war forts; an empty table when the content has none (the war activities then name
    /// why they cannot be played).
    war_forts: WarForts,
    courses: Arc<CourseRoutes>,
    /// The gather nodes of each instance game mode whose map is another level than the
    /// `[swarm]` level, by the lowercase game mode id.
    trial_nodes: Arc<HashMap<String, Arc<[GatherNode]>>>,
    /// A game mode of each instance level, by the level's folder.
    trial_levels: Arc<HashMap<String, String>>,
    /// The grounds the bots' bodies walk on, by level, and the level they log in on.
    grounds: Arc<LevelGrounds>,
    level: String,
    /// The teleport doors of the `[swarm]` level and their frames (none when the level's door
    /// file does not load).
    door_frames: DoorFrames,
    /// Retail's spawn group members of the slices of the retail tables (town props, encounter
    /// roots and objects; a table that does not load adds none).
    retail_cards: Arc<RetailCards>,
}

/// Retail's spawn group members of the slices of the content's retail tables of `layout`.
fn retail_cards(layout: &ContentLayout) -> RetailCards {
    let tables: Vec<TownProps> = [
        nw_content::layout::TOWN_PROPS,
        nw_content::layout::ENCOUNTER_ROOTS,
        nw_content::layout::ENCOUNTER_OBJECTS,
    ]
    .into_iter()
    .filter_map(|file| TownProps::load(layout, file).ok())
    .collect();
    RetailCards::of_rows(
        tables
            .iter()
            .flat_map(TownProps::iter)
            .map(|prop| (&prop.asset, prop.members.as_slice())),
    )
}

impl PlayContent {
    fn load(config: &BotConfig) -> Result<Self, Box<dyn std::error::Error>> {
        let layout = level_layout(config)?;
        let tables = ContentBundle::load(&layout)?.tables;
        let trial_nodes = Arc::new(trial_nodes(&layout, &tables, &config.swarm.level));
        let trial_levels = Arc::new(trial_levels(&tables, &config.swarm.level));
        let world = WorldFile::load(&layout, &config.swarm.level)?;
        Ok(Self {
            trial_nodes,
            trial_levels,
            courses: Arc::new(CourseRoutes {
                rules: QuickCourseRules::from_tables(&tables),
                paths: QuickCoursePaths::load(&layout)?,
            }),
            tables,
            town_stations: TownStations::load(&layout)?,
            war_forts: WarForts::load(&layout).unwrap_or_default(),
            grounds: Arc::new(LevelGrounds::new(layout.clone())),
            level: config.swarm.level.clone(),
            door_frames: DoorFrames::of_level(
                &LevelDoors::load(&layout, &config.swarm.level).unwrap_or_default(),
                &world.capitals,
            ),
            retail_cards: Arc::new(retail_cards(&layout)),
            layout,
            world,
        })
    }

    /// The play data of a bot that plays `activities`, in the seat `group` of a group of bots.
    fn play_data(&self, activities: Vec<Activity>, group: Option<GroupSeat>) -> PlayData {
        let points = nw_world::gather_points::level_gather_points(
            &self.world,
            &nw_content::gathering::CyclicGatherables::from_tables(&self.tables),
        );
        let nodes = gather_nodes_of(&points);
        let gatherables = Gatherables::from_tables(&self.tables);
        let containers = points
            .iter()
            .map(|point| point.gatherable_id)
            .filter(|crc| {
                gatherables
                    .get(*crc)
                    .is_some_and(|kind| kind.loot_container)
            })
            .collect();
        PlayData {
            activities,
            activities_first: false,
            game_master_setup: true,
            nodes,
            trial_nodes: Arc::clone(&self.trial_nodes),
            trial_levels: Arc::clone(&self.trial_levels),
            containers,
            poi_tags: PoiTags::from_tables(&self.tables),
            group,
            courses: Arc::clone(&self.courses),
            mount_reward_box: mount_reward_box(&self.tables),
            achievements: Arc::new(old_client_bot::achievements::AchievementBook::from_tables(
                &self.tables,
            )),
            arena: None,
            attribute_plan: old_client_bot::play::attribute_plan(
                &nw_content::character_points::CharacterPoints::of_tables(&self.tables),
            ),
            walking: Walking {
                device: InputDevice::Keys,
                grounds: Arc::clone(&self.grounds),
                level: self.level.clone(),
            },
            retail_cards: Arc::clone(&self.retail_cards),
        }
    }
}

/// Runs `futures` at the same time; their outputs in order.
async fn all<F: Future>(futures: Vec<F>) -> Vec<F::Output> {
    let mut running: Vec<Pin<Box<F>>> = futures.into_iter().map(Box::pin).collect();
    let mut outputs: Vec<Option<F::Output>> = running.iter().map(|_| None).collect();
    std::future::poll_fn(|context| {
        let mut pending = false;
        for (future, output) in running.iter_mut().zip(outputs.iter_mut()) {
            if output.is_none() {
                match future.as_mut().poll(context) {
                    Poll::Ready(done) => *output = Some(done),
                    Poll::Pending => pending = true,
                }
            }
        }
        if pending {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
    outputs.into_iter().flatten().collect()
}

/// The `expedition` run: the bots of `bots` (the leader first) form a group, enter the
/// expedition of `game_mode` and walk its start area; the report goes to `report_path`.
async fn expedition(
    config: &BotConfig,
    http: &reqwest::Client,
    trusted: &DtlsClientConfig,
    game_mode: &str,
    bots: &[PlaySettings],
    report_path: &std::path::Path,
    ledger: &LedgerSlot,
) -> Result<bool, Box<dyn std::error::Error>> {
    let content = PlayContent::load(config)?;
    let catalog = InstanceCatalog::from_tables(&content.tables);
    let mode = catalog
        .by_id(game_mode)
        .ok_or_else(|| format!("no game mode {game_mode}"))?;
    let fewest = usize::try_from(mode.min_group.max(1))?;
    let most = usize::try_from(mode.capacity)?;
    if !(fewest..=most).contains(&bots.len()) {
        return Err(format!(
            "{game_mode} takes a group of {fewest} to {most} players; {} accounts given",
            bots.len()
        )
        .into());
    }
    let level = &mode.map.folder;
    let ground = CollisionIndex::new(LevelCollision::load(&content.layout, level)?);
    let seats = GroupBoard::seats(bots.len());
    // With quests, the leader plays them once the group is formed; else every bot walks.
    let questing = bots.first().is_some_and(|leader| !leader.quests.is_empty());
    let runs = bots.iter().zip(&seats).map(|(settings, seat)| {
        let steps = if questing {
            quest_group_steps(seat, settings.hold, !settings.quests.is_empty())
        } else {
            expedition_steps(seat, &mode.id, mode.crc, settings.mutation)
        };
        let activity = Activity {
            kind: ActivityKind::Group,
            steps: Ok(steps),
        };
        let mut data = content.play_data(vec![activity], Some(seat.clone()));
        data.walking.device = seat_device(seat);
        data.activities_first = questing;
        let bot = seat.number();
        let seat = seat.clone();
        async move {
            let report = run_play(
                http,
                settings,
                data,
                |token| {
                    RepClient::new(trusted, config.mtu, token, 0).map(|client| ledger.give(client))
                },
                move |line| println!("bot {bot}: {line}"),
            )
            .await;
            if seat.leads() {
                seat.set_leader_done();
            }
            report
        }
    });
    let reports = all(runs.collect()).await;
    let mut markdown = format!(
        "# Expedition run: {game_mode} ({level}), {} bots\n",
        bots.len()
    );
    let mut passed = true;
    for ((settings, seat), report) in bots.iter().zip(&seats).zip(reports) {
        let role = if seat.leads() { "leader" } else { "member" };
        let _ = write!(
            markdown,
            "\n## Bot {} ({role}, account {}, {:?})\n\n",
            seat.number(),
            settings.account.account,
            seat_device(seat)
        );
        passed &= expedition_section(&mut markdown, report, seat, &ground, questing);
    }
    std::fs::write(report_path, &markdown)?;
    println!("{markdown}");
    println!("report in {}", report_path.display());
    Ok(passed)
}

/// The `arena` run: the bots of `bots` queue for the arena and play its match, or (`duel`) the
/// two bots duel; the report goes to `report_path`.
async fn arena(
    config: &BotConfig,
    http: &reqwest::Client,
    trusted: &DtlsClientConfig,
    bots: &[PlaySettings],
    duel: bool,
    report_path: &std::path::Path,
    ledger: &LedgerSlot,
) -> Result<bool, Box<dyn std::error::Error>> {
    let content = PlayContent::load(config)?;
    let activity_data = ActivityData {
        world: &content.world,
        tables: &content.tables,
        town_stations: &content.town_stations,
        war_forts: &content.war_forts,
        door_frames: &content.door_frames,
    };
    let (mode, title) = if duel {
        if bots.len() != DUELISTS {
            return Err(format!("a duel takes {DUELISTS} accounts; {} given", bots.len()).into());
        }
        (duel_mode(), format!("Duel run: {DUELISTS} bots"))
    } else {
        if bots.len() < FEWEST_ARENA_BOTS || !bots.len().is_multiple_of(ARENA_TEAMS) {
            return Err(format!(
                "an arena match takes an even number of at least {FEWEST_ARENA_BOTS} accounts; {} given",
                bots.len()
            )
            .into());
        }
        let per_team = bots.len() / ARENA_TEAMS;
        let catalog = InstanceCatalog::from_tables(&content.tables);
        let arena = catalog
            .modes()
            .find(|mode| mode.kind == nw_content::instances::InstanceKind::Arena)
            .ok_or("no arena game mode in the content")?;
        (
            arena.crc,
            format!(
                "Arena run: {} ({per_team}v{per_team}), {} bots",
                arena.id,
                bots.len()
            ),
        )
    };
    let seats = ArenaBoard::seats(bots.len(), mode);
    let runs = bots.iter().zip(&seats).map(|(settings, seat)| {
        let activity = if duel {
            Activity {
                kind: ActivityKind::Duel,
                steps: Ok(duel_steps(seat)),
            }
        } else {
            Activity::of(ActivityKind::Arena, &activity_data)
        };
        let mut data = content.play_data(vec![activity], None);
        data.activities_first = true;
        data.arena = Some(seat.clone());
        let bot = seat.number();
        async move {
            run_play(
                http,
                settings,
                data,
                |token| {
                    RepClient::new(trusted, config.mtu, token, 0).map(|client| ledger.give(client))
                },
                move |line| println!("bot {bot}: {line}"),
            )
            .await
        }
    });
    let reports = all(runs.collect()).await;
    let runs: Vec<BotRun> = bots
        .iter()
        .zip(&seats)
        .zip(reports)
        .map(
            |((settings, seat), report): ((&PlaySettings, &ArenaSeat), _)| BotRun {
                account: settings.account.account.clone(),
                facts: seat.facts(),
                play: report.map_err(|error| error.to_string()),
            },
        )
        .collect();
    let (markdown, passed) = run_markdown(&title, &runs, duel);
    std::fs::write(report_path, &markdown)?;
    println!("{markdown}");
    println!("report in {}", report_path.display());
    Ok(passed)
}

/// The `systems` run of `check` by the bots of `bots` (the first leads), with the save checks'
/// `record` file; the report goes to `report_path`.
#[expect(
    clippy::too_many_arguments,
    reason = "the run's connection, its bots and its files, as `expedition` takes them"
)]
async fn systems(
    config: &BotConfig,
    http: &reqwest::Client,
    trusted: &DtlsClientConfig,
    check: SystemsCheck,
    bots: &[PlaySettings],
    record: Option<PathBuf>,
    report_path: &std::path::Path,
    ledger: &LedgerSlot,
) -> Result<bool, Box<dyn std::error::Error>> {
    if !check.bots().contains(&bots.len()) {
        return Err(format!(
            "the check {check:?} takes {:?} accounts; {} given",
            check.bots(),
            bots.len()
        )
        .into());
    }
    let content = PlayContent::load(config)?;
    let wave_vitals = InvasionForts::load(&content.layout)?
        .fort(INVASION_FIGHT_TERRITORY)
        .map(|fort| {
            let mut vitals: Vec<u32> = fort
                .waves
                .iter()
                .flat_map(|wave| &wave.spawns)
                .map(|spawn| spawn.vitals)
                .collect();
            vitals.sort_unstable();
            vitals.dedup();
            vitals
        })
        .unwrap_or_default();
    let activity = ActivityData {
        world: &content.world,
        tables: &content.tables,
        town_stations: &content.town_stations,
        war_forts: &content.war_forts,
        door_frames: &content.door_frames,
    };
    let data = SystemsData {
        activity: &activity,
        record,
        board: Arc::new(SystemsBoard::default()),
        first_account: bots
            .first()
            .map(|bot| bot.account.account.clone())
            .unwrap_or_default(),
        wave_vitals,
    };
    let seats = GroupBoard::seats(bots.len());
    let runs = bots.iter().zip(&seats).map(|(settings, seat)| {
        let activities = seat_activities(check, seat, &data);
        let mut play = content.play_data(activities, Some(seat.clone()));
        play.activities_first = true;
        play.game_master_setup = check.game_master_setup();
        let bot = seat.number();
        async move {
            run_play(
                http,
                settings,
                play,
                |token| {
                    RepClient::new(trusted, config.mtu, token, 0).map(|client| ledger.give(client))
                },
                move |line| println!("bot {bot}: {line}"),
            )
            .await
        }
    });
    let reports = all(runs.collect()).await;
    let mut markdown = format!("# Systems run: {check:?}, {} bots\n", bots.len());
    let mut passed = true;
    for ((settings, seat), report) in bots.iter().zip(&seats).zip(reports) {
        let _ = write!(
            markdown,
            "\n## Bot {} (account {})\n\n",
            seat.number(),
            settings.account.account
        );
        match report {
            Ok(report) => {
                markdown.push_str(&report.markdown());
                passed &= report
                    .activities
                    .iter()
                    .all(|play| play.verdict == Verdict::Completed);
            }
            Err(error) => {
                let _ = writeln!(markdown, "The bot failed: {error}");
                passed = false;
            }
        }
    }
    std::fs::write(report_path, &markdown)?;
    println!("{markdown}");
    println!("report in {}", report_path.display());
    Ok(passed)
}

/// The `--input` name of the keyboard.
const KEYS_INPUT: &str = "keys";
/// The `--input` name of the game pad.
const PAD_INPUT: &str = "pad";

/// The device of the `--input` name `name`.
fn input_device(name: &str) -> Result<InputDevice, String> {
    match name {
        KEYS_INPUT => Ok(InputDevice::Keys),
        PAD_INPUT => Ok(InputDevice::Pad),
        other => Err(format!(
            "no input device {other}: {KEYS_INPUT} or {PAD_INPUT}"
        )),
    }
}

/// The device a group bot walks with: the keyboard on even seats, a game pad on odd ones, so a
/// run walks with both.
const fn seat_device(seat: &GroupSeat) -> InputDevice {
    /// The devices the seats take in turn.
    const DEVICES: usize = 2;
    if seat.number().is_multiple_of(DEVICES) {
        InputDevice::Keys
    } else {
        InputDevice::Pad
    }
}

/// Writes one bot's part of the expedition report into `markdown`: how its steps ended and its
/// server places against the floor of `ground`; whether its steps all passed.
fn expedition_section(
    markdown: &mut String,
    report: Result<PlayReport, old_client_bot::pair::PairError>,
    seat: &GroupSeat,
    ground: &CollisionIndex,
    questing: bool,
) -> bool {
    let report = match report {
        Ok(report) => report,
        Err(error) => {
            let _ = writeln!(markdown, "- the bot did not run: {error}");
            return false;
        }
    };
    let mut passed = !report.activities.is_empty();
    for play in &report.activities {
        let _ = writeln!(markdown, "- verdict: {:?}", play.verdict);
        passed &= play.verdict == Verdict::Completed;
        for action in &play.actions {
            let _ = writeln!(markdown, "  - {action}");
        }
    }
    if questing {
        if seat.leads() {
            passed &= report
                .quests
                .iter()
                .all(|play| play.verdict == Verdict::Completed);
            let _ = writeln!(markdown, "\n{}", report.markdown());
        }
        return passed;
    }
    let _ = writeln!(
        markdown,
        "\nServer places in the instance against the floor:\n"
    );
    for line in floor_lines(&seat.places(), ground) {
        let _ = writeln!(markdown, "{line}");
    }
    let _ = writeln!(
        markdown,
        "\nFindings:\n\n{}\nGame master lines:\n\n{}",
        old_client_bot::findings::findings_table(&report.findings),
        report.gm_lines.table()
    );
    passed
}

async fn registration(
    config: &BotConfig,
    http: &reqwest::Client,
    trusted: &DtlsClientConfig,
    settings: &WalkSettings,
    ledger: &LedgerSlot,
) -> Result<bool, Box<dyn std::error::Error>> {
    let admission = walk(http, settings, |line| println!("{line}")).await?;
    let token = login_token(&admission.token);
    let registration_timeout = Duration::from_secs(config.registration_timeout_seconds);
    let new_client =
        || RepClient::new(trusted, config.mtu, token.clone(), 0).map(|client| ledger.give(client));
    let outcome = run_rep(
        admission.rep_address,
        new_client()?,
        Hold::For(Duration::from_secs(config.hold_seconds)),
        registration_timeout,
    )
    .await?;
    let Some(status) = outcome.status else {
        println!("no registration response");
        return Ok(false);
    };
    println!(
        "registration status {status}, server version {}",
        outcome.server_version.as_deref().unwrap_or_default()
    );
    println!(
        "held {:.1} s: {} pings echoed, closed by server: {}",
        outcome.held.as_secs_f64(),
        outcome.pings,
        outcome.closed_by_server
    );
    // The ticket is single-use: the same token must be refused now.
    let again = run_rep(
        admission.rep_address,
        new_client()?,
        Hold::For(Duration::ZERO),
        registration_timeout,
    )
    .await?;
    let Some(second_status) = again.status else {
        println!("no response to the second registration");
        return Ok(false);
    };
    println!("second registration with the same ticket: status {second_status}");
    Ok(status == REGISTRATION_STATUS_AUTHORIZED
        && outcome.pings_kept_up()
        && !outcome.closed_by_server
        && second_status != REGISTRATION_STATUS_AUTHORIZED)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// Longer than any end of a run may wait.
    const BLOCKED: Duration = Duration::from_secs(10);
    const QUICK: Duration = Duration::from_secs(2);

    #[test]
    fn a_blank_quest_list_names_no_quest() {
        assert!(listed(vec![String::new()]).is_empty());
        assert_eq!(
            listed(vec!["q1".to_owned(), " ".to_owned(), "q2".to_owned()]),
            ["q1", "q2"]
        );
    }

    #[test]
    fn a_waiting_input_read_does_not_hold_the_end() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .build()
            .expect("runtime");
        let started = Instant::now();
        let code = finish(runtime, async {
            // Stands for the read of standard input, which waits until the input ends.
            tokio::task::spawn_blocking(|| std::thread::sleep(BLOCKED));
            ExitCode::SUCCESS
        });
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(started.elapsed() < QUICK, "{:?}", started.elapsed());
    }
}
