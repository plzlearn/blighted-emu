// SPDX-License-Identifier: AGPL-3.0-or-later
//! The town board state of a player (3829 `m_communityGoals`, the client's `MissionOptionData`
//! per territory): the seed of a refresh period and the town project missions the player took in
//! it. The seed (`FUN_143a37340` -> `FUN_1439d3b90`) is the low 32 bits of the FNV-1a 64 hash of
//! the player's `characterId` text, plus the territory id, plus the start of the period in
//! minutes since 2000-01-01: `t + c/2` rounded down to a whole `c`, `c` the period
//! (`javelin.territory-progression-mission-cooldown-min`, retail 30: the client reads the same
//! remote config key, [`nw_content::gameplay_config::GameplayConfig::mission_period_minutes`]). Retail proof: the seeds of two characters
//! (`Hivetownboardmissions` territory 6, 237811823 for the takes at 24.0 s and 237811853 for the
//! takes at 585.5 s of the next period; `Playthrough_Part_04` territory 2, 2261767683 at
//! 932.7 s) are exactly this for their `characterId`.
//!
//! A take (3819) at a board in a claim puts the mission on that territory's list: a list of an
//! older period starts again with the new seed (`Hivetownboardmissions`: the six takes of the
//! first period left the list when the next period's two came). The client hides and refuses
//! the listed missions itself (`FUN_14495d920` -> `FUN_1449550d0` with its check on); the
//! server's handler (`FUN_144959770`) calls `FUN_1449550d0` with that check off, so a take of a
//! listed mission is not refused there. The login card carries the whole
//! map (retail 0.507 s), a take a change of it. Retail sent that change 60 to 380 s after the
//! take (cause Unknown); this server sends it with the take, the state the client already
//! holds.

use nw_bus::CarriedCommunityGoal;
use nw_messages::objective_interactor::{
    CommunityGoal, OBJECTIVE_INTERACTOR_COMPONENT, ObjectiveInteractorState,
};
use nw_messages::{BundleMember, MemberState};
use uuid::Uuid;

use super::{Player, SimWorld};

const MS_PER_MINUTE: u64 = 60_000;
/// FNV-1a 64 offset basis and prime (`FUN_1439d3b90`: the low 32 bits `0x84222325` and `0x1b3`).
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// The low 32 bits of the FNV-1a 64 hash of `text`.
fn fnv1a_low32(text: &[u8]) -> u32 {
    let hash = text.iter().fold(FNV_OFFSET_BASIS, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(FNV_PRIME)
    });
    // The client keeps the low 32 bits.
    hash as u32
}

/// The town board seed of territory `territory` for character `character` at server time
/// `server_ms` (ms since 2000-01-01), with a refresh period of `period` minutes.
fn mission_seed(character: Uuid, territory: u16, server_ms: u64, period: u64) -> u32 {
    let minutes = server_ms / MS_PER_MINUTE + period / 2;
    let period_start = minutes - minutes % period;
    // The client adds in 32 bits.
    fnv1a_low32(character.hyphenated().to_string().as_bytes())
        .wrapping_add(u32::from(territory))
        .wrapping_add(period_start as u32)
}

/// The wire form of `goals`.
fn wire_goals(goals: &[CarriedCommunityGoal]) -> Vec<CommunityGoal> {
    goals
        .iter()
        .map(|goal| CommunityGoal {
            territory: goal.territory,
            mission_seed: goal.mission_seed,
            unavailable_missions: goal.unavailable_missions.clone(),
            second: Vec::new(),
        })
        .collect()
}

impl Player {
    /// The objective interactor state of its own card: the town board state of each territory
    /// with one (retail login card, 0.507 s); `None` with none, where the card's empty map is
    /// already the retail one (`01 08 00`).
    pub(super) fn community_goals_card(&self) -> Option<BundleMember> {
        (!self.community_goals.is_empty()).then(|| BundleMember {
            component: OBJECTIVE_INTERACTOR_COMPONENT,
            state: MemberState::ObjectiveInteractor(ObjectiveInteractorState {
                community_goals: Some(wire_goals(&self.community_goals)),
                ..ObjectiveInteractorState::new_character()
            }),
        })
    }
}

