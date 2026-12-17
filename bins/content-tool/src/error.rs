// SPDX-License-Identifier: AGPL-3.0-or-later
//! Top-level error of `content-tool`.

use nw_common::config::ConfigError;
use nw_content::ContainerError;
use nw_content::breach_tiers::BreachTiersError;
use nw_content::combat::CombatDataError;
use nw_content::fill::FillError;
use nw_design::DesignRunError;
use nw_protocol::store_api::StoreTableError;

use crate::ai_data::AiDataError;
use crate::ai_trace::AiTraceError;
use crate::catacombs::CatacombCheckError;
use crate::codegen::CodegenError;
use crate::collision::CollisionError;
use crate::combat::NwdbError;
use crate::creature_animations::CreatureAnimationsError;
use crate::dungeon_scripts::DungeonScriptsBuildError;
use crate::effect_areas::EffectAreasBuildError;
use crate::ftue_entities::FtueEntitiesError;
use crate::level_doors::LevelDoorsBuildError;
use crate::map_tiles::MapTilesError;
use crate::mob_prefabs::MobPrefabsError;
use crate::panel_icons::PanelIconsError;
use crate::quest_volumes::QuestVolumesBuildError;
use crate::roads::RoadsError;
use crate::source::SourceError;
use crate::territory_areas::TerritoryAreasBuildError;
use crate::water::WaterError;
use crate::world::WorldBuildError;
use nw_capture::CaptureError;

