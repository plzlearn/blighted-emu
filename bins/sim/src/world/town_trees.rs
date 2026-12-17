// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Winter Convergence Tree of Light of the towns (winter convergence findings, 2026-12-16):
//! its daily gift and the Event town project that raises its tier.
//!
//! **Old build** (depot 1063731, manifest 7466883100325656157):
//!
//! - Each town slice's `Event` station slot (`Public_Event_Centerpieces`, entity
//!   `WinterConvergence`) spawned `settlement_winterconv_treeoflife_master`, whose `Tree` entity
//!   spawns `slices/master_lootcontainer.dynamicslice` with the variant
//!   `WinterConv_Settlement_Tree_T1`; the tier slices `_t1` to `_t3` take `_T1` to `_T3`. The
//!   variant's gatherable `WinterConvSettlementTreeT{n}` is a loot container (`IsLootContainer`,
//!   `MinRespawnRate` and `MaxRespawnRate` 79200 s) that rolls `WinterConv_Settlement_Tree_T{n}`:
//!   the tier's present (once a day, the loot limit `WinterTree_Limit`), gypsum and holiday food.
//!   Its visual is the tier's gift pile (`Settlement_WinterConv_Tree_T{n}`: Forlorn, Magnificent
//!   and Exquisite Gift Pile).
//! - The projects `EventProjectId` (Tree of Light tier 1, 3000 points), `EventProjectId2`
//!   (tier 2, 5000 points) and `EventProjectId3` (all upgrades complete) are of progression type
//!   and category Event, cost 0; the town board missions `EventProjectId_1_*` and
//!   `EventProjectId2_2_*` add their points.
//! - Today's town slices keep the `Event` slot, empty, and the tree of each town's holiday props
//!   layer stands where the slot's tree stood (Brightwood exactly).
//!
//! **Inferred** (no retail capture of the event was studied):
//!
//! - The tree stands, at its town's tier, while `EventWinter` is open; a town without the Event
//!   upgrade has tier 1 (its first project raises it to 2).
//! - The Event project runs by itself in every town with a tree while the event is open
//!   ([`nw_db::run_event_projects`]); its points come from the town board missions as any town
//!   project's ([`super::town_projects`]).
//! - Each player opens the tree once until its lock resets, as an instanced loot container
//!   ([`super::gathering`]: the tree stays for every other player); the loot limit keeps the
//!   present to one a day.

use nw_bus::Point;
use nw_content::territory_projects::EVENT;
use nw_db::EventProject;
use nw_sim_core::Position;

use super::SimWorld;
use super::town_projects::EventRun;

/// The schedule that opens Winter Convergence.
const SCHEDULE: &str = "EventWinter";

/// The upgrade id of the Event category (`SettlementProgressionCategory` Event; the claims list
/// its tier with the others, [`super::invasions::UPGRADE_IDS`]).
pub(super) const EVENT_UPGRADE: u8 = 20;

/// The first and the last tier of a tree.
const FIRST_TIER: u8 = 1;
const LAST_TIER: u8 = 3;

/// The start object of each tier's tree, by tier from 1: the old build's tree slice, whose loot
/// container the dungeon scripts file holds under that name (`content-tool dungeon-scripts`).
const TIER_SLICES: [&str; 3] = [
    "slices/holiday/winterconvergence/activities/treeoflife/settlement_winterconv_treeoflife_t1.dynamicslice",
    "slices/holiday/winterconvergence/activities/treeoflife/settlement_winterconv_treeoflife_t2.dynamicslice",
    "slices/holiday/winterconvergence/activities/treeoflife/settlement_winterconv_treeoflife_t3.dynamicslice",
];

/// The gift pile of each tier's tree, by tier from 1: its loot container's `Visual_Loot`
/// (`Gatherable_LootContainers` `WinterConv_Settlement_Tree_T1` to `T3`: presents, parchments
/// and gleamites, and from tier 2 a sled and poinsettias). Its prefab spawner is server
/// authoritative, so the sim spawns it beside the tree (`content-tool dungeon-scripts`,
/// `PakVisual`); a client shows no pile without it (live 2026-12-17: no tree had presents).
const TIER_PILES: [&str; 3] = [
    "slices/pois/winterholiday/settlement_wctree_decor/settlement_winterconv_tree_t1.dynamicslice",
    "slices/pois/winterholiday/settlement_wctree_decor/settlement_winterconv_tree_t2.dynamicslice",
    "slices/pois/winterholiday/settlement_wctree_decor/settlement_winterconv_tree_t3.dynamicslice",
];

