// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Winter Convergence villages (winter convergence findings, 2026-12-14): the Holiday Hut's
//! crafting station, the village sanctuary and the village fast travel shrine.
//!
//! Today's game data has no winter villages; the ProjectNP client patch brings back the four
//! village layers of the old Convergence build (depot 1063731, manifest 7466883100325656157).
//! Each village slice (`winter_convergence_village_48m_04_*`) holds the yeti `npc_BruteYeti`
//! (whose conversation opens the event shop) and the Holiday Hut cart, whose entity
//! `InteractBound1` has the interaction `OpenCraftingOption` with station
//! `wcStation`; the old build's recipes name it `wcstation1` (`javelindata_crafting_seasons`,
//! category `Tokens`). The server's level has no such station, so the client's open of it was
//! refused.
//!
//! The hut's entity id is the client's own (a level object of the village capital), and no
//! retail capture names it. So a station open that names no known station is taken as the
//! winter station, with its interact tag, when the player stands in a village while
//! `EventWinter` is open.
//!
//! The villages' centers and footprints are their capitals in the old build's
//! `*_holiday_wc_props.capitals.json` (a 35 m `Circle` footprint each).

use nw_sim_core::Position;

use super::SimWorld;
use crate::travel_rules::ShrinePoint;
use nw_world::metadata::SHRINE_LANDMARK_TYPE;

/// The schedule that opens Winter Convergence.
const SCHEDULE: &str = "EventWinter";
/// The station type of the Holiday Hut, as the old build's recipes name it.
pub(super) const STATION_TYPE: &str = "wcstation1";
/// The Holiday Hut's interact tag (its `InteractBound1` entity), which the quest step
/// `0424_0101_d_01_OpenConvergenceBox1` (`TaskInteract`) waits for.
pub(super) const INTERACT_TAG: &str = "wcStation";
/// How far from a village's center its station is taken, m: its 35 m footprint and a margin.
const VILLAGE_RADIUS_M: f32 = 36.0;
/// How far from a village's center its sanctuary reaches, m: the village's
/// `FastTravel_Sancturary_DetectionBounds` is a 100 m tall prism of 12 vertices 46 to 56 m from
/// the center that gives the `Sanctuary` status effect to players inside it; Inferred: a circle
/// of 50 m stands for it.
const SANCTUARY_RADIUS_M: f32 = 50.0;

/// A winter village: its center, the name key and territory id of its point of interest (the old
/// build's `javelindata_poidefinitions_*` rows, whose strings today's client still has), and its
/// fast travel shrine.
///
/// The village's `FastTravelPoint` entity is a respawn point of type 11
/// (`eRespawnType_FastTravelPoint`), and the old build's `region.metadata` has a shrine landmark
/// (type 27) at it, so the village is a spirit shrine fast travel point. As for a retail shrine
/// ([`crate::retail_home_points`]), the point's entity is the capital id of its level capital
/// (the village slice's capital in `*_holiday_wc_props.capitals.json`) and it lies on its shrine
/// landmark. Its landmark's territory ids are `area` (its `IsTerritory` territory), `territory`
/// and `subzone`; a 3713 names a shrine by one of them, and the village's is taken by the last two
/// (the area holds other shrines).
struct Village {
    x: f32,
    y: f32,
    name: &'static str,
    territory: u16,
    area: u32,
    subzone: u16,
    capital: u64,
    shrine: [f32; 3],
}

/// The four villages: Monarch's Bluffs, Brightwood, Everfall and Weaver's Fen.
const VILLAGES: [Village; 4] = [
    Village {
        x: 7244.0,
        y: 2416.0,
        name: "@ui_poi_wintervillage_30145",
        territory: 30145,
        area: 12,
        subzone: 9008,
        capital: 0xf777_18af_1d93_a753,
        shrine: [7241.8496, 2406.6943, 125.80197],
    },
    Village {
        x: 8593.0,
        y: 6266.0,
        name: "@ui_poi_40348_wintervillage",
        territory: 40348,
        area: 2,
        subzone: 9042,
        capital: 0xbe32_34ca_69e7_8db3,
        shrine: [8588.306, 6274.569, 228.61314],
    },
    Village {
        x: 10512.0,
        y: 4582.0,
        name: "@ui_poi_wintervillage_50151",
        territory: 50151,
        area: 4,
        subzone: 9031,
        capital: 0x434d_64fb_ab08_9583,
        shrine: [10504.187, 4575.7363, 148.98448],
    },
    Village {
        x: 11689.0,
        y: 6280.0,
        name: "@ui_poi_50300_wintervillage",
        territory: 50300,
        area: 13,
        subzone: 9153,
        capital: 0x926e_27fd_fe72_6ab3,
        shrine: [11691.841, 6271.1514, 177.276],
    },
];

/// The village within `radius_m` of whose center `position` lies.
fn village_within(position: Position, radius_m: f32) -> Option<&'static Village> {
    VILLAGES.iter().find(|village| {
        let center = Position {
            x: village.x,
            y: village.y,
            z: position.z,
        };
        center.horizontal_distance(position) <= radius_m
    })
}

/// The village whose footprint holds `position`.
fn village_at(position: Position) -> Option<&'static Village> {
    village_within(position, VILLAGE_RADIUS_M)
}

