// SPDX-License-Identifier: AGPL-3.0-or-later
//! The open world's area spawners of plain gatherables ([`GatherableSpawner`]): the Winter
//! Convergence lost presents along the roads, one spawner per territory.
//!
//! Observed (game paks of build 25810808): each spawner names 150 locations, keeps 105 presents
//! (`m_liveCount`), spawns one again 180 s after one goes (`m_minRespawnRange` and
//! `m_maxRespawnRange`) and keeps its population (`m_maintainPopulation`); its alias names one
//! present slice, a gatherable with no encounter.
//!
//! Inferred (no retail capture of the event was studied):
//! - a spawner spawns only while its schedule is open ([`super::schedule_gate`]); when the
//!   schedule closes, every present it spawned goes;
//! - a spawner fills its live count at once when its schedule opens, each present at a free
//!   location picked at random, and a gathered present comes back at another free location
//!   after a respawn time picked in the range;
//! - a sim keeps its share of the live count: the share of the spawner's locations in its own
//!   cells, rounded up, at those locations;
//! - a slice of the remote config's red button list (`red-button-disable-spawn-slice-list`)
//!   does not spawn ([`SimWorld::red_buttoned`]).
//!
//! A present is a start object of the encounter objects ([`super::encounter_roots`]): a player
//! gathers it as any gatherable ([`super::gathering`]), the gather takes it away, and its
//! spawner sees it gone.

use nw_bus::Point;
use nw_world::dungeon_scripts::GatherableSpawner;

use super::SimWorld;

/// Milliseconds in one second.
const MS_PER_S: f32 = 1000.0;
/// The separator of a pak path.
const PATH_SEPARATOR: char = '/';
/// The extension of a dynamic slice.
const DYNAMIC_SLICE_SUFFIX: &str = ".dynamicslice";

/// One spawner and the presents it keeps.
#[derive(Debug, Clone, PartialEq)]
struct SpawnerRun {
    def: GatherableSpawner,
    /// The standing objects it spawned: (location index, entity number).
    standing: Vec<(usize, u64)>,
    /// When each of its next spawns is due (server ms).
    due_ms: Vec<u64>,
    /// It spawned at its last tick (its schedule was open).
    open: bool,
}

/// The open world's gatherable spawners.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct GatherableSpawners {
    runs: Vec<SpawnerRun>,
}

impl GatherableSpawners {
    /// The runs of `spawners`, nothing spawned, each location once ([`one_per_spot`]).
    pub(super) fn new(spawners: &[GatherableSpawner]) -> Self {
        Self {
            runs: spawners
                .iter()
                .map(|def| SpawnerRun {
                    def: one_per_spot(def),
                    standing: Vec::new(),
                    due_ms: Vec::new(),
                    open: false,
                })
                .collect(),
        }
    }

    /// How many objects its spawners keep standing on this sim.
    #[cfg(test)]
    pub(super) fn standing(&self) -> usize {
        self.runs.iter().map(|run| run.standing.len()).sum()
    }
}

/// Locations nearer than this to an earlier location of the same spawner are the same spot.
const SAME_SPOT_M: f32 = 0.5;

/// `def` with each spot's location once: a location within [`SAME_SPOT_M`] of an earlier one
/// goes. Observed (game paks of build 25810808): seven location pairs of four spawners stand at
/// the very same place (Everfall 27 and 28, 42 and 44, 61 and 69, 71 and 73; Edengrove 53 and 54;
/// Reekwater 44 and 45; Ebonscale Reach 46 and 47), where two presents stood at once in the
/// live world.
fn one_per_spot(def: &GatherableSpawner) -> GatherableSpawner {
    let mut kept: Vec<usize> = Vec::new();
    for (index, at) in def.locations.iter().enumerate() {
        let near = |other: &usize| {
            let [x, y, z] = def.locations[*other];
            (x - at[0]).hypot(y - at[1]).hypot(z - at[2]) < SAME_SPOT_M
        };
        if !kept.iter().any(near) {
            kept.push(index);
        }
    }
    let mut def = def.clone();
    def.turns_deg = kept
        .iter()
        .filter_map(|index| def.turns_deg.get(*index).copied())
        .collect();
    def.locations = kept.iter().map(|index| def.locations[*index]).collect();
    def
}

