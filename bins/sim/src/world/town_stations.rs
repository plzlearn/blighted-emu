// SPDX-License-Identifier: AGPL-3.0-or-later
//! The settlements' crafting and refining stations ([`nw_content::town_stations`]): the open
//! world's sim spawns each slot as the slice of the tier its territory's claim has for the slot's
//! upgrade, with a card of that slice, its place and the slice's retail states. A station comes
//! into a view as a camp does; its use opens it as any crafting station
//! ([`SimWorld::open_station`]), and recipes take its station type.
//!
//! A claim tier changes with a town project or a lost invasion ([`super::invasions`]): the slot
//! then leaves every view and comes back as the new tier's slice, with a new id (Inferred: retail
//! sent each tier as its own slice card at one place).
//!
//! Each slot also shows its building, a card of its own at the slot's place: the building
//! slice that its shown station slice names ([`nw_content::station_buildings`]), so it changes
//! with the station. The town props hold one building per slot, of the tier the captures saw;
//! the sim takes those out of the props ([`take_slot_buildings`]) and keeps only their places.
//! (Live 2026-12-17: every station looked tier 5 from its captured building while the server
//! showed a tier-2 station inside it.)
//!
//! A shown station's slice stands in every player's ground with its solids: the client stands on
//! the station's floor, not on the terrain under it. So do the settlements' trading post
//! buildings ([`super::trading_post_cards::solids`]) and the town props
//! ([`nw_content::town_props`]: station buildings, lights, fireplaces, armories, house plots),
//! which always stand. Each is a card of its slice with a place state, and the client puts the
//! slice where that state places it, turned and scaled as it says; the open world's collision
//! keeps each such slice at the origin of its own frame, and [`card_solids`] moves its solids to
//! the card's place. Observed (live 2026-12-09, Monarch's Bluffs, patched client trace): the
//! client stood on the trading post building's floors turned as its card sent it, where the
//! level's own slice on that point stood 0.53 m lower and turned another way.

use std::sync::Arc;

use nw_content::station_buildings::StationBuildings;
use nw_content::town_props::{TownProp, TownProps};
use nw_content::town_stations::{TownStationSlot, TownStations, station_tier};
use nw_messages::{
    BundleMember, DYNAMIC_SLICE_SUB_ID, MemberState, PositionInTheWorldReplicatedState,
};
use nw_world::collision::{Affine, Body, IDENTITY_AFFINE, compose, place_of};
use nw_world::collision_index::CollisionIndex;

use crate::asset_solids::SliceSolids;

use super::crafting::{Station, Stations, dynamic_ref};
use super::town_props::spawned_station;
use super::{Player, SimWorld};

/// Names the ids this server makes for settlement stations.
const TOWN_STATION_NAMESPACE: u64 = 0x746f_776e_7374_6174;
/// Names the ids this server makes for settlement station buildings.
const TOWN_BUILDING_NAMESPACE: u64 = 0x746f_776e_6275_696c;
/// How far a station building of the town props may stand from a slot's place to be that
/// slot's, m (our choice: 129 of the 130 retail slots have one at their place to the byte and
/// the other one 3 mm off; four older captures of a building stand 1 to 2 m off a slot).
const SLOT_BUILDING_M: f32 = 3.0;
/// What the pak path of a station building slice has.
const BUILDING_PATH_MARK: &str = "/craftingstation_t";
/// Where the open world's collision keeps the solids of a slice the sim spawns by a card: the
/// origin of the slice's own frame (content-tool `collision`).
pub(super) const OWN_FRAME_ORIGIN: [f32; 3] = [0.0; 3];
/// The turn of a place state without a rotation: none (the quaternion x, y, z, w).
const NO_TURN: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
/// The scale of `place_of` when the scale goes on as its own factors.
const UNIT_SCALE: f32 = 1.0;
/// The axes of a place.
const AXES: usize = 3;
/// The ids of one slot: one per station type it can show.
const IDS_PER_SLOT: usize = 8;

/// What a slot shows as a camp of its own ([`camp_key`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TownCamp {
    Station,
    Building,
}

/// The key of the camp that shows `what` of id `id` (a slot's id for one station type): the
/// same in every sim ([`Stations::place_keyed_camp`]), and another one for each station type, so
/// a slot whose type changed comes into the views as a new camp (module doc).
fn camp_key(id: usize, what: TownCamp) -> u64 {
    let id = id as u64;
    match what {
        TownCamp::Station => id * 2,
        TownCamp::Building => id * 2 + 1,
    }
}