/// How long an Event project runs past each territory read, ms: it runs on while the event is
/// open, and ends a day after the event closes.
const EVENT_RUN_MS: u64 = 86_400_000;

/// How far above the terrain the tree's floor is looked for, m (the paving of a town square).
const FLOOR_ABOVE_M: f32 = 1.5;

/// The floor of a tree that stands on a platform high above the terrain, by territory: Reekwater's
/// tree stands on a wooden platform over the water (live 2026-12-17: at the terrain, its VFX
/// were under the platform). Probed in the live collision: the platform's top is 84.66 to
/// 85.03 m around the trunk, the terrain (the water's floor) 73.31 m, and the tree's own
/// solids begin at 86.58 m (1.8 m above its foot, as at the other towns). Ebonscale Reach's and
/// Weaver's Fen's trees stand on stone platforms (live 2026-12-17: gift and pile under the
/// tree); the trunk's solids are 1.8 and 3.3 m above the platform's top, as Windsward's above
/// its terrain: Ebonscale Reach 99.90 and 101.43 m over a top of 98.14 m (lower floors 85.5 to
/// 97.5 m), Weaver's Fen 46.03 and 47.56 m over 44.19 to 44.27 m (terrain 39.8 m).
const RAISED_FLOORS: [(u16, f32); 3] = [(5, 84.8), (8, 98.1), (13, 44.25)];

/// A town's tree: its territory and where its trunk stands (the big tree
/// `jav_sup_cursedtree_wintconv_a` of the town's holiday props layer in the client patch).
#[derive(Debug, Clone, Copy, PartialEq)]
struct TownTree {
    territory: u16,
    x: f32,
    y: f32,
}

/// Where the trunk of the big tree stands from its pivot, m, unrotated: the gift pile's garland
/// rings the trunk, so the tree and its pile stand here (live 2026-12-17: at the pivot the
/// garland hung off one side of the trunk and cut into the other). Probed in the live
/// collision: the solids around the trunk are a disk of 6.3 m whose center is (0.06, -0.41)
/// from the pivot in Reekwater and (0.03, -0.33) in Windsward.
const TRUNK_OFFSET: [f32; 2] = [0.05, -0.37];

/// The yaw of the big tree of a town whose tree is turned, degrees by territory (the others
/// stand unturned): from the tree's transform in the holiday props layer.
const TURNED_TREES: [(u16, f32); 2] = [(14, 43.0), (16, -88.0)];

/// Where `tree`'s trunk stands: its pivot moved by [`TRUNK_OFFSET`] turned with the tree.
fn trunk_center(tree: TownTree) -> [f32; 2] {
    let yaw = TURNED_TREES
        .iter()
        .find(|(territory, _)| *territory == tree.territory)
        .map_or(0.0, |(_, degrees)| degrees.to_radians());
    let (sin, cos) = yaw.sin_cos();
    let [dx, dy] = TRUNK_OFFSET;
    [tree.x + dx * cos - dy * sin, tree.y + dx * sin + dy * cos]
}

/// The towns' trees, from the client patch's holiday props layers (`*_holiday_wc_props`).
const TOWN_TREES: [TownTree; 12] = [
    // Brimstone Sands (`16bs`).
    TownTree {
        territory: 16,
        x: 6421.9,
        y: 8420.0,
    },
    // Reekwater (`05wc`).
    TownTree {
        territory: 5,
        x: 11019.4,
        y: 3297.3,
    },
    // Brightwood (`02brightwood`).
    TownTree {
        territory: 2,
        x: 9576.4,
        y: 6329.9,
    },
    // Edengrove (`crater`).
    TownTree {
        territory: 14,
        x: 10922.0,
        y: 7911.6,
    },
    // Weaver's Fen (`13wf`).
    TownTree {
        territory: 13,
        x: 11428.6,
        y: 5271.2,
    },
    // Monarch's Bluffs (`monarchs_a10`).
    TownTree {
        territory: 12,
        x: 7368.5,
        y: 3746.3,
    },
    // Windsward (`06swindsward`).
    TownTree {
        territory: 6,
        x: 9339.1,
        y: 2710.3,
    },
    // Ebonscale Reach (`08qp`).
    TownTree {
        territory: 8,
        x: 7281.7,
        y: 5409.1,
    },
    // Everfall (`ef_a07`).
    TownTree {
        territory: 4,
        x: 8903.3,
        y: 4220.2,
    },
    // Restless Shore (`15rs`).
    TownTree {
        territory: 15,
        x: 12938.9,
        y: 4460.5,
    },
    // Cutlass Keys (`10ws`).
    TownTree {
        territory: 10,
        x: 7919.9,
        y: 1919.5,
    },
    // Mourningdale (`port_a02`).
    TownTree {
        territory: 11,
        x: 13165.6,
        y: 6972.0,
    },
];