impl SimWorld {
    /// Player `number` took the town project mission of CRC `mission` at a board of territory
    /// `territory`: the mission goes on that territory's list of this period, and the client
    /// gets the whole map.
    pub(super) fn note_community_goal(&mut self, number: u64, territory: u16, mission: u32) {
        let server_ms = self.server_ms;
        let period = self.content.gameplay.mission_period_minutes();
        let Some(mut player) = self
            .player_by_number(number)
            .and_then(|entity| self.world.get_mut::<Player>(entity))
        else {
            return;
        };
        let seed = mission_seed(player.character, territory, server_ms, period);
        let goals = &mut player.community_goals;
        match goals.iter_mut().find(|goal| goal.territory == territory) {
            Some(goal) if goal.mission_seed == seed => goal.unavailable_missions.push(mission),
            Some(goal) => {
                goal.mission_seed = seed;
                goal.unavailable_missions = vec![mission];
            }
            None => goals.push(CarriedCommunityGoal {
                territory,
                mission_seed: seed,
                unavailable_missions: vec![mission],
            }),
        }
        let state = ObjectiveInteractorState {
            community_goals: Some(wire_goals(&player.community_goals)),
            ..ObjectiveInteractorState::default()
        };
        player.extra_members.push(BundleMember {
            component: OBJECTIVE_INTERACTOR_COMPONENT,
            state: MemberState::ObjectiveInteractor(state),
        });
    }
}

#[cfg(test)]
mod tests {
    use nw_bus::{Admit, CarriedCommunityGoal, PlayerProgression};
    use nw_messages::objective_interactor::CommunityGoal;
    use nw_messages::{MemberState, objective_interactor::ObjectiveInteractorState};
    use uuid::Uuid;

    use super::mission_seed;
    use crate::world::tests::{
        CELL_M, NOW, SERVER_TIME, admit_at, connection, own_member_states, table, tick, world,
    };
    use crate::world::{OWN_CARD_DELAY_MS, Player, SimWorld};

    /// The `characterId` of the retail `Hivetownboardmissions` character.
    const HIVE_CHARACTER: &str = "6feb6367-972f-49cd-b1fb-339c5bdebcb1";
    /// Its board's territory.
    const HIVE_TERRITORY: u16 = 6;
    /// Server times of its first take (24.0 s) and of its first take of the next period
    /// (585.5 s), ms since 2000-01-01.
    const HIVE_FIRST_TAKE_MS: u64 = 834_693_236_124;
    const HIVE_NEXT_PERIOD_TAKE_MS: u64 = 834_693_797_597;
    /// The retail seeds of those takes.
    const HIVE_FIRST_SEED: u32 = 237_811_823;
    const HIVE_NEXT_SEED: u32 = 237_811_853;
    /// The `characterId` of the retail `Playthrough_Part_21` character, whose territory 2 seed
    /// is in `Playthrough_Part_04` at 932.7 s.
    const PLAYTHROUGH_CHARACTER: &str = "91718716-c921-4642-a35e-ba01a68881c0";
    const PLAYTHROUGH_TERRITORY: u16 = 2;
    const PLAYTHROUGH_MS: u64 = 846_089_685_193;
    const PLAYTHROUGH_SEED: u32 = 2_261_767_683;
    /// CRC-32 of lowercase mission ids, from the retail Hive list.
    const FIRST_MISSION: u32 = 0x6579_7156;
    const SECOND_MISSION: u32 = 0xd852_dd13;
    const NEXT_PERIOD_MISSION: u32 = 0xacf0_576c;
    /// A territory with no take yet.
    const OTHER_TERRITORY: u16 = 12;
    const PLAYER: u64 = 1;
    /// Retail's refresh period, minutes.
    const RETAIL_PERIOD: u64 = 30;

    fn character(text: &str) -> Uuid {
        Uuid::parse_str(text).expect("character id")
    }

    #[test]
    fn the_seed_is_the_retail_one_of_each_character_territory_and_period() {
        let hive = character(HIVE_CHARACTER);
        assert_eq!(
            mission_seed(hive, HIVE_TERRITORY, HIVE_FIRST_TAKE_MS, RETAIL_PERIOD),
            HIVE_FIRST_SEED
        );
        assert_eq!(
            mission_seed(
                hive,
                HIVE_TERRITORY,
                HIVE_NEXT_PERIOD_TAKE_MS,
                RETAIL_PERIOD
            ),
            HIVE_NEXT_SEED,
            "the next period's seed is 30 above"
        );
        assert_eq!(
            mission_seed(
                character(PLAYTHROUGH_CHARACTER),
                PLAYTHROUGH_TERRITORY,
                PLAYTHROUGH_MS,
                RETAIL_PERIOD
            ),
            PLAYTHROUGH_SEED
        );
    }