/// The settlement stations this sim shows: per slot of the table, its slot key and the station
/// type it shows.
#[derive(Debug, Clone, Default)]
pub(super) struct TownStationsShown {
    shown: Vec<Option<(u64, u8)>>,
    /// Per slot, the slot key of its shown building ([`take_slot_buildings`]).
    buildings: Vec<Option<u64>>,
    /// The solids of each slot's shown slice and building.
    bodies: Vec<Vec<Body>>,
    /// The solids of the trading post buildings and of the town props, which always stand;
    /// `None` before the first sync.
    standing: Option<Vec<Body>>,
    /// The solids of all shown slices, of the trading post buildings and of the town props, as
    /// the players' ground has them.
    solids: Option<Arc<CollisionIndex>>,
}

/// Two are equal when they show the same slices: the index only places their solids.
impl PartialEq for TownStationsShown {
    fn eq(&self, other: &Self) -> bool {
        self.shown == other.shown
            && self.buildings == other.buildings
            && self.bodies == other.bodies
            && self.standing == other.standing
    }
}

impl TownStationsShown {
    /// Shows each slot of `table` among `stations` as the slice of the claim tier `tier_of` gives
    /// its territory and upgrade, with the slice's solids of `solids` at the slot's place; a
    /// slot whose station type changed leaves every view and comes back as the new one (module
    /// doc). With its station, a slot shows its building of `slot_buildings` as the building
    /// slice that its shown station slice names in `buildings` (the building it was captured
    /// as when the table names none). The first sync adds the solids of the trading post
    /// buildings and of the town props `props`.
    #[allow(clippy::too_many_arguments)]
    fn sync(
        &mut self,
        table: &TownStations,
        props: &TownProps,
        slot_buildings: &[Option<TownProp>],
        buildings: &StationBuildings,
        stations: &mut Stations,
        solids: &SliceSolids,
        tier_of: impl Fn(u16, u8) -> u8,
    ) {
        let slots = table.slots();
        self.shown.resize(slots.len(), None);
        self.buildings.resize(slots.len(), None);
        self.bodies.resize(slots.len(), Vec::new());
        let mut changed = self.standing.is_none();
        let standing = self.standing.get_or_insert_with(|| {
            let mut bodies = super::trading_post_cards::solids(solids);
            bodies.extend(props_solids(props, solids));
            bodies
        });
        for (index, slot) in slots.iter().enumerate() {
            let tier = tier_of(slot.territory, slot.upgrade);
            let station_type = station_tier(slot.upgrade, tier);
            let shown = self.shown[index];
            if shown.is_some_and(|(_, shown_type)| shown_type == station_type) {
                continue;
            }
            if let Some((number, _)) = shown {
                stations.remove_camp(number);
            }
            if let Some(number) = self.buildings[index].take() {
                stations.remove_camp(number);
            }
            let station = town_station(table, index, slot, tier);
            let slice = table.slice_of(slot, tier);
            let mut bodies: Vec<Body> = station
                .as_ref()
                .zip(slice)
                .zip(place_state(std::iter::once(slot.place.as_slice())))
                .map(|((_, slice), place)| card_solids(solids, slice.asset, &place))
                .unwrap_or_default();
            if let Some(prop) = slot_buildings.get(index).and_then(Option::as_ref) {
                let asset = slice
                    .and_then(|slice| buildings.building_of(slice.asset))
                    .unwrap_or(prop.asset);
                let id = index * IDS_PER_SLOT + usize::from(station_type);
                let building = spawned_station(
                    dynamic_ref(TOWN_BUILDING_NAMESPACE, id),
                    asset,
                    prop.members.iter().map(Vec::as_slice),
                    String::new(),
                    Vec::new(),
                );
                if let Some(place) = place_state(prop.members.iter().map(Vec::as_slice)) {
                    bodies.extend(card_solids(solids, asset, &place));
                }
                self.buildings[index] = building.map(|building| {
                    stations.place_keyed_camp(camp_key(id, TownCamp::Building), building)
                });
            }
            self.bodies[index] = bodies;
            let id = index * IDS_PER_SLOT + usize::from(station_type);
            self.shown[index] = station.map(|station| {
                let number = stations.place_keyed_camp(camp_key(id, TownCamp::Station), station);
                (number, station_type)
            });
            changed = true;
        }
        if changed {
            self.solids = solids.index([self.bodies.concat(), standing.clone()].concat());
        }
    }
}

