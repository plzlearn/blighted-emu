// SPDX-License-Identifier: AGPL-3.0-or-later
//! Mission boards (finding "mission board", retail board capture 2026-06-13). The player opens
//! a town project board (interaction kind 51); the server accepts the interaction and names the
//! board in the player's objective interactor state (3829) with an empty mission list (retail
//! 21.328 s and 21.342 s), and the board shows the progression data of the claim the player is
//! in ([`super::governance::BoardKind::TownBoard`]): the client lists the missions of the
//! projects that data names. The same interaction on a faction representative (an NPC) opens the
//! faction board, whose state lists the missions it offers ([`super::faction_board`]). The client takes a town mission by its id and its project (3819); the
//! mission runs its objective template with its own values ([`crate::player_content::MissionRow`])
//! and counts against the missions journal limit; it goes on the player's town board state of
//! the board's territory ([`super::community_goals`]). The client turns a mission in at the board
//! by its instance (2461): that is the interact of its `ReturnToGiver` task.

use bevy_ecs::entity::Entity;
use nw_bus::{ConnectionRef, MISSION_BOARD_ID_LEN, MissionTake};
use nw_messages::client_input::TOWN_BOARD_NAME;
use nw_messages::items::FullList;
use nw_messages::list_delta::ReplicatedList;
use nw_messages::objective_interactor::{OBJECTIVE_INTERACTOR_COMPONENT, ObjectiveInteractorState};
use nw_messages::{BundleMember, InteractionRequest, MemberState, ObjectiveInteractorClientMsg};

use super::conversation::NPC_NAME_MARK;
use super::faction_board::Taken;
use super::gathering::GATHER_ACCEPTED;
use super::gear::unix_ns;
use super::governance::{BoardKind, claim_of};
use super::{Body, Player, SimWorld, gather_answer, send_now};
use crate::objectives::Event;
use nw_sim_core::Position;

/// The interact tags of a mission's turn-in task (`M_ReturnToGiver`, `CM_ReturnToGiver`,
/// `M_ReturnToAnyGiver` of the templates).
pub(super) const TURN_IN_TAGS: [&str; 2] = ["ReturnToGiver", "ReturnToAnyGiver"];

/// The expiration a town project board's state names (Observed: 0 at the Monarch's Bluffs board
/// use, `SQ-Monarchs-Bluffs` 39.013 s).
const TOWN_BOARD_EXPIRATION_NS: u64 = 0;

/// The mission board a player opened last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct OpenBoard {
    /// The provider its objective interactor names (a zone capital plot).
    provider: [u8; MISSION_BOARD_ID_LEN],
    /// The claim it stands in: the origin territory of the town missions taken there.
    claim: Option<u16>,
}