    /// The Hive character joined at the board's time.
    fn hive_world() -> SimWorld {
        let mut world = world();
        world.set_table(&table(&["sim-a", "sim-b"])).expect("table");
        let admit = Admit {
            character: character(HIVE_CHARACTER),
            ..admit_at(PLAYER, CELL_M / 2.0, true)
        };
        world.admit(&admit, NOW, SERVER_TIME).expect("admit");
        world
    }

    fn player(world: &SimWorld) -> &Player {
        let entity = *world
            .by_connection
            .get(&connection(PLAYER))
            .expect("player");
        world.world.get::<Player>(entity).expect("player")
    }

    /// The map of the last objective interactor change for the player.
    fn last_change(world: &SimWorld) -> Option<Vec<CommunityGoal>> {
        player(world)
            .extra_members
            .iter()
            .rev()
            .find_map(|member| match &member.state {
                MemberState::ObjectiveInteractor(state) => state.community_goals.clone(),
                _ => None,
            })
    }

    fn goal(territory: u16, mission_seed: u32, missions: &[u32]) -> CarriedCommunityGoal {
        CarriedCommunityGoal {
            territory,
            mission_seed,
            unavailable_missions: missions.to_vec(),
        }
    }

    #[test]
    fn a_take_lists_the_mission_and_a_new_period_starts_the_list_again() {
        let mut world = hive_world();
        world.server_ms = HIVE_FIRST_TAKE_MS;
        world.note_community_goal(PLAYER, HIVE_TERRITORY, FIRST_MISSION);
        world.note_community_goal(PLAYER, HIVE_TERRITORY, SECOND_MISSION);
        let other_seed = mission_seed(
            character(HIVE_CHARACTER),
            OTHER_TERRITORY,
            HIVE_FIRST_TAKE_MS,
            RETAIL_PERIOD,
        );
        world.note_community_goal(PLAYER, OTHER_TERRITORY, FIRST_MISSION);
        let first_period = vec![
            goal(
                HIVE_TERRITORY,
                HIVE_FIRST_SEED,
                &[FIRST_MISSION, SECOND_MISSION],
            ),
            goal(OTHER_TERRITORY, other_seed, &[FIRST_MISSION]),
        ];
        assert_eq!(player(&world).community_goals, first_period);
        assert_eq!(
            last_change(&world),
            Some(super::wire_goals(&first_period)),
            "a take sends the whole map"
        );
        world.server_ms = HIVE_NEXT_PERIOD_TAKE_MS;
        world.note_community_goal(PLAYER, HIVE_TERRITORY, NEXT_PERIOD_MISSION);
        let next_period = vec![
            goal(HIVE_TERRITORY, HIVE_NEXT_SEED, &[NEXT_PERIOD_MISSION]),
            goal(OTHER_TERRITORY, other_seed, &[FIRST_MISSION]),
        ];
        assert_eq!(
            player(&world).community_goals,
            next_period,
            "the takes of the old period leave the list; the other territory keeps its own"
        );
        assert_eq!(
            player(&world).progression().community_goals,
            next_period,
            "a save and a handoff carry the state"
        );
    }

    #[test]
    fn the_own_card_carries_the_saved_state() {
        let saved = vec![goal(HIVE_TERRITORY, HIVE_FIRST_SEED, &[FIRST_MISSION])];
        let mut world = world();
        world.set_table(&table(&["sim-a", "sim-b"])).expect("table");
        let admit = Admit {
            progression: PlayerProgression {
                community_goals: saved.clone(),
                ..PlayerProgression::default()
            },
            ..admit_at(PLAYER, CELL_M / 2.0, true)
        };
        world.admit(&admit, NOW, SERVER_TIME).expect("admit");
        let messages = tick(&mut world, NOW + OWN_CARD_DELAY_MS).messages;
        let states: Vec<ObjectiveInteractorState> =
            own_member_states(&messages, &connection(PLAYER))
                .into_iter()
                .filter_map(|state| match state {
                    MemberState::ObjectiveInteractor(state) => Some(state),
                    _ => None,
                })
                .collect();
        assert_eq!(
            states,
            [ObjectiveInteractorState {
                community_goals: Some(super::wire_goals(&saved)),
                ..ObjectiveInteractorState::new_character()
            }]
        );
    }
}
