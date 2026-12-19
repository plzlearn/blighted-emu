// SPDX-License-Identifier: AGPL-3.0-or-later
//! The root groups of the open world's encounters (encounter states note, 2026-11-10): the
//! entity of each encounter slice that a player near it sees, with the encounter manager's
//! status (6786) and each stage's status history (2133).
//!
//! Observed (retail captures): a root group is the card of the encounter slice, the position,
//! the manager state `01 01 status:u32`, one stage state `01 01 count:u8 (sequence:u32
//! status:u32)*count` per `EncounterComponent` of the slice, and the states of the slice's other
//! replicated components (spawner, timelines, placement obstructions). Each component keeps its
//! number in every placement of one slice, so the table ([`nw_content::town_props`] in the
//! encounter roots file) holds the usual retail members of each slice, and this module rewrites
//! the position, the manager and the stages. The `k`-th stage state (by component number) is the
//! `k`-th `EncounterComponent` of the slice in stream order: the stage counts of all 240 placed
//! slices that retail shows match, and in one slice the finished, running and waiting waves had
//! 4, 3 and 2 history entries in that order. The status values are the client's
//! `eEncounterStatus_*` names in their order in our `NewWorld.exe` (Inferred: 0 to 4); a history
//! starts as retail's waiting stages do, `(0, 0) (1, 1)`.
//!
//! A stage's entity event on an entity of the encounter slice (dungeon gates note 2026-11-11,
//! Observed in the Dynasty Shipyard cave monolith) goes out on the root group, at the component
//! number of the target's component ([`EncounterRoots::entity_event`]): `Activate` on a
//! timeline starts it (1647, the root's next version), `Trigger` on a delayed event sends its
//! `totalDelayDuration` and, the delay later, its completion, and `Activate` or `Deactivate` on
//! a placement obstruction sets it to 1 or 0. Retail sent nothing for `Trigger` on a timeline
//! nor for `Activate` on a delayed event (4 of 4), and neither does the sim. Inferred: a started
//! timeline ends after its length as a gate's does ([`super::gates`]).
//!
//! The start objects ([`EncounterObjects`]) are the gatherable slices a stage spawns and its
//! destroyed objective counts (`Wave_01 - Objective: Interact IO`): retail sends each one a card
//! of its slice with a variation, position, gatherable controller, delayed event and placement
//! obstruction state (the encounter objects file, mined as the roots are). A player gathers it
//! as any gatherable ([`super::gathering`]); the gather ends it, and its stage counts it. The
//! table also holds objects a stage spawns that no player gathers (the holdout's solid door and
//! door animation; their checks are in `world_event_doors.rs`): they stand until a stage or the
//! encounter's end takes them away.

use std::collections::HashMap;

use nw_content::dungeon_gates::EntityComponent;
use nw_content::mob_prefabs::PrefabPlace;
use nw_content::town_props::TownProps;
use nw_messages::keyed_list::KeyedList;
use nw_messages::position::{PositionInTheWorldReplicatedState, Rotation, WorldPosition};
use nw_messages::timeline_state::{TIMELINE_TYPE_INDEX, TimelineState};
use nw_messages::{
    AssetId, BundleGroup, BundleMember, DYNAMIC_SLICE_SUB_ID, DelayedEventState,
    FIRST_DAMAGE_FLAGS, FullList, GdeMetadataReplicatedState, InteractState, MemberState,
    OBJECTIVES_TYPE_INDEX, ObjectiveRecord, ObjectivesState, PlacementObstructionState, Reader,
    ReplicatedList, TaskEntry, TaskKey, TaskWireState, VitalsData, VitalsSlot0, VitalsState,
    Writer,
};
use nw_sim_core::Position;
use nw_world::dungeon_scripts::{Encounter, EncounterTasks, PakObject, PakVisual, SliceVariant};

use crate::player_content::MobLook;

use super::crafting::{CARD_COMPONENT, dynamic_ref};
use super::dungeon_script::{
    EVENT_ACTIVATE, EVENT_DEACTIVATE, EVENT_TRIGGER, ObjectivePhase, TaskRun,
};
use super::gates::{gatherable_member, merge_members, seconds_ms, timeline_member};
use super::slots::Slot;
use super::unix_ns;

mod object_hits;
mod object_scripts;

use object_scripts::ScriptRun;

/// The entity numbers of the encounter roots start here.
pub(super) const ENCOUNTER_ROOT_ENTITY_BASE: u64 = 1 << 43;
/// The entity numbers of the encounters' start objects start here.
pub(super) const ENCOUNTER_OBJECT_ENTITY_BASE: u64 = 1 << 44;
/// Names the ids this server makes for start objects.
const OBJECT_NAMESPACE: u64 = 0x656e_636f_626a_6563;
/// Names the ids this server makes for encounter roots.
const ROOT_NAMESPACE: u64 = 0x656e_636f_756e_7472;
/// `MB::PositionInTheWorldReplicatedState`.
const POSITION_CLASS: u64 = 13;
/// `MB::EncounterManagerComponentReplicatedState`.
pub(super) const MANAGER_CLASS: u64 = 6786;
/// `MB::EncounterComponentReplicatedState`.
pub(super) const STAGE_CLASS: u64 = 2133;
/// The slot byte and child mask of a manager or stage state.
const STATE_HEAD: [u8; 2] = [0x01, 0x01];
/// `eEncounterStatus_Uninitialized`.
pub(super) const STATUS_UNINITIALIZED: u32 = 0;
/// `eEncounterStatus_NotStarted`.
pub(super) const STATUS_NOT_STARTED: u32 = 1;
/// `eEncounterStatus_InProgress`.
pub(super) const STATUS_IN_PROGRESS: u32 = 2;
/// `eEncounterStatus_Succeeded`.
pub(super) const STATUS_SUCCEEDED: u32 = 3;
/// `eEncounterStatus_Failed`.
pub(super) const STATUS_FAILED: u32 = 4;
/// The most entries a stage history keeps (Observed: the corrupted breach ledgers of
/// 2026-10-28 send histories of up to 10 entries, the longest from sequence 150 to 159: the
/// stage's newest 10, as a ring).
const MAX_HISTORY: usize = 10;
/// The entity event changes a root keeps for its viewers (Inferred: a viewer catches up within a
/// tick; a stage sends at most a few at once).
const MAX_EVENT_CHANGES: usize = 16;
/// The completion of a delayed event (retail `0583310103000001`: no delay left, completed).
const DELAY_DONE: DelayedEventState = DelayedEventState {
    total_delay_s: Some(0.0),
    completed: Some(true),
};

/// The status history of one stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct History {
    /// Its entries, oldest first: (sequence, status).
    entries: Vec<(u32, u32)>,
    /// The sequence of the next entry.
    next: u32,
}

impl Default for History {
    fn default() -> Self {
        Self {
            entries: vec![(0, STATUS_UNINITIALIZED), (1, STATUS_NOT_STARTED)],
            next: 2,
        }
    }
}

impl History {
    /// Its newest status.
    pub(super) fn status(&self) -> u32 {
        self.entries
            .last()
            .map_or(STATUS_UNINITIALIZED, |entry| entry.1)
    }

    /// Adds `status` when it is not the newest; `true` when it changed.
    pub(super) fn set(&mut self, status: u32) -> bool {
        if self.status() == status {
            return false;
        }
        self.entries.push((self.next, status));
        self.next += 1;
        if self.entries.len() > MAX_HISTORY {
            self.entries.remove(0);
        }
        true
    }

    pub(super) fn body(&self) -> Vec<u8> {
        let mut body = STATE_HEAD.to_vec();
        body.push(u8::try_from(self.entries.len()).unwrap_or(u8::MAX));
        for (sequence, status) in &self.entries {
            body.extend_from_slice(&sequence.to_be_bytes());
            body.extend_from_slice(&status.to_be_bytes());
        }
        body
    }
}

/// The root group of one encounter.
#[derive(Debug, Clone, PartialEq)]
struct Root {
    /// The encounter's index in the open world script.
    encounter: usize,
    position: Position,
    /// The card, the position and the slice's other states, as retail sent them.
    members: Vec<BundleMember>,
    manager_component: u64,
    /// The stage states' component numbers, by stage.
    stage_components: Vec<u64>,
    manager: u32,
    stages: Vec<History>,
    /// The sim owns the encounter: the root is shown.
    shown: bool,
    /// Counts its state changes, so each player gets each one once.
    version: u32,
    /// The member changes of stage entity events, with the version each came with.
    changes: Vec<(u32, BundleMember)>,
    /// Its objective member (3857), when the encounter has tasks and its slice an objectives
    /// component.
    objective: Option<RootObjective>,
}

/// The objective of an encounter's root (encounter objectives note): the task tree of the
/// encounter and the member's lists. Observed: retail makes it when the first task's stage
/// starts (accept time then), lists each task entry from its first progress in that order, a
/// timed task's start time while it runs, and at the end the instance in the completed list
/// with every other list empty. One version counter counts the member's changes; a list sent
/// carries the version of its own last change (`NH-MSQ-6.3` 29.864 s: completed v7, the
/// others v8).
#[derive(Debug, Clone, PartialEq)]
struct RootObjective {
    /// The component number of the root's objectives component.
    component: u64,
    tasks: EncounterTasks,
    /// The objective id, `PoI<name>[<entity id>]` (client `FUN_143a2f6b0`; Inferred: the
    /// encounter's name and the root's entity number, retail uses its runtime id).
    objective: u32,
    /// The encounter's index, for the instance numbers.
    encounter: usize,
    /// How many objectives it made.
    made: u64,
    /// The running objective: its record and task entries; `None` before the first and after
    /// the end.
    live: Option<(ObjectiveRecord, Vec<TaskEntry>)>,
    /// The running timed tasks' starts (Unix ns).
    start_times: Vec<(TaskKey, u64)>,
    /// A start time was sent: the list goes out from then on, also empty.
    start_times_sent: bool,
    /// The instances of its ended objectives (the last one).
    completed: Vec<u64>,
    /// The member's change counter.
    version: u64,
    /// The version of each list's last change: start times, completed, active and tasks;
    /// tracked keeps the first version (it stays empty).
    versions: ListVersions,
}

/// The version of each list's last change ([`RootObjective::versions`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ListVersions {
    start_times: u64,
    tracked: u64,
    completed: u64,
    active: u64,
    tasks: u64,
}

/// The prefix of an objective id (`DAT_148259cd8`, client `FUN_143a2f6b0`).
const OBJECTIVE_ID_PREFIX: &str = "PoI";
/// The high bits of the objective instances of the roots (Inferred: retail instances are
/// runtime numbers no capture explains; ours are the encounter's index and its count of
/// objectives under this prefix, apart from the players' quest instances).
const OBJECTIVE_INSTANCE_NAMESPACE: u64 = 0x506f_4900_0000_0000;
/// The bits of an objective instance that count the encounter's objectives.
const OBJECTIVE_COUNT_BITS: u32 = 20;
/// The progress of a done task that does not count, and of a done container.
const DONE_PROGRESS: u32 = 1;

impl RootObjective {
    fn new(
        component: u64,
        tasks: EncounterTasks,
        name: &str,
        number: u64,
        encounter: usize,
    ) -> Self {
        let objective = nw_formats::objectstream::lowercase_crc32(&format!(
            "{OBJECTIVE_ID_PREFIX}{name}[{number}]"
        ));
        Self {
            component,
            tasks,
            objective,
            encounter,
            made: 0,
            live: None,
            start_times: Vec::new(),
            start_times_sent: false,
            completed: Vec::new(),
            version: 0,
            versions: ListVersions::default(),
        }
    }

    /// The member's next version.
    fn bump(&mut self) -> u64 {
        self.version += 1;
        self.version
    }

    /// The task entries of `runs` (in task order), kept in the order of `entries`' first
    /// appearance: a task from its first count or its end, its container from the task's end,
    /// the root from the first container's end (progress: done containers; complete when all
    /// are).
    fn entries(&self, instance: u64, runs: &[TaskRun], entries: &[TaskEntry]) -> Vec<TaskEntry> {
        let mut computed = Vec::new();
        let entry = |index, task, progress, state| TaskEntry {
            instance,
            index,
            task,
            progress,
            state,
        };
        let mut done = 0_u32;
        for (task, run) in self.tasks.tasks.iter().zip(runs) {
            let state = if run.done {
                TaskWireState::Complete
            } else {
                TaskWireState::Active
            };
            let progress = if run.counts { run.count } else { DONE_PROGRESS };
            if run.done || (run.counts && run.count > 0) {
                computed.push(entry(task.index, task.task, progress, state));
            }
            if run.done {
                done += 1;
                computed.push(entry(
                    task.index + 1,
                    task.container,
                    DONE_PROGRESS,
                    TaskWireState::Complete,
                ));
            }
        }
        if done > 0 {
            let all = usize::try_from(done).is_ok_and(|done| done == self.tasks.tasks.len());
            let state = if all {
                TaskWireState::Complete
            } else {
                TaskWireState::Active
            };
            computed.push(entry(
                self.tasks.root_index,
                self.tasks.root_task,
                done,
                state,
            ));
        }
        let mut kept: Vec<TaskEntry> = entries
            .iter()
            .filter_map(|old| computed.iter().find(|new| new.index == old.index).copied())
            .collect();
        for new in computed {
            if !kept.iter().any(|old| old.index == new.index) {
                kept.push(new);
            }
        }
        kept
    }

    /// The objective after its encounter's step: `phase` (see [`ObjectivePhase`]); whether the
    /// member changed.
    fn step(&mut self, phase: Option<ObjectivePhase>) -> bool {
        match (self.live.take(), phase) {
            (None, Some(ObjectivePhase::Running(runs))) => {
                let Some(first_ms) = runs.iter().filter_map(|run| run.started_ms).min() else {
                    return false;
                };
                let index = u64::try_from(self.encounter).unwrap_or(u64::MAX);
                let instance = OBJECTIVE_INSTANCE_NAMESPACE
                    | (index << OBJECTIVE_COUNT_BITS)
                    | (self.made & ((1 << OBJECTIVE_COUNT_BITS) - 1));
                self.made += 1;
                let mut record = ObjectiveRecord::available(self.objective, instance);
                record.accept_time = unix_ns(first_ms);
                record.poi = true;
                let version = self.bump();
                self.versions.active = version;
                self.versions.tasks = version;
                if self.versions.tracked == 0 {
                    self.versions.tracked = version;
                }
                self.live = Some((record, Vec::new()));
                self.update(&runs);
                true
            }
            (Some(live), Some(ObjectivePhase::Running(runs))) => {
                self.live = Some(live);
                self.update(&runs)
            }
            (Some((record, _)), ended) => {
                let version = self.bump();
                if matches!(ended, Some(ObjectivePhase::Ended)) {
                    self.completed = vec![record.instance];
                    self.versions.completed = version;
                }
                self.versions.active = version;
                self.versions.tasks = version;
                if !self.start_times.is_empty() {
                    self.start_times.clear();
                    self.versions.start_times = version;
                }
                true
            }
            (None, Some(ObjectivePhase::Ended) | None) => false,
        }
    }

