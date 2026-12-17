// SPDX-License-Identifier: AGPL-3.0-or-later
//! Travel (run 15 travel study, scripts in `local-data/scratch-work/run15/travel`): fast travel to
//! a landmark or a home, unstuck, the map marker, the respawn points a player binds (an inn, a
//! respawn camp), territory discovery, door passes, and the house plot and furniture calls.
//!
//! Retail order and timing, from the captures:
//! - A fast travel (3713 to a landmark, 3712 to a home) channels [`TravelRules::channel_ms`]; the
//!   server then sends the loading screen (3951, flag 1) and the end of the channel (3696) and
//!   moves the player. A movement key during the channel cancels it with 3042 (7 of 8 cancels of
//!   the cancel capture came 25 to 30 ms after the first record with the forward key; no travel
//!   that ended had one). A travel to a settlement or a shrine takes its azoth at the end of the
//!   channel, in the ms of the loading screen (travel cost survey of 2026-10-31); an inn recall
//!   and a home travel take none. A destination in another sim's cells hands the player over once
//!   the move's own states are out.
//! - An unstuck (388) is accepted at once (3980, the wait in nanoseconds) and moves the player
//!   after the wait (2190) to the oldest of its breadcrumbs (Inferred: 31 retail landings were on
//!   the player's own trail, 39 to 264 m back), [`UNSTUCK_LIFT_M`] over it, from where it falls
//!   onto the floor. Retail does not skip a trail place near mobs (Observed: 7 of 18 retail
//!   landings had mobs within 30 m, the nearest a live one 4.9 m away). A breadcrumb is a place where the body stood on the level's floor
//!   ([`on_floor`]), not one in the air over it. It is denied (2774) while dead, while one runs, on
//!   cooldown, or without breadcrumbs, with the cooldown left. A failed move ends the cooldown
//!   (retail asked again 54 s after one and was accepted). The player kneels while it waits and
//!   may not interact, and stands up at the move (the lists' `Unstuck_Teleport` reads the wait,
//!   [`super::cage`]).
//! - A map marker (2728) comes back as the waypoints state (4321) in the next bundle.
//! - Binding a respawn camp (interaction 73) demolishes the player's own camp (6760, every one of
//!   8 retail binds; its entity goes and the save forgets it) and is accepted (3743), and its
//!   `BindCamp` game event fires as a built own camp's does (retail `06a_msq_08_rescuegideon`:
//!   a bind to a permanent camp at 88.937 s, its quest's `BindCamp` task complete at 89.006 s);
//!   checking in at an inn (70, then 18) is accepted.
//!   The bound ids are the ids a respawn request (1938) names.
//! - A door (67) is accepted and the server puts the player on its other side
//!   ([`nw_world::door_frames`]); a war gate's door the same way in the gate's frame, only for the
//!   gate's own side while it stands ([`super::siege_structures`]).
//!
//! The run 15 travel2 study (`local-data/scratch-work/run15/travel2`) adds:
//! - The player's travel states after its card, and again after each change: the player time
//!   (3290), the housing state (2768) with its owned houses, the home points (3652) its respawn
//!   screen lists (the bound inn, the houses, the placed camp) and the camping state (1292).
//! - An inn recall is a 3713 of landmark type `InnRespawn` (20; 61 retail recalls): it goes to
//!   the bound inn, at most once per the inn home point's cooldown (900 s in every retail one).
//! - The fast travel azoth cost is the client's formula ([`crate::travel_rules::FastTravelCosts`])
//!   with the values retail charges: 20 azoth, half within the player's territory (203 paid
//!   retail travels of 256 ledgers). 63 retail travels were free; why is Unknown.
//! - A house plot's type comes from the level (`HousingPlotComponent.m_houseTypeString`): its
//!   cost, the level rule of `javelin.housing.house-level-reqs`, one house per territory, the
//!   weekly tax (due 7 days after the purchase or the last payment), the home fast travel
//!   cooldown of its type and its reset for azoth (1998: `max(10, 200 * left / cooldown)`, the
//!   cooldown ends at once, no answer but the housing state). Placed furniture leaves the bag
//!   (the 3277 item is the client item index: the housing rows after the other items) and comes
//!   back when picked up.
//! - A teleporter (interaction 82) is a capital whose slice holds its destination; retail answered
//!   and moved the player 1 s later (or after the fast travel channel for `m_channelDuration`
//!   0) with 3951 and 3696.
//! - A camp (2236 from build mode, answered by 441; a former camp goes with 6760, as retail's
//!   second placement) needs the `Camping` rank (its tier), a territory with `CanPlaceCamp`, the
//!   blueprint the 2236 names (or the default camp of its tier; a PvP-flagged player's is the
//!   blueprint's `PvPCampVariantID`), an enabled skin whose achievement the player has, and its
//!   `StructureCost` items in the bag, which leave it as the owner builds the camp. It stands in
//!   the world as an entity ([`super::camps`], with its build stage); the camping state (1292) names it and its bind cooldown end (placement
//!   plus [`CAMP_BIND_COOLDOWN_MS`]), the home points (3652) list its respawn point.

use std::collections::VecDeque;
use std::sync::Arc;

use bevy_ecs::entity::Entity;
use nw_bus::{
    ConnectionRef, HomeRecord, HousingItem, ListVersions, OwnedHome, PlacedCamp, PlayerTravel,
    Point, StoredPoint,
};
use nw_content::camps::default_camp;
use nw_content::character_points::TerritoryBonusKind::{HouseItems, PropertyTax};
use nw_content::progression::{AZOTH_PROGRESSION, CAMPING_PROGRESSION};
use nw_messages::facet::component as player_component;
use nw_messages::items::{FIRST_VERSION, FullList};
use nw_messages::travel::{
    BUILDER_COMPONENT, ItemPlacement, PlotRef, StructurePlacement, TerritoryResidentData,
    UnstuckDenial, WAYPOINTS_COMPONENT, WAYPOINTS_TYPE_INDEX, WaypointsState, component,
};
use nw_messages::travel_states::{
    CAMPING_COMPONENT, CAMPING_TYPE_INDEX, CampRef, CampingState, HomePoint, HouseDataRef,
    NO_PHASED_ENTITY, OwnedHouse, PLAYER_HOME_COMPONENT, PLAYER_HOME_TYPE_INDEX,
    PLAYER_HOUSING_COMPONENT, PLAYER_HOUSING_TYPE_INDEX, PLAYER_TIME_COMPONENT,
    PLAYER_TIME_TYPE_INDEX, PlayerHomeState, PlayerHousingState, PlayerTimeState, home_point_id,
    home_point_kind,
};
use nw_messages::{
    BUILDER_STATE_COMPONENT, BuilderState, BundleMember, FacetHeader, InputRecord,
    InteractionRequest, MemberState, NS_PER_MS, RAW_ID_LEN, ServerMessage,
    TeleportWithLoadingScreenMsg, TravelClientMsg, TravelServerMsg,
};
use nw_sim_core::{Ground, Position, StartBeach};

use crate::charting::CHART_EVENT;
use crate::objectives::Event;
use crate::travel_rules::{HousingRules, ShrinePoint, TravelRules};

use super::camp_raids::CAMP_LOST_COOLDOWN_MS;
use super::camps::{
    APPLY_ALL_RESOURCES_KIND, CampBuild, CampEntity, CampPlacement, placed_deployables,
};
use super::dungeon_respawns::{DungeonPoint, ReachedPoint, dungeon_home_state};
use super::gear::ItemReason;
use super::housing_states::{HouseViews, decoration_points, house_decoration};
use super::quest_objects::gain_experience;
use super::siege_structures::GateDoor;
use super::statics::{interaction_enabled, interactor_target};
use super::territory_bonuses::{bonus_points_of, cut_fee};
use super::wallet::CoinReason;
use super::{Body, Placement, Player, SimWorld, Vitals, gather_answer, send_now, unix_ns};
use nw_world::door_frames::DoorFrame;

/// Whether `at` stands on the level's floor (its collision and its terrain), as a breadcrumb must:
/// a place over the terrain counts as grounded for a move ([`super::GROUNDED_SLACK_M`]) also in
/// the air over a rock or in a jump, which is no place the player stood on. A place where the
/// level has no floor data counts.
fn on_floor(ground: &(impl Ground + ?Sized), at: Position) -> bool {
    ground
        .floor_at(at.x, at.y, at.z + super::GROUNDED_SLACK_M)
        .is_none_or(|floor| (at.z - floor).abs() <= super::GROUNDED_SLACK_M)
}

mod house_stays;

/// Interaction kinds of the client's `InteractionUIActions` that travel answers (survey of 721
/// ledgers, `GAPS.md` section 2.0).
pub mod kind {
    /// `SetSpawnPoint`: check in at an inn.
    pub const SET_SPAWN_POINT: u8 = 18;
    /// `HousingPurchase`: the purchase screen of a house plot.
    pub const HOUSING_PURCHASE: u8 = 57;
    /// `HousingEnter`: enter a house.
    pub const HOUSING_ENTER: u8 = 58;
    /// `HousingQuickEnter`: enter one's own house.
    pub const HOUSING_QUICK_ENTER: u8 = 59;
    /// `HousingExit`: leave a house.
    pub const HOUSING_EXIT: u8 = 60;
    /// `TeleportToOtherSideOfDoor`.
    pub const DOOR: u8 = nw_world::door_frames::DOOR_PASS_KIND;
    /// `OpenInnScreen`.
    pub const OPEN_INN: u8 = 70;
    /// `BindToCamp`: bind the respawn to a respawn camp.
    pub const BIND_TO_CAMP: u8 = 73;
    /// `InteractTeleporter`.
    pub const TELEPORTER: u8 = 82;
}

/// The 3743 status of an accepted interaction.
const ACCEPTED: u8 = 1;
/// The 3743 status of a house exit (retail: two answers, the first without the name).
const EXITED: u8 = 2;
/// The flag of the loading screen of a fast travel (3951).
const LOADING_SCREEN: bool = true;
/// How far from a capital (an inn, a teleporter) a player may be to check in at it or to use
/// it, across the ground. Inferred: the client's interaction reach is a few metres, and the
/// object may stand some metres from its capital's place; generous, so that only a use from far
/// away is refused.
const CAPITAL_USE_REACH_M: f32 = 50.0;
/// The bag weight share of a bag exactly at the encumbrance limit.
const FULL_ENCUMBRANCE: f64 = 1.0;
/// The decoration result of a done change (`eHousingDecorationResult_Success`, retail 0).
const DECORATION_SUCCESS: u8 = 0;
/// `eHousingDecorationResult_NotOwner` (the client's enum order, Inferred from success 0).
const DECORATION_NOT_OWNER: u8 = 1;
/// `eHousingDecorationResult_InvalidHousingItemId`.
const DECORATION_INVALID_ITEM_ID: u8 = 5;
/// `eHousingDecorationResult_HousingItemIdExceeded`.
const DECORATION_ITEM_ID_EXCEEDED: u8 = 6;
/// `eTerritoryLandmarkType_InnRespawn` (the client's enum registration `FUN_14465e8e0`).
const INN_RESPAWN_LANDMARK: u8 = 20;
/// The game event of a placed camp.
pub(super) const BIND_CAMP_EVENT: &str = "BindCamp";
/// The camp a `!questplan` names for a camp step ([`SimWorld::camp_for_plan`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CampPlan {
    /// The skin of the placement to send.
    pub(crate) skin: u32,
    /// The slice asset of the camp, whose card the build interacts with.
    pub(crate) asset: [u8; nw_world::slice_data::GUID_LEN],
    /// Its costs (item, quantity), which its build takes from the bag.
    pub(crate) costs: Vec<(String, u32)>,
}

/// The rotation of the camp a `!questplan` checks: none (x, y, z 0, w 1).
const NO_ROTATION: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
/// A placement skin that names no blueprint: the server builds the player's default camp of its
/// tier ([`SimWorld::camp_placement`]).
const NO_CAMP_SKIN: u32 = 0;
/// The 441 result of a placed structure (0 in all 5 retail answers).
const PLACEMENT_PLACED: u8 = 0;
/// The 441 result of a refused structure. Observed (client `FUN_1447d2b20`,
/// `BuilderComponentClientFacet::SyncPlacementRequestResults`): the client takes 0 as placed and
/// any other value as refused, which it only logs ("Unable to build for reason %i, client
/// thought you could build but server refused"); it shows the player no reason, so the value
/// past 0 is ours (the server's reason list is not in the client).
const PLACEMENT_REFUSED: u8 = 1;
/// The second number of 441 (0 in all 5 retail answers).
const PLACEMENT_VALUE: u32 = 0;
/// The status of a refused interaction (the crafting station's refusal).
const INTERACTION_REFUSED: u8 = 2;
/// How far above its breadcrumb's floor an unstuck puts the player, which then falls onto it.
/// Observed (13 retail landings on the open world, `local-data/scratch-work/overnight-2026-11-29/
/// unstuck/`): each landed on the player's own earlier place, 0.00 to 0.17 m above the level's
/// floor there (0.03 to 0.17 m on a rock or a building), and the client settled 0.04 to 0.31 m
/// down in the next seconds (`Nightbreak-Roost` 272.931 s, `Playthrough_Part_12` 935.033 s,
/// `Playthrough_Part_14` 3252.473 s). Our breadcrumbs lie on the floor itself. Bug, game VM
/// 2026-11-29 21:48:17Z: an unstuck put a player exactly on a rock's floor (98.78 m, 6.4 m over the
/// terrain); its camera fell 5.8 m in 1.1 s while the server kept it on the rock. Inferred: feet on
/// the very face of a mesh are inside it for the client, which falls through; a bit more than the
/// highest retail landing.
const UNSTUCK_LIFT_M: f32 = 0.2;
/// How long after a camp's placement its owner may not bind to it (Observed: retail `Hivecamp`
/// 1292 with the camp at 1781367544.712, `campBindCooldownEndTime` 60 s after the placement).
const CAMP_BIND_COOLDOWN_MS: u64 = 60_000;
/// The facet entity of the zero camp id that names no camp after a camp went (Observed:
/// `enemy_pvp_destroying_camp` 32.289 s, 1292 `currentCampRef` the zero id and `0xffffffff`).
const NO_CAMP_FACET: u64 = 0xffff_ffff;
/// The farthest a player may die from its camp and respawn there, m (Inferred: the New World
/// community wiki gives 500 m; the client takes the value of a camp point from its
/// `PlayerDataManager`, client `FUN_1434fe630`, and its respawn screen shows a camp farther than
/// it as out of range, `@ui_deathrecap_respawn_out_of_range`).
const CAMP_RESPAWN_RANGE_M: f32 = 500.0;
/// The cooldown of a camp home point (1 s in all 14 retail camp elements).
const CAMP_COOLDOWN_NS: u64 = 1_000_000_000;
/// The name of a house home point (all 1,042 retail ones).
const HOUSE_POINT_NAME: &[u8] = b"House";
/// The name of a spirit shrine home point (Observed: 131 of 131 retail shrine points; a crow's
/// nest point has none).
const SPIRIT_SHRINE_POINT_NAME: &[u8] = b"@ui_spirit_shrine";
/// The name of a town or outpost home point (Observed: 22 of 22 retail points).
const TOWN_POINT_NAME: &[u8] = b"@Respawn_OutpostName";
/// The index of a single home point of an entity (every inn, house and camp of retail).
pub(super) const SINGLE_POINT: u32 = 0;
/// The cooldown of a start beach's watchtower point (Observed: 30 s in each retail element).
const BEACH_POINT_COOLDOWN_MS: u64 = 30_000;
/// `lastHouseRequestResponse` (0 in every retail body).
const NO_HOUSE_RESPONSE: u8 = 0;
/// The house flags retail sets on 756 of 804 owned houses.
const HOUSE_HANDSHAKE: bool = true;

/// Why a camp placement is refused (each answers [`PLACEMENT_REFUSED`]: the client shows no
/// reason for any value).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CampRefusal {
    /// The player is dead or not here.
    Dead,
    /// Its `Camping` rank is 0.
    Rank,
    /// None of its territories allows camps.
    Territory,
    /// The content has neither the named blueprint nor the default camp of its tier.
    Blueprint,
    /// The camp's skin is disabled, or the player lacks its achievement.
    Skin,
    /// The content has no slice of the blueprint.
    Slice,
}

impl CampRefusal {
    /// The system chat line a game master gets for this refusal: the client shows none
    /// ([`PLACEMENT_REFUSED`]), so a game master learns why a camp did not go up.
    const fn gm_line(self) -> &'static str {
        match self {
            Self::Dead => "Camp refused: you are dead.",
            Self::Rank => "Camp refused: no Camping rank (camp tier 0; tier 1 opens at level 10).",
            Self::Territory => "Camp refused: camps are not allowed in this area.",
            Self::Blueprint => "Camp refused: no camp blueprint for this tier or skin.",
            Self::Skin => "Camp refused: this camp skin is off or its achievement is missing.",
            Self::Slice => "Camp refused: the content has no slice for this camp.",
        }
    }
}

/// What a channel is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// A fast travel to a landmark, for `azoth`.
    Landmark {
        /// The cost.
        azoth: u32,
    },
    /// A recall to the bound inn.
    Inn,
    /// A fast travel to the home on plot `plot`.
    Home {
        /// The plot's raw id.
        plot: [u8; RAW_ID_LEN],
    },
    /// A teleporter.
    Teleporter,
}

/// Where a fast travel goes.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Channel {
    /// The destination.
    to: Position,
    /// The facing there, when the destination has one.
    facing: Option<f32>,
    /// When the channel ends (sim milliseconds).
    due_ms: u64,
    /// What it is for.
    purpose: Purpose,
}

/// The travel states its client does not have yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct StatesDue {
    time: bool,
    housing: bool,
    homes: bool,
    camping: bool,
    /// The builder state's changed slots ([`super::camps`]).
    builder: Option<BuilderState>,
}

impl StatesDue {
    const ALL: Self = Self {
        time: true,
        housing: true,
        homes: true,
        camping: true,
        builder: None,
    };
}

/// A player's travel state: what a save keeps ([`PlayerTravel`]) and what runs now.
#[derive(Debug, Default)]
pub(super) struct TravelState {
    saved: PlayerTravel,
    /// The fast travel that channels.
    channel: Option<Channel>,
    /// When the accepted unstuck moves the player (sim milliseconds).
    unstuck_due_ms: Option<u64>,
    /// Places the player stood, oldest first.
    breadcrumbs: VecDeque<Position>,
    /// The marker is not sent yet.
    waypoint_due: bool,
    /// The house plot of the player's last housing interaction.
    plot: Option<[u8; RAW_ID_LEN]>,
    /// The plot of the house the player is in.
    inside: Option<[u8; RAW_ID_LEN]>,
    /// Its stay in that house ([`house_stays`]).
    stay: Option<house_stays::Stay>,
    /// The states its client does not have yet.
    due: StatesDue,
    /// Its placed camp's entity in this sim.
    pub(super) camp: Option<CampEntity>,
    /// The build of that camp while it is not built ([`super::camps`]).
    pub(super) camp_build: Option<CampBuild>,
    /// The 5361 of that camp waits for its group to reach the client ([`super::camps`]).
    pub(super) camp_blocked_due: bool,
    /// When its camp fell to a raid and went (unix ms; [`super::camp_raids`]): the camping
    /// state names no camp with the bind cooldown from then on, until a new placement.
    camp_lost_ms: Option<u64>,
    /// The versions of the owned house and home point lists its client has.
    houses_version: u64,
    homes_version: u64,
    /// The session's start (server ms since 2000) and the played time then (ms).
    session: Option<(u64, u64)>,
    /// Its replicated housing states ([`super::housing_states`]).
    pub(super) houses: HouseViews,
    /// Its home point inside the running expedition ([`super::dungeon_respawns`]).
    dungeon_point: Option<ReachedPoint>,
}

impl TravelState {
    /// The state of a player with the saved state `saved`: its marker goes out after its card.
    /// The inn the player is bound to (its capital's entity id).
    pub(super) const fn bound_inn(&self) -> Option<u64> {
        self.saved.inn
    }

    /// The client's house and home point lists go on above `versions` (0 for none).
    pub(super) fn of(saved: PlayerTravel, versions: ListVersions) -> Self {
        Self {
            waypoint_due: saved.waypoint.is_some(),
            saved,
            due: StatesDue::ALL,
            houses_version: versions.houses.max(FIRST_VERSION),
            homes_version: versions.homes.max(FIRST_VERSION),
            ..Self::default()
        }
    }

    /// The player came near `point`: it becomes its only home point.
    pub(super) fn reach_dungeon_point(&mut self, point: DungeonPoint) {
        if self
            .dungeon_point
            .is_some_and(|reached| reached.point.id == point.id)
        {
            return;
        }
        self.dungeon_point = Some(ReachedPoint {
            point,
            cooldown_end_ms: 0,
            used: false,
        });
        self.due.homes = true;
    }

    /// The player respawns at its point inside the expedition: the point's cooldown runs to Unix
    /// ms `cooldown_end_ms`. Gives the point's place.
    pub(super) fn use_dungeon_point(&mut self, cooldown_end_ms: u64) -> Option<[f32; 3]> {
        let reached = self.dungeon_point.as_mut()?;
        reached.used = true;
        reached.cooldown_end_ms = cooldown_end_ms;
        self.due.homes = true;
        Some(reached.point.position)
    }

    /// The versions of the newest house and home point lists the client has, for the next sim.
    pub(super) fn list_versions(&self) -> ListVersions {
        ListVersions {
            houses: self.houses_version,
            homes: self.homes_version,
            ..ListVersions::default()
        }
    }

    /// What a save or a handoff carries: a camp that is not built yet stays out
    /// ([`CampBuild`]).
    pub(super) fn carried(&self) -> PlayerTravel {
        let mut carried = self.saved.clone();
        if self.camp_build.is_some() {
            carried.placed_camp = None;
        }
        carried
    }

    /// The camping state goes out again: its camp's raid changed ([`super::camp_raids`]).
    pub(super) fn camping_changed(&mut self) {
        self.due.camping = true;
    }

    /// Its camp fell to a raid: the save and the home points forget it, and the camping state
    /// goes out ([`super::camp_raids`]).
    pub(super) fn camp_fell(&mut self) {
        self.saved.placed_camp = None;
        self.due.camping = true;
        self.due.homes = true;
    }

    /// Its fallen camp went at `unix_ms`: the camping state names no camp with the bind
    /// cooldown ([`CAMP_LOST_COOLDOWN_MS`]) and the builder state counts no placed camp
    /// ([`super::camp_raids`]).
    pub(super) fn camp_lost(&mut self, unix_ms: u64) {
        self.camp_lost_ms = Some(unix_ms);
        self.due.camping = true;
        self.builder_changed(placed_deployables(false));
    }

    /// The builder state changes by `change`: its set slots go out with the next travel states.
    pub(super) fn builder_changed(&mut self, change: BuilderState) {
        let due = self.due.builder.get_or_insert_default();
        due.builder = change.builder.or(due.builder);
        due.placed = change.placed.or(due.placed);
    }

    /// The decoration score of the player's best house at `unix_ms` with the furniture of
    /// `rules` ([`house_decoration`]); 0 without a house.
    pub(super) fn best_decoration_score(&self, rules: &TravelRules, unix_ms: u64) -> f32 {
        self.saved
            .homes
            .iter()
            .map(|home| house_decoration(home, rules, unix_ms).score)
            .fold(0.0, f32::max)
    }

    /// The homes it owns.
    pub(super) fn homes(&self) -> &[OwnedHome] {
        &self.saved.homes
    }

    /// The homes it owns, to change.
    pub(super) fn homes_mut(&mut self) -> &mut [OwnedHome] {
        &mut self.saved.homes
    }

    /// A fast travel channels.
    pub(super) const fn fast_travel_channels(&self) -> bool {
        self.channel.is_some()
    }

    /// An accepted unstuck waits to move the player.
    pub(super) const fn unstuck_due(&self) -> bool {
        self.unstuck_due_ms.is_some()
    }

    /// The plot of the house it is in.
    pub(super) const fn inside(&self) -> Option<[u8; RAW_ID_LEN]> {
        self.inside
    }

    /// Where a save puts it while it is in its house: the house's exit place.
    pub(super) fn house_exit(&self) -> Option<Position> {
        self.stay.as_ref().map(house_stays::Stay::exit)
    }

    /// The plot of its last housing interaction.
    pub(super) const fn plot(&self) -> Option<[u8; RAW_ID_LEN]> {
        self.plot
    }

    /// Its client gets the housing state again.
    pub(super) const fn mark_housing_due(&mut self) {
        self.due.housing = true;
    }

    fn home(&self, plot: &[u8; RAW_ID_LEN]) -> Option<&OwnedHome> {
        self.saved.homes.iter().find(|home| &home.plot == plot)
    }

    fn home_mut(&mut self, plot: &[u8; RAW_ID_LEN]) -> Option<&mut OwnedHome> {
        self.saved.homes.iter_mut().find(|home| &home.plot == plot)
    }

    /// The owned home a call names by `plot`: it learns the reference's other ids, which only
    /// the client knows (the third is of unknown meaning).
    fn named_home(&mut self, plot: &PlotRef) -> Option<&mut OwnedHome> {
        let home = self.home_mut(&plot.id)?;
        home.record.plot_facet = plot.facet;
        home.record.plot_extra = plot.extra;
        Some(home)
    }

    /// Keeps `at` as a breadcrumb when it is `spacing_m` or more from the newest one; at most
    /// `max` are kept, the oldest go first.
    fn drop_crumb(&mut self, at: Position, spacing_m: f32, max: usize) {
        let far = self
            .breadcrumbs
            .back()
            .is_none_or(|last| last.horizontal_distance(at) >= spacing_m);
        if far {
            self.breadcrumbs.push_back(at);
        }
        while self.breadcrumbs.len() > max {
            self.breadcrumbs.pop_front();
        }
    }
}

/// The tax due each period on house `home` of player `player`: its house type's tax
/// ([`HousingRules::tax`]) cut by the player's property tax standing bonus in the house's
/// territory; `None` for an unknown house type.
fn house_tax(rules: &TravelRules, player: &Player, home: &OwnedHome) -> Option<u64> {
    let house_type = rules.house_type_of_crc(home.record.house_type)?;
    let points = bonus_points_of(player, home.record.territory, PropertyTax);
    Some(cut_fee(
        u64::from(rules.housing.tax(house_type)),
        PropertyTax.total(points),
    ))
}

/// The position of a stored point.
fn position_of(point: StoredPoint) -> Position {
    let Point { x, y, z } = point.point();
    Position { x, y, z }
}

/// The stored form of a position.
fn stored(at: Position) -> StoredPoint {
    StoredPoint::of(Point {
        x: at.x,
        y: at.y,
        z: at.z,
    })
}

/// A `f32` rotation as bit patterns.
fn rotation_bits(placement: &ItemPlacement) -> [u32; 4] {
    placement.rotation.map(f32::to_bits)
}

/// The level id of a raw id (its first 8 bytes, little-endian).
pub(super) fn id_of_raw(raw: &[u8; RAW_ID_LEN]) -> u64 {
    let mut bytes = [0; size_of::<u64>()];
    bytes.copy_from_slice(&raw[..size_of::<u64>()]);
    u64::from_le_bytes(bytes)
}

/// The reference of level entity `id` (the open world's zero phase; the third id, which only a
/// client names, is 0).
pub(super) fn entity_ref(id: u64) -> PlotRef {
    let mut raw = [0; RAW_ID_LEN];
    raw[..size_of::<u64>()].copy_from_slice(&id.to_le_bytes());
    PlotRef {
        id: raw,
        facet: id,
        extra: 0,
    }
}

/// The plot reference of `home`, with the ids its client named.
fn home_ref(home: &OwnedHome) -> PlotRef {
    PlotRef {
        id: home.plot,
        facet: if home.record.plot_facet == 0 {
            id_of_raw(&home.plot)
        } else {
            home.record.plot_facet
        },
        extra: home.record.plot_extra,
    }
}

/// Unix nanoseconds of Unix milliseconds `ms`; 0 stays 0 (none).
const fn unix_ms_ns(ms: u64) -> u64 {
    ms.saturating_mul(NS_PER_MS)
}

/// The header of a call to the travel component `component` of player `number`.
fn header(component: u64, number: u64) -> FacetHeader {
    FacetHeader::of(component, number)
}

fn housing(number: u64, answer: fn(FacetHeader) -> TravelServerMsg) -> ServerMessage {
    ServerMessage::Travel(answer(header(component::PLAYER_HOUSING, number)))
}

impl SimWorld {
    /// The Unix milliseconds of the last tick's server time.
    pub(super) fn unix_ms(&self) -> u64 {
        unix_ns(self.server_ms) / NS_PER_MS
    }

    /// Sends `messages` to the client of `entity` now.
    pub(super) fn send_travel(&mut self, entity: Entity, messages: &[ServerMessage]) {
        let Some(connection) = self
            .world
            .get::<Player>(entity)
            .map(|player| player.connection.clone())
        else {
            return;
        };
        send_now(&mut self.combat_messages, &connection, messages);
    }