impl SimWorld {
    /// Shows each settlement station at the tier its claim has now ([`TownStationsShown::sync`]).
    /// Only the open world's sim has the settlements.
    pub(super) fn tick_town_stations(&mut self) {
        if self.is_tutorial() || self.settings.instance_role {
            return;
        }
        let dominion = self.territories.dominion();
        self.town_stations.sync(
            &self.content.town_stations,
            &self.content.town_props,
            &self.content.town_station_buildings,
            &self.content.station_buildings,
            &mut self.stations,
            &self.content.slice_solids,
            |territory, upgrade| dominion.tier(territory, upgrade),
        );
        let solids = &self.town_stations.solids;
        let mut query = self.world.query::<&mut Player>();
        for mut player in query.iter_mut(&mut self.world) {
            let same = match (&player.solids, solids) {
                (Some(held), Some(shown)) => Arc::ptr_eq(held, shown),
                (held, shown) => held.is_none() && shown.is_none(),
            };
            if !same {
                player.solids.clone_from(solids);
            }
        }
    }
}

/// The solids of the town props `props`, each where its card's place state puts it
/// ([`card_solids`]); a prop without a place state has none, as it is in no view.
fn props_solids(props: &TownProps, solids: &SliceSolids) -> Vec<Body> {
    props
        .iter()
        .filter_map(|prop| {
            place_state(prop.members.iter().map(Vec::as_slice))
                .map(|place| card_solids(solids, prop.asset, &place))
        })
        .flatten()
        .collect()
}

/// Takes the station buildings of the slots of `stations` out of `props`: per slot, the
/// building prop (a [`BUILDING_PATH_MARK`] slice) nearest its place within [`SLOT_BUILDING_M`],
/// `None` when it has none. Every other building prop that near a slot goes too (an older
/// capture's building of that slot); props near no slot stay. The sim shows a slot's building
/// with its station, of its station's tier ([`TownStationsShown::sync`]).
pub(crate) fn take_slot_buildings(
    props: &mut TownProps,
    stations: &TownStations,
) -> Vec<Option<TownProp>> {
    fn at<'a>(members: impl IntoIterator<Item = &'a [u8]>) -> Option<(f32, f32)> {
        place_state(members)
            .and_then(|place| place.position)
            .map(|position| (position.x, position.y))
    }
    let slots: Vec<Option<(f32, f32)>> = stations
        .slots()
        .iter()
        .map(|slot| at(std::iter::once(slot.place.as_slice())))
        .collect();
    let mut nearest: Vec<Option<(usize, f32)>> = vec![None; slots.len()];
    let mut taken = vec![false; props.len()];
    for (prop_index, prop) in props.iter().enumerate() {
        if !prop
            .slice
            .as_deref()
            .is_some_and(|slice| slice.contains(BUILDING_PATH_MARK))
        {
            continue;
        }
        let Some((x, y)) = at(prop.members.iter().map(Vec::as_slice)) else {
            continue;
        };
        for (slot, place) in slots.iter().enumerate() {
            let Some((slot_x, slot_y)) = place else {
                continue;
            };
            let distance = (x - slot_x).hypot(y - slot_y);
            if distance > SLOT_BUILDING_M {
                continue;
            }
            taken[prop_index] = true;
            if nearest[slot].is_none_or(|(_, best)| distance < best) {
                nearest[slot] = Some((prop_index, distance));
            }
        }
    }
    let all: Vec<TownProp> = props.iter().cloned().collect();
    let buildings = nearest
        .into_iter()
        .map(|found| found.map(|(prop_index, _)| all[prop_index].clone()))
        .collect();
    *props = all
        .into_iter()
        .zip(taken)
        .filter_map(|(prop, taken)| (!taken).then_some(prop))
        .collect();
    buildings
}

/// The place state among the bundle members `members` (each the bytes of one member); `None`
/// when none reads as one.
pub(super) fn place_state<'a>(
    members: impl IntoIterator<Item = &'a [u8]>,
) -> Option<PositionInTheWorldReplicatedState> {
    members
        .into_iter()
        .find_map(|bytes| match BundleMember::read_from(bytes).ok()?.0.state {
            MemberState::Position(place) => Some(place),
            _ => None,
        })
}

/// The solids of the dynamic slice `asset` that a card places as its place state `place` says:
/// the slice's solids that the level collision of `solids` keeps at the origin of the slice's
/// own frame, moved, turned and scaled as the client puts the slice it shows (module doc).
/// Empty when the state holds no position or the collision keeps no such slice.
pub(super) fn card_solids(
    solids: &SliceSolids,
    asset: [u8; 16],
    place: &PositionInTheWorldReplicatedState,
) -> Vec<Body> {
    let Some(at) = place.position else {
        return Vec::new();
    };
    let turn = place
        .rotation
        .map_or(NO_TURN, |rotation| rotation.quaternion());
    let factors = place
        .scale
        .map_or([UNIT_SCALE; AXES], |scale| scale.factors());
    let card = compose(
        &place_of(turn, UNIT_SCALE, [at.x, at.y, at.z()]),
        &scaled(factors),
    );
    solids
        .bodies_of(asset, DYNAMIC_SLICE_SUB_ID, OWN_FRAME_ORIGIN)
        .into_iter()
        .map(|body| Body {
            geometry: body.geometry,
            place: compose(&card, &body.place),
        })
        .collect()
}