    /// Updates the running objective's entries and start times from `runs`; whether they
    /// changed.
    fn update(&mut self, runs: &[TaskRun]) -> bool {
        let Some((record, entries)) = &self.live else {
            return false;
        };
        let instance = record.instance;
        let new_entries = self.entries(instance, runs, entries);
        let new_starts: Vec<(TaskKey, u64)> = self
            .tasks
            .tasks
            .iter()
            .zip(runs)
            .filter(|(_, run)| run.timed && !run.done)
            .filter_map(|(task, run)| {
                Some((
                    TaskKey {
                        instance,
                        index: task.index,
                    },
                    unix_ns(run.started_ms?),
                ))
            })
            .collect();
        let entries_changed = new_entries != *entries;
        let starts_changed = new_starts != self.start_times;
        if !entries_changed && !starts_changed {
            return false;
        }
        let version = self.bump();
        if entries_changed {
            self.versions.tasks = version;
            if let Some((_, entries)) = &mut self.live {
                *entries = new_entries;
            }
        }
        if starts_changed {
            self.versions.start_times = version;
            self.start_times_sent |= !new_starts.is_empty();
            self.start_times = new_starts;
        }
        true
    }

    /// The member, once it made an objective.
    fn member(&self) -> Option<BundleMember> {
        if self.version == 0 {
            return None;
        }
        let full = |version: u64| Some(version);
        let (active, tasks) = match &self.live {
            Some((record, entries)) => (vec![record.clone()], entries.clone()),
            None => (Vec::new(), Vec::new()),
        };
        let state = ObjectivesState {
            task_start_times: self
                .start_times_sent
                .then(|| KeyedList::full(self.versions.start_times, self.start_times.clone())),
            tracked: Some(FullList {
                version: full(self.versions.tracked),
                elements: Vec::new(),
            }),
            completed: (!self.completed.is_empty()).then(|| {
                ReplicatedList::Full(FullList {
                    version: full(self.versions.completed),
                    elements: self.completed.clone(),
                })
            }),
            active: Some(FullList {
                version: full(self.versions.active),
                elements: active,
            }),
            tasks: Some(FullList {
                version: full(self.versions.tasks),
                elements: tasks,
            }),
            ..ObjectivesState::default()
        };
        let mut writer = Writer::new();
        match state.write(&mut writer) {
            Ok(()) => Some(recorded(
                self.component,
                OBJECTIVES_TYPE_INDEX,
                writer.finish(),
            )),
            Err(reason) => {
                tracing::warn!(component = self.component, %reason, "encounter objective body");
                None
            }
        }
    }
}

/// A root change that goes out later.
#[derive(Debug, Clone, Copy, PartialEq)]
enum DueChange {
    /// A started timeline ends.
    TimelineEnd { component: u64, length_s: f32 },
    /// A triggered delayed event completes.
    DelayDone { component: u64 },
}

impl Root {
    /// The highest version of its timeline states (one counter per entity, Inferred).
    fn timeline_version(&self) -> u64 {
        self.members
            .iter()
            .filter_map(|member| match &member.state {
                MemberState::Recorded { class, body } if *class == TIMELINE_TYPE_INDEX => {
                    TimelineState::read(&mut Reader::new(body)).ok()?.version()
                }
                _ => None,
            })
            .max()
            .unwrap_or_default()
    }

    /// `member` changes: a new viewer gets it in the spawn group, a viewer that has the root
    /// gets it once.
    fn change(&mut self, member: BundleMember) {
        merge_members(&mut self.members, std::slice::from_ref(&member));
        self.version += 1;
        self.changes.push((self.version, member));
        if self.changes.len() > MAX_EVENT_CHANGES {
            self.changes.remove(0);
        }
    }

    /// Its timeline `component` starts or ends (`length_s` given) at its next version.
    fn play(&mut self, component: u64, length_s: Option<f32>) {
        let version = self.timeline_version() + 1;
        let state = match length_s {
            Some(length_s) => TimelineState::end(version, length_s),
            None => TimelineState::start(version),
        };
        if let Some(member) = timeline_member(component, &state) {
            self.change(member);
        }
    }

    fn manager_member(&self) -> BundleMember {
        recorded(
            self.manager_component,
            MANAGER_CLASS,
            manager_body(self.manager),
        )
    }

    /// The manager, the stages and the objective (once made) of the root.
    fn state_members(&self) -> impl Iterator<Item = BundleMember> + '_ {
        std::iter::once(self.manager_member())
            .chain(
                self.stage_components
                    .iter()
                    .zip(&self.stages)
                    .map(|(component, history)| recorded(*component, STAGE_CLASS, history.body())),
            )
            .chain(self.objective.as_ref().and_then(RootObjective::member))
    }
}

/// The card of slice `asset` with id `gde_ref`.
pub(super) fn card(asset: [u8; 16], gde_ref: [u8; nw_messages::RAW_ID_LEN]) -> BundleMember {
    BundleMember {
        component: CARD_COMPONENT,
        state: MemberState::GdeMetadata(GdeMetadataReplicatedState {
            asset: Some(AssetId {
                id: asset,
                sub_id: DYNAMIC_SLICE_SUB_ID,
            }),
            gde_ref: Some(gde_ref),
        }),
    }
}

/// The position state of component `component` at `at`, turned by `half_yaw` (radians, half
/// the yaw).
pub(super) fn place_member(component: u64, at: [f32; 3], half_yaw: f32) -> BundleMember {
    let [x, y, z] = at;
    BundleMember {
        component,
        state: MemberState::Position(PositionInTheWorldReplicatedState {
            position: WorldPosition::from_metres(x, y, z),
            rotation: Some(Rotation::of_quaternion([
                0.0,
                0.0,
                half_yaw.sin(),
                half_yaw.cos(),
            ])),
            scale: None,
        }),
    }
}

/// The members of a table row; `None` when one does not read.
fn row_members(members: &[Vec<u8>]) -> Option<Vec<BundleMember>> {
    members
        .iter()
        .map(|bytes| BundleMember::read_from(bytes).map(|(member, _)| member))
        .collect::<Result<Vec<_>, _>>()
        .ok()
}

/// The class of `MB::VariationComponentReplicatedState`: the variant row a slice shows.
pub(super) const VARIATION_CLASS: u64 = 14;
/// The first byte of a variation state body.
const VARIATION_HEAD: u8 = 0x01;
/// The field mask of a variation row of one byte (`Variation Index`).
const VARIATION_INDEX_8_BIT: u8 = 0x01;
/// The field mask of a variation row of two bytes, big end first (`Variation Index 16 Bit`).
const VARIATION_INDEX_16_BIT: u8 = 0x02;

/// The variation state body of row `row`: one byte for a row below 256, else two. Observed:
/// all 46 retail start object cards of a row below 256 send `01 01 row`, all 28 of a higher
/// row `01 02 row:u16` (the open world encounter objects table).
pub(super) fn variation_body(row: u16) -> Vec<u8> {
    match u8::try_from(row) {
        Ok(small) => vec![VARIATION_HEAD, VARIATION_INDEX_8_BIT, small],
        Err(_) => {
            let [high, low] = row.to_be_bytes();
            vec![VARIATION_HEAD, VARIATION_INDEX_16_BIT, high, low]
        }
    }
}

/// The encounter manager state body of `status` (`01 01 status:u32`).
pub(super) fn manager_body(status: u32) -> Vec<u8> {
    let mut body = STATE_HEAD.to_vec();
    body.extend_from_slice(&status.to_be_bytes());
    body
}

pub(super) fn recorded(component: u64, class: u64, body: Vec<u8>) -> BundleMember {
    BundleMember {
        component,
        state: MemberState::Recorded { class, body },
    }
}

/// The encounter roots of one sim.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct EncounterRoots {
    roots: Vec<Root>,
    /// The root of each encounter index.
    by_encounter: HashMap<usize, usize>,
    /// Changes that go out later: (due time, root, change).
    due: Vec<(u64, usize, DueChange)>,
}

impl EncounterRoots {
    /// The roots of the open world's `encounters` whose slice the table `table` holds with as
    /// many stage states as the encounter has stages; the others have no root (no retail group
    /// of their slice shows its layout).
    pub(super) fn build(table: &TownProps, encounters: &[Encounter]) -> Self {
        let by_slice: HashMap<&str, _> = table
            .iter()
            .filter_map(|row| Some((row.slice.as_deref()?, row)))
            .collect();
        let mut roots = Self::default();
        for (index, encounter) in encounters.iter().enumerate() {
            let Some(row) = by_slice.get(encounter.slice.as_str()) else {
                continue;
            };
            let Some(states) = row_members(&row.members) else {
                continue;
            };
            let class_of = |member: &BundleMember| member.state.type_index();
            let Some(manager_component) = states
                .iter()
                .find(|member| class_of(member) == MANAGER_CLASS)
                .map(|member| member.component)
            else {
                continue;
            };
            let mut stage_components: Vec<u64> = states
                .iter()
                .filter(|member| class_of(member) == STAGE_CLASS)
                .map(|member| member.component)
                .collect();
            stage_components.sort_unstable();
            if stage_components.len() != encounter.stages.len() {
                continue;
            }
            let [x, y, z] = encounter.position;
            let position = Position { x, y, z };
            let half_yaw = encounter.yaw_deg.to_radians() / 2.0;
            let members = std::iter::once(card(row.asset, dynamic_ref(ROOT_NAMESPACE, index)))
                .chain(
                    states
                        .into_iter()
                        .filter_map(|member| match class_of(&member) {
                            // A mined objectives member is a frozen retail body (another
                            // instance, accept time and tasks): the root's live objective
                            // replaces it.
                            MANAGER_CLASS | STAGE_CLASS | OBJECTIVES_TYPE_INDEX => None,
                            POSITION_CLASS => {
                                Some(place_member(member.component, encounter.position, half_yaw))
                            }
                            _ => Some(member),
                        }),
                )
                .collect();
            let number =
                ENCOUNTER_ROOT_ENTITY_BASE + u64::try_from(roots.roots.len()).unwrap_or_default();
            let objective = encounter
                .objectives_component
                .zip(encounter.objective_tasks())
                .map(|(component, tasks)| {
                    RootObjective::new(component, tasks, &encounter.name, number, index)
                });
            roots.by_encounter.insert(index, roots.roots.len());
            roots.roots.push(Root {
                encounter: index,
                position,
                members,
                manager_component,
                stages: vec![History::default(); stage_components.len()],
                stage_components,
                manager: STATUS_NOT_STARTED,
                shown: false,
                version: 0,
                changes: Vec::new(),
                objective,
            });
        }
        roots
    }

    /// How many encounters have a root.
    pub(super) fn len(&self) -> usize {
        self.roots.len()
    }

    /// Encounter `encounter` is `manager` and its stages `stages`, and this sim owns it
    /// (`owned`); a change goes to the players who see its root.
    pub(super) fn set(&mut self, encounter: usize, owned: bool, manager: u32, stages: &[u32]) {
        let Some(root) = self
            .by_encounter
            .get(&encounter)
            .and_then(|index| self.roots.get_mut(*index))
        else {
            return;
        };
        let mut changed = root.shown != owned || root.manager != manager;
        root.shown = owned;
        root.manager = manager;
        for (history, status) in root.stages.iter_mut().zip(stages) {
            changed |= history.set(*status);
        }
        if changed {
            root.version += 1;
        }
    }

    /// The objective of encounter `encounter` after its step: `phase` gives where it stands from
    /// the root's task tree (`None` when the root has no objective); a change goes to the
    /// players who see the root.
    pub(super) fn set_objective(
        &mut self,
        encounter: usize,
        phase: impl FnOnce(&EncounterTasks) -> Option<ObjectivePhase>,
    ) {
        let Some(root) = self
            .by_encounter
            .get(&encounter)
            .and_then(|index| self.roots.get_mut(*index))
        else {
            return;
        };
        let Some(objective) = &mut root.objective else {
            return;
        };
        let phase = phase(&objective.tasks);
        if objective.step(phase) {
            root.version += 1;
        }
    }

    /// A stage of encounter `encounter` sent entity event `event` at `now_ms` to an entity of
    /// its slice whose replicated components are `components` (see the module text).
    pub(super) fn entity_event(
        &mut self,
        encounter: usize,
        components: &[EntityComponent],
        event: u32,
        now_ms: u64,
    ) {
        let Some(&index) = self.by_encounter.get(&encounter) else {
            return;
        };
        let Some(root) = self.roots.get_mut(index) else {
            return;
        };
        for component in components {
            match (*component, event) {
                (
                    EntityComponent::Timeline {
                        component,
                        length_s,
                    },
                    EVENT_ACTIVATE,
                ) => {
                    root.play(component, None);
                    self.due.push((
                        now_ms.saturating_add(seconds_ms(length_s)),
                        index,
                        DueChange::TimelineEnd {
                            component,
                            length_s,
                        },
                    ));
                }
                (EntityComponent::DelayedEvent { component, delay_s }, EVENT_TRIGGER) => {
                    root.change(BundleMember {
                        component,
                        state: MemberState::DelayedEvent(DelayedEventState {
                            total_delay_s: Some(delay_s),
                            completed: None,
                        }),
                    });
                    self.due.push((
                        now_ms.saturating_add(seconds_ms(delay_s)),
                        index,
                        DueChange::DelayDone { component },
                    ));
                }
                (
                    EntityComponent::PlacementObstruction { component },
                    EVENT_ACTIVATE | EVENT_DEACTIVATE,
                ) => root.change(BundleMember {
                    component,
                    state: MemberState::PlacementObstruction(PlacementObstructionState {
                        has_completion_obstruction: Some(u8::from(event == EVENT_ACTIVATE)),
                    }),
                }),
                _ => {}
            }
        }
    }

    /// Sends the changes due at `now_ms` (timeline ends, delayed event completions).
    pub(super) fn tick(&mut self, now_ms: u64) {
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.due)
            .into_iter()
            .partition(|(at_ms, _, _)| *at_ms <= now_ms);
        self.due = later;
        for (_, index, change) in due {
            let Some(root) = self.roots.get_mut(index) else {
                continue;
            };
            match change {
                DueChange::TimelineEnd {
                    component,
                    length_s,
                } => root.play(component, Some(length_s)),
                DueChange::DelayDone { component } => root.change(BundleMember {
                    component,
                    state: MemberState::DelayedEvent(DELAY_DONE),
                }),
            }
        }
    }

    /// The entity numbers of the shown roots within `radius_m` of `position`.
    pub(super) fn numbers_near(
        &self,
        position: Position,
        radius_m: f32,
    ) -> impl Iterator<Item = u64> + '_ {
        (0_u64..)
            .zip(&self.roots)
            .filter(move |(_, root)| {
                root.shown && root.position.horizontal_distance(position) <= radius_m
            })
            .map(|(index, _)| ENCOUNTER_ROOT_ENTITY_BASE + index)
    }

    /// The group of root `number` for a viewer at `slot`: the whole group in a new slot, its
    /// manager and stage states after a change, else `None`. `sent` holds the versions the
    /// viewer has.
    pub(super) fn group(
        &self,
        number: u64,
        slot: Slot,
        sent: &mut HashMap<u64, u32>,
    ) -> Option<BundleGroup> {
        let index = usize::try_from(number.checked_sub(ENCOUNTER_ROOT_ENTITY_BASE)?).ok()?;
        let root = self.roots.get(index)?;
        let known = sent.get(&number).copied();
        if !slot.new && known == Some(root.version) {
            return None;
        }
        sent.insert(number, root.version);
        let members = if slot.new {
            root.members
                .iter()
                .cloned()
                .chain(root.state_members())
                .collect()
        } else {
            let unsent = root
                .changes
                .iter()
                .filter(move |(version, _)| known.is_none_or(|known| *version > known))
                .map(|(_, member)| member.clone());
            root.state_members().chain(unsent).collect()
        };
        Some(BundleGroup {
            interest: u64::from(slot.interest),
            members,
        })
    }

    /// The encounter of each root, for the tests.
    #[cfg(test)]
    fn encounters(&self) -> Vec<usize> {
        self.roots.iter().map(|root| root.encounter).collect()
    }
}