    /// A travel call of the client of `connection` at `now_ms`.
    pub fn travel_call(&mut self, connection: &ConnectionRef, call: TravelClientMsg, now_ms: u64) {
        let Some(&entity) = self.by_connection.get(connection) else {
            return;
        };
        let Some(number) = self.world.get::<Player>(entity).map(|player| player.number) else {
            return;
        };
        match call {
            TravelClientMsg::FastTravelLandmark { landmark, .. }
                if landmark.landmark_type == INN_RESPAWN_LANDMARK =>
            {
                self.inn_recall(entity, number, now_ms);
            }
            TravelClientMsg::FastTravelLandmark { landmark, .. } => {
                let found = self
                    .content
                    .travel
                    .arrival(landmark.landmark_type, landmark.territory)
                    .or_else(|| {
                        // A winter village's shrine, while the villages stand
                        // ([`super::winter_villages`]).
                        self.winter_villages_open()
                            .then(|| {
                                super::winter_villages::shrine_arrival(
                                    landmark.landmark_type,
                                    landmark.territory,
                                )
                            })
                            .flatten()
                    });
                let discovered = self
                    .content
                    .travel
                    .discovered_achievement(u32::from(landmark.territory))
                    .is_none_or(|achievement| {
                        self.world.get::<Player>(entity).is_some_and(|player| {
                            player
                                .flow
                                .has_achievement(&self.achievement_rules, achievement)
                        })
                    });
                match found.filter(|_| discovered) {
                    Some(([x, y, z], territory)) => {
                        let to = Position { x, y, z };
                        let azoth = self.fast_travel_cost(entity, to, territory);
                        self.start_channel(entity, number, to, now_ms, Purpose::Landmark { azoth });
                    }
                    None => {
                        tracing::info!(
                            player = number,
                            territory = landmark.territory,
                            landmark_type = landmark.landmark_type,
                            discovered,
                            "fast travel to an unknown or undiscovered landmark refused"
                        );
                        self.send_travel(entity, &[housing(number, fast_travel_failed)]);
                    }
                }
            }
            TravelClientMsg::FastTravelHome { plot, .. } => {
                let unix_ms = self.unix_ms();
                let home = self.world.get_mut::<Player>(entity).and_then(|mut player| {
                    let home = player.travel.named_home(&plot)?;
                    let ready = home.record.fast_travel_ready_ms <= unix_ms;
                    Some((position_of(home.position), ready))
                });
                match home {
                    Some((to, true)) => {
                        self.start_channel(
                            entity,
                            number,
                            to,
                            now_ms,
                            Purpose::Home { plot: plot.id },
                        );
                    }
                    found => {
                        tracing::info!(
                            player = number,
                            owned = found.is_some(),
                            "fast travel home refused (no home or its cooldown runs)"
                        );
                        self.send_travel(entity, &[housing(number, fast_travel_failed)]);
                    }
                }
            }
            TravelClientMsg::CancelFastTravel { .. } => self.cancel_channel(entity, number),
            TravelClientMsg::FastTravelTimeout { .. } => {
                tracing::info!(player = number, "client fast travel timed out");
            }
            TravelClientMsg::SetWaypoint { position, .. } => {
                if let Some(mut player) = self.world.get_mut::<Player>(entity) {
                    let [x, y, z] = position;
                    player.travel.saved.waypoint = Some(StoredPoint::of(Point { x, y, z }));
                    player.travel.waypoint_due = true;
                }
            }
            TravelClientMsg::Unstuck { .. } => self.unstuck_request(entity, number, now_ms),
            TravelClientMsg::SetCampSkin { skin, .. } => self.set_camp_skin(entity, number, skin),
            TravelClientMsg::EnterPlot { facet, .. } => {
                self.enter_house(entity, number, facet, now_ms);
            }
            TravelClientMsg::ExitPlot { plot, .. } => {
                let staying = self
                    .world
                    .get::<Player>(entity)
                    .is_some_and(|player| player.travel.stay.is_some());
                tracing::info!(player = number, ?plot, staying, "house exit asked");
                // A player in its house leaves whatever plot the call names (the housing HUD's
                // Leave key, live 2026-12-16: no leave followed); outside a house an empty plot
                // changes nothing.
                if staying || !plot.is_none() {
                    if let Some(mut player) = self.world.get_mut::<Player>(entity) {
                        player.travel.named_home(&plot);
                    }
                    self.leave_house(entity, number, now_ms);
                }
            }
            TravelClientMsg::BuyHome { .. } => self.buy_home(entity, number),
            TravelClientMsg::AbandonHome { .. } => self.abandon_home(entity, number),
            TravelClientMsg::ResetCooldown { plot, .. } => {
                self.reset_cooldown(entity, number, &plot)
            }
            TravelClientMsg::PayTaxes { plot, .. } => self.pay_taxes(entity, number, &plot),
            TravelClientMsg::TaxesDue { plot, .. } => self.taxes_due(entity, number, &plot),
            TravelClientMsg::PlotInfo { .. } => self.plot_info(entity, number),
            TravelClientMsg::ResidentData { .. } => self.resident_data(entity, number),
            TravelClientMsg::PlaceItem {
                item, placement, ..
            } => self.place_item(entity, number, item, &placement),
            TravelClientMsg::MoveItem {
                index, placement, ..
            } => self.move_item(entity, number, index, &placement),
            TravelClientMsg::RemoveItem { index, .. } => {
                self.remove_item(entity, number, index, now_ms);
            }
            TravelClientMsg::RemoveAllFurniture { .. } => {
                self.remove_all_furniture(entity, number, now_ms);
            }
            TravelClientMsg::PlaceStructure { placement, .. } => {
                self.place_camp(entity, number, &placement, now_ms);
            }
            TravelClientMsg::InteractHousingItem { index, .. } => {
                self.use_housing_item(entity, Some(index));
            }
            TravelClientMsg::HousingItemInteractionEnded { .. } => {
                self.use_housing_item(entity, None);
            }
            call @ TravelClientMsg::CancelPlacingStructure { .. } => {
                // Retail answers none of these (the build mode cancel): the client plays it on
                // its own.
                tracing::debug!(
                    player = number,
                    type_index = call.type_index(),
                    "travel call"
                );
            }
        }
    }

    /// The azoth of a fast travel of player `entity` to `to` in territory `territory` (the
    /// `IsTerritory` territory of the landmark): half within the territory the player stands in
    /// (the territory its body is in; retail survey: 111 of 111 such travels).
    fn fast_travel_cost(&self, entity: Entity, to: Position, territory: Option<u32>) -> u32 {
        let costs = &self.content.travel.costs;
        if costs.disabled {
            return 0;
        }
        let distance = self
            .world
            .get::<Body>(entity)
            .map_or(0.0, |body| body.motion.position().horizontal_distance(to));
        let in_territory = territory.is_some_and(|territory| {
            self.world.get::<Player>(entity).is_some_and(|player| {
                player
                    .territories
                    .iter()
                    .any(|&inside| u32::from(inside) == territory)
            })
        });
        costs.cost(f64::from(distance), self.bag_load(entity), in_territory)
    }

    /// A recall of player `number` (`entity`) to the inn it checked in at, in front of its
    /// innkeeper ([`TravelRules::inn_landing`]); before any inn, to its start beach's watchtower
    /// ([`StartBeach::home_position`]; retail answered such a recall as an inn recall). Refused
    /// without either or while the point's cooldown runs.
    fn inn_recall(&mut self, entity: Entity, number: u64, now_ms: u64) {
        let unix_ms = self.unix_ms();
        let rules = &self.content.travel;
        let landing = self.world.get::<Player>(entity).and_then(|player| {
            let saved = &player.travel.saved;
            let (landing, cooldown_ms) = match saved.inn {
                Some(inn) => (rules.inn_landing(inn), rules.inn_cooldown_ms),
                None => (
                    start_beach(&player.done_quests, self.quests_of_player(number))
                        .map(StartBeach::home_position),
                    BEACH_POINT_COOLDOWN_MS,
                ),
            };
            let ready = saved.inn_recalled_ms.saturating_add(cooldown_ms) <= unix_ms
                || saved.inn_recalled_ms == 0;
            landing.filter(|_| ready)
        });
        match landing {
            Some([x, y, z]) => {
                self.start_channel(entity, number, Position { x, y, z }, now_ms, Purpose::Inn);
            }
            None => {
                tracing::info!(
                    player = number,
                    "inn recall refused (no inn nor start beach, or its cooldown runs)"
                );
                self.send_travel(entity, &[housing(number, fast_travel_failed)]);
            }
        }
    }

    /// Starts the fast travel of player `number` (`entity`) to `to` for `purpose`: refused while
    /// dead, while another travel channels, or while it carries more than its encumbrance limit.
    fn start_channel(
        &mut self,
        entity: Entity,
        number: u64,
        to: Position,
        now_ms: u64,
        purpose: Purpose,
    ) {
        let delay_ms = self.content.travel.channel_ms;
        self.start_channel_after(
            entity,
            number,
            to,
            None,
            (now_ms, now_ms.saturating_add(delay_ms)),
            purpose,
        );
    }

    /// [`Self::start_channel`] facing `facing` at the end, from `now_ms` to `due_ms`. A fast
    /// travel (not a teleporter) gets a rider off its mount and starts the kneel (the lists'
    /// `FastTravel` reads the channel, [`super::cage`]) with an unstuck's accept
    /// (3980, the channel's wait): the client plays its kneel for that accept (live 2026-11-08,
    /// before the sim sent any unstuck pose), and not for the channel flag of the housing state,
    /// though the flag reached it (client trace: `FUN_14359ed60` set the fast travel teleporting
    /// byte to 1 at the channel's start), nor for the same pose (the user's call: copy the
    /// unstuck).
    fn start_channel_after(
        &mut self,
        entity: Entity,
        number: u64,
        to: Position,
        facing: Option<f32>,
        (now_ms, due_ms): (u64, u64),
        purpose: Purpose,
    ) {
        let dead = self
            .world
            .get::<Vitals>(entity)
            .is_none_or(|vitals| vitals.health.is_dead());
        let encumbered = self.encumbered(entity);
        let channel = Channel {
            to,
            facing,
            due_ms,
            purpose,
        };
        let started = self
            .world
            .get_mut::<Player>(entity)
            .is_some_and(|mut player| {
                let free =
                    !dead && !encumbered && !player.frozen && player.travel.channel.is_none();
                if free {
                    player.travel.channel = Some(channel);
                    player.travel.due.housing = true;
                }
                free
            });
        if started {
            tracing::info!(
                player = number,
                x = to.x,
                y = to.y,
                ?purpose,
                "fast travel channels"
            );
            if purpose != Purpose::Teleporter {
                self.mount_fast_travel(entity, now_ms);
                self.kneel_down(entity);
                self.send_travel(
                    entity,
                    &[ServerMessage::Travel(TravelServerMsg::UnstuckAccepted {
                        header: header(component::UNSTUCK, number),
                        delay_ns: due_ms.saturating_sub(now_ms).saturating_mul(NS_PER_MS),
                    })],
                );
            }
        } else {
            tracing::info!(player = number, dead, encumbered, "fast travel refused");
            let failed = match purpose {
                Purpose::Teleporter => {
                    ServerMessage::Travel(TravelServerMsg::TeleportFailedOrCancelled {
                        header: header(player_component::PLAYER, number),
                    })
                }
                _ => housing(number, fast_travel_failed),
            };
            self.send_travel(entity, &[failed]);
        }
    }

    /// The channel of a fast travel (not a teleporter's) of player `number` (`entity`) ended,
    /// arrived or cancelled: it may interact again and stands still ([`interaction_enabled`]; the
    /// lists end the kneel with the channel, [`super::cage`]), and its client's unstuck kneel
    /// ends (2190). Inferred for a cancel: no retail capture cancels a channel.
    fn end_kneel(&mut self, entity: Entity, number: u64, purpose: Purpose) {
        if purpose != Purpose::Teleporter {
            self.stand_up(entity);
            self.send_travel(
                entity,
                &[ServerMessage::Travel(TravelServerMsg::UnstuckCompleted {
                    header: header(component::UNSTUCK, number),
                })],
            );
        }
    }

    /// Player `entity` kneels and may not interact until it stands up ([`interaction_enabled`];
    /// the lists play the kneel, [`super::cage`]).
    fn kneel_down(&mut self, entity: Entity) {
        if let Some(mut player) = self.world.get_mut::<Player>(entity) {
            player.extra_members.push(interaction_enabled(false));
        }
    }

    /// Player `entity` stands up from its kneel and may interact again ([`interaction_enabled`]).
    fn stand_up(&mut self, entity: Entity) {
        if let Some(mut player) = self.world.get_mut::<Player>(entity) {
            player.extra_members.push(interaction_enabled(true));
        }
    }

    /// The weight of the bag of `entity`, in the units of the item tables: each item lightened
    /// by the `ItemClassWeightMods` of the player's held effects and of the effects of its
    /// attribute thresholds ([`nw_content::equip_load::EquipLoads::bag_weight`]; Strength 150
    /// "-10% weight of mined items", Focus 150 "-10% in carry weight of fish").
    fn bag_load(&self, entity: Entity) -> f64 {
        let Some(player) = self.world.get::<Player>(entity) else {
            return 0.0;
        };
        let Some(gear) = player.gear.as_ref() else {
            return 0.0;
        };
        let rules = &self.content.status_effects;
        let mut weight_mods = player.status_effects.item_weight_mods(rules);
        weight_mods.extend(
            self.attribute_effects(entity)
                .into_iter()
                .filter_map(|effect| rules.by_id(effect))
                .flat_map(|rule| rule.item_weight_mods.iter().cloned()),
        );
        let weights = &self.content.equip_loads;
        gear.carried()
            .iter()
            .filter(|item| matches!(item.place, nw_bus::ItemPlace::Bag(_)))
            .map(|item| weights.bag_weight(&item.item_id, &weight_mods) * f64::from(item.quantity))
            .sum()
    }

    /// The encumbrance limit of player `entity`: the player container's `EncumbranceBaseMax`
    /// plus its carry bonus ([`Self::carry_bonus`]). `None` without the player row of
    /// `EncumbranceData`.
    fn encumbrance_limit(&self, entity: Entity) -> Option<f64> {
        let base = self.content.travel.encumbrance_max?;
        Some(base + self.carry_bonus(entity))
    }

    /// The weight player `entity` carries above the base limit: the `Encumbrance` of its held
    /// effects and of the effects of its attribute thresholds (the Strength 50 bonus "+25
    /// encumbrance": `ATB_Str_Bonus_50_2_Effect` 250; Inferred: the units are a tenth of the
    /// shown weight), and the carry weight of its worn bags and their perks
    /// ([`nw_content::carry_bonus`]; Observed: retail's own bag state holds the sum).
    fn carry_bonus(&self, entity: Entity) -> f64 {
        let rules = &self.content.status_effects;
        let (effects, worn) = self.world.get::<Player>(entity).map_or((0.0, 0), |player| {
            (
                player.status_effects.encumbrance(rules),
                player
                    .gear
                    .as_ref()
                    .map_or(0, |gear| gear.carry_weight(&self.content.carry_bonuses)),
            )
        });
        effects + self.attribute_effect_sum(entity, |rule| rule.encumbrance) + f64::from(worn)
    }

    /// Sets the carry bonus of every player's gear, which its own bag state shows.
    pub(super) fn refresh_carry_bonuses(&mut self) {
        let players: Vec<Entity> = self.by_connection.values().copied().collect();
        for entity in players {
            // Weights of a few thousand, never below 0 (no effect takes encumbrance away).
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let bonus = self.carry_bonus(entity).max(0.0).floor() as u32;
            if let Some(mut player) = self.world.get_mut::<Player>(entity)
                && let Some(gear) = player.gear.as_mut()
            {
                gear.set_carry_bonus(bonus);
            }
        }
    }

    /// The weight of the bag of `entity` as a share of the player's encumbrance limit; 0
    /// without the limit (the `IfEncumbered` test of its action lists).
    pub(super) fn encumbrance_share(&self, entity: Entity) -> f64 {
        self.encumbrance_limit(entity)
            .map_or(0.0, |limit| self.bag_load(entity) / limit)
    }

    /// Whether the bag of `entity` weighs more than the player's encumbrance limit
    /// (`eCanFastTravelToSettlementResults_IsEncumbered`).
    fn encumbered(&self, entity: Entity) -> bool {
        self.encumbrance_share(entity) > FULL_ENCUMBRANCE
    }

    /// Ends the channel of player `number` (`entity`), when it has one, with 3042.
    fn cancel_channel(&mut self, entity: Entity, number: u64) {
        let cancelled = self.world.get_mut::<Player>(entity).and_then(|mut player| {
            player.travel.due.housing = true;
            player.travel.channel.take()
        });
        if let Some(channel) = cancelled {
            self.end_kneel(entity, number, channel.purpose);
            tracing::info!(player = number, "fast travel cancelled");
            self.send_travel(entity, &[housing(number, fast_travel_failed)]);
        }
    }

    /// The client of `connection` sent the input records `records`, before they move its
    /// player: a movement key cancels a fast travel's channel.
    pub fn travel_input(&mut self, connection: &ConnectionRef, records: &[InputRecord]) {
        let Some(&entity) = self.by_connection.get(connection) else {
            return;
        };
        let Some((number, channeling)) = self
            .world
            .get::<Player>(entity)
            .map(|player| (player.number, player.travel.channel.is_some()))
        else {
            return;
        };
        let moving = records.iter().any(|record| {
            let keys = record.move_keys();
            keys.forward
                || keys.back
                || keys.left
                || keys.right
                || keys.jump
                || record.left_stick().is_some()
        });
        if channeling && moving {
            self.cancel_channel(entity, number);
        }
    }

    /// An unstuck request of player `number` (`entity`) at `now_ms`.
    fn unstuck_request(&mut self, entity: Entity, number: u64, now_ms: u64) {
        let unix_ms = self.unix_ms();
        let dead = self
            .world
            .get::<Vitals>(entity)
            .is_none_or(|vitals| vitals.health.is_dead());
        let rules = &self.content.travel;
        let (delay_ms, cooldown_ms) = (rules.unstuck_delay_ms, rules.unstuck_cooldown_ms);
        let unstuck = header(component::UNSTUCK, number);
        let Some(answer) = self.world.get_mut::<Player>(entity).map(|mut player| {
            let travel = &mut player.travel;
            let ready_ms = travel.saved.unstuck_ready_ms;
            let denial = if dead {
                Some(UnstuckDenial::PlayerDead)
            } else if travel.unstuck_due_ms.is_some() || travel.channel.is_some() {
                Some(UnstuckDenial::RequestAlreadyActive)
            } else if unix_ms < ready_ms {
                Some(UnstuckDenial::OnCooldown)
            } else if travel.breadcrumbs.is_empty() {
                Some(UnstuckDenial::NoBreadcrumbs)
            } else {
                None
            };
            match denial {
                Some(reason) => {
                    tracing::info!(player = number, ?reason, "unstuck denied");
                    TravelServerMsg::UnstuckDenied {
                        header: unstuck,
                        reason,
                        cooldown_ns: cooldown_left_ns(ready_ms, unix_ms),
                    }
                }
                None => {
                    travel.unstuck_due_ms = Some(now_ms.saturating_add(delay_ms));
                    travel.saved.unstuck_ready_ms = unix_ms.saturating_add(cooldown_ms);
                    tracing::info!(player = number, "unstuck accepted");
                    TravelServerMsg::UnstuckAccepted {
                        header: unstuck,
                        delay_ns: delay_ms.saturating_mul(NS_PER_MS),
                    }
                }
            }
        }) else {
            return;
        };
        let accepted = matches!(answer, TravelServerMsg::UnstuckAccepted { .. });
        self.send_travel(entity, &[ServerMessage::Travel(answer)]);
        if accepted {
            self.kneel_down(entity);
        }
    }

    /// The channels, unstuck moves and markers due at `now_ms`, the travel states due, and the
    /// breadcrumbs of the players who stand somewhere new.
    pub(super) fn tick_travel(&mut self, now_ms: u64) {
        self.reach_dungeon_points();
        self.tick_house_stays(now_ms);
        self.tick_housing_states();
        self.tick_camps(now_ms);
        self.tick_camp_raids(now_ms);
        self.send_travel_states();
        if self.is_tutorial() {
            return;
        }
        let spacing_m = self.content.travel.breadcrumb_spacing_m;
        let max_crumbs = self.content.travel.max_breadcrumbs;
        let ground = &*self.ground;
        let mut channels = Vec::new();
        let mut unstucks = Vec::new();
        let mut query = self.world.query::<(Entity, &mut Player, &Vitals)>();
        for (entity, mut player, vitals) in query.iter_mut(&mut self.world) {
            let number = player.number;
            if !vitals.health.is_dead()
                && let Some(at) = player.last_grounded
                && on_floor(ground, at)
            {
                player.travel.drop_crumb(at, spacing_m, max_crumbs);
            }
            if player
                .travel
                .channel
                .is_some_and(|channel| channel.due_ms <= now_ms)
                && let Some(channel) = player.travel.channel.take()
            {
                player.travel.due.housing = true;
                channels.push((entity, number, channel));
            }
            if player
                .travel
                .unstuck_due_ms
                .is_some_and(|due_ms| due_ms <= now_ms)
            {
                let target = player.travel.breadcrumbs.front().copied();
                unstucks.push((entity, number, target.filter(|_| !vitals.health.is_dead())));
            }
            if player.travel.waypoint_due && player.own_card_sent {
                player.travel.waypoint_due = false;
                let body = WaypointsState {
                    waypoint: player
                        .travel
                        .saved
                        .waypoint
                        .map(|point| point.point())
                        .map(|point| [point.x, point.y, point.z]),
                }
                .body();
                player.extra_members.push(BundleMember {
                    component: WAYPOINTS_COMPONENT,
                    state: MemberState::Recorded {
                        class: WAYPOINTS_TYPE_INDEX,
                        body,
                    },
                });
            }
        }
        for (entity, number, channel) in channels {
            self.complete_channel(entity, number, channel, now_ms);
        }
        for (entity, number, target) in unstucks {
            self.complete_unstuck(entity, number, target, now_ms);
        }
    }

    /// The played time of every player, and the travel states each client does not have yet
    /// (after its card).
    fn send_travel_states(&mut self) {
        let server_ms = self.server_ms;
        let unix_ms = self.unix_ms();
        // The winter villages' shrines are fast travel points while they stand
        // ([`super::winter_villages`]).
        let winter = self.winter_villages_open();
        let rules = &self.content.travel;
        let achievement_rules = &self.achievement_rules;
        let quests = &self.quests;
        let mut query = self.world.query::<&mut Player>();
        for mut player in query.iter_mut(&mut self.world) {
            let number = player.number;
            let beach = start_beach(
                &player.done_quests,
                quests.get(&number).map_or(&[][..], Vec::as_slice),
            );
            let travel = &mut player.travel;
            let (start_ms, played_at_start_ms) = *travel
                .session
                .get_or_insert((server_ms, travel.saved.played_ms));
            travel.saved.played_ms =
                played_at_start_ms.saturating_add(server_ms.saturating_sub(start_ms));
            if !player.own_card_sent || player.travel.due == StatesDue::default() {
                continue;
            }
            let due = std::mem::take(&mut player.travel.due);
            let mut members = Vec::new();
            if due.time {
                let played_ns = played_at_start_ms.saturating_mul(NS_PER_MS);
                let body = PlayerTimeState {
                    start_time_point: Some(start_ms.saturating_mul(NS_PER_MS)),
                    duration_at_start_ns: Some(played_ns),
                    paid_duration_at_start_ns: Some(played_ns),
                }
                .body();
                members.push((PLAYER_TIME_COMPONENT, PLAYER_TIME_TYPE_INDEX, Ok(body)));
            }
            if due.housing {
                player.travel.houses_version = player.travel.houses_version.saturating_add(1);
                let body = housing_state(&player.travel, rules, unix_ms).body();
                members.push((PLAYER_HOUSING_COMPONENT, PLAYER_HOUSING_TYPE_INDEX, body));
            }
            if due.homes {
                player.travel.homes_version = player.travel.homes_version.saturating_add(1);
                let mut shrines = rules.charted_shrine_points(|achievement| {
                    player.flow.has_achievement(achievement_rules, achievement)
                });
                if winter {
                    shrines.extend(super::winter_villages::shrine_points());
                }
                let body = home_state(&player.travel, rules, &shrines, beach).body();
                members.push((PLAYER_HOME_COMPONENT, PLAYER_HOME_TYPE_INDEX, body));
            }
            if due.camping {
                let travel = &player.travel;
                let lost = || {
                    travel.camp_lost_ms.map(|lost_ms| {
                        (
                            CampRef {
                                id: [0; RAW_ID_LEN],
                                facet: NO_CAMP_FACET,
                            },
                            lost_ms.saturating_add(CAMP_LOST_COOLDOWN_MS),
                        )
                    })
                };
                let body = CampingState {
                    current_camp: travel
                        .camp
                        .map(|camp| CampRef {
                            id: camp.gde_ref,
                            facet: camp.facet(),
                        })
                        .or_else(|| lost().map(|(none, _)| none)),
                    camp_skin: travel.saved.camp_skin,
                    // Retail sends it for a camp that takes hits (`enemy_pvp_destroying_camp`
                    // 0.478 s, 11.024 s and 29.288 s).
                    under_attack: travel
                        .camp
                        .and_then(|camp| camp.health)
                        .map(|health| health.under_attack),
                    bind_cooldown_end_ns: travel
                        .saved
                        .placed_camp
                        .map(|camp| camp.placed_ms.saturating_add(CAMP_BIND_COOLDOWN_MS))
                        .or_else(|| lost().map(|(_, end_ms)| end_ms))
                        .map(unix_ms_ns),
                }
                .body();
                members.push((CAMPING_COMPONENT, CAMPING_TYPE_INDEX, Ok(body)));
            }
            if let Some(builder) = due.builder {
                player.extra_members.push(BundleMember {
                    component: BUILDER_STATE_COMPONENT,
                    state: MemberState::Builder(builder),
                });
            }
            for (component, class, body) in members {
                match body {
                    Ok(body) => player.extra_members.push(BundleMember {
                        component,
                        state: MemberState::Recorded { class, body },
                    }),
                    Err(error) => {
                        tracing::warn!(player = number, class, %error, "travel state not written");
                    }
                }
            }
        }
    }

    /// The end of a fast travel's channel: what it was for (the cost, the inn and home
    /// cooldowns), the loading screen, the end of the channel, the move.
    fn complete_channel(&mut self, entity: Entity, number: u64, channel: Channel, now_ms: u64) {
        self.end_kneel(entity, number, channel.purpose);
        let unix_ms = self.unix_ms();
        let paid = match channel.purpose {
            Purpose::Landmark { azoth } => self.spend_azoth(entity, azoth),
            Purpose::Inn => {
                if let Some(mut player) = self.world.get_mut::<Player>(entity) {
                    player.travel.saved.inn_recalled_ms = unix_ms;
                    player.travel.due.homes = true;
                }
                true
            }
            Purpose::Home { plot } => {
                let cooldowns = &self.content.travel;
                if let Some(mut player) = self.world.get_mut::<Player>(entity)
                    && let Some(home) = player.travel.home_mut(&plot)
                {
                    let cooldown_ms = cooldowns
                        .house_type_of_crc(home.record.house_type)
                        .map_or(0, |house_type| house_type.cooldown_ms);
                    home.record.fast_travel_ready_ms = unix_ms.saturating_add(cooldown_ms);
                    player.travel.due.housing = true;
                    player.travel.due.homes = true;
                }
                true
            }
            Purpose::Teleporter => true,
        };
        if !paid {
            tracing::info!(player = number, "fast travel refused: not enough azoth");
            self.send_travel(entity, &[housing(number, fast_travel_failed)]);
            return;
        }
        let loading = ServerMessage::TeleportWithLoadingScreen(TeleportWithLoadingScreenMsg {
            header: header(player_component::PLAYER, number),
            flag: LOADING_SCREEN,
        });
        self.send_travel(entity, &[loading, housing(number, fast_travel_completed)]);
        if let Some(mut player) = self.world.get_mut::<Player>(entity) {
            // The places behind the player are far away now.
            player.travel.breadcrumbs.clear();
        }
        // A travel home goes into the house ([`house_stays`]); any other leaves the house the
        // player is in.
        let inside = match channel.purpose {
            Purpose::Home { plot } => self.settle_in_house(entity, plot, now_ms),
            _ => {
                if self
                    .world
                    .get::<Player>(entity)
                    .is_some_and(|player| player.travel.stay.is_some())
                {
                    self.end_stay(entity);
                }
                None
            }
        };
        let (to, facing, placement) = match inside {
            Some((to, facing)) => (to, facing, Placement::Stand),
            None => (channel.to, channel.facing, Placement::Drop),
        };
        tracing::info!(player = number, x = to.x, y = to.y, "fast travel arrives");
        self.mount_teleported(entity, now_ms);
        self.place_player(entity, to, facing, placement, now_ms);
    }