/// The share of `live_count` that falls to `own` of `total` locations, rounded up.
fn own_share(live_count: u32, own: usize, total: usize) -> usize {
    if total == 0 {
        return 0;
    }
    let live = usize::try_from(live_count).unwrap_or(usize::MAX);
    live.saturating_mul(own).div_ceil(total).min(own)
}

impl SimWorld {
    /// Whether slice `slice` (a pak path) is on the remote config's red button list: the list
    /// names slices by file name without the extension, any case (retail's
    /// `enc_winterconv_activity_gleamite_00`, the gleamite encounter).
    pub(super) fn red_buttoned(&self, slice: &str) -> bool {
        let file = slice.rsplit(PATH_SEPARATOR).next().unwrap_or(slice);
        let stem = file
            .len()
            .checked_sub(DYNAMIC_SLICE_SUFFIX.len())
            .filter(|at| file.is_char_boundary(*at))
            .filter(|at| file[*at..].eq_ignore_ascii_case(DYNAMIC_SLICE_SUFFIX))
            .map_or(file, |at| &file[..at]);
        self.content
            .gameplay
            .red_button
            .disabled_spawn_slices
            .iter()
            .any(|disabled| disabled.trim().eq_ignore_ascii_case(stem))
    }

    /// One step of the gatherable spawners at `now_ms` (server ms) ([`GatherableSpawners`]).
    pub(super) fn tick_gatherable_spawners(&mut self, now_ms: u64) {
        let unix_ms = self.unix_now_ms();
        let mut spawners = std::mem::take(&mut self.gatherable_spawners);
        for run in &mut spawners.runs {
            self.tick_gatherable_spawner(run, now_ms, unix_ms);
        }
        self.gatherable_spawners = spawners;
    }

    fn tick_gatherable_spawner(&mut self, run: &mut SpawnerRun, now_ms: u64, unix_ms: u64) {
        let slices: Vec<(String, u32)> = run
            .def
            .slices
            .iter()
            .filter(|slice| !self.red_buttoned(&slice.path))
            .map(|slice| (slice.path.clone(), slice.percent))
            .collect();
        let open = !slices.is_empty() && self.schedule_allows(run.def.schedule.as_ref(), unix_ms);
        if !open {
            if run.open {
                tracing::info!(
                    spawner = %run.def.name,
                    taken = run.standing.len(),
                    "gatherable spawner closed"
                );
            }
            for (_, number) in run.standing.drain(..) {
                self.encounter_objects.remove(number);
            }
            run.due_ms.clear();
            run.open = false;
            return;
        }
        let own: Vec<usize> = run
            .def
            .locations
            .iter()
            .enumerate()
            .filter(|(_, [x, y, z])| {
                self.owns(Point {
                    x: *x,
                    y: *y,
                    z: *z,
                })
            })
            .map(|(index, _)| index)
            .collect();
        // Cells move between sims (the director's checkerboard changes as sims join): a present
        // in a cell this sim gave away goes, and the cell's new owner spawns its own share there.
        let handed: Vec<u64> = run
            .standing
            .iter()
            .filter(|(location, _)| !own.contains(location))
            .map(|(_, number)| *number)
            .collect();
        if !handed.is_empty() {
            for number in &handed {
                self.encounter_objects.remove(*number);
            }
            run.standing.retain(|(_, number)| !handed.contains(number));
            tracing::info!(
                spawner = %run.def.name,
                handed = handed.len(),
                "gatherable spawner let go of the cells it no longer owns"
            );
        }
        let [low_s, high_s] = run.def.respawn_s;
        let low_ms = seconds_ms(low_s.min(high_s));
        let span_ms = seconds_ms(high_s.max(low_s)).saturating_sub(low_ms);
        let gone = run
            .standing
            .iter()
            .filter(|(_, number)| !self.encounter_objects.stands(*number))
            .count();
        run.standing
            .retain(|(_, number)| self.encounter_objects.stands(*number));
        for _ in 0..gone {
            let respawn_ms = low_ms.saturating_add(u64::from(
                self.dice
                    .below(u32::try_from(span_ms).unwrap_or(u32::MAX).saturating_add(1)),
            ));
            run.due_ms.push(now_ms.saturating_add(respawn_ms));
        }
        let share = own_share(run.def.live_count, own.len(), run.def.locations.len());
        let missing = share.saturating_sub(run.standing.len() + run.due_ms.len());
        run.due_ms.extend(std::iter::repeat_n(now_ms, missing));
        let mut spawned = 0_usize;
        while let Some(due) = run.due_ms.iter().position(|due_ms| *due_ms <= now_ms) {
            run.due_ms.swap_remove(due);
            if run.standing.len() >= share {
                continue;
            }
            let free: Vec<usize> = own
                .iter()
                .copied()
                .filter(|location| run.standing.iter().all(|(taken, _)| taken != location))
                .collect();
            let Some(location) = self.pick_of(&free) else {
                break;
            };
            let Some(slice) = self.weighted_slice(&slices) else {
                break;
            };
            let at = run.def.locations[location];
            let yaw_deg = run.def.turns_deg.get(location).copied().unwrap_or_default();
            if let Some(number) = self.encounter_objects.spawn(&slice, at, yaw_deg) {
                run.standing.push((location, number));
                spawned += 1;
            } else {
                tracing::warn!(spawner = %run.def.name, %slice, "gatherable slice is no start object");
                break;
            }
        }
        if !run.open && spawned > 0 {
            tracing::info!(
                spawner = %run.def.name,
                spawned,
                share,
                locations = own.len(),
                "gatherable spawner opened"
            );
        }
        run.open = true;
    }