/// The slice of a start object as retail sent it.
#[derive(Debug, Clone, PartialEq)]
struct ObjectKind {
    asset: [u8; 16],
    /// Its states besides the card; the position state is placed at each object's place.
    members: Vec<BundleMember>,
    /// How a gather ends it, when it is not at once.
    vanish: Option<GatherVanish>,
    /// The component of its interact state: its spawn group's, else its vanish's.
    interact: Option<u64>,
    /// How it takes hits and breaks, for a slice of [`DEFENDED_OBJECTS`].
    defended: Option<Defended>,
}

/// A delayed event of a start object that starts when the object breaks.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BreakEvent {
    /// Its component.
    component: u64,
    /// Its delay from the break, seconds.
    delay_s: f32,
}

/// Who hits a start object that takes hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObjectFoe {
    /// The mobs of its encounter ([`EncounterObjects::defended_place`]).
    Mobs,
    /// The players ([`object_hits`]).
    Players,
}

/// A start object slice that takes hits and breaks: its vitals lose the hits' health, and at 0
/// its delayed events start; each one's completion goes out at its end and the object goes in
/// the tick after the last one.
///
/// The supplies: the mobs of their encounter attack them (the `AIObjectiveMajor` tag of the
/// slice: the AI's attack objective, `Attack_Objective_Pos` of `Base_ObjectiveBehaviors`), with
/// a vitals component and an `AIDamageableStructure` body.
///
/// Observed (a shared retail capture of the Preiddeu Farms defence, record time 1781615888 s
/// on, two runs of `Wave 01 - Defend Three Destructible Supplies`): the three supplies come at
/// the wave's start (21.296 s, 575.492 s) with the slice's card, place, gatherable controller
/// (4), delayed event (not started), damage receiver and vitals: 9926 of 9926 health, level 15,
/// vitals id `DestructibleSupplies_A_12MB04`. A hit sends the health alone, the first one with
/// `healthChangeFlags` 3 (67.746 s, 597.105 s). At 0 the vitals send the health and the dead
/// `vitalsData` head with the block's own time, and the delayed event starts with 3 s
/// (673.272 s); 3 s later the event's completion goes out (676.271 s) and the slot stops one
/// tick after it (676.287 s). The stage counts a broken supply when it goes: its task count
/// rose at 676.302 s and 721.700 s, and the wave failed with the third one's stop (741.585 s,
/// its health 0 at 738.582 s).
///
/// The explosive barrels of the gimmick spawn groups ([`super::seasonal_spawns`]): the players
/// hit them.
///
/// Observed (own retail capture of 2026-11-30, the pirate shore camp of Monarch's Bluffs; 27
/// cards of `gimmick_static_pirate_explosive_barrel_10_12mb06`, asset `0fe19e4f...`): a barrel
/// comes with its card, its place on component 3, the same vitals state on components 1, 8 and
/// 9 (48 of 48 health, level 10, vitals id `Explosive_Barrel_10_12MB06`), damage receivers on 2
/// and 7 and delayed events on 4 and 6, not started (3648112.299 s at 6852.78, 2314.38). One
/// hit of the player broke each of 10 barrels: the vitals of components 1 and 8 (not 9) sent 0
/// health, the dead head of their life block with the block's own time and `healthChangeFlags`
/// 3 (`010f010d 00000000 01 ... ff 03`), event 6 started with 3 s and event 4 with 3.5 s
/// (3648140.120 s, 50 ms after the hit's 2071). Event 6's completion came 2.997 to 3.000 s
/// later (3648143.117 s), event 4's 3.499 to 3.500 s later (3648211.866 s, 3648276.630 s; in
/// the other breaks the slot stopped in its tick), and the slot stopped 17 to 34 ms after that
/// (3648143.617 s, 3648211.883 s, 3648276.664 s). The barrel
/// `gimmick_static_pirate_explosive_barrel_6_12mb01` (asset `e676147d...`; a shared retail
/// capture of a Monarch's Bluffs play, card at 3547.324 s) has the same vitals on components 1,
/// 8, 9 and 10 (30 health, level 6) and delayed events on 4 and 5; its break sent the vitals of
/// 1 and 8, event 5 with 3 s and event 4 with 3.5 s (3913.244 s), their completions 3.002 s and
/// 3.503 s later, and its slot stopped at 3916.782 s.
///
/// Inferred: a first hit that breaks a supply carries `healthChangeFlags` 3 too, as the
/// barrel's.
#[derive(Debug, Clone, Copy, PartialEq)]
struct DefendedKind {
    /// The slice.
    slice: &'static str,
    /// The vitals components that send its health; the first one's retail state gives its
    /// first health, its level and its vitals id.
    vitals: &'static [u64],
    /// Its delayed events that start at its break, in the order of their ends.
    break_events: &'static [BreakEvent],
    /// Who hits it.
    foe: ObjectFoe,
}

/// The start objects that take hits and break.
const DEFENDED_OBJECTS: [DefendedKind; 3] = [
    DefendedKind {
        slice: "slices/worldevents/monarchsbluffs/lakesidefarm/preddieufarms_destructiblesupplies_a.dynamicslice",
        vitals: &[1],
        break_events: &[BreakEvent {
            component: 5,
            delay_s: 3.0,
        }],
        foe: ObjectFoe::Mobs,
    },
    DefendedKind {
        slice: "slices/worldevents/universal/gimmicks/explosivebarrel/gimmick_static_pirate_explosive_barrel_10_12mb06.dynamicslice",
        vitals: &[1, 8],
        break_events: &[
            BreakEvent {
                component: 6,
                delay_s: 3.0,
            },
            BreakEvent {
                component: 4,
                delay_s: 3.5,
            },
        ],
        foe: ObjectFoe::Players,
    },
    DefendedKind {
        slice: "slices/worldevents/universal/gimmicks/explosivebarrel/gimmick_static_pirate_explosive_barrel_6_12mb01.dynamicslice",
        vitals: &[1, 8],
        break_events: &[
            BreakEvent {
                component: 5,
                delay_s: 3.0,
            },
            BreakEvent {
                component: 4,
                delay_s: 3.5,
            },
        ],
        foe: ObjectFoe::Players,
    },
];

/// How a start object that takes hits does so: its kind, and the first health, the level and
/// the vitals id of its slice's retail vitals.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Defended {
    kind: &'static DefendedKind,
    health: u32,
    level: u32,
    vitals_id: Option<u32>,
}

impl Defended {
    /// The rules of a start object of `slice` with `members`, for a slice of
    /// [`DEFENDED_OBJECTS`] whose members hold its vitals with health and level and its break
    /// events.
    fn of(slice: &str, members: &[BundleMember]) -> Option<Self> {
        let kind = DEFENDED_OBJECTS.iter().find(|kind| kind.slice == slice)?;
        let vitals = *kind.vitals.first()?;
        let first = members.iter().find_map(|member| match &member.state {
            MemberState::Vitals(VitalsState {
                slot_0: Some(first),
                ..
            }) if member.component == vitals => Some(first),
            _ => None,
        })?;
        let has_events = kind.break_events.iter().all(|event| {
            members.iter().any(|member| {
                member.component == event.component
                    && matches!(member.state, MemberState::DelayedEvent(_))
            })
        });
        if !has_events {
            return None;
        }
        // A health of a few thousand points.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a whole health of a few thousand points"
        )]
        let health = first.health_amount?.max(0.0).round() as u32;
        Some(Self {
            kind,
            health,
            level: first.vitals_level?,
            vitals_id: first.vitals_id,
        })
    }
}

/// The health and state of one defended start object in the world.
#[derive(Debug, Clone, Copy, PartialEq)]
struct DefendedRun {
    rules: Defended,
    health: u32,
    /// It took a hit (the first one sends `healthChangeFlags`).
    hit: bool,
    /// When it broke: it goes after its break events end.
    broken_at_ms: Option<u64>,
    /// How many of its break events sent their completion: it goes in the tick after the last.
    completed: usize,
}

/// A start object that a gather does not remove at once: the gather empties it and starts its
/// delayed event, and the object goes when the event's delay ends, or in the next tick.
///
/// Observed (retail `99a_msq_01b_learnsoulwardens`, the holdout glyph): at the gather's end
/// (242.570 s) the server sends the glyph's gatherable controller `Depleted` (c3 `010108`), its
/// interact state off with no interactor (c4 `01030000000000`) and its delayed event with its
/// whole delay, 3 s (c6 `01014200`); the glyph's slot stops 3.015 s later (245.585 s), in the tick
/// that ends the encounter's `Interact` stage. The glyph's spawn group has no interact member, so
/// the table names its component.
///
/// Observed (retail `FFA_CursedStashAndEliteDoubloonCache` and
/// `FFA_LootCursedHoardsAndGetGoldenCoconut`, the cursed doubloon chests of the free-for-all
/// zone): at the gather's end the server sends the chest's gatherable controller `Depleted` (c3
/// `010108`) and its delayed event with a delay of 1 s (`01013c00`: c5 of the small chest at
/// 108.871 s, c4 of the large one at 266.523 s), and no change of its interact state; the chest's
/// slot stops in the next tick (108.886 s, 266.541 s). Neither card has an interact member: the
/// gather's start counts its gatherer on c4 of the small chest (`04b22d010200000001` at
/// 103.773 s) and on c5 of the large one.
#[derive(Debug, Clone, Copy, PartialEq)]
struct GatherVanish {
    /// The start object's slice.
    slice: &'static str,
    /// The component of its interact state.
    interact: u64,
    /// Its delayed event's delay, seconds.
    delay_s: f32,
    /// The gather's end turns its interact state off ([`GATHERED_INTERACT`]).
    interact_off: bool,
    /// It goes at its delayed event's end; else in the tick after the gather's end.
    waits_for_delay: bool,
}

/// The delay of a cursed doubloon chest's delayed event at its gather's end ([`GatherVanish`]).
const CURSED_CHEST_DELAY_S: f32 = 1.0;
/// How long an object that does not wait for its delayed event stays after its gather's end:
/// no time, so the next tick ([`EncounterObjects::tick`] runs before the gathers end) removes it.
const GONE_NEXT_TICK_MS: u64 = 0;

/// The start objects whose gather a retail capture shows ending this way.
const GATHER_VANISHES: [GatherVanish; 3] = [
    GatherVanish {
        slice: "slices/pois/ancient/design/holdout/worldevent_holdout_interactobject_master.dynamicslice",
        interact: 4,
        delay_s: 3.0,
        interact_off: true,
        waits_for_delay: true,
    },
    GatherVanish {
        slice: "slices/worldevents/cutlasskeys/master_lootcontainer_pvp.dynamicslice",
        interact: 4,
        delay_s: CURSED_CHEST_DELAY_S,
        interact_off: false,
        waits_for_delay: false,
    },
    GatherVanish {
        slice: "slices/worldevents/cutlasskeys/master_lootcontainer_pvp_large.dynamicslice",
        interact: 5,
        delay_s: CURSED_CHEST_DELAY_S,
        interact_off: false,
        waits_for_delay: false,
    },
];

/// The interact state of a gathered start object (Observed: the holdout glyph at 242.570 s).
const GATHERED_INTERACT: InteractState = InteractState {
    enabled: Some(false),
    has_interactors: Some(0),
};

/// The interact change of a start object whose gather starts: one interactor, `HasInteractors`
/// alone (Observed: the holdout glyph c4 `010200000001` at 240.569 s, the gather's start; the
/// interact states of 513 ledgers count the players who gather a gatherable, as a change of
/// `HasInteractors` alone at each start and each stop).
const GATHERING_INTERACT: InteractState = InteractState {
    enabled: None,
    has_interactors: Some(1),
};

/// The interact change of a start object whose gather stopped undone or emptied it to stay: no
/// interactor (Observed: `HasInteractors` 1 then 0 on 222 retail gatherable slots; the
/// `CATACOMBS5` chest c3 `010200000001` at 156.081 s and `010200000000` at 157.079 s).
const STOPPED_INTERACT: InteractState = InteractState {
    enabled: None,
    has_interactors: Some(0),
};

/// One start object in the world.
#[derive(Debug, Clone, PartialEq)]
struct StartObject {
    /// Its slice's pak path.
    slice: String,
    gde_ref: [u8; nw_messages::RAW_ID_LEN],
    position: Position,
    members: Vec<BundleMember>,
    /// Bumped by each change of its states after its spawn.
    version: u32,
    /// It was gathered and stays, empty ([`EncounterObjects::deplete`]).
    depleted: bool,
    /// How a gather ends it, when it is not at once.
    vanish: Option<GatherVanish>,
    /// When it goes after its gather ([`EncounterObjects::gathered`]).
    vanish_at_ms: Option<u64>,
    /// The interact state's component, when its slice has one.
    interact: Option<u64>,
    /// Its health and break, for a defended object.
    defended: Option<DefendedRun>,
    /// The states its last change set, as a viewer that holds its slot gets them.
    changed: Vec<BundleMember>,
    /// Where it is in its own script, for a slice that plays one ([`object_scripts`]).
    script: Option<ScriptRun>,
}

impl StartObject {
    /// Whether it is a whole object that takes the hits of `foe`.
    fn takes_hits_of(&self, foe: ObjectFoe) -> bool {
        self.defended
            .is_some_and(|run| run.broken_at_ms.is_none() && run.rules.kind.foe == foe)
    }

    /// The changes of its script that are due by `now_ms` go out as one change. Whether it
    /// stays: a scripted object goes in the tick after its last change.
    fn plays(&mut self, now_ms: u64) -> bool {
        let Some(run) = &mut self.script else {
            return true;
        };
        if run.ended() {
            return false;
        }
        let changes = run.due(now_ms);
        if !changes.is_empty() {
            merge_members(&mut self.members, &changes);
            self.changed = changes;
            self.version += 1;
        }
        true
    }

    /// Its interact state takes the set children of `change` (the whole state stays for a new
    /// viewer) and `change` joins its last change; nothing for a slice without an interact
    /// state.
    fn set_interact(&mut self, change: InteractState) {
        let Some(component) = self.interact else {
            return;
        };
        match self
            .members
            .iter_mut()
            .find(|member| member.component == component)
        {
            Some(BundleMember {
                state: MemberState::Interact(state),
                ..
            }) => {
                state.enabled = change.enabled.or(state.enabled);
                state.has_interactors = change.has_interactors.or(state.has_interactors);
            }
            _ => {
                self.members.push(BundleMember {
                    component,
                    state: MemberState::Interact(change),
                });
                self.members.sort_by_key(|member| member.component);
            }
        }
        self.changed.push(BundleMember {
            component,
            state: MemberState::Interact(change),
        });
    }

    /// Its interact state changes to `change` alone, as its own change.
    fn interact_change(&mut self, change: InteractState) {
        if self.interact.is_none() {
            return;
        }
        self.changed.clear();
        self.set_interact(change);
        self.version += 1;
    }

    /// Its whole vitals states of `components` (what a new viewer gets) take `change`'s health,
    /// and its `vitalsData` when `change` sets one; `change` on each of them is its last change.
    fn vitals_change(&mut self, components: &[u64], change: &VitalsState) {
        self.changed.clear();
        for component in components {
            if let Some(BundleMember {
                state:
                    MemberState::Vitals(VitalsState {
                        slot_0: Some(whole),
                        ..
                    }),
                ..
            }) = self
                .members
                .iter_mut()
                .find(|member| member.component == *component)
                && let Some(changed) = &change.slot_0
            {
                whole.health_amount = changed.health_amount.or(whole.health_amount);
                whole.vitals_data = changed.vitals_data.or(whole.vitals_data);
            }
            self.changed.push(BundleMember {
                component: *component,
                state: MemberState::Vitals(change.clone()),
            });
        }
    }