/// Whether `position` is in a village's sanctuary (while the villages stand).
pub(super) fn in_sanctuary(position: Position) -> bool {
    village_within(position, SANCTUARY_RADIUS_M).is_some()
}

/// The villages' shrine home points.
pub(super) fn shrine_points() -> impl Iterator<Item = ShrinePoint> {
    VILLAGES.iter().map(|village| ShrinePoint {
        entity: village.capital,
        position: village.shrine,
        crows_nest: false,
    })
}

/// Where a fast travel to the landmark of type `landmark_type` in area `territory` arrives (the
/// arrival and its `IsTerritory` territory, as [`crate::travel_rules::TravelRules::arrival`]),
/// for a village's shrine.
pub(super) fn shrine_arrival(landmark_type: u8, territory: u16) -> Option<([f32; 3], Option<u32>)> {
    if landmark_type != SHRINE_LANDMARK_TYPE {
        return None;
    }
    VILLAGES
        .iter()
        .find(|village| village.territory == territory || village.subzone == territory)
        .map(|village| (village.shrine, Some(village.area)))
}

impl SimWorld {
    /// Player `entity` entered territory `territory`: in a village while the villages
    /// stand, the village's point of interest is discovered and charted. Today's tables have no
    /// row for it (the old build's `javelindata_poidefinitions_*` rows name no achievements), but
    /// today's achievements still have `wintervillage_<territory>_discovered` and `_charted`
    /// (none for Brightwood's 40348). Inferred: the map shows a point of interest the player
    /// has discovered.
    pub(super) fn winter_village_entered(
        &mut self,
        entity: bevy_ecs::entity::Entity,
        territory: u16,
    ) {
        if !self.winter_villages_open() {
            return;
        }
        let Some(position) = self
            .world
            .get::<super::Body>(entity)
            .map(|body| body.motion.position())
        else {
            return;
        };
        let Some(village) = village_within(position, SANCTUARY_RADIUS_M) else {
            return;
        };
        let rules = &self.achievement_rules;
        let Some(mut player) = self.world.get_mut::<super::Player>(entity) else {
            return;
        };
        let number = player.number;
        if territory != village.territory {
            tracing::info!(
                player = number,
                territory,
                village = village.territory,
                "territory entered in a winter village"
            );
            return;
        }
        let mut granted = Vec::new();
        for kind in ["discovered", "charted"] {
            let achievement = format!("wintervillage_{territory}_{kind}");
            if !player.flow.has_achievement(rules, &achievement) {
                player.flow.set_achievement(rules, &achievement);
                if player.flow.has_achievement(rules, &achievement) {
                    granted.push(achievement);
                }
            }
        }
        tracing::info!(
            player = number,
            territory,
            ?granted,
            "winter village entered"
        );
    }

    /// Whether the winter villages stand: while `EventWinter` is open.
    pub(super) fn winter_villages_open(&self) -> bool {
        self.schedule_open(SCHEDULE, self.unix_now_ms())
    }

    /// The winter station (station type and answer name) for a player who opens a station this
    /// level does not have: while `EventWinter` is open and the player stands in a village.
    pub(super) fn winter_village_station(
        &self,
        entity: bevy_ecs::entity::Entity,
    ) -> Option<(String, Vec<u8>)> {
        if !self.winter_villages_open() {
            return None;
        }
        let position = self
            .world
            .get::<super::Body>(entity)
            .map(|body| body.motion.position())?;
        let village = village_at(position)?;
        Some((STATION_TYPE.to_owned(), village.name.as_bytes().to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_village_holds_its_footprint_only() {
        let at = |x, y| Position { x, y, z: 120.0 };
        assert!(
            village_at(at(7244.0, 2416.0)).is_some(),
            "Monarch's Bluffs center"
        );
        assert!(
            village_at(at(7244.0 + 35.0, 2416.0)).is_some(),
            "inside the footprint"
        );
        assert!(
            village_at(at(7244.0 + 40.0, 2416.0)).is_none(),
            "outside it"
        );
        assert_eq!(
            village_at(at(11690.0, 6281.0)).map(|village| village.name),
            Some("@ui_poi_50300_wintervillage")
        );
    }

    #[test]
    fn a_village_is_a_sanctuary_and_its_shrine_a_fast_travel_point() {
        let at = |x, y| Position { x, y, z: 120.0 };
        assert!(in_sanctuary(at(8593.0 + 45.0, 6266.0)), "inside the bounds");
        assert!(!in_sanctuary(at(8593.0 + 60.0, 6266.0)), "outside them");
        // A 3713 names the shrine by its point of interest or its subzone, not by the area.
        let (arrival, territory) = shrine_arrival(SHRINE_LANDMARK_TYPE, 30145).expect("shrine");
        assert_eq!((arrival[0], territory), (7241.8496, Some(12)));
        assert!(shrine_arrival(SHRINE_LANDMARK_TYPE, 9008).is_some());
        assert!(
            shrine_arrival(SHRINE_LANDMARK_TYPE, 12).is_none(),
            "the area has other shrines"
        );
        assert!(
            shrine_arrival(1, 30145).is_none(),
            "a settlement landmark type"
        );
        let points: Vec<_> = shrine_points().collect();
        assert_eq!(points.len(), 4);
        assert!(
            points.iter().all(|point| point.entity & 7 == 3),
            "capital ids (tag 3)"
        );
    }
}