    /// One of `items` at random; `None` when there is none.
    fn pick_of<T: Copy>(&mut self, items: &[T]) -> Option<T> {
        let count = u32::try_from(items.len()).ok().filter(|count| *count > 0)?;
        items
            .get(usize::try_from(self.dice.below(count)).ok()?)
            .copied()
    }

    /// One of `slices` (path, alias `Percent`) at random by its weight; equal weights when none
    /// has one.
    fn weighted_slice(&mut self, slices: &[(String, u32)]) -> Option<String> {
        let total: u32 = slices.iter().map(|(_, percent)| *percent).sum();
        if total == 0 {
            let index = self.pick_of(&(0..slices.len()).collect::<Vec<_>>())?;
            return slices.get(index).map(|(path, _)| path.clone());
        }
        let mut roll = self.dice.below(total);
        for (path, percent) in slices {
            if roll < *percent {
                return Some(path.clone());
            }
            roll -= percent;
        }
        None
    }
}

/// `seconds` in whole milliseconds.
fn seconds_ms(seconds: f32) -> u64 {
    // A respawn time of a few minutes.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a respawn time of a few minutes"
    )]
    let ms = (seconds.max(0.0) * MS_PER_S) as u64;
    ms
}

#[cfg(test)]
mod tests {
    use nw_world::dungeon_scripts::{PakObject, PakVariation, SliceVariant, TargetSlice};
    use nw_world::level_script::ScheduleConstraint;

    use super::*;
    use crate::world::tests::{table, world_with_spawns};

    const PRESENT: &str = "slices/holiday/winterconvergence/activities/lostpresent/winterconv_activity_lostpresent_standard_00.dynamicslice";
    const SCHEDULE: &str = "EventWinter";
    const RESPAWN_S: f32 = 180.0;
    const RESPAWN_MS: u64 = 180_000;
    const STEP_MS: u64 = 500;
    /// A row of the present's variant (any; the real one is the table's).
    const PRESENT_ROW: u16 = 18;

    /// Two locations of a spawner at one spot are one location: two presents never stand there
    /// at once.
    #[test]
    fn a_spot_named_twice_is_one_location() {
        let mut def = present_spawner();
        def.locations = vec![
            [10.0, 10.0, 0.0],
            [10.0, 10.0, 0.0],
            [10.2, 10.1, 0.0],
            [20.0, 10.0, 0.0],
        ];
        def.turns_deg = vec![0.0, 90.0, 180.0, 270.0];
        let kept = one_per_spot(&def);
        assert_eq!(kept.locations, vec![[10.0, 10.0, 0.0], [20.0, 10.0, 0.0]]);
        assert_eq!(kept.turns_deg, vec![0.0, 270.0]);
    }