    /// Its delayed event state, whole and as a change, is `state`.
    fn delayed_event_change(&mut self, component: u64, state: DelayedEventState) {
        if let Some(member) = self
            .members
            .iter_mut()
            .find(|member| member.component == component)
        {
            member.state = MemberState::DelayedEvent(state);
        }
        self.changed.push(BundleMember {
            component,
            state: MemberState::DelayedEvent(state),
        });
    }

    /// A hit of `amount` on it at `now_ms`, when it is a defended object that has not broken:
    /// its health goes down (the first hit with `healthChangeFlags`); at 0 it breaks
    /// ([`Self::break_down`]). Whether it took the hit.
    fn take_hit(&mut self, amount: u32, now_ms: u64) -> bool {
        let Some(mut run) = self.defended.filter(|run| run.broken_at_ms.is_none()) else {
            return false;
        };
        let health = run.health.saturating_sub(amount);
        if health == 0 {
            self.break_down(now_ms, !run.hit);
            return true;
        }
        let change = if run.hit {
            VitalsState::creature_health(health)
        } else {
            VitalsState::creature_first_damage(health)
        };
        run.health = health;
        run.hit = true;
        self.defended = Some(run);
        self.vitals_change(run.rules.kind.vitals, &change);
        self.version += 1;
        true
    }

    /// It breaks at `now_ms`, when it is a defended object that has not broken: its health goes
    /// to 0 with the dead head of its life block (the block keeps its time), with
    /// `healthChangeFlags` when its `first_hit` broke it, its break events start with their
    /// delays, and it goes after they end ([`EncounterObjects::tick`]).
    fn break_down(&mut self, now_ms: u64, first_hit: bool) {
        let Some(mut run) = self.defended.filter(|run| run.broken_at_ms.is_none()) else {
            return;
        };
        let kind = run.rules.kind;
        let life = self.members.iter().find_map(|member| match &member.state {
            MemberState::Vitals(VitalsState {
                slot_0: Some(whole),
                ..
            }) if kind.vitals.first() == Some(&member.component) => whole.vitals_data,
            _ => None,
        });
        let change = VitalsState {
            slot_0: Some(VitalsSlot0 {
                health_amount: Some(0.0),
                vitals_data: life.map(VitalsData::broken),
                health_change_flags: first_hit.then_some(FIRST_DAMAGE_FLAGS),
                ..VitalsSlot0::default()
            }),
            slot_1: None,
        };
        run.health = 0;
        run.broken_at_ms = Some(now_ms);
        self.defended = Some(run);
        self.vitals_change(kind.vitals, &change);
        for event in kind.break_events {
            self.delayed_event_change(
                event.component,
                DelayedEventState {
                    total_delay_s: Some(event.delay_s),
                    completed: None,
                },
            );
        }
        self.version += 1;
    }

    /// Whether it stays at `now_ms`: a gathered object goes when its delayed event ends; a broken
    /// defended object sends the completion of each break event at its end and goes in the tick
    /// after the last one.
    fn stays_at(&mut self, now_ms: u64) -> bool {
        let Some((mut run, broken_at_ms)) =
            self.defended.and_then(|run| Some((run, run.broken_at_ms?)))
        else {
            return self
                .vanish_at_ms
                .is_none_or(|vanish_at_ms| now_ms < vanish_at_ms);
        };
        let Some(waiting) = run.rules.kind.break_events.get(run.completed..) else {
            return false;
        };
        if waiting.is_empty() {
            return false;
        }
        let due = waiting
            .iter()
            .take_while(|event| now_ms >= broken_at_ms.saturating_add(seconds_ms(event.delay_s)))
            .count();
        if due > 0 {
            self.changed.clear();
            for event in &waiting[..due] {
                self.delayed_event_change(event.component, DELAY_DONE);
            }
            run.completed += due;
            self.defended = Some(run);
            self.version += 1;
        }
        true
    }
}

/// The gatherable controller state of an emptied gatherable (Observed: a catacombs chest goes
/// from 4 to 8 when gathered and stays, `CATACOMBS5` 157.079 s).
const DEPLETED_GATHERABLE_STATE: u8 = 8;
/// The gatherable controller state of a gatherable that a player can take (Observed: the
/// talisman piles of `nw_ori_er_questliang` come with 4, go to 8 when a player takes one and
/// back to 4 about 17 s later, `99f_msq_er_fightliang` i9 163.212 s and 180.879 s).
const STANDING_GATHERABLE_STATE: u8 = 4;

/// The start objects of the open world's encounters.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct EncounterObjects {
    kinds: HashMap<String, ObjectKind>,
    /// The objects standing, by entity number.
    objects: HashMap<u64, StartObject>,
    /// The objects spawned so far: each gets its own number and id.
    spawned: u64,
    /// The server time of the last tick (ms since 2000-01-01): the life block of a defended
    /// object that spawns.
    server_ms: u64,
    /// The sim time of the last tick: the start of a scripted object's script.
    now_ms: u64,
}

impl EncounterObjects {
    /// The start object slices of table `table` (the encounter objects file).
    pub(super) fn build(table: &TownProps) -> Self {
        let kinds = table
            .iter()
            .filter_map(|row| {
                let slice = row.slice.clone()?;
                let members = row_members(&row.members)?;
                let vanish = GATHER_VANISHES
                    .iter()
                    .find(|vanish| vanish.slice == slice)
                    .copied();
                let interact = members
                    .iter()
                    .find(|member| matches!(member.state, MemberState::Interact(_)))
                    .map(|member| member.component)
                    .or(vanish.map(|vanish| vanish.interact));
                let defended = Defended::of(&slice, &members);
                Some((
                    slice,
                    ObjectKind {
                        asset: row.asset,
                        members,
                        vanish,
                        interact,
                        defended,
                    },
                ))
            })
            .collect();
        Self {
            kinds,
            ..Self::default()
        }
    }

    /// The objects with the variation row of each kind's slice that `row_of` gives (the row of
    /// its selected variant in this build's table); a kind without a row keeps its recorded one.
    /// A recorded row is of the ledger's client build: the wolf lure's card names 673, a
    /// Marauders quest object in the 25810808 table, where the lure is 675.
    pub(super) fn with_variation_rows(mut self, row_of: impl Fn(&str) -> Option<u16>) -> Self {
        for (slice, kind) in &mut self.kinds {
            let Some(row) = row_of(slice) else {
                continue;
            };
            for member in &mut kind.members {
                if let MemberState::Recorded { class, body } = &mut member.state
                    && *class == VARIATION_CLASS
                {
                    *body = variation_body(row);
                }
            }
        }
        self
    }

    /// The variation row the card of slice `slice` names ([`variation_body`]); `None` for a
    /// slice without a variation member.
    #[cfg(test)]
    pub(super) fn variation_row(&self, slice: &str) -> Option<u16> {
        self.kinds
            .get(slice)?
            .members
            .iter()
            .find_map(|member| match &member.state {
                MemberState::Recorded { class, body } if *class == VARIATION_CLASS => {
                    match body[..] {
                        [VARIATION_HEAD, VARIATION_INDEX_8_BIT, row] => Some(u16::from(row)),
                        [VARIATION_HEAD, VARIATION_INDEX_16_BIT, high, low] => {
                            Some(u16::from_be_bytes([high, low]))
                        }
                        _ => None,
                    }
                }
                _ => None,
            })
    }

    /// Makes slice `slice` a start object that shows as the retail object look `look` (its card,
    /// first states, vitals and position state: [`MobLook::object`]). Retail shows such a slice
    /// (the siren boss's tornado `dryad_siren_spawn_tornado_phase2`, asset `853ffa7c...`) with
    /// no ALC state and never takes its health down, so it is no mob.
    pub(super) fn add_object_look(&mut self, slice: &str, look: &MobLook) {
        let mut members = look.first.clone();
        if let Some(vitals) = &look.vitals {
            members.push(BundleMember {
                component: look.vitals_component,
                state: MemberState::Vitals(vitals.clone()),
            });
        }
        if let PrefabPlace::Position(component) = look.place {
            members.push(BundleMember {
                component,
                state: MemberState::Position(look.position.unwrap_or_default()),
            });
        }
        members.sort_by_key(|member| member.component);
        let interact = members
            .iter()
            .find(|member| matches!(member.state, MemberState::Interact(_)))
            .map(|member| member.component);
        self.kinds.insert(
            slice.to_owned(),
            ObjectKind {
                asset: look.asset.id,
                members,
                vanish: None,
                interact,
                defended: None,
            },
        );
    }

    /// Spawns a start object of slice `slice` at `at`, turned `yaw_deg` about the up axis; its
    /// entity number, or `None` for a slice that is no start object of the table.
    pub(super) fn spawn(&mut self, slice: &str, at: [f32; 3], yaw_deg: f32) -> Option<u64> {
        let kind = self.kinds.get(slice)?;
        let index = usize::try_from(self.spawned).ok()?;
        let number = ENCOUNTER_OBJECT_ENTITY_BASE + self.spawned;
        self.spawned += 1;
        let gde_ref = dynamic_ref(OBJECT_NAMESPACE, index);
        let server_ms = self.server_ms;
        let members = std::iter::once(card(kind.asset, gde_ref))
            .chain(kind.members.iter().map(|member| match &member.state {
                state if state.type_index() == POSITION_CLASS => {
                    let mut placed = place_member(member.component, at, yaw_deg.to_radians() / 2.0);
                    // The kind's scale stays (a retail object card's).
                    if let (MemberState::Position(kept), MemberState::Position(place)) =
                        (state, &mut placed.state)
                    {
                        place.scale = kept.scale;
                    }
                    placed
                }
                // A defended object's life block starts at its spawn (Inferred: as a creature's
                // first state, [`VitalsData::alive_since`]; retail's block named a time 5.7 s
                // before the card of each supply).
                MemberState::Vitals(VitalsState {
                    slot_0: Some(first),
                    slot_1,
                }) if kind.defended.is_some() => BundleMember {
                    component: member.component,
                    state: MemberState::Vitals(VitalsState {
                        slot_0: Some(VitalsSlot0 {
                            vitals_data: Some(VitalsData::alive_since(server_ms)),
                            ..*first
                        }),
                        slot_1: slot_1.clone(),
                    }),
                },
                _ => member.clone(),
            }))
            .collect();
        let [x, y, z] = at;
        self.objects.insert(
            number,
            StartObject {
                slice: slice.to_owned(),
                gde_ref,
                position: Position { x, y, z },
                members,
                version: 0,
                depleted: false,
                vanish: kind.vanish,
                vanish_at_ms: None,
                interact: kind.interact,
                defended: kind.defended.map(|rules| DefendedRun {
                    rules,
                    health: rules.health,
                    hit: false,
                    broken_at_ms: None,
                    completed: 0,
                }),
                changed: Vec::new(),
                script: object_scripts::script_of(slice)
                    .map(|script| ScriptRun::new(script, self.now_ms)),
            },
        );
        Some(number)
    }

    /// Start object `number` was gathered but stays, emptied: its gatherable controller state
    /// goes to [`DEPLETED_GATHERABLE_STATE`], its interact state counts no interactor, and no
    /// one can gather it again. Whether it stood and was not emptied yet.
    pub(super) fn deplete(&mut self, number: u64) -> bool {
        let Some(object) = self
            .objects
            .get_mut(&number)
            .filter(|object| !object.depleted)
        else {
            return false;
        };
        object.changed.clear();
        for member in &mut object.members {
            if let MemberState::GatherableController(state) = &mut member.state {
                state.gatherable_state = Some(DEPLETED_GATHERABLE_STATE);
                object.changed.push(member.clone());
            }
        }
        // Observed: `CATACOMBS5` chest c3 `010200000000` at 157.079 s, with its controller at 8.
        object.set_interact(STOPPED_INTERACT);
        object.depleted = true;
        object.version += 1;
        true
    }

    /// Emptied start object `number` stands again: its gatherable controller state goes back to
    /// [`STANDING_GATHERABLE_STATE`] and a player can take it. Whether it stood emptied.
    pub(super) fn replenish(&mut self, number: u64) -> bool {
        let Some(object) = self
            .objects
            .get_mut(&number)
            .filter(|object| object.depleted)
        else {
            return false;
        };
        object.changed.clear();
        for member in &mut object.members {
            if let MemberState::GatherableController(state) = &mut member.state {
                state.gatherable_state = Some(STANDING_GATHERABLE_STATE);
                object.changed.push(member.clone());
            }
        }
        object.depleted = false;
        object.version += 1;
        true
    }