/// The trees this sim keeps standing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct TownTrees {
    /// (index in [`TOWN_TREES`], its tier, its start object number).
    standing: Vec<(usize, u8, u64)>,
    /// The gift pile of each standing tree that has one: (index in [`TOWN_TREES`], its start
    /// object number).
    piles: Vec<(usize, u64)>,
    /// A tier's start object was missing (the content lacks the client patch's trees): logged
    /// once.
    missing: bool,
}

impl TownTrees {
    /// Whether start object `number` is a town tree.
    pub(super) fn has(&self, number: u64) -> bool {
        self.standing
            .iter()
            .any(|(_, _, standing)| *standing == number)
    }
}

/// The tier a tree shows for the Event upgrade tier `upgrade` (module doc).
fn tree_tier(upgrade: u8) -> u8 {
    upgrade.clamp(FIRST_TIER, LAST_TIER)
}

/// The Event projects of `projects`, by tier from 1: the levels of the Event upgrade that need
/// points (the last one, all upgrades complete, needs none).
fn event_projects(
    projects: &nw_content::territory_projects::TerritoryProjects,
) -> Vec<EventProject> {
    (FIRST_TIER..LAST_TIER)
        .map_while(|level| projects.of_level(EVENT_UPGRADE, level))
        .filter(|project| project.kind == EVENT && project.needed > 0)
        .map(|project| EventProject {
            project: project.crc,
            needed: project.needed,
        })
        .collect()
}

impl SimWorld {
    /// One step of the town trees: while `EventWinter` is open, each tree
    /// in this sim's cells stands at its town's tier, and the next territory read runs the towns'
    /// Event projects; when it closes, the trees go (module doc).
    pub(super) fn tick_town_trees(&mut self) {
        let unix_ms = self.unix_now_ms();
        let open = self.schedule_open(SCHEDULE, unix_ms);
        let projects = if open {
            event_projects(&self.content.territory_projects)
        } else {
            Vec::new()
        };
        self.territories
            .run_events((!projects.is_empty()).then(|| EventRun {
                territories: TOWN_TREES.iter().map(|tree| tree.territory).collect(),
                projects,
                now_ms: unix_ms,
                ends_ms: unix_ms.saturating_add(EVENT_RUN_MS),
            }));
        let mut trees = std::mem::take(&mut self.town_trees);
        trees.standing.retain(|(index, tier, number)| {
            let tree = TOWN_TREES[*index];
            let keep = open
                && self.encounter_objects.stands(*number)
                && self.owns(Point {
                    x: tree.x,
                    y: tree.y,
                    z: 0.0,
                })
                && *tier
                    == tree_tier(
                        self.territories
                            .dominion()
                            .tier(tree.territory, EVENT_UPGRADE),
                    );
            if !keep {
                self.encounter_objects.remove(*number);
            }
            keep
        });
        trees.piles.retain(|(index, number)| {
            let keep = trees
                .standing
                .iter()
                .any(|(standing, _, _)| standing == index);
            if !keep {
                self.encounter_objects.remove(*number);
            }
            keep
        });
        if open {
            for (index, tree) in TOWN_TREES.iter().enumerate() {
                if trees
                    .standing
                    .iter()
                    .any(|(standing, _, _)| *standing == index)
                    || !self.owns(Point {
                        x: tree.x,
                        y: tree.y,
                        z: 0.0,
                    })
                {
                    continue;
                }
                let tier = tree_tier(
                    self.territories
                        .dominion()
                        .tier(tree.territory, EVENT_UPGRADE),
                );
                let slice = TIER_SLICES[usize::from(tier - FIRST_TIER)];
                let [x, y] = trunk_center(*tree);
                let at = [x, y, self.town_tree_floor(*tree)];
                match self.encounter_objects.spawn(slice, at, 0.0) {
                    Some(number) => {
                        tracing::info!(
                            territory = tree.territory,
                            tier,
                            number,
                            "town tree stands"
                        );
                        trees.standing.push((index, tier, number));
                        let pile = TIER_PILES[usize::from(tier - FIRST_TIER)];
                        if let Some(pile) = self.encounter_objects.spawn(pile, at, 0.0) {
                            trees.piles.push((index, pile));
                        }
                    }
                    None if !trees.missing => {
                        tracing::warn!(
                            slice,
                            "town tree has no start object; the content lacks it"
                        );
                        trees.missing = true;
                    }
                    None => {}
                }
            }
        }
        self.town_trees = trees;
    }