/// The place that scales by `factors` along x, y and z.
fn scaled(factors: [f32; AXES]) -> Affine {
    let mut place = IDENTITY_AFFINE;
    for (axis, factor) in factors.into_iter().enumerate() {
        place[axis][axis] = factor;
    }
    place
}

/// The station slot `slot` (index `index` of `table`) shows at the claim tier `tier`; `None`
/// when the table has no slice for it or its states do not read.
fn town_station(
    table: &TownStations,
    index: usize,
    slot: &TownStationSlot,
    tier: u8,
) -> Option<Station> {
    let slice = table.slice_of(slot, tier)?;
    let id = index * IDS_PER_SLOT + usize::from(slice.tier);
    spawned_station(
        dynamic_ref(TOWN_STATION_NAMESPACE, id),
        slice.asset,
        std::iter::once(slot.place.as_slice()).chain(slice.members.iter().map(Vec::as_slice)),
        slice.station_type.clone(),
        slice.name.as_bytes().to_vec(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use nw_content::town_stations::TownStations;

    use super::*;
    use crate::player_content::PlayerContent;
    use crate::world::tests::{join, world_with_spawns};

    /// The Windsward smelter slot and its type-3 and type-4 slices (retail captures).
    const TABLE: &str = r#"{"slots": [
        {"territory": 6, "upgrade": 9, "place": "020d01034611c11f45284f5b164443f4ee", "alt": false}
      ], "slices": [
        {"upgrade": 9, "station_type": "Smelting3", "name": "@SmeltingT2_MasterName", "alt": false,
         "asset": "3c6f2d1aa36a5a1b8a4f2e7b9d1c0e55",
         "members": ["01ba180107050000017a00", "038b22010100", "04b22d010200000000"]},
        {"upgrade": 9, "station_type": "Smelting4", "name": "@SmeltingT3_MasterName", "alt": false,
         "asset": "1170a97191f759ac97698f128ab0609a",
         "members": ["01ba180107050000017a00", "038b22010100", "04b22d010200000000"]}
    ]}"#;

    fn world() -> SimWorld {
        let mut world = world_with_spawns(Vec::new());
        world.content = Arc::new(PlayerContent {
            town_stations: TownStations::parse(TABLE).expect("table"),
            ..PlayerContent::default()
        });
        world
    }

    #[test]
    fn a_settlement_station_stands_at_its_place_as_its_tier_s_slice() {
        let mut world = world();
        world.tick_town_stations();
        let (number, station_type) = world.town_stations.shown[0].expect("shown");
        assert_eq!(station_type, 3, "a new town's smelter: claim tier 0 + 3");
        let members = world.stations.members(number).expect("members");
        assert_eq!(members.len(), 5, "card, place and the three slice states");
        let hex = hex::encode(members[0].encode().expect("card"));
        assert!(
            hex.starts_with("000a01033c6f2d1aa36a5a1b8a4f2e7b9d1c0e5500000002"),
            "{hex}"
        );
        let near: Vec<u64> = world
            .stations
            .numbers_near(
                nw_sim_core::Position {
                    x: 9328.0,
                    y: 2693.0,
                    z: 57.0,
                },
                10.0,
            )
            .collect();
        assert_eq!(near, [number], "it stands at the retail smelter's place");
        world.tick_town_stations();
        assert_eq!(
            world.town_stations.shown[0].map(|(shown, _)| shown),
            Some(number),
            "an unchanged tier keeps the station"
        );
    }

    #[test]
    fn a_shown_station_s_solids_stand_in_the_players_ground() {
        use nw_world::collision::{DeferredSlice, Geometry, IDENTITY_AFFINE, LevelCollision};
        /// The smelter's floor: a box 0.5 m high on the station's place, as the carpentry
        /// station's floor stood 0.4 to 0.5 m above the terrain in the retail towns session.
        const FLOOR_HALF_M: f32 = 0.25;
        const SMELTER: &str = "3c6f2d1aa36a5a1b8a4f2e7b9d1c0e55";
        let table = TownStations::parse(TABLE).expect("table");
        let at = town_station(&table, 0, &table.slots()[0], 0)
            .expect("station")
            .position;
        let mut place = IDENTITY_AFFINE;
        place[2][3] = FLOOR_HALF_M;
        let mut slice = [0; 16];
        hex::decode_to_slice(SMELTER, &mut slice).expect("asset id");
        let collision = LevelCollision {
            geometries: vec![Geometry::Box {
                half_extents: [2.0, 2.0, FLOOR_HALF_M],
            }],
            deferred: vec![DeferredSlice {
                slice,
                sub_id: DYNAMIC_SLICE_SUB_ID,
                origin: OWN_FRAME_ORIGIN,
                bodies: vec![Body { geometry: 0, place }],
                healthy: Vec::new(),
                depleted: Vec::new(),
            }],
            ..LevelCollision::default()
        };
        let index = Arc::new(CollisionIndex::new(collision.clone()));
        let mut world = world();
        world.content = Arc::new(PlayerContent {
            town_stations: table,
            slice_solids: SliceSolids::of(&collision, &index),
            ..PlayerContent::default()
        });
        join(&mut world, 1, 0.0);
        world.tick_town_stations();
        let entity = world.player_by_number(1).expect("player");
        let solids = world
            .world
            .get::<Player>(entity)
            .and_then(|player| player.solids.clone())
            .expect("the station's solids");
        let floor = solids.floor_at(at.x, at.y, at.z + 1.0).expect("its floor");
        assert!(
            (floor - (at.z + 2.0 * FLOOR_HALF_M)).abs() < 1e-3,
            "{floor}"
        );
    }

    #[test]
    fn a_trading_post_building_stands_in_the_players_ground_without_any_station_slot() {
        use nw_messages::WorldPosition;
        use nw_world::collision::{DeferredSlice, Geometry, IDENTITY_AFFINE, LevelCollision};
        use nw_world::settlements::TRADING_POST_BUILDING;
        /// The Prydwen trading post building's point (its retail place state).
        const PRYDWEN: WorldPosition = WorldPosition {
            x: 7349.4575,
            y: 3743.714,
            z_raw: 6600,
        };
        /// Half the height of the test building's floor over its own origin, m.
        const FLOOR_HALF_M: f32 = 0.33;
        let mut place = IDENTITY_AFFINE;
        place[2][3] = FLOOR_HALF_M;
        let collision = LevelCollision {
            geometries: vec![Geometry::Box {
                half_extents: [6.0, 10.0, FLOOR_HALF_M],
            }],
            deferred: vec![DeferredSlice {
                slice: TRADING_POST_BUILDING.id,
                sub_id: TRADING_POST_BUILDING.sub_id,
                origin: [0.0; 3],
                bodies: vec![Body { geometry: 0, place }],
                healthy: Vec::new(),
                depleted: Vec::new(),
            }],
            ..LevelCollision::default()
        };
        let index = Arc::new(CollisionIndex::new(collision.clone()));
        let mut world = world_with_spawns(Vec::new());
        world.content = Arc::new(PlayerContent {
            slice_solids: SliceSolids::of(&collision, &index),
            ..PlayerContent::default()
        });
        join(&mut world, 1, 0.0);
        world.tick_town_stations();
        let entity = world.player_by_number(1).expect("player");
        let solids = world
            .world
            .get::<Player>(entity)
            .and_then(|player| player.solids.clone())
            .expect("the trading post's solids");
        let floor = solids
            .floor_at(PRYDWEN.x, PRYDWEN.y, PRYDWEN.z() + 1.0)
            .expect("the building's floor");
        assert!(
            (floor - (PRYDWEN.z() + 2.0 * FLOOR_HALF_M)).abs() < 1e-3,
            "{floor}"
        );
    }

    /// A town prop's solids stand where its card's place state puts the prop's slice: moved,
    /// turned and scaled as the state says (the client puts the slice it shows there).
    #[test]
    fn a_town_prop_s_solids_stand_at_its_card_s_place_turned_and_scaled() {
        use nw_content::town_props::TownProps;
        use nw_world::collision::{DeferredSlice, Geometry, IDENTITY_AFFINE, LevelCollision};
        /// A prop at (100, 200, 10.007) turned a quarter turn left (z of the turn 55,937 of
        /// 65,535) at twice its size (binary16 0x4000).
        const PROPS: &str = r#"{"props": [{"asset": "55555555555555555555555555555555",
            "members": ["010d010742c80000434800000d6903da81014000"]}]}"#;
        const AT: [f32; 3] = [100.0, 200.0, 10.007];
        /// The test box stands 2 m east of the slice's own origin, at twice that after the scale
        /// and north after the turn.
        const BOX_EAST_M: f32 = 2.0;
        const SCALE: f32 = 2.0;
        const TOLERANCE: f32 = 0.01;
        let props = TownProps::parse(PROPS).expect("props");
        let mut place = IDENTITY_AFFINE;
        place[0][3] = BOX_EAST_M;
        let collision = LevelCollision {
            geometries: vec![Geometry::Box {
                half_extents: [0.5, 0.5, 0.5],
            }],
            deferred: vec![DeferredSlice {
                slice: [0x55; 16],
                sub_id: DYNAMIC_SLICE_SUB_ID,
                origin: OWN_FRAME_ORIGIN,
                bodies: vec![Body { geometry: 0, place }],
                healthy: Vec::new(),
                depleted: Vec::new(),
            }],
            ..LevelCollision::default()
        };
        let index = Arc::new(CollisionIndex::new(collision.clone()));
        let bodies = props_solids(&props, &SliceSolids::of(&collision, &index));
        assert_eq!(bodies.len(), 1);
        let centre = nw_world::collision::transform_point(&bodies[0].place, [0.0; 3]);
        let expected = [AT[0], AT[1] + BOX_EAST_M * SCALE, AT[2]];
        for (axis, (got, want)) in centre.iter().zip(expected).enumerate() {
            assert!(
                (got - want).abs() < TOLERANCE,
                "axis {axis}: {got} against {want}"
            );
        }
        let corner = nw_world::collision::transform_point(&bodies[0].place, [1.0, 0.0, 0.0]);
        assert!(
            (corner[1] - centre[1] - SCALE).abs() < TOLERANCE,
            "one metre of the slice is two after the scale"
        );
    }

    #[test]
    fn a_use_of_a_settlement_station_opens_it_with_its_station_type() {
        const INTERACTION: u64 = 18_148_271_865_582_212_903;
        let mut world = world();
        world.tick_town_stations();
        let (number, _) = world.town_stations.shown[0].expect("shown");
        let gde_ref = world
            .stations
            .members(number)
            .and_then(|members| match &members[0].state {
                nw_messages::MemberState::GdeMetadata(card) => card.gde_ref,
                _ => None,
            })
            .expect("card id");
        join(&mut world, 1, 0.0);
        let entity = world.player_by_number(1).expect("player");
        world.open_station(
            entity,
            1,
            nw_messages::client_input::InteractionRequest {
                target: gde_ref,
                target_entity: nw_messages::facet_of_raw_id(&gde_ref),
                interaction: INTERACTION,
                kind: nw_messages::client_input::CRAFTING_STATION_KIND,
                gatherable: None,
            },
        );
        let player = world
            .world
            .get::<crate::world::Player>(entity)
            .expect("player");
        assert_eq!(player.station.as_deref(), Some("Smelting3"));
        assert_eq!(player.station_interaction, Some(INTERACTION));
    }

    #[test]
    fn a_raised_claim_tier_puts_the_next_slice_in_the_old_one_s_place() {
        let mut world = world();
        world.tick_town_stations();
        let (old, _) = world.town_stations.shown[0].expect("shown");
        let table = Arc::clone(&world.content);
        world.town_stations.sync(
            &table.town_stations,
            &table.town_props,
            &table.town_station_buildings,
            &table.station_buildings,
            &mut world.stations,
            &table.slice_solids,
            |territory, upgrade| u8::from(territory == 6 && upgrade == 9),
        );
        let (new, station_type) = world.town_stations.shown[0].expect("shown again");
        assert_eq!(station_type, 4, "claim tier 1: Smelting4");
        assert_ne!(new, old, "a new slot key: the old station left the views");
        assert!(world.stations.members(old).is_none());
        let card = hex::encode(
            world.stations.members(new).expect("new")[0]
                .encode()
                .expect("card"),
        );
        assert!(
            card.starts_with("000a01031170a97191f759ac97698f128ab0609a"),
            "{card}"
        );
    }

    /// The Windsward smelter's building as the captures hold it (the type-4 look) at the slot's
    /// place, and a lantern beside it.
    const PROPS: &str = r#"{"props": [
        {"asset": "77777777777777777777777777777777",
         "slice": "slices/structures/crafting/smelting/craftingstation_t4_smelting_complete.dynamicslice",
         "members": ["010d01034611c11f45284f5b164443f4ee"]},
        {"asset": "88888888888888888888888888888888",
         "slice": "slices/pois/assembly/crafting/props/lighting/lights/lantern_post/struc_ltrn_or_settlement.dynamicslice",
         "members": ["010d01034611c11f45284f5b164443f4ee"]}
    ]}"#;
    /// The building each smelter slice names.
    const TYPE_3_BUILDING: [u8; 16] = [0x22; 16];
    const TYPE_4_BUILDING: [u8; 16] = [0x44; 16];

    fn world_with_building() -> SimWorld {
        use nw_content::station_buildings::{StationBuilding, StationBuildings};
        let mut world = world_with_spawns(Vec::new());
        let town_stations = TownStations::parse(TABLE).expect("table");
        let mut town_props = TownProps::parse(PROPS).expect("props");
        let town_station_buildings = take_slot_buildings(&mut town_props, &town_stations);
        let building = |station: &str, building: [u8; 16]| {
            let mut asset = [0; 16];
            hex::decode_to_slice(station, &mut asset).expect("asset");
            StationBuilding {
                station: asset,
                station_slice: String::new(),
                building,
                building_slice: String::new(),
            }
        };
        world.content = Arc::new(PlayerContent {
            town_stations,
            town_props,
            town_station_buildings,
            station_buildings: StationBuildings::of(vec![
                building("3c6f2d1aa36a5a1b8a4f2e7b9d1c0e55", TYPE_3_BUILDING),
                building("1170a97191f759ac97698f128ab0609a", TYPE_4_BUILDING),
            ]),
            ..PlayerContent::default()
        });
        world
    }

    /// The asset of the card of slot key `number`.
    fn card_asset(world: &SimWorld, number: u64) -> [u8; 16] {
        match &world.stations.members(number).expect("members")[0].state {
            MemberState::GdeMetadata(card) => card.asset.expect("asset").id,
            other => panic!("not a card: {other:?}"),
        }
    }

    #[test]
    fn a_slot_s_building_leaves_the_props_and_the_lantern_stays() {
        let content = Arc::clone(&world_with_building().content);
        assert_eq!(content.town_props.len(), 1, "the lantern");
        assert_eq!(
            content.town_props.iter().next().expect("prop").asset,
            [0x88; 16]
        );
        assert_eq!(content.town_station_buildings.len(), 1);
        assert_eq!(
            content.town_station_buildings[0]
                .as_ref()
                .expect("building")
                .asset,
            [0x77; 16]
        );
    }

    #[test]
    fn a_slot_s_building_is_the_one_its_shown_station_names_and_follows_its_tier() {
        let mut world = world_with_building();
        world.tick_town_stations();
        let building = world.town_stations.buildings[0].expect("a building");
        assert_eq!(
            card_asset(&world, building),
            TYPE_3_BUILDING,
            "a new town's smelter: the building of its type-3 slice, not the captured type 4"
        );
        let table = Arc::clone(&world.content);
        world.town_stations.sync(
            &table.town_stations,
            &table.town_props,
            &table.town_station_buildings,
            &table.station_buildings,
            &mut world.stations,
            &table.slice_solids,
            |territory, upgrade| u8::from(territory == 6 && upgrade == 9),
        );
        let raised = world.town_stations.buildings[0].expect("a building again");
        assert_ne!(raised, building, "the old building left the views");
        assert!(world.stations.members(building).is_none());
        assert_eq!(card_asset(&world, raised), TYPE_4_BUILDING);
    }

    /// A player that another sim hands over keeps that sim's slot keys: each sim gives a slot's
    /// station and building the same keys, whatever camps it placed before.
    #[test]
    fn every_sim_gives_a_slot_s_station_and_building_the_same_slot_keys() {
        let mut first = world_with_building();
        first.tick_town_stations();
        let mut second = world_with_building();
        let camp = second
            .stations
            .members(first.town_stations.shown[0].expect("shown").0);
        assert!(camp.is_none(), "nothing placed yet");
        let station = Station {
            gde_ref: dynamic_ref(1, 1),
            position: nw_sim_core::Position {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            station_type: String::new(),
            name: Vec::new(),
            members: Vec::new(),
        };
        second.stations.place_camp(|_| station.clone());
        second.stations.place_camp(|_| station);
        second.tick_town_stations();
        assert_eq!(first.town_stations.shown, second.town_stations.shown);
        assert_eq!(
            first.town_stations.buildings,
            second.town_stations.buildings
        );
        let (number, _) = second.town_stations.shown[0].expect("shown");
        let building = second.town_stations.buildings[0].expect("a building");
        assert_ne!(number, building);
        assert_eq!(card_asset(&second, building), TYPE_3_BUILDING);
    }
}