    /// The start objects of slice `slice` that stand, not emptied, within `radius_m` of
    /// `position`.
    pub(super) fn fresh_near<'a>(
        &'a self,
        slice: &'a str,
        position: Position,
        radius_m: f32,
    ) -> impl Iterator<Item = u64> + 'a {
        self.fresh_within(position, radius_m)
            .filter(move |(number, _)| self.slice_of(*number) == Some(slice))
            .map(|(number, _)| number)
    }

    /// The start objects that stand, not emptied, within `radius_m` of `position`, with their
    /// places.
    pub(super) fn fresh_within(
        &self,
        position: Position,
        radius_m: f32,
    ) -> impl Iterator<Item = (u64, Position)> + '_ {
        self.objects
            .iter()
            .filter(move |(_, object)| {
                !object.depleted && object.position.horizontal_distance(position) <= radius_m
            })
            .map(|(number, object)| (*number, object.position))
    }

    /// A player's gather of start object `number` starts: its interact state counts one
    /// interactor ([`GATHERING_INTERACT`]).
    pub(super) fn gather_started(&mut self, number: u64) {
        if let Some(object) = self
            .objects
            .get_mut(&number)
            .filter(|object| !object.depleted)
        {
            object.interact_change(GATHERING_INTERACT);
        }
    }

    /// A player's gather of start object `number` stopped undone: its interact state counts no
    /// interactor ([`STOPPED_INTERACT`]).
    pub(super) fn gather_stopped(&mut self, number: u64) {
        if let Some(object) = self
            .objects
            .get_mut(&number)
            .filter(|object| !object.depleted)
        {
            object.interact_change(STOPPED_INTERACT);
        }
    }

    /// A player's gather of start object `number` ended at `now_ms`: an object of
    /// [`GATHER_VANISHES`] is emptied, its delayed event starts and its interact state goes off
    /// when its row says so (it goes at the event's end or in the next tick, [`Self::tick`]);
    /// any other goes now.
    pub(super) fn gathered(&mut self, number: u64, now_ms: u64) {
        let Some(object) = self.objects.get_mut(&number) else {
            return;
        };
        let Some(vanish) = object.vanish.filter(|_| !object.depleted) else {
            self.objects.remove(&number);
            return;
        };
        object.changed.clear();
        let StartObject {
            members, changed, ..
        } = object;
        for member in members.iter_mut() {
            match &mut member.state {
                MemberState::GatherableController(state) => {
                    state.gatherable_state = Some(DEPLETED_GATHERABLE_STATE);
                }
                MemberState::DelayedEvent(state) => {
                    *state = DelayedEventState {
                        total_delay_s: Some(vanish.delay_s),
                        completed: None,
                    };
                }
                _ => continue,
            }
            changed.push(member.clone());
        }
        if vanish.interact_off {
            object.set_interact(GATHERED_INTERACT);
        }
        object.changed.sort_by_key(|member| member.component);
        object.depleted = true;
        object.version += 1;
        let stays_ms = if vanish.waits_for_delay {
            seconds_ms(vanish.delay_s)
        } else {
            GONE_NEXT_TICK_MS
        };
        object.vanish_at_ms = Some(now_ms.saturating_add(stays_ms));
    }

    /// The gathered start objects whose delayed event ended by `now_ms` go, and the broken
    /// defended ones send their completions and go in the tick after the last
    /// ([`StartObject::stays_at`]);
    /// the scripted ones send their due changes, and go after their last
    /// ([`StartObject::plays`]). `server_ms` is the server time of the tick.
    pub(super) fn tick(&mut self, now_ms: u64, server_ms: u64) {
        self.server_ms = server_ms;
        self.now_ms = now_ms;
        self.objects
            .retain(|_, object| object.stays_at(now_ms) && object.plays(now_ms));
    }

    /// A hit of `amount` on defended start object `number` at `now_ms`
    /// ([`StartObject::take_hit`]); whether it took the hit.
    pub(super) fn hurt(&mut self, number: u64, amount: u32, now_ms: u64) -> bool {
        self.objects
            .get_mut(&number)
            .is_some_and(|object| object.take_hit(amount, now_ms))
    }

    /// Start object `number` goes for its encounter (a stage's `KillSpawns`, a reset): a
    /// defended one that has not broken breaks and goes after its delay, a broken one goes at
    /// the end of its delay, any other goes now. Observed: the `KillSpawns` at the end of the
    /// Preiddeu Farms defence's `Wave 02 - Defeat Lost Brute` (Farmer Sneed's death) took the
    /// three whole supplies to 0 with their 3 s delayed event (206.589 to 206.606 s) and their
    /// slots stopped 3 s later (209.623 s).
    pub(super) fn take_down(&mut self, number: u64, now_ms: u64) {
        match self.objects.get_mut(&number) {
            Some(object) if object.defended.is_some() => object.break_down(now_ms, false),
            Some(_) => {
                self.objects.remove(&number);
            }
            None => {}
        }
    }

    /// The place of start object `number` while it is a defended object that has not broken:
    /// what the mobs of its encounter attack.
    pub(super) fn defended_place(&self, number: u64) -> Option<Position> {
        self.objects
            .get(&number)
            .filter(|object| object.takes_hits_of(ObjectFoe::Mobs))
            .map(|object| object.position)
    }

    /// The start objects that a player's hit lands on (the whole ones of [`ObjectFoe::Players`]),
    /// with their places.
    pub(super) fn player_targets(&self) -> impl Iterator<Item = (u64, Position)> + '_ {
        self.objects
            .iter()
            .filter(|(_, object)| object.takes_hits_of(ObjectFoe::Players))
            .map(|(number, object)| (*number, object.position))
    }

    /// The vitals ids of the start object slices that a player's hit lands on (the barrels').
    pub(super) fn player_target_vitals(&self) -> Vec<u32> {
        self.kinds
            .values()
            .filter_map(|kind| kind.defended)
            .filter(|rules| rules.kind.foe == ObjectFoe::Players)
            .filter_map(|rules| rules.vitals_id)
            .collect()
    }

    /// Whether a player's hit lands on start object `number` ([`Self::player_targets`]).
    pub(super) fn is_player_target(&self, number: u64) -> bool {
        self.objects
            .get(&number)
            .is_some_and(|object| object.takes_hits_of(ObjectFoe::Players))
    }

    /// The start object a player's hit lands on whose facet entity is `facet` (what a client's
    /// spread shot names), with its place.
    pub(super) fn player_target_of(&self, facet: u64) -> Option<(u64, Position)> {
        self.objects
            .iter()
            .find(|(_, object)| {
                object.takes_hits_of(ObjectFoe::Players)
                    && nw_messages::facet_of_raw_id(&object.gde_ref) == facet
            })
            .map(|(number, object)| (*number, object.position))
    }

    /// The `GdeRef` and facet entity of standing start object `number`: what a hit's 2071 names.
    pub(super) fn card_id_of(&self, number: u64) -> Option<([u8; nw_messages::RAW_ID_LEN], u64)> {
        let gde_ref = self.objects.get(&number)?.gde_ref;
        Some((gde_ref, nw_messages::facet_of_raw_id(&gde_ref)))
    }

    /// Where defended start object `number` stands and when it broke, once it broke.
    pub(super) fn broken_at(&self, number: u64) -> Option<(Position, u64)> {
        let object = self.objects.get(&number)?;
        Some((object.position, object.defended?.broken_at_ms?))
    }

    /// Where defended start object `number` stands, with the vitals id and level of its slice's
    /// retail vitals: the source of a hit of its own (a barrel's explosion).
    pub(super) fn defended_source(&self, number: u64) -> Option<(Position, u32, u32)> {
        let object = self.objects.get(&number)?;
        let rules = object.defended?.rules;
        Some((object.position, rules.vitals_id?, rules.level))
    }

    /// The vitals level of defended start object `number`: its armor's level row.
    pub(super) fn defended_level(&self, number: u64) -> Option<u32> {
        self.objects
            .get(&number)?
            .defended
            .map(|run| run.rules.level)
    }

    /// The health of defended start object `number`.
    pub(super) fn defended_health(&self, number: u64) -> Option<u32> {
        self.objects.get(&number)?.defended.map(|run| run.health)
    }

    /// Whether the table is built and holds a start object slice.
    pub(super) fn has_kinds(&self) -> bool {
        !self.kinds.is_empty()
    }

    /// Whether `slice` is the slice of a start object of the table.
    pub(super) fn is_kind(&self, slice: &str) -> bool {
        self.kinds.contains_key(slice)
    }

    /// Makes each slice of `objects` that is no start object yet one from its own data
    /// ([`PakObject`]): its card, its position state and its gatherable controller standing
    /// ([`STANDING_GATHERABLE_STATE`]), as a dungeon gate spawns ([`super::gates`]); a gather
    /// ends it at once. A slice with a variation state shows its variant's row in this build's
    /// table, which `row_of` gives ([`variation_body`]): the client spawns the variant's visuals
    /// by it. Its placement obstructions are free and its delayed events not done, as retail
    /// start object cards send them (Observed: `088b22010100` and `0483310103000000` on the
    /// Reekwater powderkeg card; Inferred: the lost present showed its idle sparkles but not its
    /// healthy visual while its card had neither). The slices the table holds keep their retail
    /// states. How many it made.
    pub(super) fn add_pak_objects(
        &mut self,
        objects: &[PakObject],
        row_of: impl Fn(&SliceVariant) -> Option<u16>,
    ) -> usize {
        let mut made = 0;
        for object in objects {
            if self.kinds.contains_key(&object.slice) {
                continue;
            }
            let mut members = vec![gatherable_member(
                object.gatherable_component,
                STANDING_GATHERABLE_STATE,
            )];
            if let Some(component) = object.position_component {
                members.push(place_member(component, [0.0; 3], 0.0));
            }
            members.extend(
                object
                    .obstruction_components
                    .iter()
                    .map(|component| BundleMember {
                        component: *component,
                        state: MemberState::PlacementObstruction(PlacementObstructionState {
                            has_completion_obstruction: Some(0),
                        }),
                    }),
            );
            members.extend(
                object
                    .delayed_event_components
                    .iter()
                    .map(|component| BundleMember {
                        component: *component,
                        state: MemberState::DelayedEvent(DelayedEventState {
                            total_delay_s: Some(0.0),
                            completed: Some(false),
                        }),
                    }),
            );
            if let Some(variation) = &object.variation {
                match row_of(&variation.variant) {
                    Some(row) => members.push(recorded(
                        variation.component,
                        VARIATION_CLASS,
                        variation_body(row),
                    )),
                    None => tracing::warn!(
                        slice = %object.slice,
                        table = %variation.variant.table,
                        variant = %variation.variant.id,
                        "a pak object's variant has no row"
                    ),
                }
            }
            members.sort_by_key(|member| member.component);
            self.kinds.insert(
                object.slice.clone(),
                ObjectKind {
                    asset: object.guid,
                    members,
                    vanish: None,
                    interact: object.interact_component,
                    defended: None,
                },
            );
            made += 1;
        }
        made
    }

    /// Makes each slice of `visuals` that is no start object yet one with its card and its
    /// position state alone ([`PakVisual`]: a visual slice the server spawns, as the town tree's
    /// gift pile). How many it made.
    pub(super) fn add_pak_visuals(&mut self, visuals: &[PakVisual]) -> usize {
        let mut made = 0;
        for visual in visuals {
            if self.kinds.contains_key(&visual.slice) {
                continue;
            }
            self.kinds.insert(
                visual.slice.clone(),
                ObjectKind {
                    asset: visual.guid,
                    members: vec![place_member(visual.position_component, [0.0; 3], 0.0)],
                    vanish: None,
                    interact: None,
                    defended: None,
                },
            );
            made += 1;
        }
        made
    }

    /// Whether `entity` is a start object's number.
    pub(super) const fn is_object(entity: u64) -> bool {
        entity >= ENCOUNTER_OBJECT_ENTITY_BASE
    }

    /// The facet entity of standing start object `number`: what a client's interaction with it
    /// names.
    pub(super) fn facet_of(&self, number: u64) -> Option<u64> {
        self.objects
            .get(&number)
            .map(|object| nw_messages::facet_of_raw_id(&object.gde_ref))
    }

    /// The slice path of standing start object `number`.
    pub(super) fn slice_of(&self, number: u64) -> Option<&str> {
        self.objects
            .get(&number)
            .map(|object| object.slice.as_str())
    }

    /// The slice asset of a start object that stands, not gathered, within `radius_m` of
    /// `position` (the card a player sees and gathers).
    pub(super) fn standing_asset_near(
        &self,
        position: Position,
        radius_m: f32,
    ) -> Option<[u8; 16]> {
        self.standing_near(position, radius_m)
            .map(|(_, asset)| asset)
    }

    /// The slice and the slice asset of a start object that stands, not gathered, within
    /// `radius_m` of `position`.
    pub(super) fn standing_near(
        &self,
        position: Position,
        radius_m: f32,
    ) -> Option<(&str, [u8; 16])> {
        self.standing_where(position, radius_m, |_| true)
            .map(|(slice, asset, _)| (slice, asset))
    }

    /// The slice, slice asset and place of a start object whose slice is `wanted` that stands,
    /// not gathered, within `radius_m` of `position`.
    pub(super) fn standing_where(
        &self,
        position: Position,
        radius_m: f32,
        wanted: impl Fn(&str) -> bool,
    ) -> Option<(&str, [u8; 16], Position)> {
        self.objects
            .values()
            .filter(|object| {
                !object.depleted
                    && wanted(&object.slice)
                    && object.position.horizontal_distance(position) <= radius_m
            })
            .find_map(|object| {
                self.kinds
                    .get(&object.slice)
                    .map(|kind| (object.slice.as_str(), kind.asset, object.position))
            })
    }

    /// Whether start object `number` stands.
    pub(super) fn stands(&self, number: u64) -> bool {
        self.objects.contains_key(&number)
    }

    /// Where start object `number` stands.
    pub(super) fn position_of(&self, number: u64) -> Option<Position> {
        self.objects.get(&number).map(|object| object.position)
    }

    /// Start object `number` goes (gathered, or its encounter reset).
    pub(super) fn remove(&mut self, number: u64) {
        self.objects.remove(&number);
    }

    /// The start object whose id is `gde_ref` and that stands within `reach_m` of `position`.
    pub(super) fn at(
        &self,
        gde_ref: &[u8; nw_messages::RAW_ID_LEN],
        position: Position,
        reach_m: f32,
    ) -> Option<u64> {
        self.objects
            .iter()
            .find(|(_, object)| {
                object.gde_ref == *gde_ref
                    && !object.depleted
                    && object.position.horizontal_distance(position) <= reach_m
            })
            .map(|(number, _)| *number)
    }

    /// The numbers of the start objects within `radius_m` of `position`.
    pub(super) fn numbers_near(
        &self,
        position: Position,
        radius_m: f32,
    ) -> impl Iterator<Item = u64> + '_ {
        self.objects
            .iter()
            .filter(move |(_, object)| object.position.horizontal_distance(position) <= radius_m)
            .map(|(number, _)| *number)
    }

    /// The group of start object `number` for a viewer that gives it `slot` and was sent the
    /// versions `sent`: every state in a new slot, then the states of each change
    /// ([`Self::deplete`], [`Self::gathered`]); `None` when the viewer has the object's last
    /// version.
    pub(super) fn group(
        &self,
        number: u64,
        slot: Slot,
        sent: &mut HashMap<u64, u32>,
    ) -> Option<BundleGroup> {
        let object = self.objects.get(&number)?;
        if !slot.new && sent.get(&number) == Some(&object.version) {
            return None;
        }
        sent.insert(number, object.version);
        let members = if slot.new {
            object.members.clone()
        } else {
            object.changed.clone()
        };
        Some(BundleGroup {
            interest: u64::from(slot.interest),
            members,
        })
    }
}

#[cfg(test)]
pub(in crate::world) mod tests {
    use nw_world::dungeon_scripts::Stage;

    use super::*;

    const SLICE: &str =
        "slices/darkness/events/minor/minor_grove/enc_darkness_minor_grove_00.dynamicslice";
    const AT: [f32; 3] = [9551.7, 6655.5, 103.0];

    /// The usual retail root group of the minor grove (the mined table's row): spawner (4005),
    /// manager, position, objectives (3857), seven stages, placement obstructions (2187) and
    /// timelines (1647).
    const MEMBERS: [&str; 18] = [
        "01a53e010200000003",
        "02826a010100000002",
        "030d0103461a03d945ae1ee7212b03acd2",
        "04913c021a000108000001080120af901a664930392f7e005d000000000000000000000000000000000000000018d6d48b6efba0f00000010001000000000000000000000000010800",
        "059521010103000000000000000000000001000000010000000200000002",
        "0695210101040000000000000000000000010000000100000002000000020000000300000003",
        "07952101010200000000000000000000000100000001",
        "08952101010200000000000000000000000100000001",
        "098b22010101",
        "0aaf19010300010701000001070100000000",
        "0baf19010300010701000001070140800000",
        "0c952101010200000000000000000000000100000001",
        "0d9521010103000000000000000000000001000000010000000200000002",
        "0e952101010200000000000000000000000100000001",
        "0f8b22010100",
        "108b22010101",
        "11af19010300010701000001070140d147b4",
        "12af19010300010701000001070100000000",
    ];
    /// Its stages.
    const STAGES: usize = 7;