    /// A present's card names its variant's row, by which the client spawns the present itself
    /// (without it the client showed only the present's idle sparkles).
    #[test]
    fn a_present_shows_its_variant_s_row() {
        let world = world_with_presents();
        assert_eq!(
            world.encounter_objects.variation_row(PRESENT),
            Some(PRESENT_ROW)
        );
    }

    #[test]
    fn a_sim_keeps_its_share_of_the_live_count() {
        assert_eq!(own_share(105, 150, 150), 105);
        assert_eq!(own_share(105, 0, 150), 0);
        assert_eq!(own_share(105, 75, 150), 53, "rounded up");
        assert_eq!(own_share(1, 3, 10), 1);
        assert_eq!(own_share(20, 3, 4), 3, "no more than its own locations");
        assert_eq!(own_share(5, 0, 0), 0);
    }

    fn present_spawner() -> GatherableSpawner {
        GatherableSpawner {
            name: "WintConv_Activity_LostPresent_SpawnGroup_Standard_Test".to_owned(),
            group: "coatgen/test/wintconv_test.dynamicslice#7".to_owned(),
            slices: vec![TargetSlice {
                path: PRESENT.to_owned(),
                guid: [7; 16],
                ..TargetSlice::default()
            }],
            locations: vec![
                [10.0, 10.0, 0.0],
                [20.0, 10.0, 0.0],
                [30.0, 10.0, 0.0],
                [40.0, 10.0, 0.0],
            ],
            turns_deg: vec![0.0, 90.0, 180.0, 270.0],
            live_count: 2,
            respawn_s: [RESPAWN_S, RESPAWN_S],
            schedule: Some(ScheduleConstraint {
                schedule: SCHEDULE.to_owned(),
                invert: false,
            }),
        }
    }

    fn world_with_presents() -> SimWorld {
        let mut world = world_with_spawns(Vec::new());
        world.set_table(&table(&["sim-a"])).expect("table");
        let made = world.encounter_objects.add_pak_objects(
            &[PakObject {
                slice: PRESENT.to_owned(),
                guid: [7; 16],
                position_component: Some(2),
                gatherable_component: 3,
                interact_component: Some(6),
                variation: Some(PakVariation {
                    component: 1,
                    variant: SliceVariant {
                        table: "Gatherable_Holiday".to_owned(),
                        id: "WinterConv_LostPresent".to_owned(),
                    },
                }),
                obstruction_components: vec![7],
                delayed_event_components: vec![5],
            }],
            |variant| (variant.id == "WinterConv_LostPresent").then_some(PRESENT_ROW),
        );
        assert_eq!(made, 1);
        world.gatherable_spawners = GatherableSpawners::new(&[present_spawner()]);
        world
    }

    /// The presents stand only while their schedule is open: the spawner fills its live count
    /// when the schedule opens, a gathered present comes back after the respawn time, and every
    /// present goes when the schedule closes.
    #[test]
    fn the_presents_stand_while_their_schedule_is_open() {
        let mut world = world_with_presents();
        let mut now_ms = 1_000;
        world.tick_gatherable_spawners(now_ms);
        assert_eq!(world.gatherable_spawners.standing(), 0, "closed schedule");
        world.open_schedule(SCHEDULE, 1, world.unix_now_ms());
        world.tick_gatherable_spawners(now_ms);
        assert_eq!(world.gatherable_spawners.standing(), 2, "the live count");
        let numbers: Vec<u64> = world.gatherable_spawners.runs[0]
            .standing
            .iter()
            .map(|(_, number)| *number)
            .collect();
        assert!(
            numbers
                .iter()
                .all(|number| world.encounter_objects.stands(*number))
        );
        let places: std::collections::BTreeSet<usize> = world.gatherable_spawners.runs[0]
            .standing
            .iter()
            .map(|(location, _)| *location)
            .collect();
        assert_eq!(places.len(), 2, "each at its own location");

        // A gather takes one away; it comes back after the respawn time.
        world.encounter_objects.remove(numbers[0]);
        now_ms += STEP_MS;
        world.tick_gatherable_spawners(now_ms);
        assert_eq!(world.gatherable_spawners.standing(), 1);
        world.tick_gatherable_spawners(now_ms + RESPAWN_MS - STEP_MS);
        assert_eq!(
            world.gatherable_spawners.standing(),
            1,
            "not before its time"
        );
        world.tick_gatherable_spawners(now_ms + RESPAWN_MS);
        assert_eq!(
            world.gatherable_spawners.standing(),
            2,
            "back after its time"
        );

        // The schedule closes: every present goes.
        let standing: Vec<u64> = world.gatherable_spawners.runs[0]
            .standing
            .iter()
            .map(|(_, number)| *number)
            .collect();
        world.open_schedule(SCHEDULE, 0, world.unix_now_ms());
        world.tick_gatherable_spawners(now_ms + RESPAWN_MS + STEP_MS);
        assert_eq!(world.gatherable_spawners.standing(), 0);
        assert!(
            standing
                .iter()
                .all(|number| !world.encounter_objects.stands(*number))
        );
    }