    /// Takes `azoth` from the azoth balance of `entity`: `false` (nothing taken) when it has
    /// less.
    fn spend_azoth(&mut self, entity: Entity, azoth: u32) -> bool {
        if azoth == 0 {
            return true;
        }
        let Some(currency) = self
            .content
            .progression
            .categorical(AZOTH_PROGRESSION)
            .cloned()
        else {
            return false;
        };
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return false;
        };
        let balance = player.masteries.experience(&currency);
        if balance < azoth {
            return false;
        }
        player.masteries.set(&currency, balance - azoth);
        true
    }

    /// The move of an accepted unstuck to `target`; `None` fails it (2774 teleport failed, and
    /// the cooldown ends). Either way the player stands up from the unstuck's kneel (retail: the
    /// stand 10 ms before the 2190; Inferred for a failed move), unless it died.
    fn complete_unstuck(
        &mut self,
        entity: Entity,
        number: u64,
        target: Option<Position>,
        now_ms: u64,
    ) {
        // The move, or its failure, ends the wait the lists' `Unstuck_Teleport` kneels in
        // (`IfUnstuckTeleporting`).
        if let Some(mut player) = self.world.get_mut::<Player>(entity) {
            player.travel.unstuck_due_ms = None;
        }
        let unstuck = header(component::UNSTUCK, number);
        let Some(to) = target else {
            let dead = self
                .world
                .get::<Vitals>(entity)
                .is_none_or(|vitals| vitals.health.is_dead());
            if !dead {
                self.stand_up(entity);
            }
            if let Some(mut player) = self.world.get_mut::<Player>(entity) {
                if dead {
                    // A dead player keeps its death pose; it only may interact again.
                    player.extra_members.push(interaction_enabled(true));
                }
                player.travel.saved.unstuck_ready_ms = 0;
            }
            tracing::info!(player = number, "unstuck move failed");
            self.send_travel(
                entity,
                &[ServerMessage::Travel(TravelServerMsg::UnstuckDenied {
                    header: unstuck,
                    reason: UnstuckDenial::TeleportFailed,
                    cooldown_ns: 0,
                })],
            );
            return;
        };
        if let Some(mut player) = self.world.get_mut::<Player>(entity) {
            player.travel.breadcrumbs.retain(|crumb| *crumb == to);
        }
        let lifted = Position {
            z: to.z + UNSTUCK_LIFT_M,
            ..to
        };
        tracing::info!(player = number, x = to.x, y = to.y, z = lifted.z, "unstuck");
        self.mount_teleported(entity, now_ms);
        self.place_player(entity, lifted, None, Placement::Drop, now_ms);
        self.stand_up(entity);
        self.send_travel(
            entity,
            &[ServerMessage::Travel(TravelServerMsg::UnstuckCompleted {
                header: unstuck,
            })],
        );
    }

    /// Player `entity` entered territory `territory`: a discoverable one is discovered (its
    /// `DiscoveredAchievement`); `true` when this entry discovered it.
    pub(super) fn discover_territory(&mut self, entity: Entity, territory: u16) -> bool {
        let Some(achievement) = self
            .content
            .travel
            .discovered_achievement(u32::from(territory))
        else {
            return false;
        };
        if let Some(mut player) = self.world.get_mut::<Player>(entity)
            && !player
                .flow
                .has_achievement(&self.achievement_rules, achievement)
        {
            player
                .flow
                .set_achievement(&self.achievement_rules, achievement);
            tracing::info!(player = player.number, territory, achievement, "discovered");
            return true;
        }
        false
    }

    /// Player `entity` came into territory `territory`: a town or outpost it was not in before
    /// gives it the town's fast travel point, and the home points go out again
    /// ([`crate::retail_home_points`]).
    pub(super) fn visit_town(&mut self, entity: Entity, territory: u16) {
        if !self.content.travel.is_town(territory) {
            return;
        }
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return;
        };
        if player.travel.saved.visited_towns.contains(&territory) {
            return;
        }
        player.travel.saved.visited_towns.push(territory);
        player.travel.due.homes = true;
        tracing::info!(player = player.number, territory, "town visited");
    }

    /// Player `number` (`entity`) came into area `area` at `now_ms`: a chartable one it has not
    /// charted is charted ([`crate::charting`]): its `ChartedAchievement` is set, and the
    /// `Chart_Location` game event gives its experience (the event's `UniversalExpAmount`
    /// times the territory's `POIDiscoveryXPModifier`) and its standing to the territory.
    pub(super) fn chart_area(&mut self, entity: Entity, number: u64, area: u16, now_ms: u64) {
        let content = Arc::clone(&self.content);
        let charting = &content.charting;
        let Some(achievement) = charting.charted_achievement(u32::from(area)) else {
            return;
        };
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return;
        };
        if player
            .flow
            .has_achievement(&self.achievement_rules, achievement)
        {
            return;
        }
        player
            .flow
            .set_achievement(&self.achievement_rules, achievement);
        // A charted shrine is a new fast travel point: the home points go out again.
        if content.travel.is_shrine_chart(achievement) {
            player.travel.due.homes = true;
        }
        let amount = charting
            .territory_of(u32::from(area))
            .and_then(|territory| charting.experience(territory))
            .map_or(0, |territory| territory.chart_amount);
        let per_amount = content.rewards.experience(CHART_EVENT);
        gain_experience(
            &mut player,
            per_amount.saturating_mul(amount),
            &content.gameplay.xp,
        );
        tracing::info!(player = number, area, achievement, amount, "charted");
        self.grant_event_standing(number, CHART_EVENT);
        self.mark_quests_unsaved(number);
        self.quest_event(number, Event::AchievementSet(achievement), now_ms);
        self.quest_event(number, Event::GameEvent(CHART_EVENT), now_ms);
    }

    /// Whether player `entity` is within [`CAPITAL_USE_REACH_M`] of the capital `capital`
    /// (across the ground); `false` for a capital whose place the level does not give.
    fn capital_in_reach(&self, entity: Entity, capital: u64) -> bool {
        let Some([x, y, z]) = self.content.travel.spawn_point(capital) else {
            return false;
        };
        self.world.get::<Body>(entity).is_some_and(|body| {
            body.motion
                .position()
                .horizontal_distance(Position { x, y, z })
                <= CAPITAL_USE_REACH_M
        })
    }

    /// Player `number` (`entity`) passes the door its accepted `request` names
    /// ([`nw_world::door_frames`]): its interactor names the door (Observed: retail
    /// `12a_msq_20_collectcrown`, the bundle 33 ms after the request), the server puts it on the
    /// door's other side, and the interaction ends, so that the next press of the same door is
    /// a new one (Observed: both retail uses of the crown chamber door carry one interaction
    /// id, and each got its answer; the same for a war gate's door). A door without a frame
    /// (`frame`) moves nobody.
    fn pass_door(
        &mut self,
        entity: Entity,
        number: u64,
        request: &InteractionRequest,
        frame: Option<DoorFrame>,
        now_ms: u64,
    ) {
        let from = self
            .world
            .get::<Body>(entity)
            .map(|body| body.motion.position());
        if let Some(mut player) = self.world.get_mut::<Player>(entity) {
            player
                .extra_members
                .push(interactor_target(request.target_entity));
            if let Some(last) = player.last_interaction.as_mut() {
                last.cancelled = true;
            }
        }
        let (Some(frame), Some(from)) = (frame, from) else {
            tracing::debug!(player = number, target = ?request.target, "door without a frame");
            return;
        };
        let to = frame.other_side(from);
        tracing::info!(player = number, ?from, ?to, "door pass");
        self.place_player(entity, to, None, Placement::Stand, now_ms);
    }

    /// A travel interaction (`kind`) of player `number` (`entity`): `false` for another kind.
    pub(super) fn travel_interaction(
        &mut self,
        entity: Entity,
        number: u64,
        request: InteractionRequest,
        name: &[u8],
        now_ms: u64,
    ) -> bool {
        let accepted = gather_answer(number, request, ACCEPTED, name);
        match request.kind {
            kind::DOOR => {
                let frame = match self.gate_door(entity, &request.target) {
                    Some(GateDoor::Refused) => {
                        let refused = gather_answer(number, request, INTERACTION_REFUSED, name);
                        self.send_travel(entity, &[refused]);
                        return true;
                    }
                    Some(GateDoor::Pass(gate)) => Some(gate),
                    None => self
                        .content
                        .locked_doors
                        .frame_of(&request.target)
                        .or_else(|| self.content.level_door_frames.of(&request.target)),
                };
                self.send_travel(entity, &[accepted]);
                self.pass_door(entity, number, &request, frame, now_ms);
            }
            kind::BIND_TO_CAMP => {
                let had_camp = self.world.get::<Player>(entity).is_some_and(|player| {
                    player.travel.camp.is_some() || player.travel.saved.placed_camp.is_some()
                });
                self.despawn_camp(entity);
                if let Some(mut player) = self.world.get_mut::<Player>(entity) {
                    player.travel.saved.camp = Some(request.target_entity);
                    player.travel.saved.placed_camp = None;
                    player.travel.due.camping = true;
                    player.travel.due.homes = true;
                    if had_camp {
                        player.travel.builder_changed(placed_deployables(false));
                    }
                }
                let demolish = ServerMessage::Travel(TravelServerMsg::DemolishCamp {
                    header: header(component::CAMPING, number),
                });
                self.send_travel(entity, &[demolish, accepted]);
                self.fire_game_event(number, BIND_CAMP_EVENT, now_ms);
            }
            kind::OPEN_INN => self.send_travel(entity, &[accepted]),
            APPLY_ALL_RESOURCES_KIND => self.ask_camp_build(entity, number, request, now_ms),
            kind::SET_SPAWN_POINT if !self.capital_in_reach(entity, request.target_entity) => {
                tracing::info!(
                    player = number,
                    inn = request.target_entity,
                    "inn check in from out of reach refused"
                );
                let refused = gather_answer(number, request, INTERACTION_REFUSED, name);
                self.send_travel(entity, &[refused]);
            }
            kind::SET_SPAWN_POINT => {
                if let Some(mut player) = self.world.get_mut::<Player>(entity) {
                    player.travel.saved.inn = Some(request.target_entity);
                    player.travel.due.homes = true;
                }
                self.send_travel(entity, &[accepted]);
            }
            kind::TELEPORTER => {
                match self
                    .content
                    .travel
                    .teleporter(request.target_entity)
                    .copied()
                    .filter(|_| self.capital_in_reach(entity, request.target_entity))
                {
                    Some(teleporter) => {
                        self.send_travel(entity, &[accepted]);
                        let [x, y, z] = teleporter.destination;
                        self.start_channel_after(
                            entity,
                            number,
                            Position { x, y, z },
                            Some(teleporter.yaw_rad),
                            (now_ms, now_ms.saturating_add(teleporter.delay_ms)),
                            Purpose::Teleporter,
                        );
                    }
                    None => {
                        tracing::info!(
                            player = number,
                            teleporter = request.target_entity,
                            "interaction with an unknown or out of reach teleporter refused"
                        );
                        let refused = gather_answer(number, request, INTERACTION_REFUSED, name);
                        self.send_travel(entity, &[refused]);
                    }
                }
            }
            // The purchase screen gets the plot's house info at once: Observed, retail sent 3692
            // 5 to 10 ms after accepting each of 4 purchase screens (`house_purchase`,
            // `buy_house_in_corinth` twice, `Hive house plot`) and before the client's 3700.
            kind::HOUSING_PURCHASE => {
                self.note_plot(entity, request.target);
                self.send_travel(entity, &[accepted]);
                self.plot_info(entity, number);
            }
            kind::HOUSING_ENTER => {
                self.note_plot(entity, request.target);
                self.send_travel(entity, &[accepted]);
            }
            // The door's Enter: only into a house of the player's own ([`house_stays`]).
            kind::HOUSING_QUICK_ENTER => {
                let owned = self
                    .world
                    .get::<Player>(entity)
                    .is_some_and(|player| player.travel.home(&request.target).is_some());
                if owned {
                    self.send_travel(entity, &[accepted]);
                    self.enter_own_house(entity, number, request.target, now_ms);
                } else {
                    tracing::info!(
                        player = number,
                        "house quick enter refused: not its own house"
                    );
                    let refused = gather_answer(number, request, INTERACTION_REFUSED, name);
                    self.send_travel(entity, &[refused]);
                }
            }
            kind::HOUSING_EXIT => {
                let unnamed = gather_answer(number, request, EXITED, &[]);
                let named = gather_answer(number, request, EXITED, name);
                self.send_travel(entity, &[unnamed, named]);
            }
            _ => return false,
        }
        true
    }

    /// Notes the plot of a housing interaction of `entity`.
    fn note_plot(&mut self, entity: Entity, plot: [u8; RAW_ID_LEN]) {
        if let Some(mut player) = self.world.get_mut::<Player>(entity) {
            player.travel.plot = Some(plot);
        }
    }

    /// The loading screen and the end of the channel of a move into or out of a house (retail
    /// 3951 and 3696, 30 to 90 ms after the call).
    fn send_plot_transition(&mut self, entity: Entity, number: u64) {
        let loading = ServerMessage::TeleportWithLoadingScreen(TeleportWithLoadingScreenMsg {
            header: header(player_component::PLAYER, number),
            flag: LOADING_SCREEN,
        });
        self.send_travel(entity, &[loading, housing(number, fast_travel_completed)]);
    }

    /// Player `number` buys the home on the plot of its last housing interaction (the client's
    /// `CanPurchasePlot` order): refused on a plot it owns, with the most houses, with a house in
    /// the plot's territory, below the level `house-level-reqs` names, or without the coins.
    /// The house's taxes are due 7 days later; the house info follows (retail 3692 3.8 s after
    /// the 3700).
    fn buy_home(&mut self, entity: Entity, number: u64) {
        if self.purchase_home(entity, number) {
            self.plot_info(entity, number);
        }
    }

    /// The purchase of [`Self::buy_home`]: whether it went through.
    fn purchase_home(&mut self, entity: Entity, number: u64) -> bool {
        let unix_ms = self.unix_ms();
        let Some(at) = self
            .world
            .get::<Body>(entity)
            .map(|body| body.motion.position())
        else {
            return false;
        };
        let rules = &self.content.travel;
        let progression = &self.content.progression;
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return false;
        };
        let Some(plot_raw) = player.travel.plot else {
            tracing::info!(player = number, "home bought without a plot interaction");
            return false;
        };
        let Some(plot) = rules.plot(id_of_raw(&plot_raw), [at.x, at.y, at.z]) else {
            tracing::info!(
                player = number,
                "home bought on a plot the level does not have"
            );
            return false;
        };
        let Some(house_type) = rules.house_type(plot.house_type) else {
            return false;
        };
        let territory = player
            .territories
            .iter()
            .copied()
            .find(|territory| rules.is_territory(u32::from(*territory)))
            .unwrap_or_default();
        let owned = player.travel.saved.homes.len();
        let cost = rules.housing.cost(house_type, owned);
        let level = progression.level_of(player.experience);
        let refusal = if player.travel.home(&plot_raw).is_some() {
            Some("it owns a house on the plot")
        } else if rules.housing.level_for(owned).is_none() {
            Some("it owns the most houses")
        } else if player
            .travel
            .saved
            .homes
            .iter()
            .any(|home| home.record.territory == territory)
        {
            Some("it owns a house in the territory")
        } else if rules
            .housing
            .level_for(owned)
            .is_some_and(|needed| level.saturating_add(1) < needed)
        {
            Some("its level is too low")
        } else if player.coins < cost {
            Some("it has too few coins")
        } else {
            None
        };
        if let Some(reason) = refusal {
            tracing::info!(player = number, reason, "home purchase refused");
            return false;
        }
        let [x, y, z] = plot.position;
        let coins = player.coins - cost;
        player.set_coins(coins, CoinReason::Housing);
        player.travel.saved.homes.push(OwnedHome {
            plot: plot_raw,
            position: stored(Position { x, y, z }),
            purchased_ms: unix_ms,
            items: Vec::new(),
            record: HomeRecord {
                plot_facet: id_of_raw(&plot_raw),
                house_type: house_type.crc,
                territory,
                taxes_due_ms: HousingRules::first_due(unix_ms),
                ..HomeRecord::default()
            },
        });
        player.travel.due.housing = true;
        player.travel.due.homes = true;
        tracing::info!(player = number, cost, house_type = %house_type.id, "home bought");
        true
    }

    /// Player `number` gives up the home on the plot of its last housing interaction; its
    /// furniture goes back to the bag, and the house info follows (retail 3692 7.4 s after the
    /// 3701, with score 0).
    fn abandon_home(&mut self, entity: Entity, number: u64) {
        // A player in the house it gives up goes out first.
        let leaves = self.world.get::<Player>(entity).is_some_and(|player| {
            player.travel.stay.is_some() && player.travel.inside == player.travel.plot
        });
        if leaves {
            self.leave_house(entity, number, self.last_now_ms);
        }
        let Some(home) = self.world.get_mut::<Player>(entity).and_then(|mut player| {
            let plot = player.travel.plot?;
            let at = player
                .travel
                .saved
                .homes
                .iter()
                .position(|home| home.plot == plot)?;
            if player.travel.inside == Some(plot) {
                player.travel.inside = None;
            }
            player.travel.due.housing = true;
            player.travel.due.homes = true;
            Some(player.travel.saved.homes.remove(at))
        }) else {
            return;
        };
        tracing::info!(player = number, "home abandoned");
        self.refund_furniture(number, &home.items, self.server_ms);
        self.plot_info(entity, number);
    }

    /// Player `number` pays the taxes of its home on `plot` (952: paid or not).
    /// Player `number` (`entity`) picks camp skin `skin` (CRC-32 of the lowercase `CampSkinID`):
    /// it is kept for its next camp when the skin is enabled and the player holds its
    /// `RequiredAchievementId`; another skin changes nothing (Inferred: retail's refusal is
    /// Unknown, no capture picks a skin the player lacks).
    fn set_camp_skin(&mut self, entity: Entity, number: u64, skin: u32) {
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return;
        };
        let owned = self.content.camps.skin_of_crc(skin).is_some_and(|row| {
            row.enabled
                && row
                    .required_achievement
                    .as_deref()
                    .is_none_or(|achievement| {
                        player
                            .flow
                            .has_achievement(&self.achievement_rules, achievement)
                    })
        });
        if !owned {
            tracing::debug!(player = number, skin, "camp skin the player does not own");
            return;
        }
        player.travel.saved.camp_skin = Some(skin);
        player.travel.due.camping = true;
    }

    fn pay_taxes(&mut self, entity: Entity, number: u64, plot: &PlotRef) {
        let unix_ms = self.unix_ms();
        let rules = &self.content.travel;
        let paid = self
            .world
            .get_mut::<Player>(entity)
            .is_some_and(|mut player| {
                let Some(tax) = player
                    .travel
                    .home(&plot.id)
                    .and_then(|home| house_tax(rules, &player, home))
                else {
                    return false;
                };
                if player.coins < tax {
                    return false;
                }
                let coins = player.coins - tax;
                player.set_coins(coins, CoinReason::Housing);
                player.travel.due.housing = true;
                player.travel.named_home(plot).is_some_and(|home| {
                    home.record.taxes_due_ms =
                        HousingRules::paid_until(home.record.taxes_due_ms, unix_ms);
                    true
                })
            });
        tracing::info!(player = number, paid, "taxes paid");
        self.send_travel(
            entity,
            &[ServerMessage::Travel(TravelServerMsg::PayTaxFinished {
                header: header(component::PLAYER_HOUSING, number),
                paid,
            })],
        );
    }

    /// Player `number` asks for the taxes due on its home on `plot` (3694; retail 31 ms later).
    fn taxes_due(&mut self, entity: Entity, number: u64, plot: &PlotRef) {
        let rules = &self.content.travel;
        let amount = self
            .world
            .get_mut::<Player>(entity)
            .and_then(|mut player| {
                player.travel.named_home(plot)?;
                let home = player.travel.home(&plot.id)?;
                house_tax(rules, &player, home)
            })
            .map_or(0, |tax| u32::try_from(tax).unwrap_or(u32::MAX));
        self.send_travel(
            entity,
            &[ServerMessage::Travel(TravelServerMsg::TaxesDue {
                header: header(component::PLAYER_HOUSING, number),
                amount,
            })],
        );
    }

    /// The information of the plot of player `number`'s last housing interaction (3692; retail
    /// 42 ms after the 3717): the next top-house evaluation and the house's score.
    fn plot_info(&mut self, entity: Entity, number: u64) {
        let unix_ms = self.unix_ms();
        let rules = &self.content.travel;
        let Some((plot, points)) = self.world.get::<Player>(entity).and_then(|player| {
            let raw = player.travel.plot?;
            Some(match player.travel.home(&raw) {
                Some(home) => (home_ref(home), decoration_points(&home.items, rules)),
                None => (entity_ref(id_of_raw(&raw)), 0.0),
            })
        }) else {
            return;
        };
        self.send_travel(
            entity,
            &[ServerMessage::Travel(TravelServerMsg::HouseInfo {
                header: header(component::PLAYER_HOUSING, number),
                next_recompute_ns: HousingRules::next_recompute_ns(unix_ms),
                house_score: HousingRules::house_score(points),
                plot,
            })],
        );
        self.show_plot_houses(entity);
    }

    /// The data of the territories player `number` resides in (3695): one per territory of its
    /// houses, with its territory's status effects, which this server does not run (none).
    fn resident_data(&mut self, entity: Entity, number: u64) {
        let Some(mut territories) = self.world.get::<Player>(entity).map(|player| {
            player
                .travel
                .saved
                .homes
                .iter()
                .map(|home| home.record.territory)
                .collect::<Vec<_>>()
        }) else {
            return;
        };
        territories.sort_unstable();
        territories.dedup();
        let territories = territories
            .into_iter()
            .map(|territory| {
                (
                    territory,
                    TerritoryResidentData {
                        territory_actor: [0; RAW_ID_LEN],
                        status_effects: Vec::new(),
                    },
                )
            })
            .collect();
        self.send_travel(
            entity,
            &[ServerMessage::Travel(TravelServerMsg::ResidentData {
                header: header(component::PLAYER_HOUSING, number),
                territories,
            })],
        );
    }

    /// Player `number` resets the fast travel cooldown of its home on `plot` (1998) for its
    /// azoth: the cooldown ends now (retail sends no answer but the housing state).
    fn reset_cooldown(&mut self, entity: Entity, number: u64, plot: &PlotRef) {
        let unix_ms = self.unix_ms();
        let rules = &self.content.travel;
        let Some((left_ms, cooldown_ms)) =
            self.world.get_mut::<Player>(entity).and_then(|mut player| {
                let home = player.travel.named_home(plot)?;
                let cooldown_ms = rules.house_type_of_crc(home.record.house_type)?.cooldown_ms;
                Some((
                    home.record.fast_travel_ready_ms.saturating_sub(unix_ms),
                    cooldown_ms,
                ))
            })
        else {
            return;
        };
        if left_ms == 0 {
            return;
        }
        let azoth = rules.housing.reset_cost(left_ms, cooldown_ms);
        if !self.spend_azoth(entity, azoth) {
            tracing::info!(
                player = number,
                azoth,
                "home cooldown reset refused: too little azoth"
            );
            return;
        }
        if let Some(mut player) = self.world.get_mut::<Player>(entity)
            && let Some(home) = player.travel.home_mut(&plot.id)
        {
            home.record.fast_travel_ready_ms = unix_ms;
            player.travel.due.housing = true;
            player.travel.due.homes = true;
        }
        tracing::info!(player = number, azoth, "home cooldown reset");
    }

    /// The home of the house `entity` is in, when it owns it.
    fn owned_home_inside(&self, entity: Entity) -> Option<[u8; RAW_ID_LEN]> {
        let player = self.world.get::<Player>(entity)?;
        let plot = player.travel.inside?;
        player.travel.home(&plot).map(|_| plot)
    }

    /// Player `number` places `item` (a client item index) in the home it is in: the item leaves
    /// its bag, at the next index above the home's items (retail: 24, then 25). Refused for an
    /// item that is not furniture or not in the bag, and in a full house.
    fn place_item(&mut self, entity: Entity, number: u64, item: u32, placement: &ItemPlacement) {
        let plot = self.owned_home_inside(entity);
        let rules = &self.content.travel;
        let furniture = rules.furniture(item);
        let (result, index) = match plot.and_then(|plot| {
            let mut player = self.world.get_mut::<Player>(entity)?;
            let max_items = player.travel.home(&plot).map_or(usize::MAX, |home| {
                rules
                    .house_type_of_crc(home.record.house_type)
                    .map_or(usize::MAX, |house_type| {
                        let points = bonus_points_of(&player, home.record.territory, HouseItems);
                        let more = usize::try_from(HouseItems.whole_total(points)).unwrap_or(0);
                        house_type.max_items.saturating_add(more)
                    })
            });
            let Some(furniture) = furniture else {
                return Some((DECORATION_INVALID_ITEM_ID, u16::MAX));
            };
            let home = player.travel.home(&plot)?;
            let index = match home.items.iter().map(|placed| placed.index).max() {
                Some(top) => top.checked_add(1),
                None => Some(0),
            };
            let (Some(index), true) = (index, home.items.len() < max_items) else {
                return Some((DECORATION_ITEM_ID_EXCEEDED, u16::MAX));
            };
            let taken = player
                .gear
                .as_mut()
                .is_some_and(|gear| gear.take(&furniture.item_id, 1, ItemReason::Housing));
            if !taken {
                return Some((DECORATION_INVALID_ITEM_ID, u16::MAX));
            }
            let [x, y, z] = placement.position;
            let home = player.travel.home_mut(&plot)?;
            home.items.push(HousingItem {
                index,
                item,
                position: StoredPoint::of(Point { x, y, z }),
                rotation: rotation_bits(placement),
            });
            Some((DECORATION_SUCCESS, index))
        }) {
            Some(done) => done,
            None => (DECORATION_NOT_OWNER, u16::MAX),
        };
        tracing::info!(
            player = number,
            item,
            furniture = furniture.is_some(),
            inside = plot.is_some(),
            result,
            index,
            "house item placed"
        );
        self.send_travel(
            entity,
            &[ServerMessage::Travel(TravelServerMsg::PlaceItemResult {
                header: header(component::PLAYER_HOUSING, number),
                result,
                index,
            })],
        );
    }

    /// Gives the furniture `items` back to the bag of player `number`.
    fn refund_furniture(&mut self, number: u64, items: &[HousingItem], now_ms: u64) {
        let refund: Vec<(String, u32)> = items
            .iter()
            .filter_map(|placed| self.content.travel.furniture(placed.item))
            .map(|furniture| (furniture.item_id.clone(), 1))
            .collect();
        if !refund.is_empty() {
            self.give_loot(number, refund, ItemReason::Housing, now_ms);
        }
    }

    /// Player `number` picks every placed piece of furniture of the home it is in up (5490):
    /// they go back to its bag.
    fn remove_all_furniture(&mut self, entity: Entity, number: u64, now_ms: u64) {
        let Some(plot) = self.owned_home_inside(entity) else {
            return;
        };
        let items = self
            .world
            .get_mut::<Player>(entity)
            .and_then(|mut player| {
                let home = player.travel.home_mut(&plot)?;
                Some(std::mem::take(&mut home.items))
            })
            .unwrap_or_default();
        self.refund_furniture(number, &items, now_ms);
    }

    /// What player `entity` places with `placement` (2236): the camp of its `Camping` rank's
    /// tier, of the blueprint the placement names (the default camp of the tier when it names
    /// none), in a territory that allows camps, of a skin it may use, with a slice. Its costs
    /// need not be in the bag: the build takes them as they come (the client's
    /// `ui_insufficientStructureMaterials`: "You don't have enough resources to complete this
    /// structure. You can place the plan now and acquire more resources later.").
    fn camp_placement(
        &self,
        entity: Entity,
        placement: &StructurePlacement,
    ) -> Result<CampPlacement, CampRefusal> {
        let player = self.world.get::<Player>(entity).ok_or(CampRefusal::Dead)?;
        if self
            .world
            .get::<Vitals>(entity)
            .is_none_or(|vitals| vitals.health.is_dead())
        {
            return Err(CampRefusal::Dead);
        }
        let tier = u32::from(
            player
                .masteries
                .rank(&self.content.progression, CAMPING_PROGRESSION),
        );
        if tier == 0 {
            return Err(CampRefusal::Rank);
        }
        if !self.camp_allowed_where(player) {
            return Err(CampRefusal::Territory);
        }
        let camps = &self.content.camps;
        let named = camps
            .blueprint_of_crc(placement.skin)
            .or_else(|| camps.blueprint(&default_camp(tier)))
            .ok_or(CampRefusal::Blueprint)?;
        let blueprint = camps.placed(named, player.pvp_flagged);
        if let Some(skin) = camps.skin_of(blueprint) {
            let achieved = skin
                .required_achievement
                .as_deref()
                .is_none_or(|achievement| {
                    player
                        .flow
                        .has_achievement(&self.achievement_rules, achievement)
                });
            if !skin.enabled || !achieved {
                return Err(CampRefusal::Skin);
            }
        }
        if self.content.camp_slices.get(&blueprint.id).is_none() {
            return Err(CampRefusal::Slice);
        }
        let [x, y, z] = placement.position;
        Ok(CampPlacement {
            blueprint: blueprint.id.clone(),
            position: Position { x, y, z },
            rotation: placement.rotation,
            tier,
        })
    }

    /// What player `entity` needs to place and build a camp at `at`, as a `!questplan` names it
    /// ([`SimWorld::camp_placement`] of a placement with no skin there): the skin to send, the
    /// slice asset and the costs of the camp the server would build, else the refusal's game
    /// master line.
    pub(super) fn camp_for_plan(
        &self,
        entity: Entity,
        at: Position,
    ) -> Result<CampPlan, &'static str> {
        let placement = StructurePlacement {
            position: [at.x, at.y, at.z],
            rotation: NO_ROTATION,
            skin: NO_CAMP_SKIN,
            structure: [0; RAW_ID_LEN],
            owner: [0; RAW_ID_LEN],
            socket: 0,
            value: 0,
            flag: false,
        };
        let camp = self
            .camp_placement(entity, &placement)
            .map_err(CampRefusal::gm_line)?;
        let slice = self
            .content
            .camp_slices
            .get(&camp.blueprint)
            .ok_or_else(|| CampRefusal::Slice.gm_line())?;
        Ok(CampPlan {
            skin: NO_CAMP_SKIN,
            asset: slice.asset,
            costs: self.content.structure_costs.of(&camp.blueprint).to_vec(),
        })
    }

    /// Whether `player` stands where a camp may go: in no area that forbids camps (the points of
    /// interest: `CanPlaceCamp` false), and in an area or a zone that allows them, the zones of
    /// its areas and its last known zone among them. A player in no area and no zone (a level
    /// with no territory areas, [`crate::territory_map`]) is where its client allows the camp:
    /// the client checks the place itself before it asks (Inferred: its own
    /// `ui_camping_error_*` texts, such as "Cannot camp in landmarks").
    fn camp_allowed_where(&self, player: &Player) -> bool {
        if player.territories.is_empty() && player.last_zone.is_none() {
            return true;
        }
        let rules = &self.content.travel;
        let charting = &self.content.charting;
        let areas: Vec<u32> = player
            .territories
            .iter()
            .map(|area| u32::from(*area))
            .collect();
        let in_forbidden_area = areas
            .iter()
            .any(|area| !rules.is_territory(*area) && !rules.can_place_camp(*area));
        let zones = areas
            .iter()
            .filter_map(|area| charting.territory_of(*area))
            .chain(player.last_zone);
        !in_forbidden_area
            && areas
                .iter()
                .copied()
                .chain(zones)
                .any(|territory| rules.can_place_camp(territory))
    }

    /// Player `number` places its camp (2236, [`SimWorld::camp_placement`]): a former camp goes
    /// (6760), the camp stands in the world unbuilt and its build starts ([`super::camps`]: its
    /// costs leave the bag as the owner builds it, and its `BindCamp` game event fires once it
    /// is built). Answered by 441, and by 5361 once the camp's group reached the client; a
    /// refusal changes nothing.
    fn place_camp(
        &mut self,
        entity: Entity,
        number: u64,
        placement: &StructurePlacement,
        now_ms: u64,
    ) {
        let unix_ms = self.unix_ms();
        let placed = self.camp_placement(entity, placement);
        tracing::info!(player = number, ?placed, "camp placement");
        if let Err(refusal) = placed
            && let Some(connection) = self
                .world
                .get::<Player>(entity)
                .filter(|player| player.game_master)
                .map(|player| player.connection.clone())
        {
            self.answer_gm_chat(&connection, vec![refusal.gm_line().to_owned()]);
        }
        let had_camp = self.world.get::<Player>(entity).is_some_and(|player| {
            player.travel.camp.is_some() || player.travel.saved.placed_camp.is_some()
        });
        let mut answers = Vec::new();
        if let Ok(camp) = &placed {
            let costs = self.content.structure_costs.of(&camp.blueprint).to_vec();
            self.despawn_camp(entity);
            if had_camp {
                answers.push(ServerMessage::Travel(TravelServerMsg::DemolishCamp {
                    header: header(component::CAMPING, number),
                }));
            }
            let spawned = self.spawn_camp(entity, camp, false);
            if let Some(mut player) = self.world.get_mut::<Player>(entity) {
                player.travel.camp = spawned;
                player.travel.camp_lost_ms = None;
                player.travel.saved.placed_camp = Some(PlacedCamp {
                    position: stored(camp.position),
                    tier: u8::try_from(camp.tier).unwrap_or(u8::MAX),
                    placed_ms: unix_ms,
                    rotation: camp.rotation.map(f32::to_bits),
                    blueprint: nw_formats::objectstream::lowercase_crc32(&camp.blueprint),
                });
                player.travel.due.camping = true;
                player.travel.due.homes = true;
            }
            if spawned.is_some() {
                self.start_camp_build(entity, &costs, now_ms);
            }
        }
        answers.push(ServerMessage::Travel(TravelServerMsg::PlacementResults {
            header: header(BUILDER_COMPONENT, number),
            result: if placed.is_ok() {
                PLACEMENT_PLACED
            } else {
                PLACEMENT_REFUSED
            },
            value: PLACEMENT_VALUE,
        }));
        self.send_travel(entity, &answers);
    }

    /// Where player `entity`, dead at `died_at`, respawns at its own home point `point`: its
    /// camp's respawn point, when it died within [`CAMP_RESPAWN_RANGE_M`] of it, or one of its
    /// houses.
    pub(super) fn own_spawn_point(
        &self,
        entity: Entity,
        point: u64,
        died_at: Position,
    ) -> Option<[f32; 3]> {
        let travel = &self.world.get::<Player>(entity)?.travel;
        if let Some(camp) = travel.camp.filter(|camp| camp.facet() == point) {
            let Position { x, y, z } = camp.spawn_point;
            return (camp.spawn_point.distance(died_at) <= CAMP_RESPAWN_RANGE_M)
                .then_some([x, y, z]);
        }
        travel
            .saved
            .homes
            .iter()
            .find(|home| home_ref(home).facet == point)
            .map(|home| {
                let Point { x, y, z } = home.position.point();
                [x, y, z]
            })
    }

    /// Player `number` moves item `index` of the home it is in.
    fn move_item(&mut self, entity: Entity, number: u64, index: u16, placement: &ItemPlacement) {
        let result = self.change_item(entity, index, |items| {
            let item = items.iter_mut().find(|placed| placed.index == index)?;
            let [x, y, z] = placement.position;
            item.position = StoredPoint::of(Point { x, y, z });
            item.rotation = rotation_bits(placement);
            Some(())
        });
        self.send_travel(
            entity,
            &[ServerMessage::Travel(TravelServerMsg::MoveItemResult {
                header: header(component::PLAYER_HOUSING, number),
                result,
                index,
            })],
        );
    }

    /// Player `number` picks item `index` of the home it is in up: it goes back to the bag.
    fn remove_item(&mut self, entity: Entity, number: u64, index: u16, now_ms: u64) {
        let mut removed = None;
        let result = self.change_item(entity, index, |items| {
            let at = items.iter().position(|placed| placed.index == index)?;
            removed = Some(items.remove(at));
            Some(())
        });
        if let Some(placed) = removed {
            self.refund_furniture(number, &[placed], now_ms);
        }
        self.send_travel(
            entity,
            &[ServerMessage::Travel(TravelServerMsg::RemoveItemResult {
                header: header(component::PLAYER_HOUSING, number),
                result,
                index,
            })],
        );
    }

    /// Changes the items of the home `entity` is in with `change`: the decoration result.
    fn change_item(
        &mut self,
        entity: Entity,
        index: u16,
        change: impl FnOnce(&mut Vec<HousingItem>) -> Option<()>,
    ) -> u8 {
        let Some(plot) = self.owned_home_inside(entity) else {
            return DECORATION_NOT_OWNER;
        };
        let changed = self
            .world
            .get_mut::<Player>(entity)
            .and_then(|mut player| {
                let home = player.travel.home_mut(&plot)?;
                change(&mut home.items)
            })
            .is_some();
        if changed {
            DECORATION_SUCCESS
        } else {
            tracing::info!(index, "housing item not found");
            DECORATION_INVALID_ITEM_ID
        }
    }
}