    fn table() -> TownProps {
        let members: Vec<String> = MEMBERS.iter().map(|hex| format!("\"{hex}\"")).collect();
        TownProps::parse(&format!(
            r#"{{"props": [{{"asset": "6e56650a3eb85decb1f4f0f709a8fc24", "slice": "{SLICE}",
            "members": [{}]}}]}}"#,
            members.join(",")
        ))
        .expect("table")
    }

    fn encounter(stages: usize) -> Encounter {
        Encounter {
            slice: SLICE.to_owned(),
            position: AT,
            stages: vec![Stage::default(); stages],
            ..Encounter::default()
        }
    }

    fn slot(new: bool) -> Slot {
        Slot { interest: 5, new }
    }

    fn body_of(group: &BundleGroup, component: u64) -> Vec<u8> {
        group
            .members
            .iter()
            .find_map(|member| match &member.state {
                MemberState::Recorded { body, .. } if member.component == component => {
                    Some(body.clone())
                }
                _ => None,
            })
            .expect("member")
    }

    #[test]
    fn a_root_comes_whole_then_sends_only_its_status_changes() {
        let mut roots =
            EncounterRoots::build(&table(), &[encounter(STAGES - 1), encounter(STAGES)]);
        assert_eq!(
            roots.encounters(),
            [1],
            "the stage count must match the slice's"
        );
        assert_eq!(
            roots
                .numbers_near(
                    Position {
                        x: AT[0],
                        y: AT[1],
                        z: AT[2]
                    },
                    50.0
                )
                .count(),
            0
        );
        roots.set(1, true, STATUS_NOT_STARTED, &[STATUS_NOT_STARTED; STAGES]);
        let near = Position {
            x: AT[0],
            y: AT[1],
            z: AT[2],
        };
        let number = roots
            .numbers_near(near, 50.0)
            .next()
            .expect("shown when owned");
        let mut sent = HashMap::new();
        let whole = roots.group(number, slot(true), &mut sent).expect("whole");
        assert!(matches!(
            whole.members[0].state,
            MemberState::GdeMetadata(_)
        ));
        assert!(
            whole
                .members
                .iter()
                .any(|member| member.state.type_index() == 4005)
        );
        assert_eq!(
            whole.members.len(),
            MEMBERS.len(),
            "the card and every state but the mined objectives body"
        );
        assert!(
            whole
                .members
                .iter()
                .all(|member| member.state.type_index() != OBJECTIVES_TYPE_INDEX),
            "no objective before its first task's stage starts"
        );
        assert_eq!(body_of(&whole, 2), [1, 1, 0, 0, 0, 1], "not started");
        assert_eq!(
            body_of(&whole, 5),
            [1, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1]
        );
        assert!(
            roots.group(number, slot(false), &mut sent).is_none(),
            "no change"
        );
        let mut stages = [STATUS_NOT_STARTED; STAGES];
        stages[0] = STATUS_IN_PROGRESS;
        roots.set(1, true, STATUS_IN_PROGRESS, &stages);
        let change = roots.group(number, slot(false), &mut sent).expect("change");
        assert_eq!(
            change.members.len(),
            STAGES + 1,
            "the manager and the stages"
        );
        assert_eq!(body_of(&change, 2), [1, 1, 0, 0, 0, 2]);
        assert_eq!(
            body_of(&change, 5),
            [
                1, 1, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 2
            ],
            "the first stage's history gains (2, in progress)"
        );
    }

    /// The minor grove's objectives component (the mined member's component number).
    const OBJECTIVES_COMPONENT: u64 = 4;
    /// The kills its one task needs.
    const KILLS: u32 = 2;
    /// When the task's stage starts, server time.
    const STAGE_START_MS: u64 = 5_000;

    /// An encounter of the minor grove's slice whose first stage is a user wave with one kill
    /// objective (`time_limit_s` its limit).
    fn tasked_encounter(time_limit_s: u32) -> Encounter {
        let mut encounter = encounter(STAGES);
        encounter.name = "Enc_Darkness_Minor_Grove_00".to_owned();
        encounter.objectives_component = Some(OBJECTIVES_COMPONENT);
        encounter.top_stages = vec![0];
        encounter.stages[0] = Stage {
            user_wave: true,
            objectives: vec![nw_world::dungeon_scripts::StageObjective {
                time_limit_s,
                succeed_on_timeout: false,
                failure: false,
                kind: nw_world::dungeon_scripts::ObjectiveSpec::SliceDestroyed {
                    target: None,
                    required: KILLS,
                },
            }],
            ..Stage::default()
        };
        encounter
    }

    fn running(count: u32, timed: bool, done: bool) -> Option<ObjectivePhase> {
        Some(ObjectivePhase::Running(vec![TaskRun {
            started_ms: Some(STAGE_START_MS),
            count,
            counts: true,
            timed,
            done,
        }]))
    }

    /// The root's objective as a viewer that has the root gets it after a change.
    fn objective_of(
        roots: &EncounterRoots,
        number: u64,
        sent: &mut HashMap<u64, u32>,
    ) -> ObjectivesState {
        let group = roots.group(number, slot(false), sent).expect("change");
        let body = body_of(&group, OBJECTIVES_COMPONENT);
        ObjectivesState::read(&mut Reader::new(&body)).expect("objectives")
    }

    fn entries(state: &ObjectivesState) -> Vec<(u8, u32, u32, TaskWireState)> {
        state
            .tasks
            .as_ref()
            .expect("tasks")
            .elements
            .iter()
            .map(|entry| (entry.index, entry.task, entry.progress, entry.state))
            .collect()
    }

    /// Retail (encounter objectives note): the objective comes when the first task's stage
    /// starts (accept time then, tasks empty), the task from its first kill, the task done with
    /// its container and the root, and at the end the instance in the completed list with the
    /// others empty; the next run makes a new instance.
    #[test]
    fn a_root_sends_its_live_objective_from_the_first_task_to_its_end() {
        const SLICE_DESTROYED: u32 = 0x2306_90d4;
        const CONTAINER_2: u32 = 0xa278_1fd7;
        const ROOT_CONTAINER: u32 = 0x1004_d537;
        let mut roots = EncounterRoots::build(&table(), &[tasked_encounter(0)]);
        roots.set(0, true, STATUS_IN_PROGRESS, &[STATUS_NOT_STARTED; STAGES]);
        let near = Position {
            x: AT[0],
            y: AT[1],
            z: AT[2],
        };
        let number = roots.numbers_near(near, 50.0).next().expect("shown");
        let mut sent = HashMap::new();
        roots.group(number, slot(true), &mut sent).expect("whole");
        roots.set_objective(0, |_| None);
        assert!(
            roots.group(number, slot(false), &mut sent).is_none(),
            "no objective yet"
        );
        roots.set_objective(0, |tasks| {
            assert_eq!(tasks.root_index, 3);
            running(0, false, false)
        });
        let made = objective_of(&roots, number, &mut sent);
        let record = made.active.as_ref().expect("active").elements[0].clone();
        assert_eq!(record.accept_time, unix_ns(STAGE_START_MS));
        assert!(record.available && record.poi);
        assert!(entries(&made).is_empty(), "no task entry before a kill");
        assert!(
            made.tracked
                .as_ref()
                .is_some_and(|list| list.elements.is_empty())
        );
        assert!(made.completed.is_none() && made.task_start_times.is_none());
        roots.set_objective(0, |_| running(0, false, false));
        assert!(
            roots.group(number, slot(false), &mut sent).is_none(),
            "no change"
        );
        roots.set_objective(0, |_| running(1, false, false));
        assert_eq!(
            entries(&objective_of(&roots, number, &mut sent)),
            [(1, SLICE_DESTROYED, 1, TaskWireState::Active)]
        );
        roots.set_objective(0, |_| running(KILLS, false, true));
        assert_eq!(
            entries(&objective_of(&roots, number, &mut sent)),
            [
                (1, SLICE_DESTROYED, KILLS, TaskWireState::Complete),
                (2, CONTAINER_2, 1, TaskWireState::Complete),
                (3, ROOT_CONTAINER, 1, TaskWireState::Complete),
            ]
        );
        roots.set_objective(0, |_| Some(ObjectivePhase::Ended));
        let ended = objective_of(&roots, number, &mut sent);
        let completed = ended
            .completed
            .as_ref()
            .and_then(ReplicatedList::full)
            .expect("full");
        assert_eq!(completed.elements, [record.instance]);
        assert!(
            ended
                .active
                .as_ref()
                .is_some_and(|list| list.elements.is_empty())
        );
        assert!(entries(&ended).is_empty());
        roots.set_objective(0, |_| Some(ObjectivePhase::Ended));
        roots.set_objective(0, |_| None);
        assert!(
            roots.group(number, slot(false), &mut sent).is_none(),
            "ended stays ended"
        );
        roots.set_objective(0, |_| running(0, false, false));
        let again = objective_of(&roots, number, &mut sent);
        let next = &again.active.as_ref().expect("active").elements[0];
        assert_ne!(next.instance, record.instance, "a new instance");
        assert_eq!(next.objective, record.objective);
    }

    /// A timed task's start goes in the start times while it runs (retail holdout key 3 at
    /// 245.585 s) and leaves at its end; the list goes out empty from then on.
    #[test]
    fn a_timed_task_s_start_time_stands_while_it_runs() {
        let mut roots = EncounterRoots::build(&table(), &[tasked_encounter(60)]);
        roots.set(0, true, STATUS_IN_PROGRESS, &[STATUS_NOT_STARTED; STAGES]);
        let near = Position {
            x: AT[0],
            y: AT[1],
            z: AT[2],
        };
        let number = roots.numbers_near(near, 50.0).next().expect("shown");
        let mut sent = HashMap::new();
        roots.group(number, slot(true), &mut sent).expect("whole");
        roots.set_objective(0, |_| running(0, true, false));
        let started = objective_of(&roots, number, &mut sent);
        let Some(KeyedList::Full(starts)) = &started.task_start_times else {
            panic!("start times");
        };
        let instance = started.active.as_ref().expect("active").elements[0].instance;
        assert_eq!(
            starts.elements,
            [(TaskKey { instance, index: 1 }, unix_ns(STAGE_START_MS))]
        );
        roots.set_objective(0, |_| running(KILLS, true, true));
        let done = objective_of(&roots, number, &mut sent);
        let Some(KeyedList::Full(starts)) = &done.task_start_times else {
            panic!("start times");
        };
        assert!(starts.elements.is_empty(), "the key goes at the task's end");
    }

    /// A reset (the encounter idle again) drops the running objective without completing it.
    #[test]
    fn a_reset_drops_the_objective_without_completing_it() {
        let mut roots = EncounterRoots::build(&table(), &[tasked_encounter(0)]);
        roots.set(0, true, STATUS_IN_PROGRESS, &[STATUS_NOT_STARTED; STAGES]);
        let near = Position {
            x: AT[0],
            y: AT[1],
            z: AT[2],
        };
        let number = roots.numbers_near(near, 50.0).next().expect("shown");
        let mut sent = HashMap::new();
        roots.group(number, slot(true), &mut sent).expect("whole");
        roots.set_objective(0, |_| running(1, false, false));
        objective_of(&roots, number, &mut sent);
        roots.set_objective(0, |_| None);
        let dropped = objective_of(&roots, number, &mut sent);
        assert!(dropped.completed.is_none());
        assert!(
            dropped
                .active
                .as_ref()
                .is_some_and(|list| list.elements.is_empty())
        );
        assert!(entries(&dropped).is_empty());
    }

    /// The retail start object of the Lucian event (its usual group): variation, position,
    /// gatherable controller, delayed event, placement obstruction.
    const OBJECT_SLICE: &str =
        "slices/quest/nighthaven/io_worldevent_17zqus1_encstartlucian.dynamicslice";

    fn object_table() -> TownProps {
        let members: Vec<String> = MEMBERS[2..3]
            .iter()
            .map(|hex| format!("\"{hex}\""))
            .collect();
        TownProps::parse(&format!(
            r#"{{"props": [{{"asset": "11223344556677889900aabbccddeeff", "slice": "{OBJECT_SLICE}",
            "members": [{}]}}]}}"#,
            members.join(",")
        ))
        .expect("table")
    }

    /// A kind's variation row is its slice's row in this build's table: the wolf lure's retail
    /// card names 673 (`01 02 02a1`), a Marauders object in the 25810808 table, which holds the
    /// lure at 675; a row below 256 takes one byte; a kind without a row keeps its own.
    #[test]
    fn a_start_object_shows_its_variant_s_row_of_this_build() {
        const LURE: &str =
            "slices/worldevents/everfall/io_worldevent_syndicate01_wolflure.dynamicslice";
        const SMALL: &str = "slices/small.dynamicslice";
        const KEPT: &str = "slices/kept.dynamicslice";
        const LURE_ROW: u16 = 675;
        const SMALL_ROW: u16 = 18;
        const RETAIL_LURE_VARIATION: &str = "010e010202a1";
        const RETAIL_KEPT_VARIATION: &str = "010e010107";
        let table = TownProps::parse(&format!(
            r#"{{"props": [
            {{"asset": "11223344556677889900aabbccddeeff", "slice": "{LURE}", "members": ["{RETAIL_LURE_VARIATION}"]}},
            {{"asset": "11223344556677889900aabbccddeeff", "slice": "{SMALL}", "members": ["{RETAIL_LURE_VARIATION}"]}},
            {{"asset": "11223344556677889900aabbccddeeff", "slice": "{KEPT}", "members": ["{RETAIL_KEPT_VARIATION}"]}}]}}"#
        ))
        .expect("table");
        let objects = EncounterObjects::build(&table).with_variation_rows(|slice| match slice {
            LURE => Some(LURE_ROW),
            SMALL => Some(SMALL_ROW),
            _ => None,
        });
        let body = |slice: &str| match &objects.kinds[slice].members[0].state {
            MemberState::Recorded { class, body } if *class == VARIATION_CLASS => body.clone(),
            other => panic!("no variation member: {other:?}"),
        };
        assert_eq!(body(LURE), [0x01, 0x02, 0x02, 0xa3], "row 675");
        assert_eq!(body(SMALL), [0x01, 0x01, 0x12], "row 18 in one byte");
        assert_eq!(body(KEPT), [0x01, 0x01, 0x07], "no row: the recorded one");
        assert_eq!(objects.variation_row(LURE), Some(LURE_ROW));
        assert_eq!(objects.variation_row(SMALL), Some(SMALL_ROW));
        assert_eq!(objects.variation_row("slices/other.dynamicslice"), None);
    }

    #[test]
    fn a_start_object_spawns_at_its_place_shows_once_and_goes_when_removed() {
        let mut objects = EncounterObjects::build(&object_table());
        assert_eq!(objects.spawn("slices/other.dynamicslice", AT, 0.0), None);
        let number = objects.spawn(OBJECT_SLICE, AT, 0.0).expect("spawned");
        assert!(EncounterObjects::is_object(number) && objects.stands(number));
        assert_eq!(objects.slice_of(number), Some(OBJECT_SLICE));
        let near = Position {
            x: AT[0],
            y: AT[1],
            z: AT[2],
        };
        assert_eq!(
            objects.numbers_near(near, 10.0).collect::<Vec<_>>(),
            [number]
        );
        assert_eq!(
            objects.standing_asset_near(near, 10.0),
            Some([
                0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0x00, 0xaa, 0xbb, 0xcc, 0xdd,
                0xee, 0xff
            ]),
            "the card a player gathers"
        );
        let mut sent = HashMap::new();
        let group = objects
            .group(number, slot(true), &mut sent)
            .expect("spawn group");
        let MemberState::GdeMetadata(card) = &group.members[0].state else {
            panic!("card first");
        };
        let gde_ref = card.gde_ref.expect("id");
        assert_eq!(objects.at(&gde_ref, near, 3.0), Some(number));
        assert_eq!(
            objects.at(
                &gde_ref,
                Position {
                    x: AT[0] + 10.0,
                    ..near
                },
                3.0
            ),
            None,
            "out of reach"
        );
        let MemberState::Position(place) = &group.members[1].state else {
            panic!("the place");
        };
        assert!((place.position.expect("place").x - AT[0]).abs() < 0.01);
        assert!(
            objects.group(number, slot(false), &mut sent).is_none(),
            "no change since"
        );
        objects.remove(number);
        assert!(!objects.stands(number));
        assert_eq!(objects.slice_of(number), None);
        assert_eq!(objects.numbers_near(near, 10.0).count(), 0);
    }

    /// The storm priest's swarmer portal (own capture of the Windsward Demon Storm quests,
    /// 2026-11-30, its first card at 575.247 s): a spawn sends its retail card and members, the
    /// object then sends its script's six changes ([`object_scripts`]) and goes in the tick
    /// after the last (the capture's slot was free 14,267 ms after the card).
    #[test]
    fn the_chaplain_portal_shows_as_retail_plays_its_script_and_goes() {
        use nw_content::layout::{ENCOUNTER_OBJECTS, repo_layout};
        const PORTAL: &str = "slices/encounters/msq/damned_cultist_chaplain_portal.dynamicslice";
        const PORTAL_ASSET: [u8; 16] = [
            0x89, 0x59, 0x1a, 0x0b, 0x32, 0x74, 0x50, 0x91, 0xb7, 0x3a, 0xae, 0xc9, 0xbc, 0xd0,
            0x6f, 0xa3,
        ];
        /// Its retail members after the card and the position, in component order.
        const RETAIL_MEMBERS: [&str; 7] = [
            "02af19010300010201000001020100000000",
            "03af19010300010201000001020100000000",
            "0483310103000000",
            "0583310103000000",
            "0683310103000000",
            "0783310103460000",
            "0883310103460000",
        ];
        /// The retail turn of the first portal.
        const YAW_DEG: f32 = 124.67;
        const SCRIPT_STEPS: usize = 6;
        /// The members of its six changes: 1, 5, 1, 1, 1 and 2.
        const SCRIPT_CHANGES: usize = 11;
        const START_MS: u64 = 1_000_000;
        const STEP_MS: u64 = 16;
        /// Its last change, and the slot free in the capture.
        const LAST_CHANGE_MS: u64 = 14_000;
        const SLOT_FREE_MS: u64 = 14_267;
        let table = TownProps::load(&repo_layout(), ENCOUNTER_OBJECTS).expect("objects file");
        let mut objects = EncounterObjects::build(&table);
        objects.tick(START_MS, 0);
        let number = objects.spawn(PORTAL, AT, YAW_DEG).expect("a start object");
        let mut sent = HashMap::new();
        let first = objects
            .group(number, slot(true), &mut sent)
            .expect("its card");
        let MemberState::GdeMetadata(card) = &first.members[0].state else {
            panic!("card first");
        };
        assert_eq!(card.asset.map(|asset| asset.id), Some(PORTAL_ASSET));
        let MemberState::Position(place) = &first.members[1].state else {
            panic!("the place second");
        };
        assert!((place.position.expect("place").y - AT[1]).abs() < 0.01);
        let members: Vec<String> = first.members[2..]
            .iter()
            .map(|member| {
                let bytes = member.encode().expect("member bytes");
                bytes.iter().map(|byte| format!("{byte:02x}")).collect()
            })
            .collect();
        assert_eq!(members, RETAIL_MEMBERS);

        let mut changes = Vec::new();
        let mut now = START_MS;
        while objects.stands(number) {
            now += STEP_MS;
            objects.tick(now, 0);
            if let Some(change) = objects.group(number, slot(false), &mut sent) {
                changes.push((now - START_MS, change.members.len()));
            }
            assert!(now - START_MS <= SLOT_FREE_MS, "still there");
        }
        assert_eq!(changes.len(), SCRIPT_STEPS, "{changes:?}");
        assert_eq!(
            changes.iter().map(|(_, members)| members).sum::<usize>(),
            SCRIPT_CHANGES
        );
        assert!(changes.last().is_some_and(|(ms, _)| *ms >= LAST_CHANGE_MS));
        assert!(
            now - START_MS > LAST_CHANGE_MS,
            "it goes after its last change"
        );
    }

    /// Retail `CATACOMBS5` 157.079 s: a gathered catacombs chest stays with its gatherable
    /// controller at 8; a viewer that saw it gets that state once, and no one can gather it.
    #[test]
    fn a_depleted_start_object_stays_sends_its_state_once_and_cannot_be_gathered() {
        let table = TownProps::parse(
            r#"{"props": [{"asset": "4f02cd285a915193bb49a98e5ca0ab49",
            "slice": "slices/test/chest.dynamicslice",
            "members": ["010d010342f14580447f28da1b0f03da81", "020c010104"]}]}"#,
        )
        .expect("table");
        let mut objects = EncounterObjects::build(&table);
        let number = objects
            .spawn("slices/test/chest.dynamicslice", AT, 0.0)
            .expect("spawned");
        let near = Position {
            x: AT[0],
            y: AT[1],
            z: AT[2],
        };
        let mut sent = HashMap::new();
        let first = objects.group(number, slot(true), &mut sent).expect("card");
        let MemberState::GdeMetadata(card) = &first.members[0].state else {
            panic!("card first");
        };
        let gde_ref = card.gde_ref.expect("id");
        assert!(objects.deplete(number));
        assert!(!objects.deplete(number), "once");
        assert!(objects.stands(number));
        assert_eq!(objects.at(&gde_ref, near, 3.0), None, "emptied");
        let change = objects
            .group(number, slot(false), &mut sent)
            .expect("the change");
        assert_eq!(change.members.len(), 1);
        assert!(matches!(
            change.members[0].state,
            MemberState::GatherableController(nw_messages::GatherableControllerState {
                gatherable_state: Some(DEPLETED_GATHERABLE_STATE)
            })
        ));
        assert!(objects.group(number, slot(false), &mut sent).is_none());
    }

    /// Retail `99f_msq_er_fightliang` i9: a talisman pile taken by touch goes to 8 (163.212 s)
    /// and stands again with 4 (180.879 s); only a pile that is not emptied is found near.
    #[test]
    fn an_emptied_start_object_stands_again_and_sends_its_state() {
        const PILE: &str = "slices/gatherables/msq/msq_abominableliang_talismanpile.dynamicslice";
        let table = TownProps::parse(&format!(
            r#"{{"props": [{{"asset": "d0368aa17e2856b696d8a96f0180366c", "slice": "{PILE}",
            "members": ["010d0103448124ae446d167f1c0903da81", "020c010104"]}}]}}"#
        ))
        .expect("table");
        let mut objects = EncounterObjects::build(&table);
        let number = objects.spawn(PILE, AT, 0.0).expect("spawned");
        let near = Position {
            x: AT[0] + 0.5,
            y: AT[1],
            z: AT[2],
        };
        assert_eq!(
            objects.fresh_near(PILE, near, 1.0).collect::<Vec<_>>(),
            [number]
        );
        assert_eq!(
            objects
                .fresh_near("slices/other.dynamicslice", near, 1.0)
                .count(),
            0
        );
        assert!(!objects.replenish(number), "it stands already");
        let mut sent = HashMap::new();
        objects.group(number, slot(true), &mut sent).expect("card");
        assert!(objects.deplete(number));
        assert_eq!(objects.fresh_near(PILE, near, 1.0).count(), 0, "emptied");
        objects
            .group(number, slot(false), &mut sent)
            .expect("emptied state");
        assert!(objects.replenish(number));
        let change = objects
            .group(number, slot(false), &mut sent)
            .expect("the change");
        assert!(matches!(
            change.members[..],
            [BundleMember {
                state: MemberState::GatherableController(nw_messages::GatherableControllerState {
                    gatherable_state: Some(STANDING_GATHERABLE_STATE)
                }),
                ..
            }]
        ));
        assert_eq!(objects.fresh_near(PILE, near, 1.0).count(), 1);
    }

    /// The encoded members of `group`.
    fn encoded_members(group: &BundleGroup) -> Vec<String> {
        group
            .members
            .iter()
            .map(|member| hex::encode(member.encode().expect("encodes")))
            .collect()
    }

    /// Retail `99a_msq_01b_learnsoulwardens`: the holdout glyph's interact state (c4, not in its
    /// spawn group) counts its gatherer at the gather's start (240.569 s, `010200000001`) and
    /// goes off at its end (242.570 s); a stop in between counts none.
    #[test]
    fn a_start_object_counts_its_gatherer_from_the_gathers_start() {
        let table = TownProps::parse(&format!(
            r#"{{"props": [{{"asset": "7b34ec22115254cc843a326be210eac6",
            "slice": "{}", "members": ["020d0103460597454585b419228a032986", "030c010104"]}}]}}"#,
            GATHER_VANISHES[0].slice
        ))
        .expect("table");
        let mut objects = EncounterObjects::build(&table);
        let number = objects
            .spawn(GATHER_VANISHES[0].slice, AT, 0.0)
            .expect("spawned");
        let mut sent = HashMap::new();
        objects.group(number, slot(true), &mut sent).expect("card");
        objects.gather_started(number);
        let started = objects
            .group(number, slot(false), &mut sent)
            .expect("start");
        assert_eq!(encoded_members(&started), ["04b22d010200000001"]);
        objects.gather_stopped(number);
        let stopped = objects.group(number, slot(false), &mut sent).expect("stop");
        assert_eq!(encoded_members(&stopped), ["04b22d010200000000"]);
        objects.gather_started(number);
        objects
            .group(number, slot(false), &mut sent)
            .expect("start again");
        objects.gathered(number, 0);
        let ended = objects.group(number, slot(false), &mut sent).expect("end");
        assert_eq!(
            encoded_members(&ended),
            ["030c010108", "04b22d01030000000000"]
        );
        let viewer = objects
            .group(number, slot(true), &mut HashMap::new())
            .expect("card");
        assert!(
            encoded_members(&viewer).contains(&"04b22d01030000000000".to_owned()),
            "a new viewer gets the whole interact state"
        );
        objects.gather_started(number);
        assert!(
            objects.group(number, slot(false), &mut sent).is_none(),
            "gathered once"
        );
    }

    /// The cursed doubloon chests' slices, assets and card members, and their retail changes
    /// ([`GatherVanish`]): the gather's start on the interact state the table names, and at
    /// the end `Depleted` and the delayed event of 1 s, no interact change.
    const CURSED_CHESTS: [(usize, &str, &str, &str, &str, &str); 2] = [
        (
            1,
            "ea4cab4b321e5561b102d355026e892e",
            r#"["010e0101c8", "020d010145c26700442fb00011bb", "030c010104", "0583310103000000"]"#,
            "04b22d010200000001",
            "05833101013c00",
            "the small chest (FFA_CursedStashAndEliteDoubloonCache)",
        ),
        (
            2,
            "0aa858ccff7a5bc0af9992a3f3c0c9f9",
            r#"["010e0101ca", "020d010345bf761d440710b01566407fac7d50fdd2", "030c010104", "0483310103000000"]"#,
            "05b22d010200000001",
            "04833101013c00",
            "the large chest (FFA_LootCursedHoardsAndGetGoldenCoconut)",
        ),
    ];

    /// The small cursed doubloon chest's index in [`CURSED_CHESTS`].
    pub(in crate::world) const SMALL_CURSED_CHEST: usize = 0;

    /// The slice of cursed doubloon chest `chest` of [`CURSED_CHESTS`] and a start object table
    /// of its retail row.
    pub(in crate::world) fn cursed_chest_table(chest: usize) -> (&'static str, TownProps) {
        let (vanish, asset, members, ..) = CURSED_CHESTS[chest];
        let slice = GATHER_VANISHES[vanish].slice;
        let table = TownProps::parse(&format!(
            r#"{{"props": [{{"asset": "{asset}", "slice": "{slice}", "members": {members}}}]}}"#
        ))
        .expect("table");
        (slice, table)
    }

    /// A cursed doubloon chest counts its gatherer at the gather's start; its end sends
    /// `Depleted` and its 1 s delayed event, and the chest goes in the next tick.
    #[test]
    fn a_cursed_chest_goes_in_the_tick_after_its_gather() {
        const GATHER_END_MS: u64 = 108_871;
        const NEXT_TICK_MS: u64 = GATHER_END_MS + 15;
        for (index, (_, _, _, started_change, delayed_change, chest)) in
            CURSED_CHESTS.into_iter().enumerate()
        {
            let (slice, table) = cursed_chest_table(index);
            let mut objects = EncounterObjects::build(&table);
            let number = objects.spawn(slice, AT, 0.0).expect("spawned");
            let mut sent = HashMap::new();
            objects.group(number, slot(true), &mut sent).expect("card");
            objects.gather_started(number);
            let started = objects
                .group(number, slot(false), &mut sent)
                .expect("start");
            assert_eq!(encoded_members(&started), [started_change], "{chest}");
            objects.gathered(number, GATHER_END_MS);
            let ended = objects.group(number, slot(false), &mut sent).expect("end");
            assert_eq!(
                encoded_members(&ended),
                ["030c010108", delayed_change],
                "{chest}: no interact change"
            );
            assert!(objects.stands(number), "{chest}: sent before it goes");
            objects.tick(NEXT_TICK_MS, 0);
            assert!(!objects.stands(number), "{chest}: gone in the next tick");
        }
    }

    /// Retail `CATACOMBS5`: the chest's interact state (c3) counts its gatherer from 156.081 s
    /// and none at 157.079 s, when its controller goes to 8 and it stays.
    #[test]
    fn a_depleted_start_object_counts_no_gatherer() {
        let table = TownProps::parse(
            r#"{"props": [{"asset": "4f02cd285a915193bb49a98e5ca0ab49",
            "slice": "slices/test/chest.dynamicslice",
            "members": ["010d010342f14580447f28da1b0f03da81", "020c010104", "03b22d010101"]}]}"#,
        )
        .expect("table");
        let mut objects = EncounterObjects::build(&table);
        let number = objects
            .spawn("slices/test/chest.dynamicslice", AT, 0.0)
            .expect("spawned");
        let mut sent = HashMap::new();
        objects.group(number, slot(true), &mut sent).expect("card");
        objects.gather_started(number);
        let started = objects
            .group(number, slot(false), &mut sent)
            .expect("start");
        assert_eq!(encoded_members(&started), ["03b22d010200000001"]);
        assert!(objects.deplete(number));
        let emptied = objects
            .group(number, slot(false), &mut sent)
            .expect("emptied");
        assert_eq!(
            encoded_members(&emptied),
            ["020c010108", "03b22d010200000000"]
        );
    }

    /// The slice and asset of a supply of the Preiddeu Farms defence, and its retail members
    /// (shared retail capture of the event, 21.296 s, slot 15): vitals (9926 of 9926, level 15),
    /// damage receiver, position, gatherable controller (4) and delayed event (not started).
    pub(in crate::world) const SUPPLY_SLICE: &str = DEFENDED_OBJECTS[0].slice;
    pub(in crate::world) const SUPPLY_ASSET: &str = "3b2780401f4752a3bc48f8b28973bdff";
    pub(in crate::world) const SUPPLY_MEMBERS: [&str; 5] = [
        "010f01ff461b180000000000000b96456a4d7711570000000000000000ff00461b180000003f8000004b0000091887270000000f26c6",
        "02b81701030000000020",
        "030d010345edf4d9453a47ef1617007e98794c4e5a",
        "040c010104",
        "0583310103000000",
    ];
    /// The supply's whole health and vitals level (Observed).
    pub(in crate::world) const SUPPLY_HEALTH: u32 = 9926;
    pub(in crate::world) const SUPPLY_LEVEL: u32 = 15;

    /// An objects table of the supply's retail row.
    pub(in crate::world) fn supply_table() -> TownProps {
        let members: Vec<String> = SUPPLY_MEMBERS
            .iter()
            .map(|hex| format!("\"{hex}\""))
            .collect();
        TownProps::parse(&format!(
            r#"{{"props": [{{"asset": "{SUPPLY_ASSET}", "slice": "{SUPPLY_SLICE}", "members": [{}]}}]}}"#,
            members.join(",")
        ))
        .expect("table")
    }

    /// The hex of a vitals change of slot 0 with the children of mask `mask`: `parts` in order.
    fn vitals_hex(mask: &str, parts: &[String]) -> String {
        format!("010f01{mask}{}", parts.concat())
    }

    /// A supply of the Preiddeu Farms defence (Observed, the shared retail capture, two runs):
    /// it spawns with its retail states and a life block of its spawn; a hit sends the health
    /// alone, the first one with `healthChangeFlags` 3 (`010f0109 <health> 03`, 67.746 s); at 0
    /// it sends the health and the dead head of its own life block (`010f0105 00000000 01 ...`)
    /// and its delayed event with 3 s (`05833101014200`, 673.272 s); it stands for the delay,
    /// then sends the completion (`0583310103000001`, 676.271 s) and goes in the next tick
    /// (676.287 s). The mobs attack it only while it is whole.
    #[test]
    fn a_supply_takes_hits_breaks_at_0_and_goes_after_its_delay() {
        const SERVER_MS: u64 = 834_931_103_792;
        const HIT: u32 = 210;
        const DELAY_MS: u64 = 3_000;
        const TICK_MS: u64 = 33;
        let mut objects = EncounterObjects::build(&supply_table());
        objects.tick(0, SERVER_MS);
        let number = objects.spawn(SUPPLY_SLICE, AT, 0.0).expect("spawned");
        assert_eq!(objects.defended_level(number), Some(SUPPLY_LEVEL));
        assert_eq!(objects.defended_health(number), Some(SUPPLY_HEALTH));
        let mut sent = HashMap::new();
        let first = objects.group(number, slot(true), &mut sent).expect("card");
        let shown = encoded_members(&first);
        for retail in &SUPPLY_MEMBERS[1..] {
            if !retail.starts_with("030d") {
                assert!(
                    shown.contains(&(*retail).to_owned()),
                    "{retail} in {shown:?}"
                );
            }
        }
        let life = VitalsData::alive_since(SERVER_MS);
        let Some(MemberState::Vitals(VitalsState {
            slot_0: Some(vitals),
            ..
        })) = first
            .members
            .iter()
            .find(|member| member.component == 1)
            .map(|member| &member.state)
        else {
            panic!("vitals");
        };
        assert_eq!(vitals.health_amount, Some(9926.0));
        assert_eq!(vitals.vitals_level, Some(SUPPLY_LEVEL));
        assert_eq!(
            vitals.vitals_data,
            Some(life),
            "its life starts at its spawn"
        );
        let place = Position {
            x: AT[0],
            y: AT[1],
            z: AT[2],
        };
        assert_eq!(objects.defended_place(number), Some(place));
        // A whole health of a few thousand points.
        #[allow(clippy::cast_precision_loss, reason = "a health far below 2^24")]
        let health_hex = |health: u32| hex::encode((health as f32).to_be_bytes());
        let now = 1_000;
        assert!(objects.hurt(number, HIT, now));
        let hit = objects.group(number, slot(false), &mut sent).expect("hit");
        assert_eq!(
            encoded_members(&hit),
            [vitals_hex(
                "09",
                &[health_hex(SUPPLY_HEALTH - HIT), "03".to_owned()]
            )]
        );
        assert!(objects.hurt(number, HIT, now));
        let again = objects.group(number, slot(false), &mut sent).expect("hit");
        assert_eq!(
            encoded_members(&again),
            [vitals_hex("01", &[health_hex(SUPPLY_HEALTH - 2 * HIT)])]
        );
        let broke_ms = now + TICK_MS;
        assert!(objects.hurt(number, SUPPLY_HEALTH, broke_ms));
        let broken = objects
            .group(number, slot(false), &mut sent)
            .expect("break");
        // The block: head, two big-endian times and its tail.
        let dead = life.broken();
        let block = format!(
            "{:02x}{:016x}{:016x}{:02x}",
            dead.head, dead.a, dead.b, dead.tail
        );
        assert_eq!(
            encoded_members(&broken),
            [
                vitals_hex("05", &[health_hex(0), block]),
                "05833101014200".to_owned(),
            ]
        );
        assert!(
            !objects.hurt(number, HIT, broke_ms),
            "a broken supply takes no hit"
        );
        assert_eq!(
            objects.defended_place(number),
            None,
            "no objective once broken"
        );
        objects.tick(broke_ms + DELAY_MS - 1, SERVER_MS);
        assert!(objects.stands(number), "it stands for its delay");
        objects.tick(broke_ms + DELAY_MS, SERVER_MS);
        assert!(objects.stands(number));
        let done = objects.group(number, slot(false), &mut sent).expect("done");
        assert_eq!(encoded_members(&done), ["0583310103000001"]);
        objects.tick(broke_ms + DELAY_MS + TICK_MS, SERVER_MS);
        assert!(!objects.stands(number), "gone a tick after its completion");
    }

    /// Observed (the shared retail capture, 206.589 to 209.623 s): the `KillSpawns` at the end
    /// of `Wave 02 - Defeat Lost Brute` broke the three whole supplies and they went 3 s later;
    /// a start object that is no supply goes at once.
    #[test]
    fn a_whole_supply_that_its_encounter_takes_down_breaks_and_goes_after_its_delay() {
        const DELAY_MS: u64 = 3_000;
        let mut objects = EncounterObjects::build(&supply_table());
        let number = objects.spawn(SUPPLY_SLICE, AT, 0.0).expect("spawned");
        objects.take_down(number, 0);
        assert!(objects.stands(number));
        assert_eq!(objects.defended_health(number), Some(0));
        objects.tick(DELAY_MS, 0);
        objects.tick(DELAY_MS + 1, 0);
        assert!(!objects.stands(number));
        let mut plain = EncounterObjects::build(&object_table());
        let other = plain.spawn(OBJECT_SLICE, AT, 0.0).expect("spawned");
        plain.take_down(other, 0);
        assert!(!plain.stands(other));
    }

    /// The slice and asset of the explosive barrel of the pirate shore camp of Monarch's Bluffs,
    /// and its retail members (own retail capture of 2026-11-30, 3648112.299 s at 6852.78,
    /// 2314.38): the same vitals on components 1, 8 and 9 (48 of 48, level 10), damage
    /// receivers on 2 and 7, the position on 3 and delayed events (not started) on 4 and 6.
    pub(in crate::world) const BARREL_SLICE: &str = DEFENDED_OBJECTS[1].slice;
    pub(in crate::world) const BARREL_ASSET: &str = "0fe19e4f7a29578cb5b06015ceab6b53";
    pub(in crate::world) const BARREL_MEMBERS: [&str; 8] = [
        "010f01ff4240000000000000000bc99526ff8fd52b0000000000000000ff004240000000003f8000004f00005fdbccf35fdbccf30000000a0030",
        "02b81701030000000020",
        "030d010345d626344510a620115d0084a27ab47fff",
        "0483310103000000",
        "0683310103000000",
        "07b81701030000000020",
        "080f01ff4240000000000000000bc99526ff8fd52b0000000000000000ff004240000000003f8000004f00005fdbccf35fdbccf30000000a0030",
        "090f01ff4240000000000000000bc99526ff8fd52b0000000000000000ff004240000000003f8000004f00005fdbccf35fdbccf30000000a0030",
    ];
    /// The barrel's whole health (Observed).
    pub(in crate::world) const BARREL_HEALTH: u32 = 48;
    /// The life block of the retail barrel's vitals: head, two times and tail.
    const BARREL_RETAIL_LIFE: &str = "000bc99526ff8fd52b0000000000000000ff";

    /// An objects table of the barrel's retail row. With `vitals`, its vitals name that vitals
    /// id and level (the rows of a test world's mob) in place of retail's.
    pub(in crate::world) fn barrel_table(vitals: Option<(u32, u32)>) -> TownProps {
        let members: Vec<String> = BARREL_MEMBERS
            .iter()
            .map(|retail| {
                let bytes = hex::decode(retail).expect("hex");
                let (mut member, _) = BundleMember::read_from(&bytes).expect("member");
                if let (
                    Some((vitals_id, level)),
                    MemberState::Vitals(VitalsState {
                        slot_0: Some(first),
                        ..
                    }),
                ) = (vitals, &mut member.state)
                {
                    first.vitals_id = Some(vitals_id);
                    first.vitals_level = Some(level);
                }
                format!("\"{}\"", hex::encode(member.encode().expect("encodes")))
            })
            .collect();
        TownProps::parse(&format!(
            r#"{{"props": [{{"asset": "{BARREL_ASSET}", "slice": "{BARREL_SLICE}", "members": [{}]}}]}}"#,
            members.join(",")
        ))
        .expect("table")
    }

    /// The hex of the life block `life`: head, two big-endian times and its tail.
    fn life_hex(life: VitalsData) -> String {
        format!(
            "{:02x}{:016x}{:016x}{:02x}",
            life.head, life.a, life.b, life.tail
        )
    }

    /// An explosive barrel (Observed, own retail capture of 2026-11-30): it comes with retail's
    /// members and no other, its life block from its spawn; the hit that breaks it sends the
    /// vitals of components 1 and 8 with 0 health, the dead head and `healthChangeFlags` 3, and
    /// starts event 6 with 3 s and event 4 with 3.5 s (3648140.120 s); event 6 completes 3 s
    /// later (3648143.117 s), event 4 3.5 s later (3648211.866 s), and it goes in the next tick
    /// (3648211.883 s). The players hit it; it is no objective of the mobs.
    #[test]
    fn a_barrel_comes_with_retail_s_members_breaks_on_a_hit_and_goes_after_its_events() {
        const SERVER_MS: u64 = 834_931_103_792;
        const FUSE_MS: u64 = 3_000;
        const END_MS: u64 = 3_500;
        const TICK_MS: u64 = 33;
        const BROKE_MS: u64 = 1_000;
        let mut objects = EncounterObjects::build(&barrel_table(None));
        objects.tick(0, SERVER_MS);
        let number = objects.spawn(BARREL_SLICE, AT, 0.0).expect("spawned");
        let mut sent = HashMap::new();
        let first = objects.group(number, slot(true), &mut sent).expect("card");
        let components: Vec<u64> = first
            .members
            .iter()
            .map(|member| member.component)
            .collect();
        assert_eq!(
            components,
            [0, 1, 2, 3, 4, 6, 7, 8, 9],
            "retail's members and no other"
        );
        let life = VitalsData::alive_since(SERVER_MS);
        let shown = encoded_members(&first);
        for retail in BARREL_MEMBERS {
            if !retail.starts_with("030d") {
                let ours = retail.replace(BARREL_RETAIL_LIFE, &life_hex(life));
                assert!(shown.contains(&ours), "{ours} in {shown:?}");
            }
        }
        assert!(objects.is_player_target(number));
        assert_eq!(objects.player_targets().count(), 1);
        assert_eq!(
            objects.defended_place(number),
            None,
            "no objective of the mobs"
        );
        assert_eq!(objects.defended_health(number), Some(BARREL_HEALTH));
        assert_eq!(objects.broken_at(number), None);
        assert!(objects.hurt(number, BARREL_HEALTH, BROKE_MS));
        let broken = objects
            .group(number, slot(false), &mut sent)
            .expect("break");
        let dead = life_hex(life.broken());
        assert_eq!(
            encoded_members(&broken),
            [
                format!("010f010d00000000{dead}03"),
                format!("080f010d00000000{dead}03"),
                "06833101014200".to_owned(),
                "04833101014300".to_owned(),
            ]
        );
        assert!(!objects.is_player_target(number), "a broken barrel");
        assert!(!objects.hurt(number, BARREL_HEALTH, BROKE_MS));
        assert_eq!(
            objects.broken_at(number).map(|(_, broke_ms)| broke_ms),
            Some(BROKE_MS)
        );
        objects.tick(BROKE_MS + FUSE_MS - 1, SERVER_MS);
        assert!(objects.group(number, slot(false), &mut sent).is_none());
        objects.tick(BROKE_MS + FUSE_MS, SERVER_MS);
        let fuse = objects.group(number, slot(false), &mut sent).expect("fuse");
        assert_eq!(encoded_members(&fuse), ["0683310103000001"]);
        objects.tick(BROKE_MS + END_MS - 1, SERVER_MS);
        assert!(objects.group(number, slot(false), &mut sent).is_none());
        objects.tick(BROKE_MS + END_MS, SERVER_MS);
        let end = objects.group(number, slot(false), &mut sent).expect("end");
        assert_eq!(encoded_members(&end), ["0483310103000001"]);
        assert!(objects.stands(number));
        objects.tick(BROKE_MS + END_MS + TICK_MS, SERVER_MS);
        assert!(!objects.stands(number), "gone a tick after its last event");
    }

    #[test]
    fn stage_entity_events_go_out_on_the_root_at_the_target_s_component() {
        // The minor grove root: timelines 0x0a and 0x0b (version 7), placement obstruction 9.
        const TIMELINE: u64 = 0x0a;
        const OBSTRUCTION: u64 = 9;
        const DELAYED: u64 = 0x13;
        const DELAY_S: f32 = 3.5;
        const NOW: u64 = 1_000;
        let mut roots = EncounterRoots::build(&table(), &[encounter(STAGES)]);
        roots.set(0, true, STATUS_IN_PROGRESS, &[STATUS_NOT_STARTED; STAGES]);
        let number = ENCOUNTER_ROOT_ENTITY_BASE;
        let mut sent = HashMap::new();
        roots.group(number, slot(true), &mut sent).expect("whole");
        roots.entity_event(
            0,
            &[
                EntityComponent::Timeline {
                    component: TIMELINE,
                    length_s: 1.0,
                },
                EntityComponent::DelayedEvent {
                    component: DELAYED,
                    delay_s: DELAY_S,
                },
            ],
            EVENT_ACTIVATE,
            NOW,
        );
        roots.entity_event(
            0,
            &[EntityComponent::DelayedEvent {
                component: DELAYED,
                delay_s: DELAY_S,
            }],
            EVENT_TRIGGER,
            NOW,
        );
        roots.entity_event(
            0,
            &[EntityComponent::PlacementObstruction {
                component: OBSTRUCTION,
            }],
            EVENT_DEACTIVATE,
            NOW,
        );
        let change = roots.group(number, slot(false), &mut sent).expect("change");
        let member = |component: u64| {
            change
                .members
                .iter()
                .find(|member| member.component == component)
                .map(|member| member.encode().expect("member"))
        };
        assert_eq!(
            body_of(&change, TIMELINE),
            TimelineState::start(8).body().expect("start"),
            "Activate starts the timeline at the root's next version"
        );
        // Retail Dynasty cave monolith: `05833101014300` and `078b22010100` (component bytes
        // differ here).
        assert_eq!(
            member(DELAYED).expect("delay")[3..],
            [0x01, 0x01, 0x43, 0x00]
        );
        assert_eq!(
            member(OBSTRUCTION).expect("obstruction")[3..],
            [0x01, 0x01, 0x00]
        );
        roots.tick(NOW + 3_499);
        roots.tick(NOW + 3_500);
        let done = roots.group(number, slot(false), &mut sent).expect("done");
        assert!(done.members.iter().any(|member| {
            member.component == DELAYED && member.state == MemberState::DelayedEvent(DELAY_DONE)
        }));
        assert!(
            done.members
                .iter()
                .all(|member| member.component != OBSTRUCTION),
            "a change goes to a viewer once"
        );
    }

    #[test]
    fn a_history_keeps_its_newest_entries() {
        // A repeated wave, as the breaches' sub-waves run: in progress and waiting by turns.
        const TURNS: u32 = 5;
        let mut history = History::default();
        for _ in 0..TURNS {
            assert!(history.set(STATUS_IN_PROGRESS));
            assert!(history.set(STATUS_NOT_STARTED));
        }
        assert!(history.set(STATUS_SUCCEEDED));
        assert!(
            !history.set(STATUS_SUCCEEDED),
            "the same status adds nothing"
        );
        assert_eq!(history.entries.len(), MAX_HISTORY);
        assert_eq!(history.entries.first(), Some(&(3, STATUS_NOT_STARTED)));
        assert_eq!(history.entries.last(), Some(&(12, STATUS_SUCCEEDED)));
        // Retail breach body (2026-10-28 ledgers): its first and last bytes.
        let body = history.body();
        assert_eq!(&body[..3], &[1, 1, 10]);
        assert_eq!(&body[body.len() - 8..], &[0, 0, 0, 12, 0, 0, 0, 3]);
    }
}