    /// A slice on the remote config's red button list does not spawn, by its file name in any
    /// case.
    #[test]
    fn a_red_buttoned_slice_does_not_spawn() {
        let mut world = world_with_presents();
        assert!(!world.red_buttoned(PRESENT));
        std::sync::Arc::get_mut(&mut world.content)
            .expect("the test world's own content")
            .gameplay
            .red_button
            .disabled_spawn_slices = vec!["WinterConv_Activity_LostPresent_Standard_00".to_owned()];
        assert!(world.red_buttoned(PRESENT));
        assert!(!world.red_buttoned(
            "slices/holiday/winterconvergence/activities/gleamites/enc_winterconv_activity_gleamite_00.dynamicslice"
        ));
        world.open_schedule(SCHEDULE, 1, world.unix_now_ms());
        world.tick_gatherable_spawners(1_000);
        assert_eq!(world.gatherable_spawners.standing(), 0);
    }

    /// A sim spawns only at the locations of its own cells.
    #[test]
    fn a_sim_spawns_only_in_its_own_cells() {
        let mut world = world_with_spawns(Vec::new());
        world.encounter_objects.add_pak_objects(
            &[PakObject {
                slice: PRESENT.to_owned(),
                guid: [7; 16],
                position_component: Some(1),
                gatherable_component: 3,
                interact_component: None,
                variation: None,
                obstruction_components: Vec::new(),
                delayed_event_components: Vec::new(),
            }],
            |_| None,
        );
        world.gatherable_spawners = GatherableSpawners::new(&[present_spawner()]);
        world.open_schedule(SCHEDULE, 1, world.unix_now_ms());
        world.tick_gatherable_spawners(1_000);
        assert_eq!(
            world.gatherable_spawners.standing(),
            0,
            "a sim with no cells"
        );
    }

    /// A sim that gives its cells away lets go of the presents in them (the new owner spawns its
    /// own), so two sims never hold presents for the same cells.
    #[test]
    fn a_sim_lets_go_of_the_presents_of_cells_it_gives_away() {
        let mut world = world_with_presents();
        world.open_schedule(SCHEDULE, 1, world.unix_now_ms());
        world.tick_gatherable_spawners(1_000);
        let numbers: Vec<u64> = world.gatherable_spawners.runs[0]
            .standing
            .iter()
            .map(|(_, number)| *number)
            .collect();
        assert_eq!(numbers.len(), 2);
        // A second sim joins and takes the west columns, where every location is.
        world.set_table(&table(&["sim-b", "sim-a"])).expect("table");
        assert!(
            !world.owns(Point {
                x: 10.0,
                y: 10.0,
                z: 0.0
            }),
            "the cells moved"
        );
        world.tick_gatherable_spawners(1_000 + STEP_MS);
        assert_eq!(world.gatherable_spawners.standing(), 0);
        assert!(
            numbers
                .iter()
                .all(|number| !world.encounter_objects.stands(*number))
        );
        // The cells come back: the share stands again at once.
        world.set_table(&table(&["sim-a"])).expect("table");
        world.tick_gatherable_spawners(1_000 + 2 * STEP_MS);
        assert_eq!(world.gatherable_spawners.standing(), 2);
    }
}