/// The housing state of `travel` at `unix_ms` with the furniture of `rules`: retail's channeling
/// flag alone without a house; with houses, the purchase flag and the owned houses (each with
/// its trophies and decoration score, [`house_decoration`]); inside a house, the plot and the
/// house entity, and in another player's house its owner.
fn housing_state(travel: &TravelState, rules: &TravelRules, unix_ms: u64) -> PlayerHousingState {
    let homes = &travel.saved.homes;
    let houses = homes
        .iter()
        .map(|home| (home, house_decoration(home, rules, unix_ms)))
        .map(|(home, decoration)| OwnedHouse {
            plot: home_ref(home),
            house_data: HouseDataRef {
                id: home.record.house_data,
                facet: home.record.house_data_facet,
            },
            position: {
                let Point { x, y, z } = home.position.point();
                [x, y, z]
            },
            taxes_due_ns: unix_ms_ns(home.record.taxes_due_ms),
            purchased_ns: unix_ms_ns(home.purchased_ms),
            territory: home.record.territory,
            buff_items_active: decoration.active,
            trophies: decoration.trophies,
            decoration_score: decoration.score,
            flag: HOUSE_HANDSHAKE,
            handshake: HOUSE_HANDSHAKE,
            fast_travel_ready_ns: unix_ms_ns(home.record.fast_travel_ready_ms),
            house_type: home.record.house_type,
        })
        .collect::<Vec<_>>();
    let owned = !houses.is_empty();
    let visit = travel.inside.and(travel.houses.visit());
    let inside = match visit {
        Some(visit) => Some((visit.plot_facet, visit.house_data_facet)),
        None => travel
            .inside
            .and_then(|plot| travel.home(&plot))
            .map(|home| (home_ref(home).facet, home.record.house_data_facet)),
    };
    // A visitor without a house of its own is phased too (Inferred: no capture shows one).
    let phased = owned || travel.houses.visit().is_some();
    PlayerHousingState {
        has_purchased_house: owned.then_some(true),
        owned_houses: owned.then_some(FullList {
            version: Some(travel.houses_version),
            elements: houses,
        }),
        last_house_request_response: owned.then_some(NO_HOUSE_RESPONSE),
        is_within_a_plot: phased.then_some(inside.is_some()),
        is_fast_travel_channeling: Some(travel.channel.is_some()),
        phased_plot: phased.then_some(inside.map_or(NO_PHASED_ENTITY, |(plot, _)| plot)),
        phased_house_data: phased.then_some(inside.map_or(NO_PHASED_ENTITY, |(_, data)| {
            if data == 0 { NO_PHASED_ENTITY } else { data }
        })),
        phased_owner: visit.map(|visit| visit.owner.clone()),
        debug_data: None,
    }
}

/// The start beach of a player that finished the objectives `done` and runs `active`: the beach
/// whose first quest it holds or finished ([`StartBeach::objective`]).
fn start_beach(done: &[String], active: &[super::ActiveQuest]) -> Option<StartBeach> {
    done.iter()
        .map(String::as_str)
        .chain(active.iter().map(|quest| quest.def.id.as_str()))
        .find_map(StartBeach::of_objective)
}

/// The home points of `travel`: its bound inn, else the watchtower of its start beach `beach`,
/// its houses, its camp's respawn point, the spirit
/// shrines and crow's nests it charted (`shrines`) and the towns and outposts it has been in. The
/// state names no used point ([`PlayerHomeState::home_point_id`]): a named inn starts its 900 s
/// recall cooldown again in the client at each send (live 2026-11-08: the end was the login's
/// time sync plus 900 s, and the recall stayed grey), and retail never names an inn.
fn home_state(
    travel: &TravelState,
    rules: &TravelRules,
    shrines: &[ShrinePoint],
    beach: Option<StartBeach>,
) -> PlayerHomeState {
    if let Some(reached) = travel.dungeon_point {
        return dungeon_home_state(travel.homes_version, reached);
    }
    let saved = &travel.saved;
    let point =
        |entity: u64, name: Vec<u8>, position: [f32; 3], cooldown_ns, cooldown_end_ns, kind| {
            HomePoint {
                entity: entity_ref(entity),
                name,
                position,
                cooldown_ns,
                cooldown_end_ns,
                kind,
                flag: false,
                extra: 0,
                id: home_point_id(entity, SINGLE_POINT),
                index: SINGLE_POINT,
            }
        };
    let inn = saved.inn.and_then(|inn| {
        // An inn's name (`@NN_InnName`) is retail's for its point; the level data does not carry
        // it ([`crate::retail_home_points::INN_POINTS`]).
        let position = rules.spawn_point(inn)?;
        Some(point(
            inn,
            crate::retail_home_points::inn_name(position)
                .map(|name| name.as_bytes().to_vec())
                .unwrap_or_default(),
            position,
            rules.inn_cooldown_ms.saturating_mul(NS_PER_MS),
            inn_cooldown_end_ns(saved.inn_recalled_ms, rules.inn_cooldown_ms),
            home_point_kind::INN,
        ))
    });
    // Retail sent the watchtower point from the first open-world arrival and never after the
    // inn check-in (Inferred: the inn takes its place).
    let watchtower = beach.filter(|_| saved.inn.is_none()).map(|beach| {
        point(
            beach.home_entity(),
            beach.home_name().as_bytes().to_vec(),
            beach.home_position(),
            BEACH_POINT_COOLDOWN_MS.saturating_mul(NS_PER_MS),
            inn_cooldown_end_ns(saved.inn_recalled_ms, BEACH_POINT_COOLDOWN_MS),
            home_point_kind::STARTING_BEACH,
        )
    });
    let houses = saved.homes.iter().map(|home| {
        let Point { x, y, z } = home.position.point();
        point(
            home_ref(home).facet,
            HOUSE_POINT_NAME.to_vec(),
            [x, y, z],
            0,
            unix_ms_ns(home.record.fast_travel_ready_ms),
            home_point_kind::HOUSE,
        )
    });
    let camp = travel.camp.zip(saved.placed_camp).map(|(camp, placed)| {
        let Position { x, y, z } = camp.spawn_point;
        HomePoint {
            entity: PlotRef {
                id: camp.gde_ref,
                // The third id of retail's camp element (`40124f2ca3b07621` in `Hivecamp`) is of
                // unknown meaning.
                ..entity_ref(camp.facet())
            },
            ..point(
                camp.facet(),
                format!("@CampT{}_MasterName", placed.tier).into_bytes(),
                [x, y, z],
                CAMP_COOLDOWN_NS,
                0,
                home_point_kind::CAMP,
            )
        }
    });
    // Retail sends a shrine's point with the name `@ui_spirit_shrine`, a crow's nest's with none,
    // and neither with a cooldown.
    let shrines = shrines.iter().map(|shrine| {
        let name = if shrine.crows_nest {
            Vec::new()
        } else {
            SPIRIT_SHRINE_POINT_NAME.to_vec()
        };
        point(
            shrine.entity,
            name,
            shrine.position,
            0,
            0,
            home_point_kind::SPIRIT_SHRINE,
        )
    });
    let towns = rules
        .visited_town_points(&saved.visited_towns)
        .into_iter()
        .map(|town| {
            point(
                town.entity,
                TOWN_POINT_NAME.to_vec(),
                town.position,
                town.cooldown_ns,
                0,
                home_point_kind::TOWN,
            )
        });
    PlayerHomeState {
        home_points: Some(FullList {
            version: Some(travel.homes_version),
            elements: inn
                .into_iter()
                .chain(watchtower)
                .chain(houses)
                .chain(camp)
                .chain(shrines)
                .chain(towns)
                .collect(),
        }),
        home_point_id: None,
    }
}

/// The end of the inn recall cooldown, Unix ns ([`HomePoint::cooldown_end_ns`]), after a recall
/// at Unix ms `recalled_ms` with a cooldown of `cooldown_ms`; 0 when it never recalled.
const fn inn_cooldown_end_ns(recalled_ms: u64, cooldown_ms: u64) -> u64 {
    if recalled_ms == 0 {
        return 0;
    }
    unix_ms_ns(recalled_ms.saturating_add(cooldown_ms))
}

/// Whether `player` waits for the own states of a server move (a fast travel's or an unstuck's
/// arrival): its handoff waits until they are out, so the sim that moved it sends them.
pub(super) fn moved_by_server(player: &Player) -> bool {
    player.moved || player.teleport_step.is_some()
}

fn fast_travel_failed(header: FacetHeader) -> TravelServerMsg {
    TravelServerMsg::FastTravelFailed { header }
}

fn fast_travel_completed(header: FacetHeader) -> TravelServerMsg {
    TravelServerMsg::FastTravelCompleted { header }
}