/// The retail table of `local-data/content` in the open world level as a live sim loads it:
/// a guard of the town stations a player used live (2026-11-14, Monarch's Bluffs: all ten
/// opened).
#[cfg(all(test, feature = "local-data"))]
mod retail_tests {
    use std::sync::Arc;

    use nw_messages::client_input::{CRAFTING_STATION_KIND, InteractionRequest};

    use crate::world::Player;
    use crate::world::tests::{NOW, connection, join};

    /// 13 settlements x 10 crafts (town crafting stations study, 2026-11-14).
    const RETAIL_SLOTS: usize = 130;

    /// The solids of the 13 trading post buildings: the building slice's 84, at each.
    const TRADING_POST_SOLIDS: usize = 13 * 84;
    /// The live client's own places on the Prydwen trading post building's floors, where it
    /// stood (patched client trace, live 2026-12-09, records 3034, 3195 and 2605). The server,
    /// on the level's master slice, held the body 0.53 m under the client at the first two
    /// (112.17 m) and on a floor 0.49 m over it at the third.
    const PRYDWEN_FEET: [[f32; 3]; 3] = [
        [7346.745, 3734.968, 112.705],
        [7347.876, 3737.624, 112.703],
        [7352.421, 3742.146, 111.680],
    ];
    /// How far over the client's feet the floor search starts, m.
    const SEARCH_ABOVE_M: f32 = 0.5;
    /// How far the server's floor may lie from the client's feet, m (the place's height is a
    /// `u16` step of 0.03 m on the wire).
    const FLOOR_TOLERANCE_M: f32 = 0.04;