    /// The floor at the foot of `tree`: its raised floor ([`RAISED_FLOORS`]), else the walkable
    /// floor up to [`FLOOR_ABOVE_M`] above the terrain (a town square's paving), else the
    /// terrain.
    fn town_tree_floor(&self, tree: TownTree) -> f32 {
        if let Some((_, floor)) = RAISED_FLOORS
            .iter()
            .find(|(territory, _)| *territory == tree.territory)
        {
            return *floor;
        }
        let terrain = self.ground.height_at(tree.x, tree.y).unwrap_or_default();
        self.ground
            .floor_at(tree.x, tree.y, terrain + FLOOR_ABOVE_M)
            .filter(|floor| *floor >= terrain - FLOOR_ABOVE_M && *floor <= terrain + FLOOR_ABOVE_M)
            .unwrap_or(terrain)
    }

    /// The position of town tree `number`, when it stands here.
    pub(super) fn town_tree_at(&self, number: u64) -> Option<Position> {
        self.town_trees
            .has(number)
            .then(|| self.encounter_objects.position_of(number))
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use nw_content::territory_projects::{TerritoryProject, TerritoryProjects};

    use super::*;

    fn project(id: &str, level: u8, needed: u32) -> TerritoryProject {
        TerritoryProject {
            id: id.to_owned(),
            crc: nw_formats::objectstream::lowercase_crc32(id),
            kind: EVENT,
            upgrade: Some(EVENT_UPGRADE),
            level,
            cost: 0,
            needed,
            run_ms: 86_400_000,
            buff: None,
        }
    }

    #[test]
    fn a_town_without_the_upgrade_shows_the_first_tier() {
        assert_eq!(tree_tier(0), 1);
        assert_eq!(tree_tier(2), 2);
        assert_eq!(tree_tier(3), 3);
        assert_eq!(tree_tier(9), 3);
    }

    #[test]
    fn the_event_projects_are_those_that_need_points_by_tier() {
        // The old build's rows: EventProjectId 3000, EventProjectId2 5000, EventProjectId3 0.
        let projects = TerritoryProjects::build(
            [
                project("EventProjectId3", 3, 0),
                project("EventProjectId", 1, 3000),
                project("EventProjectId2", 2, 5000),
            ],
            [],
        );
        let run = event_projects(&projects);
        assert_eq!(
            run,
            vec![
                EventProject {
                    project: nw_formats::objectstream::lowercase_crc32("EventProjectId"),
                    needed: 3000,
                },
                EventProject {
                    project: nw_formats::objectstream::lowercase_crc32("EventProjectId2"),
                    needed: 5000,
                },
            ]
        );
    }

    #[test]
    fn tables_without_the_event_rows_run_no_project() {
        assert!(event_projects(&TerritoryProjects::default()).is_empty());
    }

    #[test]
    fn every_tree_stands_in_a_town_territory() {
        for tree in TOWN_TREES {
            assert!(
                (2..=16).contains(&tree.territory),
                "{} is no town territory",
                tree.territory
            );
        }
        let mut territories: Vec<u16> = TOWN_TREES.iter().map(|tree| tree.territory).collect();
        territories.sort_unstable();
        territories.dedup();
        assert_eq!(territories.len(), TOWN_TREES.len(), "one tree per town");
    }

    #[test]
    fn the_tree_stands_at_its_trunk_turned_with_the_tree() {
        let reekwater = TOWN_TREES[1];
        let [x, y] = trunk_center(reekwater);
        assert!((x - reekwater.x - TRUNK_OFFSET[0]).abs() < 1e-3);
        assert!((y - reekwater.y - TRUNK_OFFSET[1]).abs() < 1e-3);
        let brimstone = TOWN_TREES[0];
        let [x, y] = trunk_center(brimstone);
        // Turned -88 degrees, the offset to the south points nearly west.
        assert!(x - brimstone.x < -0.3);
        assert!((y - brimstone.y).abs() < 0.1);
        for (territory, _) in TURNED_TREES {
            assert!(TOWN_TREES.iter().any(|tree| tree.territory == territory));
        }
    }

    #[test]
    fn each_tier_has_its_own_gift_pile_and_each_raised_floor_a_tree() {
        let mut piles = TIER_PILES.to_vec();
        piles.dedup();
        assert_eq!(piles.len(), usize::from(LAST_TIER - FIRST_TIER + 1));
        for (territory, _) in RAISED_FLOORS {
            assert!(
                TOWN_TREES.iter().any(|tree| tree.territory == territory),
                "{territory} has no tree"
            );
        }
    }
}