/// The cooldown left at `unix_ms` of a cooldown that ends at `ready_ms`, in nanoseconds:
/// negative once it ended, as retail sends it.
fn cooldown_left_ns(ready_ms: u64, unix_ms: u64) -> i64 {
    let ready_ns = i128::from(ready_ms) * i128::from(NS_PER_MS);
    let now_ns = i128::from(unix_ms) * i128::from(NS_PER_MS);
    i64::try_from(ready_ns - now_ns).unwrap_or(if ready_ns > now_ns {
        i64::MAX
    } else {
        i64::MIN
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use nw_content::achievements::AchievementIndexes;
    use nw_content::gameplay_config::TravelKeys;
    use nw_content::starter::StarterKits;
    use nw_formats::objectstream::lowercase_crc32;
    use nw_messages::travel::LandmarkRef;
    use nw_messages::{InputPosition, InteractionValidatedMsg};
    use nw_world::travel_slices::{HousingPlot, PlotPoint, PlotWalls, Teleporter};

    use super::*;
    use crate::player_content::PlayerContent;
    use crate::travel_rules::{Furniture, HouseType, TravelLandmark, TravelRules};
    use crate::world::level_flow::AchievementRules;
    use crate::world::tests::{NOW, connection, join, messages_to, tick, world_with_spawns};
    use nw_content::progression::{Mastery, Progression, ProgressionSource};

    const PLAYER: u64 = 7;
    const START_X: f32 = 100.0;
    /// The retail shrine type of 3713 and a shrine of the test level.
    const SHRINE_TYPE: u8 = 27;
    const SHRINE_TERRITORY: u16 = 20_422;
    const SHRINE: [f32; 3] = [500.0, 10.0, 60.0];
    /// How far from the shrine the client's 3713 position lies (the largest offset of 406
    /// retail shrine travels; the level radius of a shrine is 0 m).
    const CLIENT_OFFSET_M: f32 = 3.4;
    /// An area no landmark of the test level has.
    const UNKNOWN_AREA: u16 = 40_282;
    /// A discoverable territory of the test level and its achievement.
    const HIDDEN_TERRITORY: u16 = 40_406;
    const DISCOVERED: &str = "Discovered_40406";
    const DISCOVERED_BIT: u32 = 3;
    /// The retail channel and unstuck timings (rules without keys).
    const CHANNEL_MS: u64 = 10_000;
    const UNSTUCK_DELAY_MS: u64 = 10_000;
    const UNSTUCK_COOLDOWN_NS: i64 = 120_000_000_000;
    /// A plot's raw id (retail form: 8 id bytes, 8 zero bytes).
    const PLOT: [u8; RAW_ID_LEN] = [
        0xc7, 0x37, 0x66, 0xcd, 0xa0, 0x43, 0x41, 0x6a, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    /// A respawn camp's facet entity (retail NH-MSQ-1 bind, a respawn point of the captures).
    const CAMP: u64 = 16_695_474_225_659_806_323;
    /// An inn spawn point's facet entity (retail S8 check-in) and its place in the test level.
    const INN: u64 = 17_680_737_194_352_937_251;
    const INN_AT: [f32; 3] = [700.0, 10.0, 60.0];
    /// The retail inn recall cooldown.
    const INN_COOLDOWN_MS: u64 = 900_000;
    /// How far in front of the innkeeper a retail inn recall lands.
    const INN_LANDING_FORWARD_M: f32 = 3.0;
    /// Where the test player stands, and the plot there.
    const HERE: [f32; 3] = [START_X, 10.0, 50.0];
    /// The test plot's places inside and outside its house: its door faces +x.
    const HOUSE_ENTER: [f32; 3] = [START_X + 4.0, 10.0, 51.0];
    const HOUSE_ENTER_YAW: f32 = -1.5;
    const HOUSE_EXIT: [f32; 3] = [START_X + 8.0, 10.0, 50.0];
    /// The test house's walls: around the enter place, not the exit place, [`HERE`] or the
    /// test door's east side.
    const HOUSE_WALLS: [[f32; 2]; 4] = [
        [START_X + 3.0, 8.0],
        [START_X + 6.0, 8.0],
        [START_X + 6.0, 12.0],
        [START_X + 3.0, 12.0],
    ];
    /// A territory that allows camps and houses (the Hive house plot's).
    const TERRITORY: u16 = 16;
    /// `HouseTypeTier2`: its cost and its fast travel cooldown.
    const TIER_2: &str = "HouseTypeTier2";
    const TIER_2_COST: u64 = 1_000_000;
    const TIER_2_COOLDOWN_MS: u64 = 180 * 60_000;
    /// A bed (retail 3277 item 45982), its catalog index in the test content and its points.
    const BED: &str = "House_HousingItem_Bed_Settler_Bed02_C";
    const BED_INDEX: u32 = 1;
    const BED_POINTS: f64 = 0.12;
    /// A teleporter capital (the MB watchtower GUID) and where it goes.
    const TELEPORTER_GUID: &str = "f6593b66-abc3-7460-7a4d-5afaeb8b2620";
    const TELEPORTER_ID: u64 = 0x8c14_619c_4048_5243;
    const TELEPORTER_TO: [f32; 3] = [3_473.92, 6_723.95, 86.13];
    const TELEPORTER_YAW: f32 = -1.571;
    const TELEPORTER_DELAY_MS: u64 = 1_000;
    /// The teleporter capital's place: by the player's start.
    const TELEPORTER_AT: [f32; 3] = [START_X + 5.0, 10.0, 50.0];
    /// A retail camp placement's skin (`campskin_egyptian02_a`).
    const CAMP_SKIN: u32 = 0xbff6_8c5c;
    /// The azoth cap (`Azoth_Currency` rank 0 `MaximumInfluence`, content bundle 25810808), the
    /// test player's balance (less than a home cooldown reset costs) and the retail fast travel
    /// costs to another territory and within the player's.
    const AZOTH_CAP: i64 = 2_500;
    const START_AZOTH: u32 = 50;
    const AZOTH_TO_ANOTHER_TERRITORY: u32 = 20;
    const AZOTH_WITHIN_THE_TERRITORY: u32 = 10;

    fn world() -> SimWorld {
        let mut world = world_with_spawns(Vec::new());
        let mut travel = TravelRules::build(
            vec![TravelLandmark {
                landmark_type: SHRINE_TYPE,
                position: SHRINE,
                areas: vec![TERRITORY, SHRINE_TERRITORY, HIDDEN_TERRITORY],
                territory: Some(u32::from(TERRITORY)),
            }],
            HashMap::from([(u32::from(HIDDEN_TERRITORY), DISCOVERED.to_owned())]),
            HashMap::from([(INN, INN_AT), (TELEPORTER_ID, TELEPORTER_AT)]),
            None,
            TravelKeys::default(),
        )
        .with_housing(
            vec![HouseType {
                id: TIER_2.to_owned(),
                crc: lowercase_crc32(TIER_2),
                cost: TIER_2_COST,
                cooldown_ms: TIER_2_COOLDOWN_MS,
                max_items: 2,
            }],
            &[HousingPlot {
                id: id_of_raw(&PLOT),
                slice: "slices/housing/plots/test/city_house_address_001".to_owned(),
                position: HERE,
                house_type: TIER_2.to_owned(),
                enter: Some(PlotPoint {
                    position: HOUSE_ENTER,
                    yaw_rad: HOUSE_ENTER_YAW,
                }),
                exit: Some(PlotPoint {
                    position: HOUSE_EXIT,
                    yaw_rad: 0.0,
                }),
                walls: vec![PlotWalls {
                    corners: HOUSE_WALLS.to_vec(),
                    floor: 49.0,
                    height: 6.0,
                }],
            }],
            HashMap::from([(
                BED_INDEX,
                Furniture {
                    item_id: BED.to_owned(),
                    ranking_points: BED_POINTS,
                    duplicate_limit: None,
                    trophy_effect: None,
                },
            )]),
        )
        .with_teleporters(&[Teleporter {
            capital: TELEPORTER_GUID.to_owned(),
            destination: TELEPORTER_TO,
            yaw_rad: TELEPORTER_YAW,
            channel: 1,
        }])
        .with_camp_territories([u32::from(TERRITORY)])
        .with_territories([u32::from(TERRITORY)]);
        travel.housing.level_reqs = vec![1, 1];
        world.content = Arc::new(PlayerContent {
            travel,
            kits: StarterKits::default().with_housing([(BED.to_owned(), Some(1))]),
            progression: Progression::default().with_progressions([ProgressionSource {
                id: AZOTH_PROGRESSION.to_owned(),
                max_level: 0,
                auto_rank_up: false,
                ranks: vec![(0, AZOTH_CAP)],
            }]),
            ..PlayerContent::default()
        });
        world.achievement_rules = AchievementRules::of(
            &AchievementIndexes::build([(DISCOVERED.to_owned(), DISCOVERED_BIT)]),
            &[],
        );
        join(&mut world, PLAYER, START_X);
        set_azoth(&mut world, START_AZOTH);
        world
    }

    fn azoth_currency(world: &SimWorld) -> Mastery {
        world
            .content
            .progression
            .categorical(AZOTH_PROGRESSION)
            .cloned()
            .expect("azoth")
    }

    fn set_azoth(world: &mut SimWorld, azoth: u32) {
        let currency = azoth_currency(world);
        let entity = entity(world);
        world
            .world
            .get_mut::<Player>(entity)
            .expect("player")
            .masteries
            .set(&currency, azoth);
    }

    fn azoth(world: &mut SimWorld) -> u32 {
        let currency = azoth_currency(world);
        let entity = entity(world);
        world
            .world
            .get::<Player>(entity)
            .expect("player")
            .masteries
            .experience(&currency)
    }

    fn entity(world: &mut SimWorld) -> Entity {
        world.player_by_number(PLAYER).expect("player")
    }

    fn body(world: &mut SimWorld) -> Position {
        let entity = entity(world);
        world
            .world
            .get::<Body>(entity)
            .expect("body")
            .motion
            .position()
    }

    /// Places the player at `at` at `now_ms`, as a walk there.
    fn stand_at(world: &mut SimWorld, [x, y, z]: [f32; 3], now_ms: u64) {
        let entity = entity(world);
        world.place_player(entity, Position { x, y, z }, None, Placement::Stand, now_ms);
    }

    fn call(world: &mut SimWorld, call: TravelClientMsg, now_ms: u64) {
        world.travel_call(&connection(PLAYER), call, now_ms);
    }

    /// A 3713 to the shrine landmark of area `territory`, from a position off the shrine as
    /// retail's are.
    fn landmark(territory: u16) -> TravelClientMsg {
        TravelClientMsg::FastTravelLandmark {
            header: header(component::PLAYER_HOUSING, PLAYER),
            landmark: LandmarkRef {
                territory,
                landmark_type: SHRINE_TYPE,
                position: [SHRINE[0] + CLIENT_OFFSET_M, SHRINE[1], 0.0],
            },
        }
    }

    /// The travel messages of one tick at `now_ms`: the travel answers, the loading screens and
    /// the interaction answers.
    fn answers(world: &mut SimWorld, now_ms: u64) -> Vec<ServerMessage> {
        messages_to(&tick(world, now_ms).messages, PLAYER)
            .into_iter()
            .filter(|message| {
                matches!(
                    message,
                    ServerMessage::Travel(_)
                        | ServerMessage::TeleportWithLoadingScreen(_)
                        | ServerMessage::InteractionValidated(_)
                )
            })
            .collect()
    }

    /// The interactor states the player's next bundle carries: whether it may interact.
    fn interactions(world: &mut SimWorld) -> Vec<bool> {
        let entity = entity(world);
        world
            .world
            .get::<Player>(entity)
            .expect("player")
            .extra_members
            .iter()
            .filter_map(|member| match member.state {
                MemberState::Interactor(state) => state.enabled,
                _ => None,
            })
            .collect()
    }

    fn travel_answers(world: &mut SimWorld, now_ms: u64) -> Vec<TravelServerMsg> {
        answers(world, now_ms)
            .into_iter()
            .filter_map(|message| match message {
                ServerMessage::Travel(answer) => Some(answer),
                _ => None,
            })
            .collect()
    }

    fn position_record(x: f32) -> InputRecord {
        InputRecord {
            bit_7: InputPosition::from_metres(x, 10.0, 50.0),
            ..InputRecord::default()
        }
    }

    fn request(kind: u8, target_entity: u64) -> InteractionRequest {
        InteractionRequest {
            target: PLOT,
            target_entity,
            interaction: 1,
            kind,
            gatherable: None,
        }
    }

    fn validated(messages: &[ServerMessage]) -> Vec<(u8, u8)> {
        messages
            .iter()
            .filter_map(|message| match message {
                ServerMessage::InteractionValidated(InteractionValidatedMsg {
                    kind,
                    status,
                    ..
                }) => Some((*kind, *status)),
                _ => None,
            })
            .collect()
    }

    /// The channel is the fact the lists' `FastTravel` reads (`IfFastTravelTeleporting`): it
    /// holds from the call to the move.
    #[test]
    fn a_fast_travel_channels_then_moves_the_player_after_the_loading_screen() {
        let channels = |world: &SimWorld, entity| {
            world
                .world
                .get::<Player>(entity)
                .expect("player")
                .travel
                .fast_travel_channels()
        };
        let mut world = world();
        call(&mut world, landmark(SHRINE_TERRITORY), NOW);
        let entity = entity(&mut world);
        assert!(channels(&world, entity), "the channel kneels as an unstuck");
        assert_eq!(
            travel_answers(&mut world, NOW + CHANNEL_MS - 1),
            [TravelServerMsg::UnstuckAccepted {
                header: header(component::UNSTUCK, PLAYER),
                delay_ns: CHANNEL_MS * NS_PER_MS,
            }],
            "the client kneels for an unstuck's accept over the channel"
        );
        assert!(
            (body(&mut world).x - START_X).abs() < f32::EPSILON,
            "still channels"
        );
        let messages = answers(&mut world, NOW + CHANNEL_MS);
        assert!(matches!(
            messages.as_slice(),
            [
                ServerMessage::Travel(TravelServerMsg::UnstuckCompleted { .. }),
                ServerMessage::TeleportWithLoadingScreen(TeleportWithLoadingScreenMsg {
                    flag: true,
                    ..
                }),
                ServerMessage::Travel(TravelServerMsg::FastTravelCompleted { .. })
            ]
        ));
        let at = body(&mut world);
        assert_eq!([at.x, at.y], [SHRINE[0], SHRINE[1]], "at the shrine");
        assert!(!channels(&world, entity), "the move ends the channel");
        assert!(moved_by_server(
            world.world.get::<Player>(entity).expect("player")
        ));
        assert!(
            world
                .world
                .get::<Player>(entity)
                .expect("player")
                .last_grounded
                .is_none_or(|grounded| [grounded.x, grounded.y] == [SHRINE[0], SHRINE[1]]),
            "a move back goes to the shrine, not to where the travel started"
        );
    }

    #[test]
    fn a_movement_key_or_a_cancel_ends_the_channel_with_3042() {
        use crate::world::tests::{running, standing};
        let mut world = world();
        call(&mut world, landmark(SHRINE_TERRITORY), NOW);
        assert_eq!(
            interactions(&mut world),
            [false],
            "no interaction while it kneels"
        );
        world.travel_input(
            &connection(PLAYER),
            &[InputRecord::of_controls(1, &running(), &standing())],
        );
        assert_eq!(
            interactions(&mut world),
            [false, true],
            "the end lets it interact again"
        );
        assert!(matches!(
            travel_answers(&mut world, NOW + 2).as_slice(),
            [
                TravelServerMsg::UnstuckAccepted { .. },
                TravelServerMsg::UnstuckCompleted { .. },
                TravelServerMsg::FastTravelFailed { .. }
            ]
        ));
        assert!(travel_answers(&mut world, NOW + CHANNEL_MS).is_empty());
        call(&mut world, landmark(SHRINE_TERRITORY), NOW + CHANNEL_MS);
        call(
            &mut world,
            TravelClientMsg::CancelFastTravel {
                header: header(component::PLAYER_HOUSING, PLAYER),
            },
            NOW + CHANNEL_MS + 1,
        );
        assert!(matches!(
            travel_answers(&mut world, NOW + CHANNEL_MS + 2).as_slice(),
            [
                TravelServerMsg::UnstuckAccepted { .. },
                TravelServerMsg::UnstuckCompleted { .. },
                TravelServerMsg::FastTravelFailed { .. }
            ]
        ));
    }

    #[test]
    fn a_landmark_travel_takes_retails_20_azoth_or_10_within_the_territory() {
        let mut world = world();
        let travel = |world: &mut SimWorld, now_ms: u64| {
            call(world, landmark(SHRINE_TERRITORY), now_ms);
            answers(world, now_ms + CHANNEL_MS)
        };
        assert!(matches!(
            travel(&mut world, NOW).as_slice(),
            [
                ServerMessage::Travel(TravelServerMsg::UnstuckAccepted { .. }),
                ServerMessage::Travel(TravelServerMsg::UnstuckCompleted { .. }),
                ServerMessage::TeleportWithLoadingScreen(_),
                ServerMessage::Travel(TravelServerMsg::FastTravelCompleted { .. })
            ]
        ));
        assert_eq!(azoth(&mut world), START_AZOTH - AZOTH_TO_ANOTHER_TERRITORY);
        let entity = entity(&mut world);
        world.territory_changed(entity, TERRITORY, true);
        travel(&mut world, NOW + 2 * CHANNEL_MS);
        assert_eq!(
            azoth(&mut world),
            START_AZOTH - AZOTH_TO_ANOTHER_TERRITORY - AZOTH_WITHIN_THE_TERRITORY,
            "half within the player's territory"
        );
        // Less azoth than the cost: refused at the end of the channel, nothing taken.
        let short = AZOTH_WITHIN_THE_TERRITORY - 1;
        set_azoth(&mut world, short);
        world.place_player(
            entity,
            Position {
                x: START_X,
                y: HERE[1],
                z: HERE[2],
            },
            None,
            Placement::Stand,
            NOW + 4 * CHANNEL_MS,
        );
        assert!(matches!(
            travel(&mut world, NOW + 4 * CHANNEL_MS).as_slice(),
            [
                ServerMessage::Travel(TravelServerMsg::UnstuckAccepted { .. }),
                ServerMessage::Travel(TravelServerMsg::UnstuckCompleted { .. }),
                ServerMessage::Travel(TravelServerMsg::FastTravelFailed { .. })
            ]
        ));
        assert_eq!(azoth(&mut world), short);
        assert!(
            (body(&mut world).x - START_X).abs() < f32::EPSILON,
            "not moved"
        );
    }

    #[test]
    fn an_unknown_landmark_or_an_undiscovered_territory_is_refused_until_discovered() {
        let mut world = world();
        call(&mut world, landmark(UNKNOWN_AREA), NOW);
        assert!(matches!(
            travel_answers(&mut world, NOW + 1).as_slice(),
            [TravelServerMsg::FastTravelFailed { .. }]
        ));
        call(&mut world, landmark(HIDDEN_TERRITORY), NOW + 2);
        assert!(matches!(
            travel_answers(&mut world, NOW + 3).as_slice(),
            [TravelServerMsg::FastTravelFailed { .. }]
        ));
        let entity = entity(&mut world);
        world.discover_territory(entity, HIDDEN_TERRITORY);
        call(&mut world, landmark(HIDDEN_TERRITORY), NOW + 4);
        assert!(
            matches!(
                travel_answers(&mut world, NOW + 5).as_slice(),
                [TravelServerMsg::UnstuckAccepted { .. }]
            ),
            "channels"
        );
        let progression = world.departures()[0].progression.clone().expect("saved");
        assert!(progression.achievements.contains(&DISCOVERED_BIT));
    }

    #[test]
    fn a_discoverable_shrine_is_discovered_in_its_radius_and_charted_in_its_polygon() {
        use crate::charting::ChartRules;
        use crate::territory_map::TerritoryMap;
        use crate::territory_map::tests::square;
        /// The test level's discoverable territory as a shrine with a chart (retail 40293,
        /// 40295 and 40183 were charted at an entry after their discovery).
        const CHARTED: &str = "Charted_40406";
        const CHARTED_BIT: u32 = 4;
        /// The shrine's square and its discovery radius, east of the player.
        const SHRINE_HALF_M: f32 = 10.0;
        const SHRINE_RADIUS_M: f32 = 60.0;
        const SHRINE_EAST_M: f32 = 40.0;
        let mut world = world();
        let start = body(&mut world);
        let shrine = Position {
            x: start.x + SHRINE_EAST_M,
            ..start
        };
        let mut content = (*world.content).clone();
        content.charting =
            ChartRules::build([(u32::from(HIDDEN_TERRITORY), CHARTED.to_owned())], [], &[]);
        content.territory_map = TerritoryMap::build(
            vec![square(
                HIDDEN_TERRITORY,
                [shrine.x, shrine.y, shrine.z],
                SHRINE_HALF_M,
            )],
            [(HIDDEN_TERRITORY, SHRINE_RADIUS_M)],
        );
        world.content = Arc::new(content);
        world.achievement_rules = AchievementRules::of(
            &AchievementIndexes::build([
                (DISCOVERED.to_owned(), DISCOVERED_BIT),
                (CHARTED.to_owned(), CHARTED_BIT),
            ]),
            &[],
        );
        let entity = entity(&mut world);
        let known = |world: &SimWorld| {
            let player = world.world.get::<Player>(entity).expect("player");
            let has = |id| player.flow.has_achievement(&world.achievement_rules, id);
            (has(DISCOVERED), has(CHARTED))
        };
        world.tick_territories(NOW);
        assert_eq!(
            known(&world),
            (true, false),
            "the radius discovers it, outside its polygon"
        );
        world.place_player(entity, shrine, None, Placement::Stand, NOW + 1);
        world.tick_territories(NOW + 1);
        assert_eq!(known(&world), (true, true), "its polygon charts it");
    }

    #[test]
    fn the_first_entry_into_a_chartable_area_gives_retails_550_experience() {
        use nw_content::progression::{Progression, ProgressionSource};
        use nw_content::rewards::{EventGrant, EventGrants, Reward, Rewards};

        use crate::charting::{ChartRules, RANK_UP_EVENT, TerritoryExperience};

        /// Retail Windsward, its start beach and the chart's achievement and bit.
        const WINDSWARD: u16 = 6;
        const BEACH: u16 = 9011;
        const BEACH_CHARTED: &str = "starterbeach_9011_charted";
        const CHARTED_BIT: u32 = 842;
        /// Content bundle 25810808: standing rank 0 and 1 caps, rank 1's `XPReward`, the
        /// events' `UniversalExpAmount`, `Chart_Location`'s standing, Windsward's modifiers.
        const STANDING_CAPS: [(i64, i64); 2] = [(0, 150), (1, 375)];
        const RANK_ONE_REWARD: i64 = 100;
        const CHART_PER_AMOUNT: u32 = 2;
        const RANK_UP_PER_AMOUNT: u32 = 1;
        const CHART_STANDING: f64 = 50.0;
        const WINDSWARD_EXPERIENCE: TerritoryExperience = TerritoryExperience {
            chart_amount: 75,
            standing_modifier: 1.25,
        };
        /// The retail remote config's multipliers.
        const CHARACTER_MULTIPLIER: f64 = 2.0;
        const STANDING_MULTIPLIER: f64 = 3.0;
        /// Retail newchar 2026-09-18: 120 after the tutorial, 670 after the chart.
        const TUTORIAL_EXPERIENCE: u32 = 120;
        const CHART_GAIN: u32 = 550;

        let mut world = world_with_spawns(Vec::new());
        let standing_id = WINDSWARD.to_string();
        let lists = [vec![WINDSWARD, BEACH]];
        let mut content = PlayerContent {
            charting: ChartRules::build(
                [(u32::from(BEACH), BEACH_CHARTED.to_owned())],
                [(u32::from(WINDSWARD), WINDSWARD_EXPERIENCE)],
                &lists,
            ),
            progression: Progression::default()
                .with_progressions([ProgressionSource {
                    id: standing_id.clone(),
                    max_level: 300,
                    auto_rank_up: true,
                    ranks: STANDING_CAPS.to_vec(),
                }])
                .with_rank_rewards([(standing_id.clone(), 1, RANK_ONE_REWARD)]),
            rewards: Rewards::build([
                (
                    CHART_EVENT.to_owned(),
                    Reward {
                        experience: CHART_PER_AMOUNT,
                        ..Reward::default()
                    },
                ),
                (
                    RANK_UP_EVENT.to_owned(),
                    Reward {
                        experience: RANK_UP_PER_AMOUNT,
                        ..Reward::default()
                    },
                ),
            ]),
            event_grants: EventGrants::build([(
                CHART_EVENT.to_owned(),
                EventGrant {
                    territory_standing: CHART_STANDING,
                    ..EventGrant::default()
                },
            )]),
            ..PlayerContent::default()
        };
        content.gameplay.xp.character = CHARACTER_MULTIPLIER;
        content.gameplay.xp.progression = [(standing_id.clone(), STANDING_MULTIPLIER)].into();
        world.content = Arc::new(content);
        world.achievement_rules = AchievementRules::of(
            &AchievementIndexes::build([(BEACH_CHARTED.to_owned(), CHARTED_BIT)]),
            &[],
        );
        join(&mut world, PLAYER, START_X);
        let entity = entity(&mut world);
        world
            .world
            .get_mut::<Player>(entity)
            .expect("player")
            .experience = TUTORIAL_EXPERIENCE;
        let state = |world: &SimWorld| {
            let player = world.world.get::<Player>(entity).expect("player");
            let standing = world
                .content
                .progression
                .categorical(&standing_id)
                .map(|mastery| player.masteries.experience(mastery));
            let charted = player
                .flow
                .has_achievement(&world.achievement_rules, BEACH_CHARTED);
            (player.experience, standing, charted)
        };
        for at in [NOW, NOW + 1] {
            world.territory_changed(entity, BEACH, true);
            world.chart_area(entity, PLAYER, BEACH, at);
            assert_eq!(
                state(&world),
                (TUTORIAL_EXPERIENCE + CHART_GAIN, Some(150), true),
                "(75 x 2 + 100 x 1.25 x 1) x 2, standing rank 1; the second entry gives nothing"
            );
        }
    }

    #[test]
    fn an_unstuck_waits_moves_to_the_oldest_breadcrumb_and_starts_its_cooldown() {
        let mut world = world();
        let unstuck = || TravelClientMsg::Unstuck {
            header: header(component::UNSTUCK, PLAYER),
        };
        call(&mut world, unstuck(), NOW);
        assert!(matches!(
            travel_answers(&mut world, NOW + 1).as_slice(),
            [TravelServerMsg::UnstuckDenied {
                reason: UnstuckDenial::NoBreadcrumbs,
                ..
            }]
        ));
        let entity = entity(&mut world);
        let first = Position {
            x: START_X,
            y: 10.0,
            z: 50.0,
        };
        let later = Position {
            x: START_X + 30.0,
            ..first
        };
        for (at, now_ms) in [(first, NOW + 2), (later, NOW + 3)] {
            world
                .world
                .get_mut::<Player>(entity)
                .expect("player")
                .last_grounded = Some(at);
            tick(&mut world, now_ms);
        }
        call(&mut world, unstuck(), NOW + 4);
        assert_eq!(
            travel_answers(&mut world, NOW + 5),
            [TravelServerMsg::UnstuckAccepted {
                header: header(component::UNSTUCK, PLAYER),
                delay_ns: UNSTUCK_DELAY_MS * NS_PER_MS,
            }]
        );
        call(&mut world, unstuck(), NOW + 6);
        assert!(matches!(
            travel_answers(&mut world, NOW + 7).as_slice(),
            [TravelServerMsg::UnstuckDenied {
                reason: UnstuckDenial::RequestAlreadyActive,
                ..
            }]
        ));
        assert!(matches!(
            travel_answers(&mut world, NOW + 4 + UNSTUCK_DELAY_MS).as_slice(),
            [TravelServerMsg::UnstuckCompleted { .. }]
        ));
        assert_eq!(
            body(&mut world),
            Position {
                z: first.z + UNSTUCK_LIFT_M,
                ..first
            },
            "over the oldest breadcrumb"
        );
        call(&mut world, unstuck(), NOW + 5 + UNSTUCK_DELAY_MS);
        assert_eq!(
            travel_answers(&mut world, NOW + 6 + UNSTUCK_DELAY_MS),
            [TravelServerMsg::UnstuckDenied {
                header: header(component::UNSTUCK, PLAYER),
                reason: UnstuckDenial::OnCooldown,
                cooldown_ns: UNSTUCK_COOLDOWN_NS,
            }]
        );
        let saved = world.departures()[0].progression.clone().expect("saved");
        assert!(saved.travel.unstuck_ready_ms > 0, "the cooldown is saved");
    }

    /// The wait is the fact the lists' `Unstuck_Teleport` reads (`IfUnstuckTeleporting`): it
    /// holds from the accept to the move, and no interaction runs meanwhile.
    #[test]
    fn an_accepted_unstuck_kneels_until_the_move_stands_it_up() {
        /// After the own card.
        const AFTER_CARD_MS: u64 = NOW + crate::world::OWN_CARD_DELAY_MS;
        let waits = |world: &SimWorld, entity| {
            world
                .world
                .get::<Player>(entity)
                .expect("player")
                .travel
                .unstuck_due()
        };
        let mut world = world();
        let entity = entity(&mut world);
        let first = Position {
            x: START_X,
            y: 10.0,
            z: 50.0,
        };
        let later = Position {
            x: START_X + 30.0,
            ..first
        };
        for (at, now_ms) in [(first, AFTER_CARD_MS), (later, AFTER_CARD_MS + 1)] {
            world
                .world
                .get_mut::<Player>(entity)
                .expect("player")
                .last_grounded = Some(at);
            tick(&mut world, now_ms);
        }
        let unstuck = TravelClientMsg::Unstuck {
            header: header(component::UNSTUCK, PLAYER),
        };
        call(&mut world, unstuck, AFTER_CARD_MS + 2);
        assert!(waits(&world, entity), "the wait kneels");
        assert_eq!(
            interactions(&mut world),
            [false],
            "no interaction while it kneels"
        );
        assert!(matches!(
            travel_answers(&mut world, AFTER_CARD_MS + 3).as_slice(),
            [TravelServerMsg::UnstuckAccepted { .. }]
        ));
        // The tick at the wait's end moves it (the unstuck test above); here the move alone.
        world.complete_unstuck(entity, PLAYER, Some(first), AFTER_CARD_MS + 4);
        assert_eq!(
            interactions(&mut world),
            [true],
            "the move lets it interact again"
        );
        assert!(!waits(&world, entity), "the move stands it up");
    }

    /// The wait is the fact the lists' `Unstuck_Teleport` reads (`IfUnstuckTeleporting`): the
    /// runner starts its kneel, and the next own state carries the kneel's sequence that retail
    /// sent for an unstuck (`15=b247`).
    #[test]
    fn an_unstuck_wait_starts_the_lists_kneel_in_the_own_state() {
        let sequences = own_sequences_while(|travel, _, due_ms| {
            travel.unstuck_due_ms = Some(due_ms);
        });
        assert!(
            sequences.contains(&KNEEL_SEQUENCE_BYTES.to_vec()),
            "the kneel's sequence: {sequences:?}"
        );
    }

    /// The channel is the fact the lists' `FastTravel` reads (`IfFastTravelTeleporting`): its
    /// fragment plays the unstuck's kneel ([`nw_sim_core::cage_runner`]'s played fragments), as
    /// the server sent it before the runner (the user's call of 2026-11-08), not the retail
    /// `FastTravel` sequence (wire `05`) that did not play live.
    #[test]
    fn a_fast_travel_channel_plays_the_unstuck_s_kneel_in_the_own_state() {
        let sequences = own_sequences_while(|travel, at, due_ms| {
            travel.channel = Some(Channel {
                to: at,
                facing: None,
                due_ms,
                purpose: Purpose::Inn,
            });
        });
        assert!(
            sequences.contains(&KNEEL_SEQUENCE_BYTES.to_vec()),
            "the kneel's sequence: {sequences:?}"
        );
        assert!(
            !sequences.contains(&FAST_TRAVEL_SEQUENCE_BYTES.to_vec()),
            "not the retail fast travel sequence: {sequences:?}"
        );
    }

    /// The kneel's sequence on the wire (retail unstuck `15=b247`).
    const KNEEL_SEQUENCE_BYTES: [u8; 2] = [0xb2, 0x47];
    /// The retail `FastTravel` sequence on the wire (`15=05`).
    const FAST_TRAVEL_SEQUENCE_BYTES: [u8; 1] = [0x05];

    /// The own `slayerSequenceId` children of a standing player's own states over ten records,
    /// after `start` set its travel state (its position, and the time the wait ends).
    fn own_sequences_while(start: impl FnOnce(&mut TravelState, Position, u64)) -> Vec<Vec<u8>> {
        own_run_while(&crate::world::tests::standing(), start).0
    }

    /// The own `slayerSequenceId` children of a player's own states over ten records with the
    /// keys `controls` held, after `start` set its travel state (its position, and the time the
    /// wait ends), and how far its body moved.
    fn own_run_while(
        controls: &nw_messages::ClientControls,
        start: impl FnOnce(&mut TravelState, Position, u64),
    ) -> (Vec<Vec<u8>>, f32) {
        use crate::world::tests::{alc_children, camera_record, runner_world, states_of};
        /// The own `slayerSequenceId` child.
        const SEQUENCE_CHILD: usize = 15;
        const FIRST: u16 = 40;
        const RECORDS: u16 = 10;
        const FRAME_MS: u64 = 33;
        const WAIT_MS: u64 = 10_000;
        let mut world = runner_world();
        join(&mut world, 1, 0.0);
        let a = connection(1);
        let entity = world.by_connection[&a];
        let at = world
            .world
            .get::<Body>(entity)
            .expect("body")
            .motion
            .position();
        let view = nw_messages::LookDir {
            yaw: 0.0,
            pitch: 0.3,
        };
        start(
            &mut world
                .world
                .get_mut::<Player>(entity)
                .expect("player")
                .travel,
            at,
            NOW + WAIT_MS,
        );
        let mut now = NOW;
        let mut sequences = Vec::new();
        for counter in FIRST..FIRST + RECORDS {
            let record = camera_record(counter, at, view, [0.0; 2], controls, controls);
            let _ = world.move_from_input(&a, &[record], now);
            now += FRAME_MS;
            let out = tick(&mut world, now);
            sequences.extend(
                alc_children(&states_of(&world, &out.messages, &a, 1))
                    .into_iter()
                    .filter(|(child, _)| *child == SEQUENCE_CHILD)
                    .map(|(_, bytes)| bytes),
            );
        }
        let end = world
            .world
            .get::<Body>(entity)
            .expect("body")
            .motion
            .position();
        (sequences, (end.x - at.x).hypot(end.y - at.y))
    }

    /// The unstuck's kneel holds the body against the move keys (retail capture `unstuck`: the
    /// four move keys held from 2.8 s to 8.5 s after the request moved the body 0.3 m); with no
    /// wait the same keys run.
    #[test]
    fn an_unstuck_kneel_holds_the_body_against_the_move_keys() {
        /// Ten records of a run from a stand cover more than this.
        const RUN_M: f32 = 0.5;
        /// The kneel moves the body less than this.
        const STILL_M: f32 = 0.01;
        let running = crate::world::tests::running();
        let (_, kneeling_m) = own_run_while(&running, |travel, _, due_ms| {
            travel.unstuck_due_ms = Some(due_ms);
        });
        let (_, free_m) = own_run_while(&running, |_, _, _| {});
        assert!(free_m > RUN_M, "the keys run with no wait: {free_m} m");
        assert!(kneeling_m < STILL_M, "the kneel holds: {kneeling_m} m");
    }

    #[test]
    fn an_inn_cooldown_end_goes_out_as_a_unix_time() {
        /// A recall at 2026-11-08 18:00 UTC, Unix ms.
        const RECALLED_MS: u64 = 1_794_160_800_000;
        /// Its cooldown end: Unix ns, as retail's.
        const END_NS: u64 = (RECALLED_MS + INN_COOLDOWN_MS) * NS_PER_MS;
        assert_eq!(
            inn_cooldown_end_ns(0, INN_COOLDOWN_MS),
            0,
            "a never used inn is ready"
        );
        assert_eq!(
            inn_cooldown_end_ns(RECALLED_MS, INN_COOLDOWN_MS),
            END_NS,
            "the client's wall clock is a Unix clock once it has its session start"
        );
    }

    #[test]
    fn the_cooldown_left_is_negative_once_it_ended() {
        assert_eq!(cooldown_left_ns(1_000, 400), 600 * 1_000_000);
        assert_eq!(cooldown_left_ns(400, 1_000), -600 * 1_000_000);
        assert_eq!(cooldown_left_ns(0, 0), 0);
    }

    #[test]
    fn the_marker_goes_out_as_the_waypoints_state_after_the_card_and_is_saved() {
        let mut world = world();
        let marker = [9_330.3, 2_683.3, 0.0];
        call(
            &mut world,
            TravelClientMsg::SetWaypoint {
                header: header(component::WAYPOINTS, PLAYER),
                position: marker,
            },
            NOW,
        );
        let entity = entity(&mut world);
        world
            .world
            .get_mut::<Player>(entity)
            .expect("player")
            .own_card_sent = false;
        world.tick_travel(NOW + 1);
        assert!(
            world
                .world
                .get::<Player>(entity)
                .expect("player")
                .travel
                .waypoint_due,
            "it waits for the card"
        );
        world
            .world
            .get_mut::<Player>(entity)
            .expect("player")
            .own_card_sent = true;
        world.tick_travel(NOW + 2);
        let player = world.world.get::<Player>(entity).expect("player");
        assert!(player.extra_members.iter().any(|member| {
            member.component == WAYPOINTS_COMPONENT
                && member.state
                    == MemberState::Recorded {
                        class: WAYPOINTS_TYPE_INDEX,
                        body: WaypointsState {
                            waypoint: Some(marker),
                        }
                        .body(),
                    }
        }));
        let saved = player.travel.carried().waypoint.map(|point| point.point());
        assert_eq!(
            saved.map(|point| [point.x, point.y]),
            Some([marker[0], marker[1]])
        );
    }

    #[test]
    fn binding_a_camp_and_an_inn_answers_as_retail_and_keeps_the_respawn_ids() {
        let mut world = world();
        let entity = entity(&mut world);
        assert!(world.travel_interaction(
            entity,
            PLAYER,
            request(kind::BIND_TO_CAMP, CAMP),
            b"@camp",
            NOW
        ));
        let messages = answers(&mut world, NOW + 1);
        assert!(matches!(
            messages.first(),
            Some(ServerMessage::Travel(TravelServerMsg::DemolishCamp { .. }))
        ));
        assert_eq!(validated(&messages), [(kind::BIND_TO_CAMP, ACCEPTED)]);
        assert!(
            world
                .stat_events
                .iter()
                .any(|event| event.game_mode == BIND_CAMP_EVENT),
            "a bind moves a camp step as a built camp does"
        );
        stand_at(&mut world, INN_AT, NOW);
        assert!(world.travel_interaction(
            entity,
            PLAYER,
            request(kind::OPEN_INN, INN),
            b"@inn",
            NOW
        ));
        assert!(world.travel_interaction(
            entity,
            PLAYER,
            request(kind::SET_SPAWN_POINT, INN),
            b"@inn",
            NOW
        ));
        assert_eq!(
            validated(&answers(&mut world, NOW + 2)),
            [
                (kind::OPEN_INN, ACCEPTED),
                (kind::SET_SPAWN_POINT, ACCEPTED)
            ]
        );
        let travel = world.departures()[0]
            .progression
            .clone()
            .expect("saved")
            .travel;
        assert_eq!((travel.camp, travel.inn), (Some(CAMP), Some(INN)));
        assert!(!world.travel_interaction(entity, PLAYER, request(1, 0), b"", NOW));
    }

    /// A level door 1 m west of the player's start whose plane a pass crosses along x (turned
    /// -90 degrees, as the crown chamber door), and the `GdeRef` a use of it names.
    fn door_west_of_the_start(world: &mut SimWorld) -> [u8; RAW_ID_LEN] {
        const DOOR_GUID: &str = "6ba512ee-59e3-4fe7-896b-9d24c2f1932e";
        let half = -std::f32::consts::FRAC_PI_4;
        let position = [START_X - 1.0, 10.0, 50.0];
        let capital = nw_world::records::Capital {
            id: DOOR_GUID.into(),
            position,
            rotation: [0.0, 0.0, half.sin(), half.cos()],
            scale: None,
            slice_name: "door".into(),
            variant_name: None,
            slice_asset_id: String::new(),
        };
        let id = nw_world::capitals::capital_id(DOOR_GUID).expect("an id");
        let doors = nw_content::level_doors::LevelDoors {
            doors: vec![nw_content::level_doors::LevelDoor {
                capital: id,
                position,
                slice: "door".into(),
                components: Vec::new(),
            }],
            ..nw_content::level_doors::LevelDoors::default()
        };
        Arc::make_mut(&mut world.content).level_door_frames =
            nw_world::door_frames::DoorFrames::of_level(&doors, &[capital]);
        nw_messages::entity_ids::gde_ref_of(id)
    }

    #[test]
    fn a_door_use_puts_the_player_on_the_other_side_of_the_door() {
        /// A pause longer than the client's repeats of one press.
        const NEXT_PRESS_MS: u64 = 1_000;
        let mut world = world();
        let entity = entity(&mut world);
        let door = InteractionRequest {
            target: door_west_of_the_start(&mut world),
            ..request(kind::DOOR, 7)
        };
        let west = START_X - 4.0;
        let east = START_X + 2.0;
        world.interact(&connection(PLAYER), door, b"@door", NOW);
        let player = world.world.get::<Player>(entity).expect("player");
        assert!(
            player
                .extra_members
                .contains(&interactor_target(door.target_entity)),
            "the interactor names the door"
        );
        assert_eq!(
            validated(&answers(&mut world, NOW + 1)),
            [(kind::DOOR, ACCEPTED)]
        );
        let landed = body(&mut world);
        assert!(
            (landed.x - west).abs() < 0.01,
            "3 m past the door: {landed:?}"
        );
        assert!((landed.y - 10.0).abs() < 0.01 && (landed.z - 50.0).abs() < 0.01);
        // The client's repeats of the press are no second pass, and its input records carry the
        // camera's place, which moves nobody (live 2026-11-29: the body went to the camera).
        world.interact(&connection(PLAYER), door, b"@door", NOW + 30);
        world.travel_input(&connection(PLAYER), &[position_record(west + 5.0)]);
        assert!((body(&mut world).x - west).abs() < 0.01);
        assert!(validated(&answers(&mut world, NOW + 50)).is_empty());
        // The next press of the same door (the same interaction id) goes back through it.
        world.interact(&connection(PLAYER), door, b"@door", NOW + NEXT_PRESS_MS);
        assert_eq!(
            validated(&answers(&mut world, NOW + NEXT_PRESS_MS + 1)),
            [(kind::DOOR, ACCEPTED)]
        );
        assert!((body(&mut world).x - east).abs() < 0.01);
    }

    #[test]
    fn a_door_without_a_frame_is_accepted_and_moves_nobody() {
        let mut world = world();
        let entity = entity(&mut world);
        assert!(world.travel_interaction(entity, PLAYER, request(kind::DOOR, 0), b"@door", NOW));
        assert_eq!(
            validated(&answers(&mut world, NOW + 1)),
            [(kind::DOOR, ACCEPTED)]
        );
        world.travel_input(&connection(PLAYER), &[position_record(START_X + 5.0)]);
        assert!((body(&mut world).x - START_X).abs() < f32::EPSILON);
    }

    fn housing_call(world: &mut SimWorld, call: fn(FacetHeader) -> TravelClientMsg, now_ms: u64) {
        world.travel_call(
            &connection(PLAYER),
            call(header(component::PLAYER_HOUSING, PLAYER)),
            now_ms,
        );
    }

    fn plot_ref() -> PlotRef {
        PlotRef {
            id: PLOT,
            facet: id_of_raw(&PLOT),
            extra: 0x99ed_e7e1_d5a5_b24d,
        }
    }

    /// Joins the test player in the test territory with `coins` and a bed in its bag, opens
    /// the plot's purchase screen and buys its house; the purchase screen's answers are taken.
    fn home_owner(coins: u64) -> (SimWorld, Entity) {
        let (mut world, entity) = at_purchase_screen(coins);
        travel_answers(&mut world, NOW);
        housing_call(
            &mut world,
            |header| TravelClientMsg::BuyHome { header },
            NOW + 1,
        );
        (world, entity)
    }

    /// Joins the test player in the test territory with `coins` and a bed in its bag, and
    /// opens the plot's purchase screen.
    fn at_purchase_screen(coins: u64) -> (SimWorld, Entity) {
        let mut world = world();
        let entity = entity(&mut world);
        let bed = world.content.kits.item(BED).cloned().expect("bed");
        {
            let mut player = world.world.get_mut::<Player>(entity).expect("player");
            player.coins = coins;
            player.territories = vec![TERRITORY];
            if let Some(gear) = player.gear.as_mut() {
                assert!(gear.add(&bed, 1, ItemReason::GmGive));
            }
        }
        assert!(world.travel_interaction(
            entity,
            PLAYER,
            request(kind::HOUSING_PURCHASE, 0),
            b"@ui_housing",
            NOW
        ));
        (world, entity)
    }

    #[test]
    fn the_purchase_screen_gets_the_plot_s_house_info_at_once() {
        let (mut world, _) = at_purchase_screen(TIER_2_COST);
        let answers = travel_answers(&mut world, NOW);
        let plot_id = id_of_raw(&PLOT);
        assert!(
            matches!(
                answers.as_slice(),
                [TravelServerMsg::HouseInfo { house_score: 0, plot, .. }]
                    if plot.id == PLOT && plot.facet == plot_id
            ),
            "{answers:?}"
        );
    }

    fn bag_count(world: &SimWorld, entity: Entity, item: &str) -> u32 {
        world
            .world
            .get::<Player>(entity)
            .and_then(|player| player.gear.as_ref())
            .map_or(0, |gear| gear.bag_count(item))
    }

    #[test]
    fn a_home_costs_its_type_and_names_its_type_taxes_and_house_info() {
        let (mut world, entity) = home_owner(TIER_2_COST);
        let messages = travel_answers(&mut world, NOW + 2);
        assert!(matches!(
            messages.as_slice(),
            [TravelServerMsg::HouseInfo { house_score: 0, .. }]
        ));
        let player = world.world.get::<Player>(entity).expect("player");
        assert_eq!(player.coins, 0, "the house cost its type's price");
        let home = &player.travel.saved.homes[0];
        assert_eq!(
            (home.record.house_type, home.record.territory),
            (lowercase_crc32(TIER_2), TERRITORY)
        );
        assert!(home.record.taxes_due_ms > home.purchased_ms);
        // A second house in the same territory is refused; so is one without the coins.
        let (mut poor, poor_entity) = home_owner(TIER_2_COST - 1);
        travel_answers(&mut poor, NOW + 2);
        assert!(
            poor.world
                .get::<Player>(poor_entity)
                .expect("player")
                .travel
                .saved
                .homes
                .is_empty()
        );
        housing_call(
            &mut world,
            |header| TravelClientMsg::TaxesDue {
                header,
                plot: plot_ref(),
            },
            NOW + 3,
        );
        housing_call(
            &mut world,
            |header| TravelClientMsg::PayTaxes {
                header,
                plot: plot_ref(),
            },
            NOW + 4,
        );
        housing_call(
            &mut world,
            |header| TravelClientMsg::ResidentData { header },
            NOW + 5,
        );
        let answers = travel_answers(&mut world, NOW + 6);
        let tax = world
            .content
            .travel
            .housing
            .tax(world.content.travel.house_type(0).expect("house type"));
        assert!(matches!(
            answers.as_slice(),
            [
                TravelServerMsg::TaxesDue { amount, .. },
                TravelServerMsg::PayTaxFinished { paid: false, .. },
                TravelServerMsg::ResidentData { territories, .. },
            ] if *amount == tax && territories.len() == 1 && territories[0].0 == TERRITORY
        ));
        let saved = world.departures()[0]
            .progression
            .clone()
            .expect("saved")
            .travel;
        assert_eq!(
            saved.homes[0].record.plot_extra,
            plot_ref().extra,
            "the ids were learnt"
        );
    }

    #[test]
    fn a_property_tax_standing_bonus_cuts_the_taxes_due_in_the_house_s_territory() {
        use nw_content::character_points::territory_pool_crc;
        const POINTS: u16 = 2;
        let (mut world, entity) = home_owner(TIER_2_COST);
        travel_answers(&mut world, NOW + 2);
        let taxes_due = |world: &mut SimWorld, now_ms| {
            housing_call(
                world,
                |header| TravelClientMsg::TaxesDue {
                    header,
                    plot: plot_ref(),
                },
                now_ms,
            );
            match travel_answers(world, now_ms).as_slice() {
                [TravelServerMsg::TaxesDue { amount, .. }] => *amount,
                other => panic!("{other:?}"),
            }
        };
        let full = taxes_due(&mut world, NOW + 3);
        assert!(full > 0);
        {
            let mut player = world.world.get_mut::<Player>(entity).expect("player");
            let pool = territory_pool_crc(&TERRITORY.to_string());
            player.masteries = std::mem::take(&mut player.masteries).with_territory_points(&[(
                pool,
                PropertyTax.crc(),
                POINTS,
            )]);
        }
        let cut = cut_fee(u64::from(full), PropertyTax.total(POINTS));
        assert_eq!(u64::from(taxes_due(&mut world, NOW + 4)), cut);
    }

    /// The house data facet of the test player's first house.
    fn own_house_facet(world: &SimWorld, entity: Entity) -> u64 {
        world
            .world
            .get::<Player>(entity)
            .expect("player")
            .travel
            .homes()[0]
            .record
            .house_data_facet
    }

    /// The test player picks the house of house data facet `facet` in the plot's housing menu
    /// (58, then 544).
    fn enter_from_the_menu(world: &mut SimWorld, entity: Entity, facet: u64, now_ms: u64) {
        assert!(world.travel_interaction(
            entity,
            PLAYER,
            request(kind::HOUSING_ENTER, 0),
            b"@ui_housing",
            now_ms
        ));
        call(
            world,
            TravelClientMsg::EnterPlot {
                header: header(component::PLAYER_HOUSING, PLAYER),
                id: [0; RAW_ID_LEN],
                facet,
            },
            now_ms,
        );
    }

    fn inside(world: &SimWorld, entity: Entity) -> Option<[u8; RAW_ID_LEN]> {
        world
            .world
            .get::<Player>(entity)
            .expect("player")
            .travel
            .inside()
    }

    fn near(found: Position, [x, y, z]: [f32; 3]) -> bool {
        (found.x - x).abs() < 0.01 && (found.y - y).abs() < 0.01 && (found.z - z).abs() < 0.01
    }

    #[test]
    fn a_house_is_entered_by_its_owner_from_the_door_or_the_housing_menu() {
        // Another player's plot: the door's Enter is refused.
        let (mut world, entity) = at_purchase_screen(TIER_2_COST);
        travel_answers(&mut world, NOW);
        assert!(world.travel_interaction(
            entity,
            PLAYER,
            request(kind::HOUSING_QUICK_ENTER, 0),
            b"@ui_housing",
            NOW + 1
        ));
        assert_eq!(
            validated(&answers(&mut world, NOW + 1)),
            [(kind::HOUSING_QUICK_ENTER, INTERACTION_REFUSED)]
        );
        assert_eq!(inside(&world, entity), None, "not its own house");
        // Its own: the door's Enter puts it in at the enter place.
        let (mut world, entity) = home_owner(TIER_2_COST);
        travel_answers(&mut world, NOW + 1);
        assert!(world.travel_interaction(
            entity,
            PLAYER,
            request(kind::HOUSING_QUICK_ENTER, 0),
            b"@ui_housing",
            NOW + 2
        ));
        assert_eq!(
            validated(&answers(&mut world, NOW + 2)),
            [(kind::HOUSING_QUICK_ENTER, ACCEPTED)]
        );
        assert_eq!(inside(&world, entity), Some(PLOT), "in through the door");
        assert!(near(body(&mut world), HOUSE_ENTER), "at the enter place");
        // The housing HUD's Leave key names no plot: it still leaves.
        call(
            &mut world,
            TravelClientMsg::ExitPlot {
                header: header(component::PLAYER_HOUSING, PLAYER),
                plot: PlotRef {
                    id: [0; RAW_ID_LEN],
                    facet: 0xffff_ffff_0000_0000,
                    extra: 0,
                },
            },
            NOW + 3,
        );
        assert_eq!(inside(&world, entity), None);
        assert!(near(body(&mut world), HOUSE_EXIT), "at the exit place");
        // Another player's house (a facet the player has no house of) is refused.
        enter_from_the_menu(&mut world, entity, 0x1234, NOW + 3);
        assert_eq!(inside(&world, entity), None);
        assert!(
            travel_answers(&mut world, NOW + 3)
                .iter()
                .any(|answer| matches!(answer, TravelServerMsg::FastTravelFailed { .. }))
        );
        let facet = own_house_facet(&world, entity);
        enter_from_the_menu(&mut world, entity, facet, NOW + 4);
        assert_eq!(inside(&world, entity), Some(PLOT));
        assert!(near(body(&mut world), HOUSE_ENTER), "at the enter place");
    }

    #[test]
    fn a_player_in_its_house_is_put_back_when_it_walks_out_and_leaves_by_the_exit() {
        let (mut world, entity) = home_owner(TIER_2_COST);
        let facet = own_house_facet(&world, entity);
        enter_from_the_menu(&mut world, entity, facet, NOW + 2);
        answers(&mut world, NOW + 2);
        // Out of the door, once the placement settled: back in.
        let later = NOW + 10_000;
        stand_at(
            &mut world,
            [HOUSE_EXIT[0] + 1.0, HOUSE_EXIT[1], HOUSE_EXIT[2]],
            later,
        );
        answers(&mut world, later);
        assert!(near(body(&mut world), HOUSE_ENTER), "put back in");
        assert_eq!(inside(&world, entity), Some(PLOT));
        // A save keeps the exit place.
        let saved = world.departure(entity).expect("departure").position;
        assert!(near(saved, HOUSE_EXIT), "saved outside");
        // The house's exit puts it outside.
        call(
            &mut world,
            TravelClientMsg::ExitPlot {
                header: header(component::PLAYER_HOUSING, PLAYER),
                plot: plot_ref(),
            },
            later + 1,
        );
        assert_eq!(inside(&world, entity), None);
        assert!(near(body(&mut world), HOUSE_EXIT), "at the exit place");
        // Outside, a walk anywhere stays where it is.
        let away = [HOUSE_EXIT[0] + 2.0, HOUSE_EXIT[1], HOUSE_EXIT[2]];
        stand_at(&mut world, away, later + 20_000);
        answers(&mut world, later + 20_000);
        assert!(near(body(&mut world), away));
    }

    #[test]
    fn a_player_who_walks_into_a_house_from_the_open_world_is_put_out_at_its_exit() {
        let (mut world, entity) = at_purchase_screen(TIER_2_COST);
        answers(&mut world, NOW);
        let walked_in = [START_X + 4.0, 10.0, 50.0];
        stand_at(&mut world, walked_in, NOW + 10_000);
        answers(&mut world, NOW + 10_000);
        assert!(near(body(&mut world), HOUSE_EXIT), "put out at the exit");
        assert_eq!(inside(&world, entity), None);
    }
    #[test]
    fn a_fast_travel_home_lands_in_the_house() {
        let (mut world, entity) = home_owner(TIER_2_COST);
        call(
            &mut world,
            TravelClientMsg::FastTravelHome {
                header: header(component::PLAYER_HOUSING, PLAYER),
                plot: plot_ref(),
            },
            NOW + 2,
        );
        answers(&mut world, NOW + 2 + CHANNEL_MS);
        assert_eq!(inside(&world, entity), Some(PLOT));
        assert!(near(body(&mut world), HOUSE_ENTER), "at the enter place");
        // A fast travel elsewhere ends the stay.
        call(&mut world, landmark(TERRITORY), NOW + 3 + CHANNEL_MS);
        answers(&mut world, NOW + 3 + 2 * CHANNEL_MS);
        assert_eq!(inside(&world, entity), None);
    }

    #[test]
    fn furniture_leaves_the_bag_and_comes_back_and_the_home_cooldown_holds() {
        let (mut world, entity) = home_owner(TIER_2_COST);
        let facet = own_house_facet(&world, entity);
        enter_from_the_menu(&mut world, entity, facet, NOW + 2);
        let had_bed = bag_count(&world, entity, BED);
        let placement = ItemPlacement {
            position: [-0.256, -1.217, 5.754],
            rotation: [0.0, 0.0, 0.967, 0.256],
        };
        let housing_header = header(component::PLAYER_HOUSING, PLAYER);
        call(
            &mut world,
            TravelClientMsg::PlaceItem {
                header: housing_header,
                item: BED_INDEX,
                placement,
                anchor: None,
            },
            NOW + 3,
        );
        let placed = had_bed > 0;
        assert_eq!(bag_count(&world, entity, BED), had_bed.saturating_sub(1));
        call(
            &mut world,
            TravelClientMsg::RemoveItem {
                header: housing_header,
                index: 0,
                anchor: None,
            },
            NOW + 4,
        );
        assert_eq!(bag_count(&world, entity, BED), had_bed);
        let results: Vec<u8> = travel_answers(&mut world, NOW + 5)
            .into_iter()
            .filter_map(|answer| match answer {
                TravelServerMsg::PlaceItemResult { result, .. }
                | TravelServerMsg::RemoveItemResult { result, .. } => Some(result),
                _ => None,
            })
            .collect();
        let expected = if placed {
            [DECORATION_SUCCESS, DECORATION_SUCCESS]
        } else {
            [DECORATION_INVALID_ITEM_ID, DECORATION_INVALID_ITEM_ID]
        };
        assert_eq!(results, expected);
        // A fast travel home starts the type's cooldown; a second one is refused until it ends,
        // and a reset needs azoth the test player does not have.
        let home = || TravelClientMsg::FastTravelHome {
            header: header(component::PLAYER_HOUSING, PLAYER),
            plot: plot_ref(),
        };
        call(&mut world, home(), NOW + 6);
        answers(&mut world, NOW + 6 + CHANNEL_MS);
        let ready = world
            .world
            .get::<Player>(entity)
            .expect("player")
            .travel
            .saved
            .homes[0]
            .record
            .fast_travel_ready_ms;
        assert!(ready > 0, "the cooldown runs");
        call(&mut world, home(), NOW + 7 + CHANNEL_MS);
        assert!(matches!(
            travel_answers(&mut world, NOW + 8 + CHANNEL_MS).as_slice(),
            [TravelServerMsg::FastTravelFailed { .. }]
        ));
        housing_call(
            &mut world,
            |header| TravelClientMsg::ResetCooldown {
                header,
                plot: plot_ref(),
            },
            NOW + 9 + CHANNEL_MS,
        );
        assert_eq!(
            world
                .world
                .get::<Player>(entity)
                .expect("player")
                .travel
                .saved
                .homes[0]
                .record
                .fast_travel_ready_ms,
            ready,
            "no azoth, no reset"
        );
        housing_call(
            &mut world,
            |header| TravelClientMsg::AbandonHome { header },
            NOW + 10 + CHANNEL_MS,
        );
        assert!(
            world
                .world
                .get::<Player>(entity)
                .expect("player")
                .travel
                .saved
                .homes
                .is_empty()
        );
    }

    #[test]
    fn an_inn_recall_goes_to_the_bound_inn_once_per_cooldown() {
        let mut world = world();
        let entity = entity(&mut world);
        let recall = |territory| TravelClientMsg::FastTravelLandmark {
            header: header(component::PLAYER_HOUSING, PLAYER),
            landmark: LandmarkRef {
                territory,
                landmark_type: INN_RESPAWN_LANDMARK,
                position: [INN_AT[0], INN_AT[1], 0.0],
            },
        };
        call(&mut world, recall(TERRITORY), NOW);
        assert!(
            matches!(
                travel_answers(&mut world, NOW + 1).as_slice(),
                [TravelServerMsg::FastTravelFailed { .. }]
            ),
            "no inn bound"
        );
        stand_at(&mut world, INN_AT, NOW + 2);
        assert!(world.travel_interaction(
            entity,
            PLAYER,
            request(kind::SET_SPAWN_POINT, INN),
            b"@inn",
            NOW + 2
        ));
        stand_at(&mut world, HERE, NOW + 2);
        call(&mut world, recall(TERRITORY), NOW + 3);
        answers(&mut world, NOW + 3 + CHANNEL_MS);
        let at = body(&mut world);
        assert_eq!(
            [at.x, at.y],
            [INN_AT[0], INN_AT[1] + INN_LANDING_FORWARD_M],
            "in front of the unturned innkeeper"
        );
        call(&mut world, recall(TERRITORY), NOW + 4 + CHANNEL_MS);
        assert!(matches!(
            travel_answers(&mut world, NOW + 5 + CHANNEL_MS).as_slice(),
            [TravelServerMsg::FastTravelFailed { .. }]
        ));
        let saved = world.departures()[0]
            .progression
            .clone()
            .expect("saved")
            .travel;
        assert!(saved.inn_recalled_ms > 0);
        assert_eq!(world.content.travel.inn_cooldown_ms, INN_COOLDOWN_MS);
    }

    /// Retail (`Make_Characters`): a new character with no inn recalls to its start beach's
    /// watchtower, kind 8 of its home points, and the inn check-in takes the point's place.
    #[test]
    fn a_recall_before_any_inn_goes_to_the_start_beach_watchtower() {
        let mut world = world();
        let entity = entity(&mut world);
        world
            .world
            .get_mut::<Player>(entity)
            .expect("player")
            .done_quests
            .push(StartBeach::MonarchsBluffs.objective().to_owned());
        const BEACH: Option<StartBeach> = Some(StartBeach::MonarchsBluffs);
        let player = world.world.get::<Player>(entity).expect("player");
        let points = home_state(&player.travel, &world.content.travel, &[], BEACH)
            .home_points
            .expect("list")
            .elements;
        assert_eq!(
            (points[0].kind, points[0].position, points[0].cooldown_ns),
            (
                home_point_kind::STARTING_BEACH,
                StartBeach::MonarchsBluffs.home_position(),
                BEACH_POINT_COOLDOWN_MS * NS_PER_MS
            )
        );
        call(
            &mut world,
            TravelClientMsg::FastTravelLandmark {
                header: header(component::PLAYER_HOUSING, PLAYER),
                landmark: LandmarkRef {
                    territory: TERRITORY,
                    landmark_type: INN_RESPAWN_LANDMARK,
                    position: [INN_AT[0], INN_AT[1], 0.0],
                },
            },
            NOW,
        );
        answers(&mut world, NOW + CHANNEL_MS + 1);
        let at = body(&mut world);
        let [x, y, _] = StartBeach::MonarchsBluffs.home_position();
        assert_eq!([at.x, at.y], [x, y], "at the watchtower");
        world
            .world
            .get_mut::<Player>(entity)
            .expect("player")
            .travel
            .saved
            .inn = Some(INN);
        let player = world.world.get::<Player>(entity).expect("player");
        let points = home_state(&player.travel, &world.content.travel, &[], BEACH)
            .home_points
            .expect("list")
            .elements;
        assert!(
            points
                .iter()
                .all(|point| point.kind != home_point_kind::STARTING_BEACH),
            "the inn takes its place"
        );
    }

    #[test]
    fn a_teleporter_and_an_inn_check_in_from_far_away_are_refused() {
        let mut world = world();
        let entity = entity(&mut world);
        stand_at(&mut world, SHRINE, NOW);
        for (kind, capital) in [
            (kind::TELEPORTER, TELEPORTER_ID),
            (kind::SET_SPAWN_POINT, INN),
        ] {
            assert!(world.travel_interaction(entity, PLAYER, request(kind, capital), b"", NOW));
        }
        assert_eq!(
            validated(&answers(&mut world, NOW + 1)),
            [
                (kind::TELEPORTER, INTERACTION_REFUSED),
                (kind::SET_SPAWN_POINT, INTERACTION_REFUSED)
            ]
        );
        answers(&mut world, NOW + TELEPORTER_DELAY_MS);
        let at = body(&mut world);
        assert_eq!([at.x, at.y], [SHRINE[0], SHRINE[1]], "not moved");
        let inn = world
            .world
            .get::<Player>(entity)
            .expect("player")
            .travel
            .saved
            .inn;
        assert_eq!(inn, None, "no inn bound");
    }

    #[test]
    fn a_teleporter_answers_then_moves_the_player_after_its_delay() {
        let mut world = world();
        let entity = entity(&mut world);
        assert!(world.travel_interaction(
            entity,
            PLAYER,
            request(kind::TELEPORTER, TELEPORTER_ID),
            b"@dungeon_reekwater_interact_teleporter",
            NOW
        ));
        assert_eq!(
            validated(&answers(&mut world, NOW + 1)),
            [(kind::TELEPORTER, ACCEPTED)]
        );
        let messages = answers(&mut world, NOW + TELEPORTER_DELAY_MS);
        assert!(matches!(
            messages.as_slice(),
            [
                ServerMessage::TeleportWithLoadingScreen(_),
                ServerMessage::Travel(TravelServerMsg::FastTravelCompleted { .. })
            ]
        ));
        let at = body(&mut world);
        assert_eq!([at.x, at.y], [TELEPORTER_TO[0], TELEPORTER_TO[1]]);
        assert!(world.travel_interaction(
            entity,
            PLAYER,
            request(kind::TELEPORTER, 1),
            b"",
            NOW + TELEPORTER_DELAY_MS
        ));
        assert_eq!(
            validated(&answers(&mut world, NOW + TELEPORTER_DELAY_MS + 1)),
            [(kind::TELEPORTER, INTERACTION_REFUSED)]
        );
    }

    #[test]
    fn a_camp_goes_in_the_last_known_zone_but_not_in_a_point_of_interest() {
        // Live 2026-11-01: the client named only points of interest (La Roussette 30129), never
        // the zone around them, and both camps were refused.
        const SHIPWRECK: u16 = 30_129;
        let mut world = world();
        let entity = entity(&mut world);
        let allowed = |world: &mut SimWorld, areas: Vec<u16>, zone: Option<u32>| {
            let mut player = world.world.get_mut::<Player>(entity).expect("player");
            player.territories = areas;
            player.last_zone = zone;
            let player = world.world.get::<Player>(entity).expect("player");
            world.camp_allowed_where(player)
        };
        // Live 2026-11-15: a client that logged in inside an area named none; it checks the
        // place itself.
        assert!(
            allowed(&mut world, Vec::new(), None),
            "no area named since the arrival"
        );
        let zone = Some(u32::from(TERRITORY));
        assert!(allowed(&mut world, Vec::new(), zone), "the last known zone");
        assert!(
            !allowed(&mut world, vec![SHIPWRECK], zone),
            "inside a point of interest"
        );
        assert!(
            allowed(&mut world, vec![TERRITORY], None),
            "inside the zone"
        );
    }

    #[test]
    fn a_camp_needs_the_camping_rank_and_answers_with_441() {
        let mut world = world();
        let entity = entity(&mut world);
        world
            .world
            .get_mut::<Player>(entity)
            .expect("player")
            .territories = vec![TERRITORY];
        let placement = StructurePlacement {
            position: HERE,
            rotation: [0.0, 0.0, -0.512, 0.859],
            skin: CAMP_SKIN,
            structure: [5; RAW_ID_LEN],
            owner: [6; RAW_ID_LEN],
            socket: u32::MAX,
            value: 50,
            flag: true,
        };
        let call_message = TravelClientMsg::PlaceStructure {
            header: header(BUILDER_COMPONENT, PLAYER),
            placement,
        };
        call(&mut world, call_message, NOW);
        // The test player has no `Camping` rank: refused, nothing placed.
        assert_eq!(
            travel_answers(&mut world, NOW + 1),
            [TravelServerMsg::PlacementResults {
                header: header(BUILDER_COMPONENT, PLAYER),
                result: PLACEMENT_REFUSED,
                value: PLACEMENT_VALUE,
            }]
        );
        assert!(
            world
                .world
                .get::<Player>(entity)
                .expect("player")
                .travel
                .saved
                .placed_camp
                .is_none()
        );
    }

    /// Inside an expedition a respawn point near the player becomes its only home point (kind
    /// 10, as retail's); a death respawns on it and names it as used, with its 30 s cooldown.
    #[test]
    fn an_expedition_respawn_point_is_the_home_point_and_the_respawn_lands_on_it() {
        use super::super::dungeon_respawns::{
            DUNGEON_POINT_COOLDOWN_MS, DUNGEON_POINT_KIND, DUNGEON_POINT_REACH_M,
        };
        use crate::world::tests::{SERVER_TIME, admit_at, settings, slot};
        /// Players the test sim takes.
        const PLAYERS: usize = 4;
        /// The test run's phase.
        const RUN_PHASE: u64 = 3;
        /// The test player.
        const DIVER: u64 = 77;
        const POINT: [f32; 3] = [40.0, 30.0, 5.0];
        let mode = crate::world::instances::tests::trial();
        let map = mode.map.clone();
        let mut settings = settings(PLAYERS, PLAYERS as u32);
        settings.instance_role = true;
        settings.level = nw_messages::LevelSpec::instance(
            &map.folder,
            &map.map_name,
            &map.coatlicue_path,
            map.frame,
        );
        let content = Arc::new(crate::player_content::PlayerContent {
            instances: nw_content::instances::InstanceCatalog::build([mode.clone()]),
            dungeon_landmarks: vec![POINT],
            ..crate::player_content::PlayerContent::default()
        });
        let mut world = SimWorld::new(
            settings,
            crate::login::WorldIds::random(0).expect("ids"),
            Arc::new(nw_sim_core::test_support::NoGround),
            slot("inst-1"),
            crate::combat::tests::test_combat(),
            content,
        );
        let diver = admit_at(DIVER, 0.0, true);
        assert_eq!(
            world.open_instance(
                uuid::Uuid::from_u128(5),
                &mode.id,
                RUN_PHASE,
                vec![diver.character],
                None,
                NOW
            ),
            nw_bus::InstanceOpened::Opened
        );
        world.admit(&diver, NOW, SERVER_TIME).expect("admit");
        let entity = world.player_by_number(DIVER).expect("player");
        world
            .world
            .get_mut::<Vitals>(entity)
            .expect("vitals")
            .spawned = true;
        let near = Position {
            x: POINT[0] + DUNGEON_POINT_REACH_M - 1.0,
            y: POINT[1],
            z: POINT[2],
        };
        world.place_player(entity, near, None, Placement::Drop, NOW);
        world.reach_dungeon_points();
        let player = world.world.get::<Player>(entity).expect("player");
        let homes = home_state(&player.travel, &world.content.travel, &[], None);
        let points = homes.home_points.expect("list").elements;
        assert_eq!(points.len(), 1, "the open world's points are gone");
        assert_eq!(
            (points[0].kind, points[0].position),
            (DUNGEON_POINT_KIND, POINT)
        );
        assert!(homes.home_point_id.is_none(), "not used yet");
        {
            let mut vitals = world.world.get_mut::<Vitals>(entity).expect("vitals");
            let max = vitals.health.max();
            vitals.health.take(max);
            vitals.dead_since_ms = Some(NOW);
        }
        let later = NOW + world.combat.min_respawn_ms;
        let at = world
            .request_respawn(&connection(DIVER), None, later)
            .expect("respawn");
        assert_eq!((at.x, at.y), (POINT[0], POINT[1]));
        let player = world.world.get::<Player>(entity).expect("player");
        let homes = home_state(&player.travel, &world.content.travel, &[], None);
        let point = &homes.home_points.expect("list").elements[0];
        assert_eq!(homes.home_point_id.as_ref(), Some(&point.id));
        assert_eq!(
            point.cooldown_end_ns,
            (world.unix_ms() + DUNGEON_POINT_COOLDOWN_MS) * NS_PER_MS
        );
    }

    #[test]
    fn the_travel_states_go_out_after_the_card_and_list_the_home_points() {
        let mut world = world();
        let entity = entity(&mut world);
        world
            .world
            .get_mut::<Player>(entity)
            .expect("player")
            .own_card_sent = true;
        world
            .world
            .get_mut::<Player>(entity)
            .expect("player")
            .travel
            .saved
            .inn = Some(INN);
        world.tick_travel(NOW + 1);
        let player = world.world.get::<Player>(entity).expect("player");
        let classes: Vec<u64> = player
            .extra_members
            .iter()
            .filter_map(|member| match &member.state {
                MemberState::Recorded { class, .. } => Some(*class),
                _ => None,
            })
            .collect();
        for class in [
            PLAYER_TIME_TYPE_INDEX,
            PLAYER_HOUSING_TYPE_INDEX,
            PLAYER_HOME_TYPE_INDEX,
            CAMPING_TYPE_INDEX,
        ] {
            assert!(classes.contains(&class), "class {class}");
        }
        let homes = home_state(&player.travel, &world.content.travel, &[], None);
        let points = homes.home_points.expect("list").elements;
        assert_eq!(points.len(), 1);
        assert_eq!(
            (points[0].kind, points[0].position, points[0].id.clone()),
            (
                home_point_kind::INN,
                INN_AT,
                home_point_id(INN, SINGLE_POINT)
            )
        );
        assert_eq!(
            homes.home_point_id, None,
            "a named inn starts its recall cooldown again in the client"
        );
        assert_eq!(
            (points[0].cooldown_ns, points[0].cooldown_end_ns),
            (INN_COOLDOWN_MS * NS_PER_MS, 0),
            "a never used inn is ready"
        );
        assert_eq!(
            housing_state(&player.travel, &world.content.travel, 0).is_fast_travel_channeling,
            Some(false)
        );
    }

    #[test]
    fn a_furniture_change_outside_an_owned_home_is_refused() {
        let mut world = world();
        let housing_header = header(component::PLAYER_HOUSING, PLAYER);
        call(
            &mut world,
            TravelClientMsg::RemoveItem {
                header: housing_header,
                index: 0,
                anchor: None,
            },
            NOW,
        );
        assert_eq!(
            travel_answers(&mut world, NOW + 1),
            [TravelServerMsg::RemoveItemResult {
                header: housing_header,
                result: DECORATION_NOT_OWNER,
                index: 0,
            }]
        );
    }

    #[test]
    fn a_saved_travel_state_comes_back_with_its_marker_due() {
        let saved = PlayerTravel {
            waypoint: Some(StoredPoint::of(Point {
                x: 1.0,
                y: 2.0,
                z: 0.0,
            })),
            inn: Some(INN),
            ..PlayerTravel::default()
        };
        let state = TravelState::of(saved.clone(), ListVersions::default());
        assert!(state.waypoint_due);
        assert_eq!(state.carried(), saved);
        assert!(!TravelState::of(PlayerTravel::default(), ListVersions::default()).waypoint_due);
    }

    #[test]
    fn the_lists_of_a_taken_player_go_on_above_the_versions_of_the_sim_before() {
        let carried = ListVersions {
            houses: 7,
            homes: 11,
            ..ListVersions::default()
        };
        let mut world = world();
        let entity = entity(&mut world);
        {
            let mut player = world.world.get_mut::<Player>(entity).expect("player");
            player.travel = TravelState::of(PlayerTravel::default(), carried);
            player.own_card_sent = true;
        }
        world.tick_travel(NOW + 1);
        let sent = world
            .world
            .get::<Player>(entity)
            .expect("player")
            .travel
            .list_versions();
        assert!(
            sent.houses > carried.houses && sent.homes > carried.homes,
            "the client drops a list that is not newer than its own: {sent:?}"
        );
        let joined = TravelState::of(PlayerTravel::default(), ListVersions::default());
        assert_eq!(
            joined.list_versions(),
            ListVersions {
                houses: FIRST_VERSION,
                homes: FIRST_VERSION,
                ..ListVersions::default()
            },
            "a login starts at the first version"
        );
    }

    #[test]
    fn a_charted_shrine_is_a_spirit_shrine_home_point() {
        const SHRINE_ENTITY: u64 = 6_465_088_412_215_028_035;
        const SHRINE_POINT: [f32; 3] = [10_697.668, 7_510.114_7, 304.479_74];
        const CROWS_NEST_ENTITY: u64 = 0x4821_9718_6d17_f7cb;
        let shrine = ShrinePoint {
            entity: SHRINE_ENTITY,
            position: SHRINE_POINT,
            crows_nest: false,
        };
        let crows_nest = ShrinePoint {
            entity: CROWS_NEST_ENTITY,
            crows_nest: true,
            ..shrine
        };
        let state = home_state(
            &TravelState::default(),
            &TravelRules::default(),
            &[shrine, crows_nest],
            None,
        );
        let points = state.home_points.expect("list").elements;
        assert_eq!(points.len(), 2);
        let point = &points[0];
        assert_eq!(point.kind, home_point_kind::SPIRIT_SHRINE);
        assert_eq!(point.name, SPIRIT_SHRINE_POINT_NAME);
        assert_eq!(point.position, SHRINE_POINT);
        assert_eq!((point.cooldown_ns, point.cooldown_end_ns), (0, 0));
        assert_eq!(point.entity.facet, SHRINE_ENTITY);
        assert_eq!(point.id, home_point_id(SHRINE_ENTITY, SINGLE_POINT));
        assert_eq!(state.home_point_id, None, "the state names no used point");
        assert_eq!(points[1].kind, home_point_kind::SPIRIT_SHRINE);
        assert!(
            points[1].name.is_empty(),
            "retail names a crow's nest nothing"
        );
    }

    /// The retail Mountainhome outpost: its territory, its point's entity, position and cooldown.
    const MOUNTAINHOME: u16 = 40_406;
    const MOUNTAINHOME_ENTITY: u64 = 0x3cb2_f251_16d4_ba5b;
    const MOUNTAINHOME_POINT: [f32; 3] = [9_248.369, 9_066.466, 617.107_24];
    const OUTPOST_COOLDOWN_NS: u64 = 30_000_000_000;

    /// Travel rules whose level has the Mountainhome outpost.
    fn town_rules() -> TravelRules {
        TravelRules::build(
            Vec::new(),
            HashMap::new(),
            HashMap::from([(MOUNTAINHOME_ENTITY, MOUNTAINHOME_POINT)]),
            None,
            TravelKeys::default(),
        )
        .with_towns()
    }

    #[test]
    fn a_visited_town_is_a_town_home_point() {
        let state = TravelState::of(
            PlayerTravel {
                visited_towns: vec![MOUNTAINHOME],
                ..PlayerTravel::default()
            },
            ListVersions::default(),
        );
        let points = home_state(&state, &town_rules(), &[], None)
            .home_points
            .expect("list")
            .elements;
        assert_eq!(points.len(), 1);
        let point = &points[0];
        assert_eq!(point.kind, home_point_kind::TOWN);
        assert_eq!(point.name, TOWN_POINT_NAME);
        assert_eq!(point.position, MOUNTAINHOME_POINT);
        assert_eq!(point.cooldown_ns, OUTPOST_COOLDOWN_NS);
        assert_eq!(point.entity.facet, MOUNTAINHOME_ENTITY);
        assert_eq!(point.id, home_point_id(MOUNTAINHOME_ENTITY, SINGLE_POINT));
    }

    #[test]
    fn coming_into_a_town_keeps_it_once_and_sends_the_home_points() {
        use crate::territory_map::TerritoryMap;
        use crate::territory_map::tests::square;
        /// The town's square around the player, and the beach's square east of it.
        const TOWN_HALF_M: f32 = 20.0;
        const BEACH: u16 = 9_011;
        const BEACH_EAST_M: f32 = 100.0;
        let mut world = world();
        let town = body(&mut world);
        let beach = Position {
            x: town.x + BEACH_EAST_M,
            ..town
        };
        let mut content = (*world.content).clone();
        content.travel = town_rules();
        content.territory_map = TerritoryMap::build(
            vec![
                square(MOUNTAINHOME, [town.x, town.y, town.z], TOWN_HALF_M),
                square(BEACH, [beach.x, beach.y, beach.z], TOWN_HALF_M),
            ],
            [],
        );
        world.content = Arc::new(content);
        let entity = entity(&mut world);
        let go = |world: &mut SimWorld, to: Position, now_ms: u64| {
            world.place_player(entity, to, None, Placement::Stand, now_ms);
            world.tick_territories(now_ms);
        };
        let visited = |world: &SimWorld| {
            let player = world.world.get::<Player>(entity).expect("player");
            (
                player.travel.saved.visited_towns.clone(),
                player.travel.due.homes,
            )
        };
        if let Some(mut player) = world.world.get_mut::<Player>(entity) {
            player.travel.due.homes = false;
        }
        world.tick_territories(NOW);
        assert_eq!(visited(&world), (vec![MOUNTAINHOME], true));
        if let Some(mut player) = world.world.get_mut::<Player>(entity) {
            player.travel.due.homes = false;
        }
        go(&mut world, beach, NOW + 1);
        go(&mut world, town, NOW + 2);
        go(&mut world, beach, NOW + 3);
        assert_eq!(
            visited(&world),
            (vec![MOUNTAINHOME], false),
            "a town is kept once, and another territory is no town"
        );
    }

    /// The Strength 150 and 50 threshold effects (build 25810808) lighten mined items in the
    /// bag and raise the encumbrance limit, so a bag over the base limit may still fast travel.
    #[test]
    fn the_strength_thresholds_lighten_ore_and_raise_the_encumbrance_limit() {
        use nw_content::attribute_bonuses::AttributeBonuses;
        use nw_content::character_points::STRENGTH;
        use nw_content::equip_load::EquipLoads;
        use nw_content::generated::{StatusEffectData, Tables};
        use nw_content::status_effects::StatusEffectRules;
        use nw_content::table::Table;

        use crate::world::gear;
        use crate::world::tests::{SERVER_TIME, admit_at};

        const ORE: &str = "OreT1";
        /// `OreT1`'s master `Weight` and `ItemClass` (build 25810808).
        const ORE_WEIGHT: f64 = 2.0;
        const ORE_CLASS: &str = "Resource+Ore";
        const ORE_STACK: u32 = 1_000;
        const ORES: u32 = 10;
        const BASE_LIMIT: f64 = 15.0;
        /// `ATB_Str_Bonus_150_2_Effect` and `ATB_Str_Bonus_50_2_Effect` (build 25810808).
        const LIGHTER: &str = "ATB_Str_Bonus_150_2_Effect";
        const STRONGER: &str = "ATB_Str_Bonus_50_2_Effect";
        const ENCUMBRANCE: i64 = 250;
        /// A threshold every Strength value reaches, so the joined player holds both.
        const ANY_VALUE: u32 = 0;
        let mut world = world_with_spawns(Vec::new());
        let effect = |row: serde_json::Value| -> StatusEffectData {
            serde_json::from_value(row).expect("effect row")
        };
        let mut content = (*world.content).clone();
        content.kits = gear::tests::kits_with_stacks(&[(ORE, ORE_CLASS, Some(ORE_STACK))]);
        content.equip_loads = EquipLoads::new([(ORE, Some(ORE_WEIGHT), None)], [], None)
            .with_classes([(ORE, Some(ORE_CLASS))]);
        content.travel.encumbrance_max = Some(BASE_LIMIT);
        content.status_effects = StatusEffectRules::from_tables(&Tables {
            status_effect_data: vec![Table {
                source_path: String::new(),
                unique_id: String::new(),
                rows: vec![
                    effect(serde_json::json!({
                        "status_id": LIGHTER,
                        "item_class_weight_mods": "Ore=-0.1+Stone=-0.1+Gem=-0.1",
                    })),
                    effect(serde_json::json!({"status_id": STRONGER, "encumbrance": ENCUMBRANCE})),
                ],
            }],
            ..Tables::default()
        });
        let ore = content.kits.item(ORE).cloned().expect("ore");
        world.content = Arc::new(content);
        let mut admit = admit_at(PLAYER, 0.0, true);
        admit.backstory = Some(gear::tests::BACKSTORY.to_owned());
        world.admit(&admit, NOW, SERVER_TIME).expect("admit");
        let entity = entity(&mut world);
        {
            let mut player = world.world.get_mut::<Player>(entity).expect("player");
            assert!(
                player
                    .gear
                    .as_mut()
                    .expect("gear")
                    .add(&ore, ORES, ItemReason::GmGive)
            );
        }
        let full_weight = ORE_WEIGHT * f64::from(ORES);
        assert!((world.bag_load(entity) - full_weight).abs() < 1e-9);
        assert_eq!(world.encumbrance_limit(entity), Some(BASE_LIMIT));
        assert!(world.encumbered(entity), "20 over the base limit 15");
        assert!(
            (world.encumbrance_share(entity) - full_weight / BASE_LIMIT).abs() < 1e-9,
            "the share the action lists weigh"
        );
        let mut content = (*world.content).clone();
        content.attribute_bonuses = AttributeBonuses::build(
            [(
                STRENGTH,
                ANY_VALUE,
                "Str_Bonus_150_2,Str_Bonus_50_2".to_owned(),
            )],
            [],
        )
        .with_equip_effects([
            ("Str_Bonus_150_2".to_owned(), LIGHTER.to_owned()),
            ("Str_Bonus_50_2".to_owned(), STRONGER.to_owned()),
        ]);
        world.content = Arc::new(content);
        assert!((world.bag_load(entity) - full_weight * 0.9).abs() < 1e-9);
        assert_eq!(
            world.encumbrance_limit(entity),
            Some(BASE_LIMIT + 250.0),
            "+25 encumbrance"
        );
        assert!(!world.encumbered(entity));
        assert!(
            (world.encumbrance_share(entity) - full_weight * 0.9 / (BASE_LIMIT + 250.0)).abs()
                < 1e-9
        );
    }

    /// Game VM 2026-11-29 (`sim-1.log`): the rock of the unstuck bug, its floor and the terrain
    /// under it as the level's collision gives them (`groundat` at 7681.40, 3015.18).
    struct Rock;

    impl Ground for Rock {
        fn height_at(&self, _: f32, _: f32) -> Option<f32> {
            /// The terrain under the rock.
            const TERRAIN_Z: f32 = 92.404_69;
            Some(TERRAIN_Z)
        }

        fn floor_at(&self, _: f32, _: f32, z: f32) -> Option<f32> {
            /// The rock's floor.
            const ROCK_Z: f32 = 98.782_99;
            self.height_at(0.0, 0.0)
                .map(|terrain| if z >= ROCK_Z { ROCK_Z } else { terrain })
        }
    }

    #[test]
    fn a_breadcrumb_stands_on_the_floor_not_in_the_air_over_it() {
        // The server's body when it walked over the rock (21:41:25.502Z) and when it jumped.
        let stood = Position {
            x: 7681.401,
            y: 3015.177,
            z: 98.783_19,
        };
        let jumped = Position { z: 100.2, ..stood };
        assert!(on_floor(&Rock, stood));
        assert!(!on_floor(&Rock, jumped), "in the air over the rock");
        assert!(
            on_floor(&nw_sim_core::test_support::NoGround, jumped),
            "no floor data"
        );
    }

    #[test]
    fn breadcrumbs_keep_their_spacing_and_their_count() {
        let mut state = TravelState::default();
        let at = |x: f32| Position { x, y: 0.0, z: 0.0 };
        for x in [0.0, 1.0, 30.0, 60.0, 90.0] {
            state.drop_crumb(at(x), 24.0, 3);
        }
        assert_eq!(state.breadcrumbs, [at(30.0), at(60.0), at(90.0)]);
    }

    /// A player with the `Camping` rank of [`CAMP_TIER`] in the world of [`world`], whose content
    /// has the retail PvP metalfest camp, its costs and a `camp1` recipe.
    mod camp {
        use nw_content::camps::{CampBlueprint, CampRules, CampSkin};
        use nw_content::crafting::{Ingredient, IngredientKind, Recipe, Recipes, StructureCosts};
        use nw_content::progression::{Progression, ProgressionSource};
        use nw_messages::wire::Reader;
        use nw_world::camps::{CampSlice, CampSlices};
        use nw_world::stations::StationSlice;

        use super::*;
        use nw_messages::keyed_list::KeyedList;
        use nw_messages::{
            BUILDER_BUILDING, BUILDER_IDLE, BuildableControllerState, DelayedEventState,
            InteractState,
        };

        use crate::combat::{AttackOutcome, AttackRefusal};
        use crate::world::camps::tests::{
            RETAIL_AT, RETAIL_SPAWN_POINT, SPAWN_POINT_TOLERANCE_M, costs, pvp_slice,
            retail_rotation,
        };
        use crate::world::camps::{
            BUILD_ACCEPT_DELAY_MS, COMMIT_INTERVAL_MS, COMMITTABLE_DELAY_MS, COMPLETION_DELAY_MS,
        };
        use crate::world::crafting::CraftChoice;
        use crate::world::crafting::committed;
        use crate::world::gear;
        use crate::world::slots::Slot;
        use crate::world::tests::{SERVER_TIME, admit_at};

        const CAMPER: u64 = 8;
        const CAMP_TIER: u16 = 5;
        /// `Camping` (`MaxLevel` 5) with a cap of 100 per rank.
        const RANK_CAP: i64 = 100;
        const WOOD: &str = "WoodT1";
        const PVP_CAMP: &str = "CampSkin_MetalFest02_A_PVP";
        const CAMP_SKIN_ID: &str = "CampSkin_MetalFest02_A";
        /// `Hivecamp` 2236 at 1781367544.661 named `CampSkin_MetalFest02_A_PVP`.
        const PVP_CAMP_CRC: u32 = 0x89a7_af2d;
        /// A `camp1` recipe of the test content.
        const RECIPE: &str = "CampTestRecipe";
        /// The interaction kind of a crafting station (`OpenCraftingOption`).
        const CRAFTING_KIND: u8 = 20;
        /// Retail `Hivecamp` 1781367544743: the camping state (1292) of the owner of the new
        /// camp (component, class and body).
        const RETAIL_CAMPING: &str =
            "198c1401096e5ac4808181beaff1f846dcd11b879dafbe818180c45a6e18b8b065f6fa3470";
        /// The same bundle's home point list (3652, a list delta) adds the camp element: its
        /// name, its cooldown (1 s) and kind.
        const RETAIL_CAMP_NAME: &[u8] = b"@CampT5_MasterName";

        fn content(travel: TravelRules) -> PlayerContent {
            let camp = |id: &str, pvp: bool, variant: Option<&str>| CampBlueprint {
                id: id.to_owned(),
                hp: 300,
                pvp,
                pvp_variant: variant.map(str::to_owned),
            };
            PlayerContent {
                travel,
                kits: gear::tests::kits_with(&[(WOOD, "Resource")]),
                progression: Progression::default().with_progressions([ProgressionSource {
                    id: CAMPING_PROGRESSION.to_owned(),
                    max_level: i64::from(CAMP_TIER),
                    auto_rank_up: true,
                    ranks: (0..i64::from(CAMP_TIER))
                        .map(|rank| (rank, RANK_CAP))
                        .collect(),
                }]),
                camps: CampRules::build(
                    [
                        camp(CAMP_SKIN_ID, false, Some(PVP_CAMP)),
                        camp(PVP_CAMP, true, None),
                    ],
                    [CampSkin {
                        id: CAMP_SKIN_ID.to_owned(),
                        enabled: true,
                        required_achievement: None,
                    }],
                ),
                camp_slices: CampSlices::of([pvp_slice(), skin_slice()]),
                structure_costs: StructureCosts::build([(PVP_CAMP.to_owned(), costs())]),
                recipes: Recipes::build(
                    [Recipe {
                        id: RECIPE.to_owned(),
                        item: WOOD.to_owned(),
                        quantity: 1,
                        ingredients: vec![Ingredient {
                            kind: IngredientKind::Item(gear::tests::FLINT.to_owned()),
                            quantity: 1,
                        }],
                        stations: vec!["camp1".to_owned()],
                    }],
                    [],
                ),
                ..PlayerContent::default()
            }
        }

        /// The camp slice of the metalfest skin without PvP (`campskin_metalfest02_a`, its
        /// members as the build 25810808 `open-world/camp-slices.json` has them).
        fn skin_slice() -> CampSlice {
            let pvp = pvp_slice();
            CampSlice {
                slice: "slices/structures/camps/campvariants/campskin_metalfest02_a.dynamicslice"
                    .to_owned(),
                asset: [
                    0x2b, 0x42, 0x53, 0xbb, 0x58, 0x2c, 0x57, 0xe0, 0xa3, 0xb1, 0xa1, 0xae, 0x2d,
                    0xac, 0xff, 0x8f,
                ],
                station: StationSlice {
                    structure: CAMP_SKIN_ID.to_owned(),
                    ownership: Some((7, 1)),
                    ..pvp.station.clone()
                },
                vitals: None,
                damage_receiver: None,
                delayed_events: vec![4],
                ..pvp
            }
        }

        /// The world and the camper, in a camp territory with the costs of a camp (and `extra`
        /// flint) in its bag when `items`.
        fn camp_world(items: bool, extra_flint: u32) -> (SimWorld, Entity) {
            let mut world = world();
            world.content = Arc::new(content(world.content.travel.clone()));
            let mut admit = admit_at(CAMPER, START_X, true);
            admit.backstory = Some(gear::tests::BACKSTORY.to_owned());
            world.admit(&admit, NOW, SERVER_TIME).expect("admit");
            let entity = world.player_by_number(CAMPER).expect("camper");
            world
                .world
                .get_mut::<Vitals>(entity)
                .expect("vitals")
                .spawned = true;
            let content = Arc::clone(&world.content);
            let mut player = world.world.get_mut::<Player>(entity).expect("player");
            player.territories = vec![TERRITORY];
            player.own_card_sent = true;
            let camping = content
                .progression
                .categorical(CAMPING_PROGRESSION)
                .expect("camping");
            player.masteries.set(camping, u32::MAX);
            assert_eq!(
                player
                    .masteries
                    .rank(&content.progression, CAMPING_PROGRESSION),
                CAMP_TIER
            );
            let gear = player.gear.as_mut().expect("gear");
            let item = |id: &str| content.kits.item(id).cloned().expect("item");
            let flint_held = gear.bag_count(gear::tests::FLINT);
            gear.take(gear::tests::FLINT, flint_held, ItemReason::GmGive);
            if items {
                for (id, quantity) in costs() {
                    assert!(gear.add(&item(&id), quantity, ItemReason::GmGive));
                }
            }
            if extra_flint > 0 {
                assert!(gear.add(&item(gear::tests::FLINT), extra_flint, ItemReason::GmGive));
            }
            (world, entity)
        }

        fn place(world: &mut SimWorld, now_ms: u64) -> Vec<TravelServerMsg> {
            let [x, y, z] = [RETAIL_AT.x, RETAIL_AT.y, RETAIL_AT.z];
            let placement = StructurePlacement {
                position: [x, y, z],
                rotation: retail_rotation(),
                skin: PVP_CAMP_CRC,
                structure: [5; RAW_ID_LEN],
                owner: [6; RAW_ID_LEN],
                socket: u32::MAX,
                value: 50,
                flag: true,
            };
            world.travel_call(
                &connection(CAMPER),
                TravelClientMsg::PlaceStructure {
                    header: header(BUILDER_COMPONENT, CAMPER),
                    placement,
                },
                now_ms,
            );
            messages_to(&tick(world, now_ms + 1).messages, CAMPER)
                .into_iter()
                .filter_map(|message| match message {
                    ServerMessage::Travel(answer) => Some(answer),
                    _ => None,
                })
                .collect()
        }

        fn placed(result: u8) -> TravelServerMsg {
            TravelServerMsg::PlacementResults {
                header: header(BUILDER_COMPONENT, CAMPER),
                result,
                value: PLACEMENT_VALUE,
            }
        }

        fn camp_of(world: &SimWorld, entity: Entity) -> Option<CampEntity> {
            world
                .world
                .get::<Player>(entity)
                .expect("player")
                .travel
                .camp
        }

        fn bag(world: &SimWorld, entity: Entity, item: &str) -> u32 {
            world
                .world
                .get::<Player>(entity)
                .and_then(|player| player.gear.as_ref())
                .map_or(0, |gear| gear.bag_count(item))
        }

        fn shown(world: &SimWorld, camp: &CampEntity) -> bool {
            world
                .stations
                .numbers_near(RETAIL_AT, 1.0)
                .any(|number| number == camp.number)
        }

        fn retail(bytes: &str) -> MemberState {
            let bytes = hex::decode(bytes).expect("hex");
            BundleMember::read_from(&bytes)
                .expect("retail member")
                .0
                .state
        }

        #[test]
        fn a_camp_is_placed_without_its_costs_and_built_once_they_are_in_the_bag() {
            let (mut world, entity) = camp_world(false, 0);
            assert_eq!(
                place(&mut world, NOW),
                [placed(PLACEMENT_PLACED)],
                "the plan is placed"
            );
            let camp = camp_of(&world, entity).expect("the camp stands unbuilt");
            tick(&mut world, NOW + COMMITTABLE_DELAY_MS);
            let accept_ms = start_build(&mut world, entity, &camp, NOW + COMMITTABLE_DELAY_MS + 1);
            let empty = messages_to(
                &tick(&mut world, accept_ms + COMMIT_INTERVAL_MS).messages,
                CAMPER,
            );
            assert_eq!(
                build_answers(&empty),
                (Vec::new(), 1),
                "nothing to take: the build ends"
            );
            {
                let content = Arc::clone(&world.content);
                let mut player = world.world.get_mut::<Player>(entity).expect("player");
                let gear = player.gear.as_mut().expect("gear");
                for (id, quantity) in costs() {
                    assert!(gear.add(
                        &content.kits.item(&id).cloned().expect("item"),
                        quantity,
                        ItemReason::GmGive
                    ));
                }
            }
            let again = start_build(
                &mut world,
                entity,
                &camp,
                accept_ms + 2 * COMMIT_INTERVAL_MS,
            );
            tick(&mut world, again + COMMIT_INTERVAL_MS);
            assert_eq!(
                bag(&world, entity, WOOD),
                4,
                "the build takes the first unit"
            );
        }

        #[test]
        fn a_camp_is_placed_where_the_client_named_no_area_since_its_arrival() {
            let (mut world, entity) = camp_world(true, 0);
            {
                let mut player = world.world.get_mut::<Player>(entity).expect("player");
                player.territories.clear();
                player.last_zone = None;
            }
            assert_eq!(place(&mut world, NOW), [placed(PLACEMENT_PLACED)]);
            assert!(camp_of(&world, entity).is_some(), "the camp stands");
        }

        #[test]
        fn a_game_master_is_told_why_a_camp_is_refused_and_a_player_is_not() {
            for game_master in [true, false] {
                let (mut world, entity) = camp_world(true, 0);
                {
                    let content = Arc::clone(&world.content);
                    let mut player = world.world.get_mut::<Player>(entity).expect("player");
                    player.game_master = game_master;
                    let camping = content
                        .progression
                        .categorical(CAMPING_PROGRESSION)
                        .expect("camping");
                    player.masteries.set(camping, 0);
                }
                world.take_messages();
                world.travel_call(
                    &connection(CAMPER),
                    TravelClientMsg::PlaceStructure {
                        header: header(BUILDER_COMPONENT, CAMPER),
                        placement: StructurePlacement {
                            position: [RETAIL_AT.x, RETAIL_AT.y, RETAIL_AT.z],
                            rotation: retail_rotation(),
                            skin: PVP_CAMP_CRC,
                            structure: [5; RAW_ID_LEN],
                            owner: [6; RAW_ID_LEN],
                            socket: u32::MAX,
                            value: 50,
                            flag: true,
                        },
                    },
                    NOW,
                );
                let lines: Vec<String> = crate::world::gm_chat::tests::answers(&mut world, CAMPER)
                    .into_iter()
                    .map(|line| line.body)
                    .collect();
                let expected: Vec<String> = if game_master {
                    vec![CampRefusal::Rank.gm_line().to_owned()]
                } else {
                    Vec::new()
                };
                assert_eq!(lines, expected, "game master {game_master}");
                assert_eq!(camp_of(&world, entity), None, "nothing placed");
            }
        }

        #[test]
        fn a_gm_sets_the_camping_rank_by_its_progression_id() {
            const RANK: u16 = 1;
            let (mut world, entity) = camp_world(true, 0);
            assert_eq!(
                world.set_mastery_rank(CAMPER, Some(CAMPING_PROGRESSION), RANK),
                nw_bus::AdminReply::Done
            );
            let content = Arc::clone(&world.content);
            let player = world.world.get::<Player>(entity).expect("player");
            assert_eq!(
                player
                    .masteries
                    .rank(&content.progression, CAMPING_PROGRESSION),
                RANK
            );
        }

        #[test]
        fn a_placed_camp_stands_in_the_world_unbuilt() {
            let (mut world, entity) = camp_world(true, 0);
            assert_eq!(place(&mut world, NOW), [placed(PLACEMENT_PLACED)]);
            assert!(
                !world
                    .take_stat_events()
                    .iter()
                    .any(|event| event.game_mode == BIND_CAMP_EVENT),
                "BindCamp waits for the build"
            );
            assert_eq!(
                (
                    bag(&world, entity, WOOD),
                    bag(&world, entity, gear::tests::FLINT)
                ),
                (5, 1),
                "the costs leave the bag as the camp is built"
            );
            let camp = camp_of(&world, entity).expect("camp entity");
            assert!(shown(&world, &camp));
            let slot = Slot {
                interest: 1,
                new: true,
            };
            let group = world.stations.group(camp.number, slot).expect("group");
            assert_eq!(
                group.members.first().map(|member| &member.state),
                Some(&MemberState::GdeMetadata(
                    nw_messages::GdeMetadataReplicatedState {
                        asset: Some(nw_messages::gde::AssetId {
                            id: pvp_slice().asset,
                            sub_id: pvp_slice().asset_sub_id,
                        }),
                        gde_ref: Some(camp.gde_ref),
                    }
                ))
            );
            // A second camp: the first goes (6760), the new one has a slot key of its own.
            let (wood, flint) = (item_of(&world, WOOD), item_of(&world, gear::tests::FLINT));
            {
                let mut player = world.world.get_mut::<Player>(entity).expect("player");
                let gear = player.gear.as_mut().expect("gear");
                assert!(
                    gear.add(&wood, 5, ItemReason::GmGive)
                        && gear.add(&flint, 1, ItemReason::GmGive)
                );
            }
            assert_eq!(
                place(&mut world, NOW + 10),
                [
                    TravelServerMsg::DemolishCamp {
                        header: header(component::CAMPING, CAMPER),
                    },
                    placed(PLACEMENT_PLACED)
                ]
            );
            let second = camp_of(&world, entity).expect("second camp");
            assert_ne!(second.number, camp.number);
            assert!(!shown(&world, &camp) && shown(&world, &second));
            // A bind to a respawn camp demolishes it: the save forgets it.
            assert!(world.travel_interaction(
                entity,
                CAMPER,
                request(kind::BIND_TO_CAMP, CAMP),
                b"@camp",
                NOW + 20
            ));
            assert!(!shown(&world, &second));
            let player = world.world.get::<Player>(entity).expect("player");
            assert_eq!(player.travel.camp, None);
            assert!(player.travel.saved.placed_camp.is_none());
            assert_eq!(
                take_builder_due(&mut world, entity).and_then(|state| state.placed),
                Some(0),
                "no camp is placed"
            );
        }

        fn item_of(world: &SimWorld, id: &str) -> nw_content::starter::KitItem {
            world.content.kits.item(id).cloned().expect("item")
        }

        #[test]
        fn the_camping_state_and_home_points_name_the_camp_as_retail() {
            let (mut world, entity) = camp_world(true, 0);
            place(&mut world, NOW);
            let camp = camp_of(&world, entity).expect("camp");
            let placed_ms = world
                .world
                .get::<Player>(entity)
                .and_then(|player| player.travel.saved.placed_camp)
                .expect("saved")
                .placed_ms;
            world
                .world
                .get_mut::<Player>(entity)
                .expect("player")
                .extra_members
                .clear();
            world
                .world
                .get_mut::<Player>(entity)
                .expect("player")
                .travel
                .due = StatesDue::ALL;
            world.tick_travel(NOW + 2);
            let player = world.world.get::<Player>(entity).expect("player");
            let body = |class| {
                player
                    .extra_members
                    .iter()
                    .find_map(|member| match &member.state {
                        MemberState::Recorded { class: found, body } if *found == class => {
                            Some(body.clone())
                        }
                        _ => None,
                    })
            };
            let camping =
                CampingState::read(&mut Reader::new(&body(CAMPING_TYPE_INDEX).expect("1292")))
                    .expect("camping state");
            let MemberState::Camping(retail_camping) = retail(RETAIL_CAMPING) else {
                panic!("retail 1292");
            };
            assert_eq!(
                camping,
                CampingState {
                    current_camp: Some(CampRef {
                        id: camp.gde_ref,
                        facet: camp.facet(),
                    }),
                    camp_skin: None,
                    under_attack: None,
                    bind_cooldown_end_ns: Some(unix_ms_ns(placed_ms + CAMP_BIND_COOLDOWN_MS)),
                }
            );
            let retail_camp = retail_camping.current_camp.expect("retail camp");
            assert_eq!(
                (
                    retail_camp.facet,
                    retail_camping.camp_skin,
                    retail_camping.under_attack
                ),
                (
                    u64::from_le_bytes(retail_camp.id[..8].try_into().expect("8")),
                    None,
                    None
                ),
                "the retail state of a new camp: its ref and bind end only"
            );
            let homes = PlayerHomeState::read(&mut Reader::new(
                &body(PLAYER_HOME_TYPE_INDEX).expect("3652"),
            ))
            .expect("home state");
            let ours = &homes.home_points.expect("ours").elements[0];
            assert_eq!(
                (ours.entity.id, ours.entity.facet),
                (camp.gde_ref, camp.facet())
            );
            assert_eq!(ours.id, home_point_id(camp.facet(), SINGLE_POINT));
            assert_eq!(
                (ours.name.as_slice(), ours.cooldown_ns, ours.kind),
                (RETAIL_CAMP_NAME, CAMP_COOLDOWN_NS, home_point_kind::CAMP)
            );
            for (ours, theirs) in ours
                .position
                .iter()
                .zip(RETAIL_SPAWN_POINT.map(f32::from_bits))
            {
                assert!((ours - theirs).abs() <= SPAWN_POINT_TOLERANCE_M);
            }
        }

        #[test]
        fn a_camp1_recipe_crafts_at_the_camp() {
            let (mut world, entity) = camp_world(true, 1);
            place(&mut world, NOW);
            let camp = camp_of(&world, entity).expect("camp");
            world.open_station(
                entity,
                CAMPER,
                InteractionRequest {
                    target: camp.gde_ref,
                    target_entity: camp.facet(),
                    interaction: 2,
                    kind: CRAFTING_KIND,
                    gatherable: None,
                },
            );
            let station = world
                .world
                .get::<Player>(entity)
                .and_then(|player| player.station.clone());
            assert_eq!(station.as_deref(), Some("Camp5"));
            world.craft(
                entity,
                CAMPER,
                lowercase_crc32(RECIPE),
                1,
                0,
                &[],
                &CraftChoice::default(),
                NOW,
            );
            assert_eq!(world.crafts.len(), 1, "the camp is a station of the recipe");
        }

        #[test]
        fn a_respawn_at_the_camp_lands_at_its_respawn_point() {
            let (mut world, entity) = camp_world(true, 0);
            place(&mut world, NOW);
            let camp = camp_of(&world, entity).expect("camp");
            // It dies at its camp ([`CAMP_RESPAWN_RANGE_M`]).
            world.place_player(entity, RETAIL_AT, None, Placement::Drop, NOW);
            {
                let mut vitals = world.world.get_mut::<Vitals>(entity).expect("vitals");
                let max = vitals.health.max();
                vitals.health.take(max);
                vitals.dead_since_ms = Some(NOW);
            }
            let later = NOW + world.combat.min_respawn_ms;
            let at = world
                .request_respawn(&connection(CAMPER), Some(camp.facet()), later)
                .expect("respawn");
            assert_eq!(at, camp.spawn_point);
            assert!(
                at.horizontal_distance(RETAIL_AT) < 2.0,
                "1.7 m from the camp"
            );
            let retail = RETAIL_SPAWN_POINT.map(f32::from_bits);
            assert!((at.x - retail[0]).abs() <= SPAWN_POINT_TOLERANCE_M);
            assert!((at.y - retail[1]).abs() <= SPAWN_POINT_TOLERANCE_M);
        }

        #[test]
        fn a_death_farther_than_the_camp_range_does_not_respawn_at_the_camp() {
            /// Just past [`CAMP_RESPAWN_RANGE_M`].
            const FAR_M: f32 = CAMP_RESPAWN_RANGE_M + 1.0;
            let (mut world, entity) = camp_world(true, 0);
            place(&mut world, NOW);
            let camp = camp_of(&world, entity).expect("camp");
            let died_at = Position {
                x: camp.spawn_point.x + FAR_M,
                ..camp.spawn_point
            };
            world.place_player(entity, died_at, None, Placement::Drop, NOW);
            {
                let mut vitals = world.world.get_mut::<Vitals>(entity).expect("vitals");
                let max = vitals.health.max();
                vitals.health.take(max);
                vitals.dead_since_ms = Some(NOW);
            }
            assert_eq!(world.own_spawn_point(entity, camp.facet(), died_at), None);
            let near = Position {
                x: camp.spawn_point.x + CAMP_RESPAWN_RANGE_M - 1.0,
                ..camp.spawn_point
            };
            assert!(
                world.own_spawn_point(entity, camp.facet(), near).is_some(),
                "within range"
            );
            let later = NOW + world.combat.min_respawn_ms;
            let at = world
                .request_respawn(&connection(CAMPER), Some(camp.facet()), later)
                .expect("respawn");
            assert_ne!(at, camp.spawn_point, "the nearest respawn point instead");
        }

        #[test]
        fn a_camp_left_unbuilt_is_not_saved() {
            let (mut world, entity) = camp_world(true, 0);
            place(&mut world, NOW);
            let departure = world.leave(&connection(CAMPER)).expect("departure");
            let travel = departure.progression.expect("saved").travel;
            assert!(travel.placed_camp.is_none());
            assert!(world.world.get::<Player>(entity).is_none());
        }

        /// The members of the camp `camp`'s group as a new viewer gets them.
        fn group_of(world: &SimWorld, camp: &CampEntity) -> Vec<BundleMember> {
            let slot = Slot {
                interest: 1,
                new: true,
            };
            world
                .stations
                .group(camp.number, slot)
                .expect("group")
                .members
        }

        fn buildable(members: &[BundleMember]) -> BuildableControllerState {
            members
                .iter()
                .find_map(|member| match &member.state {
                    MemberState::BuildableController(state) => Some(state.clone()),
                    _ => None,
                })
                .expect("buildable")
        }

        fn interact(members: &[BundleMember]) -> Option<InteractState> {
            members.iter().find_map(|member| match &member.state {
                MemberState::Interact(state) => Some(*state),
                _ => None,
            })
        }

        fn obstruction(members: &[BundleMember]) -> Option<u8> {
            members.iter().find_map(|member| match &member.state {
                MemberState::PlacementObstruction(state) => state.has_completion_obstruction,
                _ => None,
            })
        }

        /// The builder states that went to the own bundle since the last call, or wait for
        /// the next travel states.
        fn take_builder_due(world: &mut SimWorld, entity: Entity) -> Option<BuilderState> {
            let mut player = world.world.get_mut::<Player>(entity).expect("player");
            let sent = player
                .extra_members
                .iter()
                .rev()
                .find_map(|member| match &member.state {
                    MemberState::Builder(state) => Some(*state),
                    _ => None,
                });
            player
                .extra_members
                .retain(|member| !matches!(member.state, MemberState::Builder(_)));
            player.travel.due.builder.take().or(sent)
        }

        /// The build request of the camp `camp` (kind 16, interaction `interaction`).
        fn build_request(camp: &CampEntity, interaction: u64) -> InteractionRequest {
            InteractionRequest {
                target: camp.gde_ref,
                target_entity: camp.facet(),
                interaction,
                kind: APPLY_ALL_RESOURCES_KIND,
                gatherable: None,
            }
        }

        /// The 3743 statuses and 3746 count of `messages`.
        fn build_answers(messages: &[ServerMessage]) -> (Vec<u8>, usize) {
            let statuses = messages
                .iter()
                .filter_map(|message| match message {
                    ServerMessage::InteractionValidated(answer) => Some(answer.status),
                    _ => None,
                })
                .collect();
            let ended = messages
                .iter()
                .filter(|message| matches!(message, ServerMessage::InteractionEnded(_)))
                .count();
            (statuses, ended)
        }

        /// Asks to build the camp at `at_ms` and ticks to its accept; the time of the accept.
        fn start_build(world: &mut SimWorld, entity: Entity, camp: &CampEntity, at_ms: u64) -> u64 {
            assert!(world.travel_interaction(entity, CAMPER, build_request(camp, 1), b"", at_ms));
            let accept_ms = at_ms + BUILD_ACCEPT_DELAY_MS;
            let early = messages_to(
                &tick_keeping_due(world, entity, accept_ms - 1).messages,
                CAMPER,
            );
            assert_eq!(
                build_answers(&early),
                (Vec::new(), 0),
                "no answer before the delay"
            );
            let answered =
                messages_to(&tick_keeping_due(world, entity, accept_ms).messages, CAMPER);
            assert_eq!(build_answers(&answered), (vec![1], 0), "accepted");
            accept_ms
        }

        /// The travel states wait for the own card: the builder states stay due to be read.
        fn hold_travel_states(world: &mut SimWorld, entity: Entity) {
            world
                .world
                .get_mut::<Player>(entity)
                .expect("player")
                .own_card_sent = false;
        }

        /// A tick at `now_ms` whose travel states wait ([`hold_travel_states`]).
        fn tick_keeping_due(
            world: &mut SimWorld,
            entity: Entity,
            now_ms: u64,
        ) -> crate::world::TickOutput {
            hold_travel_states(world, entity);
            tick(world, now_ms)
        }

        #[test]
        fn a_camp_is_built_unit_by_unit_as_retail() {
            let (mut world, entity) = camp_world(true, 0);
            hold_travel_states(&mut world, entity);
            place(&mut world, NOW);
            let camp = camp_of(&world, entity).expect("camp");
            let members = group_of(&world, &camp);
            let placed_state = buildable(&members);
            assert_eq!(
                placed_state.current_state,
                Some(3),
                "the slice's initial state"
            );
            assert_eq!(placed_state.check_foundation_events, None);
            assert_eq!(
                placed_state.committed_resources,
                Some(KeyedList::full(FIRST_VERSION, Vec::new()))
            );
            assert_eq!(interact(&members), None, "no interact member yet");
            assert_eq!(obstruction(&members), Some(1));
            assert_eq!(
                take_builder_due(&mut world, entity),
                Some(BuilderState {
                    builder: None,
                    placed: Some(1),
                })
            );
            tick_keeping_due(&mut world, entity, NOW + COMMITTABLE_DELAY_MS);
            assert_eq!(buildable(&group_of(&world, &camp)).current_state, Some(4));
            let accept_ms = start_build(&mut world, entity, &camp, NOW + COMMITTABLE_DELAY_MS + 1);
            assert_eq!(
                interact(&group_of(&world, &camp)).and_then(|state| state.has_interactors),
                Some(1)
            );
            assert_eq!(
                take_builder_due(&mut world, entity),
                Some(BuilderState {
                    builder: Some(BUILDER_BUILDING),
                    placed: None,
                })
            );
            // Six units: `WoodT1` 5, then `FlintT1` 1, one per commit interval.
            let units = [(4, 1), (3, 1), (2, 1), (1, 1), (0, 1), (0, 0)];
            let mut at = accept_ms;
            for (step, (wood, flint)) in units.into_iter().enumerate() {
                at += COMMIT_INTERVAL_MS;
                tick_keeping_due(&mut world, entity, at - 1);
                assert_eq!(
                    bag(&world, entity, WOOD) + bag(&world, entity, gear::tests::FLINT),
                    wood + flint + 1,
                    "step {step} waits"
                );
                let messages =
                    messages_to(&tick_keeping_due(&mut world, entity, at).messages, CAMPER);
                assert_eq!(
                    (
                        bag(&world, entity, WOOD),
                        bag(&world, entity, gear::tests::FLINT)
                    ),
                    (wood, flint),
                    "step {step}"
                );
                let last = step + 1 == units.len();
                assert_eq!(build_answers(&messages), (Vec::new(), usize::from(last)));
            }
            let state = buildable(&group_of(&world, &camp));
            assert_eq!(state.check_foundation_events, Some(true));
            assert_eq!(
                state.committed_resources,
                Some(KeyedList::full(FIRST_VERSION + 6, committed(&costs())))
            );
            assert_eq!(
                interact(&group_of(&world, &camp)).and_then(|state| state.has_interactors),
                Some(0)
            );
            assert_eq!(
                take_builder_due(&mut world, entity).and_then(|state| state.builder),
                Some(BUILDER_IDLE)
            );
            assert!(
                !world
                    .take_stat_events()
                    .iter()
                    .any(|event| event.game_mode == BIND_CAMP_EVENT)
            );
            tick_keeping_due(&mut world, entity, at + COMPLETION_DELAY_MS);
            let members = group_of(&world, &camp);
            assert_eq!(buildable(&members).current_state, Some(5));
            assert_eq!(obstruction(&members), Some(0));
            assert_eq!(
                interact(&members).and_then(|state| state.enabled),
                Some(false)
            );
            assert!(
                world
                    .take_stat_events()
                    .iter()
                    .any(|event| event.game_mode == BIND_CAMP_EVENT),
                "a built camp fires BindCamp"
            );
            let player = world.world.get::<Player>(entity).expect("player");
            assert!(player.travel.camp_build.is_none());
            assert!(
                player.travel.carried().placed_camp.is_some(),
                "a built camp is saved"
            );
        }

        #[test]
        fn a_cancelled_build_keeps_its_resources_and_goes_on_later() {
            let (mut world, entity) = camp_world(true, 0);
            place(&mut world, NOW);
            let camp = camp_of(&world, entity).expect("camp");
            tick(&mut world, NOW + COMMITTABLE_DELAY_MS);
            let accept_ms = start_build(&mut world, entity, &camp, NOW + COMMITTABLE_DELAY_MS + 1);
            tick(&mut world, accept_ms + COMMIT_INTERVAL_MS);
            tick(&mut world, accept_ms + 2 * COMMIT_INTERVAL_MS);
            assert_eq!(bag(&world, entity, WOOD), 3);
            take_builder_due(&mut world, entity);
            world.cancel_camp_build(entity, 1);
            assert_eq!(
                take_builder_due(&mut world, entity),
                Some(BuilderState {
                    builder: Some(BUILDER_IDLE),
                    placed: None,
                })
            );
            let after = messages_to(
                &tick(&mut world, accept_ms + 3 * COMMIT_INTERVAL_MS).messages,
                CAMPER,
            );
            assert_eq!(
                build_answers(&after),
                (Vec::new(), 0),
                "a cancel sends no 3746"
            );
            assert_eq!(bag(&world, entity, WOOD), 3, "no commit after the cancel");
            assert_eq!(
                interact(&group_of(&world, &camp)).and_then(|state| state.has_interactors),
                Some(0)
            );
            let again = start_build(
                &mut world,
                entity,
                &camp,
                accept_ms + 4 * COMMIT_INTERVAL_MS,
            );
            tick(&mut world, again + COMMIT_INTERVAL_MS);
            assert_eq!(bag(&world, entity, WOOD), 2, "the build goes on");
        }

        #[test]
        fn a_build_of_a_camp_not_ones_own_is_refused() {
            let (mut world, entity) = camp_world(true, 0);
            place(&mut world, NOW);
            let mut camp = camp_of(&world, entity).expect("camp");
            camp.gde_ref[0] ^= 2;
            assert!(world.travel_interaction(
                entity,
                CAMPER,
                build_request(&camp, 2),
                b"",
                NOW + 2
            ));
            let messages = messages_to(&tick(&mut world, NOW + 3).messages, CAMPER);
            assert_eq!(build_answers(&messages), (vec![2], 0));
        }

        #[test]
        fn the_completion_blocked_call_waits_for_the_camp_group() {
            let (mut world, entity) = camp_world(true, 0);
            place(&mut world, NOW);
            let camp = camp_of(&world, entity).expect("camp");
            let blocked = |messages: &[ServerMessage]| {
                messages
                    .iter()
                    .filter(|message| {
                        matches!(
                            message,
                            ServerMessage::Travel(TravelServerMsg::CompletionBlocked {
                                blocked: true,
                                ..
                            })
                        )
                    })
                    .count()
            };
            world
                .world
                .get_mut::<Player>(entity)
                .expect("player")
                .slots
                .keep_only(&[]);
            assert_eq!(
                blocked(&messages_to(&tick(&mut world, NOW + 2).messages, CAMPER)),
                0
            );
            world
                .world
                .get_mut::<Player>(entity)
                .expect("player")
                .slots
                .slot(camp.number);
            let messages = messages_to(&tick(&mut world, NOW + 3).messages, CAMPER);
            assert_eq!(blocked(&messages), 1, "once the group is out");
            let Some(ServerMessage::Travel(TravelServerMsg::CompletionBlocked { header, .. })) =
                messages.iter().find(|message| {
                    matches!(
                        message,
                        ServerMessage::Travel(TravelServerMsg::CompletionBlocked { .. })
                    )
                })
            else {
                panic!("5361");
            };
            assert_eq!(header.entity, camp.facet());
            assert_eq!(
                header.target,
                camp.facet()
                    .wrapping_add(nw_messages::travel::BUILDABLE_CONTROLLER_COMPONENT)
            );
            assert_eq!(
                blocked(&messages_to(&tick(&mut world, NOW + 4).messages, CAMPER)),
                0
            );
        }

        /// Builds the camp of the camper placed at `NOW`; the time it is built.
        fn build_whole_camp(world: &mut SimWorld, entity: Entity) -> u64 {
            let camp = camp_of(world, entity).expect("camp");
            tick(world, NOW + COMMITTABLE_DELAY_MS);
            let mut at = start_build(world, entity, &camp, NOW + COMMITTABLE_DELAY_MS + 1);
            for _ in 0..6 {
                at += COMMIT_INTERVAL_MS;
                tick(world, at);
            }
            at += COMPLETION_DELAY_MS;
            tick(world, at);
            at
        }

        #[test]
        fn a_camp_is_saved_when_its_owner_leaves_the_server() {
            let (mut world, entity) = camp_world(true, 0);
            place(&mut world, NOW);
            build_whole_camp(&mut world, entity);
            let camp = camp_of(&world, entity).expect("camp");
            let departure = world.leave(&connection(CAMPER)).expect("departure");
            assert!(
                !shown(&world, &camp),
                "the camp leaves the sim with its owner"
            );
            let travel = departure.progression.expect("saved").travel;
            assert!(
                travel.placed_camp.is_some(),
                "the camp is saved for the next login"
            );
        }

        #[test]
        fn a_camp_is_saved_when_the_server_stops() {
            let (mut world, entity) = camp_world(true, 0);
            place(&mut world, NOW);
            build_whole_camp(&mut world, entity);
            let camper = world
                .departures()
                .into_iter()
                .find(|departure| departure.connection == connection(CAMPER))
                .expect("the camper's departure");
            let saved = camper.progression.expect("saved");
            assert!(
                saved.travel.placed_camp.is_some(),
                "the camp is saved for the next login"
            );
        }

        #[test]
        fn a_camp_comes_with_its_owner_into_another_sim() {
            let (mut world, entity) = camp_world(true, 0);
            place(&mut world, NOW);
            let built_ms = build_whole_camp(&mut world, entity);
            let first = camp_of(&world, entity).expect("camp");
            // What a handoff carries (`TravelState::carried`).
            let travel = world
                .world
                .get::<Player>(entity)
                .expect("player")
                .travel
                .carried();
            world.leave(&connection(CAMPER)).expect("departure");
            assert!(!shown(&world, &first), "the camp leaves with its owner");
            let saved = travel.placed_camp.expect("a carried camp");
            assert_eq!(
                saved.rotation,
                retail_rotation().map(f32::to_bits),
                "its rotation"
            );
            assert_ne!(saved.blueprint, 0, "its blueprint");
            let mut admit = admit_at(CAMPER, START_X, true);
            admit.backstory = Some(gear::tests::BACKSTORY.to_owned());
            admit.progression.travel = PlayerTravel {
                camp_skin: Some(lowercase_crc32(CAMP_SKIN_ID)),
                ..travel
            };
            world
                .admit(&admit, built_ms + 30, SERVER_TIME)
                .expect("admit");
            let entity = world.player_by_number(CAMPER).expect("camper");
            let again = camp_of(&world, entity).expect("the camp again");
            assert!(shown(&world, &again));
            assert_eq!(
                again.spawn_point, first.spawn_point,
                "turned as placed: its respawn point is where it was"
            );
            let members = group_of(&world, &again);
            assert_eq!(
                buildable(&members).current_state,
                Some(5),
                "it comes back built"
            );
            assert_eq!(buildable(&members).check_foundation_events, Some(true));
            let player = world.world.get::<Player>(entity).expect("player");
            assert!(player.travel.camp_build.is_none());
            assert!(player.travel.camp_blocked_due, "5361 once its group is out");
            assert_eq!(
                take_builder_due(&mut world, entity),
                Some(BuilderState {
                    builder: None,
                    placed: Some(1),
                })
            );
        }

        /// The foe of the raid tests and the factions of the two.
        const FOE: u64 = 9;
        const OWNER_FACTION: u8 = 1;
        const FOE_FACTION: u8 = 2;
        /// A player weapon attack row of the test combat data.
        const SWORD: &str = "1H_Sword_Attack1";
        /// The level of a player with no experience.
        const FOE_LEVEL: u32 = 1;
        /// The test blueprint's `HP` ([`content`]) and a heal of it (a hundredth).
        const TEST_CAMP_HP: u16 = 300;
        const TEST_CAMP_HEAL: u16 = 3;
        /// The slice's own delayed event and its hit events ([`pvp_slice`]).
        const FALL_EVENT: u64 = 4;
        const SLOW_HIT_EVENT: u64 = 13;
        const QUICK_HIT_EVENT: u64 = 14;
        /// The quick hit event's delay, the heal interval and the fall event's delay (retail).
        const QUICK_EVENT_MS: u64 = 50;
        const HEAL_MS: u64 = 1_000;
        const FALL_EVENT_MS: u64 = 3_000;

        /// The camper's built PvP camp, a foe in the world and the base damage of its level.
        fn raid_world() -> (SimWorld, Entity, CampEntity, u64) {
            let (mut world, entity) = camp_world(true, 0);
            let mut source = crate::combat::test_support::test_source();
            let (_, level_row) = source.levels[0];
            source.levels.push((FOE_LEVEL, level_row));
            crate::world::tests::replace_combat_data(
                &mut world,
                Arc::new(crate::combat::test_support::with_runner_tables(
                    nw_content::combat::CombatData::build(
                        source,
                        &nw_content::combat::CombatRows::default(),
                    )
                    .expect("data")
                    .with_player_attacks(crate::combat::test_support::test_player_attacks()),
                )),
            );
            world
                .world
                .get_mut::<Player>(entity)
                .expect("player")
                .faction
                .faction = OWNER_FACTION;
            place(&mut world, NOW);
            let built_ms = build_whole_camp(&mut world, entity);
            world
                .admit(&admit_at(FOE, START_X, true), built_ms, SERVER_TIME)
                .expect("admit");
            let camp = camp_of(&world, entity).expect("camp");
            (world, entity, camp, built_ms)
        }

        fn flag(world: &mut SimWorld, number: u64, faction: u8) {
            let entity = world.player_by_number(number).expect("player");
            let mut player = world.world.get_mut::<Player>(entity).expect("player");
            player.pvp_flagged = true;
            player.faction.faction = faction;
        }

        fn delay_of(members: &[BundleMember], component: u64) -> Option<DelayedEventState> {
            members.iter().find_map(|member| match &member.state {
                MemberState::DelayedEvent(state) if member.component == component => Some(*state),
                _ => None,
            })
        }

        fn camp_vitals(members: &[BundleMember]) -> nw_messages::VitalsSlot0 {
            members
                .iter()
                .find_map(|member| match &member.state {
                    MemberState::Vitals(state) => state.slot_0,
                    _ => None,
                })
                .expect("vitals")
        }

        #[test]
        fn a_built_pvp_camp_has_its_blueprint_health_and_its_owner_faction() {
            let (world, entity, camp, _) = raid_world();
            assert_eq!(
                camp.health.map(|health| (health.max, health.under_attack)),
                Some((TEST_CAMP_HP, false))
            );
            let members = group_of(&world, &camp);
            let vitals = camp_vitals(&members);
            assert_eq!(
                (
                    vitals.health_amount,
                    vitals.health_max,
                    vitals.max_health,
                    vitals.health_change_flags
                ),
                (
                    Some(f32::from(TEST_CAMP_HP)),
                    Some(f32::from(TEST_CAMP_HP)),
                    Some(TEST_CAMP_HP),
                    Some(crate::world::camps::BUILT_HEALTH_CHANGE_FLAGS)
                )
            );
            let faction = members.iter().find_map(|member| match &member.state {
                MemberState::Ownership(state) => state.faction_type,
                _ => None,
            });
            assert_eq!(faction, Some(OWNER_FACTION));
            let travel = &world.world.get::<Player>(entity).expect("player").travel;
            assert!(travel.saved.placed_camp.is_some());
        }

        #[test]
        fn only_a_pvp_foe_of_the_owner_hits_its_camp() {
            let (mut world, _, camp, built_ms) = raid_world();
            let foe = world.player_by_number(FOE).expect("foe");
            assert!(world.camp_places(foe).is_empty(), "no flags: no target");
            assert_eq!(
                world.hit(&connection(FOE), camp.number, SWORD, None, built_ms + 1),
                Err(AttackRefusal::OwnSide)
            );
            flag(&mut world, CAMPER, OWNER_FACTION);
            flag(&mut world, FOE, OWNER_FACTION);
            assert_eq!(
                world.hit(&connection(FOE), camp.number, SWORD, None, built_ms + 2),
                Err(AttackRefusal::OwnSide),
                "a flagged player of the owner's faction"
            );
            flag(&mut world, FOE, FOE_FACTION);
            assert_eq!(
                world
                    .camp_places(foe)
                    .into_iter()
                    .map(|(number, _, _)| number)
                    .collect::<Vec<_>>(),
                [camp.number]
            );
        }

        #[test]
        fn a_pvp_foe_hurts_the_camp_which_heals_and_falls_and_goes_as_retail() {
            let (mut world, entity, camp, built_ms) = raid_world();
            flag(&mut world, CAMPER, OWNER_FACTION);
            flag(&mut world, FOE, FOE_FACTION);
            let at = built_ms + 1;
            let Ok(AttackOutcome::Hit { amount, .. }) =
                world.hit(&connection(FOE), camp.number, SWORD, None, at)
            else {
                panic!("a hit");
            };
            let amount = u16::try_from(amount).expect("a hit below the camp's health");
            assert!(amount > 0);
            let health = camp_of(&world, entity)
                .and_then(|camp| camp.health)
                .expect("health");
            assert!(health.under_attack, "the camping state says it");
            let members = group_of(&world, &camp);
            assert_eq!(
                camp_vitals(&members).health_amount,
                Some(f32::from(TEST_CAMP_HP - amount))
            );
            assert_eq!(
                delay_of(&members, SLOW_HIT_EVENT).and_then(|event| event.total_delay_s),
                Some(0.8)
            );
            assert_eq!(
                delay_of(&members, QUICK_HIT_EVENT).and_then(|event| event.total_delay_s),
                Some(0.05)
            );
            tick(&mut world, at + QUICK_EVENT_MS);
            let members = group_of(&world, &camp);
            assert_eq!(
                delay_of(&members, QUICK_HIT_EVENT).and_then(|event| event.total_delay_s),
                Some(0.0),
                "the quick event ends"
            );
            tick(&mut world, at + HEAL_MS);
            assert_eq!(
                camp_vitals(&group_of(&world, &camp)).health_amount,
                Some(f32::from(TEST_CAMP_HP - amount + TEST_CAMP_HEAL)),
                "a hundredth of the most a second"
            );
            let mut now = at + HEAL_MS + 1;
            while camp_of(&world, entity)
                .and_then(|camp| camp.health)
                .is_some_and(|health| health.standing())
            {
                now += 1;
                world
                    .hit(&connection(FOE), camp.number, SWORD, None, now)
                    .expect("a hit");
            }
            assert_eq!(
                world.hit(&connection(FOE), camp.number, SWORD, None, now + 1),
                Err(AttackRefusal::TargetDead)
            );
            let members = group_of(&world, &camp);
            let fallen = buildable(&members);
            assert_eq!(
                (fallen.current_state, fallen.ruin_damage_type),
                (
                    Some(crate::world::camp_raids::FALLEN),
                    Some(crate::world::camp_raids::FALLEN_RUIN_DAMAGE_TYPE)
                )
            );
            assert!(matches!(
                fallen.committed_resources,
                Some(KeyedList::Full(ref list)) if list.elements.is_empty()
            ));
            let vitals = camp_vitals(&members);
            assert_eq!(vitals.health_amount, Some(0.0));
            assert_eq!(
                vitals.vitals_data.map(|data| data.head),
                Some(1),
                "the dead head"
            );
            assert_eq!(
                delay_of(&members, FALL_EVENT),
                Some(DelayedEventState {
                    total_delay_s: Some(3.0),
                    completed: None,
                })
            );
            let player = world.world.get::<Player>(entity).expect("player");
            assert!(
                player.travel.saved.placed_camp.is_none(),
                "the save forgets it"
            );
            assert!(
                !player
                    .travel
                    .camp
                    .and_then(|camp| camp.health)
                    .expect("health")
                    .under_attack
            );
            tick(&mut world, now + FALL_EVENT_MS);
            assert_eq!(
                delay_of(&group_of(&world, &camp), FALL_EVENT),
                Some(DelayedEventState {
                    total_delay_s: Some(3.0),
                    completed: Some(true),
                })
            );
            let unix_ms = world.unix_ms();
            tick_keeping_due(&mut world, entity, now + FALL_EVENT_MS + 1);
            assert!(camp_of(&world, entity).is_none(), "the camp went");
            assert!(!shown(&world, &camp));
            let travel = &world.world.get::<Player>(entity).expect("player").travel;
            assert_eq!(
                travel
                    .camp_lost_ms
                    .map(|lost| lost.saturating_sub(unix_ms) < 1_000),
                Some(true)
            );
            assert_eq!(
                take_builder_due(&mut world, entity),
                Some(BuilderState {
                    builder: None,
                    placed: Some(0),
                }),
                "retail 32.289 s: no placed camp"
            );
        }

        #[test]
        fn a_lost_camp_leaves_the_zero_camp_and_the_cooldown_in_the_camping_state() {
            let (mut world, entity) = camp_world(false, 0);
            let lost_ms = world.unix_ms();
            {
                let mut player = world.world.get_mut::<Player>(entity).expect("player");
                player.extra_members.clear();
                player.travel.camp_lost(lost_ms);
            }
            world.tick_travel(NOW + 1);
            let player = world.world.get::<Player>(entity).expect("player");
            let camping = player
                .extra_members
                .iter()
                .find_map(|member| match &member.state {
                    MemberState::Recorded { class, body } if *class == CAMPING_TYPE_INDEX => {
                        Some(body.clone())
                    }
                    _ => None,
                })
                .expect("1292");
            let camping = CampingState::read(&mut Reader::new(&camping)).expect("camping state");
            assert_eq!(
                (
                    camping.current_camp,
                    camping.under_attack,
                    camping.bind_cooldown_end_ns
                ),
                (
                    Some(CampRef {
                        id: [0; RAW_ID_LEN],
                        facet: NO_CAMP_FACET,
                    }),
                    None,
                    Some(unix_ms_ns(lost_ms + CAMP_LOST_COOLDOWN_MS)),
                ),
                "retail 32.289 s"
            );
        }
    }
}