    #[test]
    fn every_retail_trading_post_building_stands_in_the_players_ground() {
        let (_level, mut world) = crate::quest_walk::tests::retail_world("trading-posts");
        assert_eq!(
            super::super::trading_post_cards::solids(&world.content.slice_solids).len(),
            TRADING_POST_SOLIDS
        );
        world.tick_town_stations();
        let solids = world.town_stations.solids.clone().expect("the solids");
        for [x, y, feet] in PRYDWEN_FEET {
            let found = solids
                .floor_at(x, y, feet + SEARCH_ABOVE_M)
                .unwrap_or_else(|| panic!("no floor at {x}, {y}"));
            assert!(
                (found - feet).abs() < FLOOR_TOLERANCE_M,
                "{x}, {y}: {found} against the client's {feet}"
            );
        }
    }
    const CRAFTS_PER_SETTLEMENT: usize = 10;
    /// Monarch's Bluffs (`12A_MSQ` story).
    const MONARCHS_BLUFFS: u16 = 12;
    const INTERACTION: u64 = 1;

    #[test]
    fn every_retail_settlement_station_stands_and_opens_with_its_station_type() {
        let (_level, mut world) = crate::quest_walk::tests::retail_world("town-stations");
        world.tick_town_stations();
        // Each shown slot's slice stands at its slot's place from the solids the level
        // collision keeps at the slice's own origin, at every tier (the t2 to t4 slices have
        // no deferred copy at the slots in the level).
        assert!(
            world.town_stations.solids.is_some(),
            "the stations stand in the ground"
        );
        let content = Arc::clone(&world.content);
        let slots = content.town_stations.slots();
        assert_eq!(slots.len(), RETAIL_SLOTS);
        assert_eq!(
            slots
                .iter()
                .filter(|slot| slot.territory == MONARCHS_BLUFFS)
                .count(),
            CRAFTS_PER_SETTLEMENT
        );
        for ((index, slot), number) in slots.iter().enumerate().zip(1..) {
            let tier = world
                .territories
                .dominion()
                .tier(slot.territory, slot.upgrade);
            let slice = content
                .town_stations
                .slice_of(slot, tier)
                .unwrap_or_else(|| panic!("slot {index}: no slice at tier {tier}"));
            let (shown, _) = world.town_stations.shown[index]
                .unwrap_or_else(|| panic!("slot {index}: not shown"));
            let card = world
                .stations
                .members(shown)
                .and_then(|members| match &members[0].state {
                    nw_messages::MemberState::GdeMetadata(card) => card.gde_ref,
                    _ => None,
                })
                .unwrap_or_else(|| panic!("slot {index}: no card"));
            join(&mut world, number, 0.0);
            world.interact(
                &connection(number),
                InteractionRequest {
                    target: card,
                    target_entity: nw_messages::facet_of_raw_id(&card),
                    interaction: INTERACTION,
                    kind: CRAFTING_STATION_KIND,
                    gatherable: None,
                },
                b"",
                NOW,
            );
            let entity = world.player_by_number(number).expect("player");
            let opened = world
                .world
                .get::<Player>(entity)
                .and_then(|player| player.station.clone());
            assert_eq!(
                opened.as_deref(),
                Some(slice.station_type.as_str()),
                "slot {index} (territory {}, upgrade {})",
                slot.territory,
                slot.upgrade
            );
        }
    }
}