impl SimWorld {
    /// Player `number` (`entity`) opens the board of `request` (its name `name`) at `now_ms`:
    /// the interaction is accepted and the player's objective interactor names the board. A
    /// town project board has no offered missions (retail: the client lists the town missions
    /// of the projects the board's progression data names, and takes one by its id); a faction representative's board (the name of an NPC)
    /// offers its missions until they expire.
    pub(super) fn open_board(
        &mut self,
        entity: Entity,
        number: u64,
        request: InteractionRequest,
        name: &[u8],
        now_ms: u64,
    ) {
        let at = self
            .world
            .get::<Body>(entity)
            .map(|body| body.motion.position());
        let provider = at
            .and_then(|at| self.zone_plot_near(at))
            .unwrap_or(request.target);
        // A town project board's name starts with the NPC mark too (live 2026-11-14: taken for a
        // faction board, it offered a player with no faction nothing, with an expiry).
        let faction_board = name != TOWN_BOARD_NAME
            && name
                .first()
                .is_some_and(|byte| char::from(*byte) == NPC_NAME_MARK);
        let (expiration_ns, elements) = if faction_board {
            self.faction_offers(entity, provider, now_ms)
        } else {
            (TOWN_BOARD_EXPIRATION_NS, Vec::new())
        };
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return;
        };
        let answer = gather_answer(number, request, GATHER_ACCEPTED, name);
        send_now(&mut self.combat_messages, &player.connection, &[answer]);
        let claim = claim_of(&player.territories, &self.content.charting);
        tracing::debug!(
            player = number,
            faction_board,
            ?claim,
            provider = ?provider,
            "board opened"
        );
        if !faction_board && let Some(territory) = claim {
            let level_number = self.stations.number_of(&request.target);
            player.desk.open(
                territory,
                request.target,
                BoardKind::TownBoard,
                level_number,
            );
        }
        player.open_board = Some(OpenBoard { provider, claim });
        player.board_version += 1;
        let state = ObjectiveInteractorState {
            provider: Some(provider),
            expiration_time: Some(expiration_ns),
            missions: Some(ReplicatedList::Full(FullList {
                version: Some(player.board_version),
                elements,
            })),
            community_goals: None,
        };
        player.extra_members.push(BundleMember {
            component: OBJECTIVE_INTERACTOR_COMPONENT,
            state: MemberState::ObjectiveInteractor(state),
        });
    }

    /// The raw id of the zone capital plot nearest to `at`: the provider retail names for a
    /// board in that zone (Inferred: both retail Windsward boards named the nearest one,
    /// `Zone_CapitalPlot_SouthWindsward`, 690 m from the town board).
    fn zone_plot_near(&self, at: Position) -> Option<[u8; MISSION_BOARD_ID_LEN]> {
        let distance = |place: &[f32; 3]| (place[0] - at.x).powi(2) + (place[1] - at.y).powi(2);
        self.content
            .zone_plots
            .iter()
            .min_by(|a, b| distance(&a.0).total_cmp(&distance(&b.0)))
            .map(|(_, id)| *id)
    }

    /// Saved take `take` with the zone capital plot as its board. The sim of 2026-12-16 16:22 to
    /// the next fix saved the town board's own id instead, which no client outpost or claim
    /// has, so the client's town board never lists the mission: such a take gets the plot
    /// nearest to that board. Any other take is kept.
    pub(super) fn repaired_take(&self, take: MissionTake) -> MissionTake {
        let board = self
            .content
            .town_boards
            .iter()
            .find(|board| nw_messages::entity_ids::gde_ref_of(board.id) == take.board);
        match board.and_then(|board| self.zone_plot_near(board.position)) {
            Some(plot) => MissionTake {
                board: plot,
                ..take
            },
            None => take,
        }
    }

    /// A board call of the player of `connection` at `now_ms`.
    pub fn board_call(
        &mut self,
        connection: &ConnectionRef,
        call: ObjectiveInteractorClientMsg,
        now_ms: u64,
    ) {
        let Some(number) = self
            .by_connection
            .get(connection)
            .and_then(|entity| self.world.get::<Player>(*entity))
            .map(|player| player.number)
        else {
            return;
        };
        match call {
            ObjectiveInteractorClientMsg::SelectCommunityGoal { mission, .. } => {
                self.take_mission(number, mission, now_ms);
            }
            ObjectiveInteractorClientMsg::CompleteObjective { instance, .. } => {
                self.turn_in_mission(number, instance, now_ms);
            }
            ObjectiveInteractorClientMsg::SelectObjective { index, .. } => {
                self.take_faction_mission(number, Taken::Index(index), now_ms);
            }
            ObjectiveInteractorClientMsg::SelectPvpMission { mission, .. } => {
                self.take_faction_mission(number, Taken::Mission(mission), now_ms);
            }
        }
    }

    /// Player `number` takes the mission whose lowercase id has the CRC-32 `mission` at its open
    /// board, at `now_ms`. The record's origin territory is the claim of that board, not the
    /// row's `AvailableTerritoryID` (retail `Hivetownboardmissions` 24.142 to 27.593 s: six
    /// takes at the board of territory 6, rows with no `AvailableTerritoryID` and one with `6`,
    /// all named origin 6; the 2024 records name one origin per board). A take at a board in no
    /// claim is refused: retail's handler (`FUN_144959770`) refuses a territory id of 0
    /// ("Attempting to select community goal mission for territoryId == 0").
    fn take_mission(&mut self, number: u64, mission: u32, now_ms: u64) {
        let Some(row) = self
            .content
            .quests
            .mission_id_by_crc(mission)
            .and_then(|id| self.content.quests.mission(id))
            .cloned()
        else {
            tracing::debug!(player = number, mission, "take of an unknown mission");
            return;
        };
        let Some((provider, territory)) = self
            .player_by_number(number)
            .and_then(|entity| self.world.get::<Player>(entity))
            .and_then(|player| player.open_board)
            .and_then(|board| Some((board.provider, board.claim?)))
        else {
            tracing::debug!(player = number, mission = %row.id, "take in no territory refused");
            return;
        };
        let take = MissionTake {
            board: provider,
            accepted_ns: unix_ns(self.server_ms),
            territory,
        };
        match self.accept_quest(number, &row.id, Some(take), now_ms) {
            Ok(()) => {
                tracing::info!(player = number, mission = %row.id, "mission taken");
                self.note_community_goal(number, territory, mission);
            }
            Err(refusal) => {
                tracing::debug!(player = number, mission = %row.id, %refusal, "mission refused");
            }
        }
    }

    /// Player `number` turns in the mission of instance `instance` at `now_ms`: its turn-in
    /// task is done, and the mission ends when its other tasks are.
    fn turn_in_mission(&mut self, number: u64, instance: u64, now_ms: u64) {
        let journal = self
            .player_by_number(number)
            .and_then(|entity| self.world.get::<Player>(entity))
            .and_then(|player| player.quest.clone());
        let Some(journal) = journal else {
            return;
        };
        let Some(id) = self
            .quests_of_player(number)
            .iter()
            .find(|quest| {
                quest.def.mission.is_some() && journal.instance(&quest.def.id) == instance
            })
            .map(|quest| quest.def.id.clone())
        else {
            tracing::debug!(
                player = number,
                instance,
                "turn-in of a mission not running"
            );
            return;
        };
        for tag in TURN_IN_TAGS {
            self.quest_event_for(number, &id, Event::Interacted(tag), now_ms);
        }
        self.update_quest_tracker(number);
    }
}