/// Any error of a `content-tool` command.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// A server panel icon cannot be written.
    #[error(transparent)]
    PanelIcons(#[from] PanelIconsError),
    /// A map tile or an item icon cannot be decoded or written.
    #[error(transparent)]
    MapTiles(#[from] MapTilesError),
    /// The catacomb check cannot run.
    #[error(transparent)]
    Catacombs(#[from] CatacombCheckError),
    /// The catacombs generation rules do not read.
    #[error("catacombs: {0}")]
    CatacombRules(#[from] nw_content::catacombs::CatacombError),
    /// A catacombs tile does not read, or the tile file cannot be written.
    #[error(transparent)]
    CatacombTiles(#[from] nw_world::catacomb_tiles::CatacombTilesError),
    /// Reading the install failed.
    #[error(transparent)]
    Source(#[from] SourceError),
    /// A music chart cannot be read or the chart file written.
    #[error(transparent)]
    MusicCharts(#[from] nw_content::music_charts::MusicChartError),
    /// Code generation failed.
    #[error(transparent)]
    Codegen(#[from] CodegenError),
    /// A datasheet does not fit its generated struct.
    #[error(transparent)]
    Fill(#[from] FillError),
    /// The client build file is missing or invalid.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The bundle cannot be written or read back.
    #[error("content bundle: {0}")]
    Bundle(#[from] ContainerError),
    /// A world file cannot be built, written or read back.
    #[error(transparent)]
    World(#[from] WorldBuildError),
    /// A collision file cannot be built, written or read back.
    #[error(transparent)]
    Collision(#[from] CollisionError),
    /// A road file cannot be built, written or read back.
    #[error(transparent)]
    Roads(#[from] RoadsError),
    /// The store table cannot be written.
    #[error(transparent)]
    StoreTable(#[from] StoreTableError),
    /// A service table (the leaderboard table, the territory names) cannot be written.
    #[error(transparent)]
    ServiceTable(#[from] nw_content::service_table::ServiceTableError),
    /// A water file cannot be built, written or read back.
    #[error(transparent)]
    Water(#[from] WaterError),
    /// The dungeon script file cannot be built.
    #[error(transparent)]
    DungeonScripts(#[from] DungeonScriptsBuildError),
    /// The effect areas file cannot be built.
    #[error(transparent)]
    EffectAreas(#[from] EffectAreasBuildError),
    /// The level doors file cannot be built.
    #[error(transparent)]
    LevelDoors(#[from] LevelDoorsBuildError),
    /// The quest volume file cannot be built.
    #[error(transparent)]
    QuestVolumes(#[from] QuestVolumesBuildError),
    /// The territory area file cannot be built.
    #[error(transparent)]
    TerritoryAreas(#[from] TerritoryAreasBuildError),
    /// The breach tiers file cannot be made.
    #[error(transparent)]
    BreachTiers(#[from] BreachTiersError),
    /// The realm data pack cannot be made or installed.
    #[error(transparent)]
    RealmPack(#[from] crate::realm_pack::PackError),
    /// The camp slice file cannot be written.
    #[error(transparent)]
    CampSlices(#[from] nw_world::camps::CampSlicesError),
    /// The alias spawner file cannot be written.
    #[error(transparent)]
    AliasSpawners(#[from] nw_world::alias_spawners::AliasSpawnersError),
    /// The alias asset of a spawner does not read.
    #[error("{path}: {source}")]
    AliasEntries {
        /// The alias asset.
        path: String,
        /// Why.
        source: nw_world::level_script::LevelScriptError,
    },
    /// The interaction animation file cannot be written.
    #[error(transparent)]
    InteractionAnimations(#[from] nw_world::interaction_animations::InteractionAnimationsError),
    /// The random encounter file cannot be written.
    #[error(transparent)]
    RandomEncounters(#[from] nw_world::random_encounters::RandomEncountersError),
    /// The seasonal spawn group file cannot be written.
    #[error(transparent)]
    SeasonalSpawns(#[from] nw_world::seasonal_spawns::SeasonalSpawnsError),
    /// The structure hit box file cannot be written.
    #[error(transparent)]
    StructureBoxes(#[from] nw_world::structure_boxes::StructureBoxesError),
    /// The claim plot file cannot be written.
    #[error(transparent)]
    ClaimPlots(#[from] nw_world::claim_plots::ClaimPlotsError),
    /// The station buildings file cannot be read or written.
    #[error(transparent)]
    StationBuildings(#[from] nw_content::station_buildings::StationBuildingsError),
    /// The seasonal solids file cannot be read or written.
    #[error(transparent)]
    SeasonalSolids(#[from] nw_world::seasonal_solids::SeasonalSolidsError),
    /// The quick course path file cannot be written.
    #[error(transparent)]
    QuickCourses(#[from] nw_world::quick_courses::QuickCoursesError),
    /// The ability instance file cannot be written.
    #[error(transparent)]
    AbilityInstances(#[from] nw_content::ability_instances::AbilityInstancesError),
    /// The reloaded bundle does not hold what was written.
    #[error("bundle check failed: {what} is {found} after reload, expected {expected}")]
    CountMismatch {
        /// What was counted.
        what: &'static str,
        /// Count before writing.
        expected: usize,
        /// Count after reload.
        found: usize,
    },
    /// A capture ledger or a type name file cannot be read.
    #[error(transparent)]
    Capture(#[from] CaptureError),
    /// A config row of the combat check is not in the bundle.
    #[error(transparent)]
    Combat(#[from] CombatDataError),
    /// The nwdb.info records cannot be read.
    #[error(transparent)]
    Nwdb(#[from] NwdbError),
    /// The mob prefab scan failed.
    #[error(transparent)]
    MobPrefabs(#[from] MobPrefabsError),
    /// The creature animation build failed.
    #[error(transparent)]
    CreatureAnimations(#[from] CreatureAnimationsError),
    /// The player attack table cannot be written.
    #[error(transparent)]
    PlayerAttacks(#[from] nw_content::player_attacks::PlayerAttacksError),
    /// The player ability table cannot be written.
    #[error(transparent)]
    PlayerAbilities(#[from] nw_content::player_abilities::PlayerAbilitiesError),
    /// The player Slayer table cannot be read or written, or the recipes file does not read.
    #[error(transparent)]
    PlayerSlayer(#[from] nw_content::player_slayer::PlayerSlayerError),
    /// The recipes of the player's Slayer sequences cannot be read.
    #[error(transparent)]
    SlayerRecipes(#[from] crate::slayer_recipes::SlayerRecipesError),
    /// The player grid table cannot be written.
    #[error(transparent)]
    PlayerCage(#[from] nw_content::player_cage::PlayerCageError),
    /// The tutorial static entity scan failed.
    #[error(transparent)]
    FtueEntities(#[from] FtueEntitiesError),
    /// The AI data build failed.
    #[error(transparent)]
    AiData(#[from] AiDataError),
    /// The mob AI trace cannot read its inputs or write its output.
    #[error(transparent)]
    AiTrace(#[from] AiTraceError),
    /// The design step cannot read or write a retail or merged file.
    #[error("design: {0}")]
    Design(#[from] DesignRunError),
    /// The design step found problems in design files.
    #[error("design check found {count} problems")]
    DesignErrors {
        /// Problems found.
        count: usize,
    },
    /// The command reads the game install, and none was given.
    #[error("this command reads the game install: set NW_GAME_DIR or pass --game-dir")]
    MissingGameDir,
    /// A step of `content build` reads the game install, its files are missing, and no install
    /// was given.
    #[error(
        "content build: `{step}` reads the game install and its files are missing: set NW_GAME_DIR or pass --game-dir"
    )]
    StepNeedsGameDir {
        /// The step's command.
        step: &'static str,
    },
    /// The content folder does not open, or its manifest cannot be read or written.
    #[error(transparent)]
    Layout(#[from] nw_content::layout::LayoutError),
    /// A file of the content folder cannot be read, moved or linked.
    #[error("{path}: {source}")]
    ContentIo {
        /// The file or folder.
        path: std::path::PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The gameplay remote config of `player-builds` does not read.
    #[error("{path}: {reason}")]
    RemoteGameplay {
        /// The file.
        path: std::path::PathBuf,
        /// Why.
        reason: String,
    },
    /// `content migrate` would move a file onto one that exists.
    #[error("content migrate: {path} exists already; nothing was moved")]
    MigrateTargetExists {
        /// The layout path that is taken.
        path: std::path::PathBuf,
    },
    /// `content record` names a file that is no pack file of the registry.
    #[error("content record: {name} is no pack file (a step records its own files)")]
    NotAPackFile {
        /// The name given.
        name: String,
    },
    /// `content record` names a pack file that is not in the content folder.
    #[error("content record: {path} does not exist; nothing was recorded")]
    PackFileMissing {
        /// The layout path of the file.
        path: std::path::PathBuf,
    },

    /// The capture check found decode failures.
    #[error("capture check found {count} decode failures")]
    CaptureFailures {
        /// Failures found.
        count: usize,
    },
    /// `check-tables` found errors in the content tables.
    #[error("check-tables found {errors} errors")]
    TableCheck {
        /// Errors found.
        errors: usize,
    },
}
