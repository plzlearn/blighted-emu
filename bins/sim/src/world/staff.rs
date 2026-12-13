// SPDX-License-Identifier: AGPL-3.0-or-later
//! Staff actions of the admin site on this sim's players (anti-cheat notes 2026-11-28, "Staff
//! roles and actions"): a warning as a system chat line, the chat mute and the jail of an
//! account ([`nw_bus::StaffHolds`]), and the take of a staff rollback.
//!
//! The holds come with the player: the director reads them from the global database at a join
//! ([`nw_bus::Admit::holds`]), a handoff carries them ([`nw_bus::HandoffOffer::holds`]), and the
//! admin site sends new ones to every sim ([`nw_bus::AdminAction::SetHolds`]).
//!
//! The jail is a point of the open sea in the open world, far from every coast. Inferred (our
//! choice, not retail): retail's level data has no GM-only place we found, and retail staff
//! tools are not in the client. Its point is in the 256 m map tile 2,2 of the open world, and
//! the map tiles (`just map-tiles`, `<content folder>/map/newworld_vitaeeterna/1/`) have no
//! picture there or in any tile nearer than 1.1 km: no land, no road, no place. A jailed player
//! swims there at the sea height; a jailed player farther than [`JAIL_RADIUS_M`] from it (a
//! fast travel, a respawn, a swim away) goes back at the next tick, until the jail ends.

use bevy_ecs::entity::Entity;
use nw_bus::{AdminReply, StaffHolds};
use nw_messages::level_info::OPEN_WORLD_LEVEL;
use nw_sim_core::Position;
use uuid::Uuid;

use super::admin::NO_BAG;
use super::gear::ItemReason;
use super::wallet::CoinReason;
use super::{Body, Placement, Player, SimWorld};

/// East of the jail point, metres (Inferred: see the module text).
pub(super) const JAIL_X_M: f32 = 640.0;
/// North of the jail point, metres (Inferred: see the module text).
pub(super) const JAIL_Y_M: f32 = 640.0;
/// How far from the jail point a jailed player may swim before it goes back (our choice: room
/// to swim, too small to reach any coast).
pub(super) const JAIL_RADIUS_M: f32 = 50.0;
/// The start of the system chat line of a staff warning.
pub(super) const WARNING_PREFIX: &str = "A staff member warns you: ";
/// The start of the system chat line of a server announcement (ProjectNP).
pub(super) const ANNOUNCEMENT_PREFIX: &str = "Server announcement: ";
/// Milliseconds per minute, for the minutes a mute has left.
const MS_PER_MINUTE: u64 = 60_000;

/// The chat line that tells a muted player how long its mute runs.
fn muted_line(minutes_left: u64) -> String {
    format!("Staff muted your chat. You can chat again in {minutes_left} minutes.")
}

impl SimWorld {
    /// Sends the staff warning `text` to the player of `character` as a system chat line.
    pub(super) fn warn_character(&mut self, character: Uuid, text: &str) -> AdminReply {
        let Some(connection) = self
            .player_of_character(character)
            .and_then(|entity| self.world.get::<Player>(entity))
            .map(|player| player.connection.clone())
        else {
            return AdminReply::NotMine;
        };
        self.answer_gm_chat(&connection, vec![format!("{WARNING_PREFIX}{text}")]);
        AdminReply::Done
    }

    /// Sends the server announcement `text` to every player on this sim as a system chat line.
    pub(super) fn announce(&mut self, text: &str) -> AdminReply {
        let connections: Vec<_> = self
            .world
            .query::<&Player>()
            .iter(&self.world)
            .map(|player| player.connection.clone())
            .collect();
        if connections.is_empty() {
            return AdminReply::NotMine;
        }
        for connection in &connections {
            self.answer_gm_chat(connection, vec![format!("{ANNOUNCEMENT_PREFIX}{text}")]);
        }
        AdminReply::Done
    }

    /// Gives every player of `account` on this sim the staff holds `holds`.
    pub(super) fn set_holds(&mut self, account: Uuid, holds: StaffHolds) -> AdminReply {
        let mut found = false;
        let mut players = self.world.query::<&mut Player>();
        for mut player in players.iter_mut(&mut self.world) {
            if player.account == account {
                player.holds = holds;
                found = true;
            }
        }
        if found {
            AdminReply::Done
        } else {
            AdminReply::NotMine
        }
    }

    /// Takes `coins` (hundredths) and `items` (item id, count) from the player of `character`,
    /// all or nothing: coins by the rule of [`Player::change_coins`], items from the bag
    /// ([`super::gear::Gear::take`]).
    pub(super) fn take_goods(
        &mut self,
        character: Uuid,
        coins: u64,
        items: &[(String, u32)],
    ) -> AdminReply {
        let Some(entity) = self.player_of_character(character) else {
            return AdminReply::NotMine;
        };
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return AdminReply::NotMine;
        };
        if !items.is_empty() {
            let Some(gear) = player.gear.as_ref() else {
                return AdminReply::Failed {
                    reason: NO_BAG.to_owned(),
                };
            };
            if let Some((item, quantity)) = items
                .iter()
                .find(|(item, quantity)| gear.bag_count(item) < *quantity)
            {
                return AdminReply::Failed {
                    reason: format!(
                        "the bag holds {} of {item}, fewer than {quantity}",
                        gear.bag_count(item)
                    ),
                };
            }
        }
        let held = player.coins;
        let change = i64::try_from(coins).map_or(i64::MIN, |coins| -coins);
        if player.change_coins(change, CoinReason::StaffTake).is_none() {
            return AdminReply::Failed {
                reason: format!("the player holds {held} coin hundredths, fewer than {coins}"),
            };
        }
        if let Some(gear) = player.gear.as_mut() {
            for (item, quantity) in items {
                gear.take(item, *quantity, ItemReason::Staff);
            }
        }
        AdminReply::Done
    }

    /// Whether the chat line of the player `sender` on `connection` goes to nobody: its account
    /// is muted at the last tick's time and it is no game master. The player then gets a system
    /// line that says how long the mute runs.
    pub(super) fn muted_chat(
        &mut self,
        sender: Entity,
        connection: &nw_bus::ConnectionRef,
    ) -> bool {
        let now_unix_ms = self.unix_ms();
        let Some(until) = self
            .world
            .get::<Player>(sender)
            .filter(|player| !player.game_master)
            .and_then(|player| player.holds.muted_until(now_unix_ms))
        else {
            return false;
        };
        let minutes_left = (until - now_unix_ms).div_ceil(MS_PER_MINUTE);
        self.answer_gm_chat(connection, vec![muted_line(minutes_left)]);
        true
    }

    /// Moves each jailed player of the open world that is farther than [`JAIL_RADIUS_M`] from
    /// the jail point back to it, at `now_ms` and the last tick's time. A sim of another level
    /// has no jail: its jailed players go to the jail when they come back to the open world.
    pub(super) fn hold_jailed(&mut self, now_ms: u64) {
        if self.settings.level.folder != OPEN_WORLD_LEVEL.folder {
            return;
        }
        let now_unix_ms = self.unix_ms();
        let mut players = self.world.query::<(Entity, &Player, &Body)>();
        let away: Vec<Entity> = players
            .iter(&self.world)
            .filter(|(_, player, _)| player.holds.jailed(now_unix_ms))
            .filter(|(_, _, body)| {
                let at = body.motion.position();
                (at.x - JAIL_X_M).hypot(at.y - JAIL_Y_M) > JAIL_RADIUS_M
            })
            .map(|(entity, _, _)| entity)
            .collect();
        let jail = Position {
            x: JAIL_X_M,
            y: JAIL_Y_M,
            z: self.settings.ocean_level_m,
        };
        for entity in away {
            self.place_player(entity, jail, None, Placement::Drop, now_ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use nw_bus::{AdminAction, AdminCommand};

    use super::*;
    use crate::world::gm_chat::tests::answers;
    use crate::world::tests::{NOW, SERVER_TIME, admit_at, connection, world_with_spawns};

    const PLAYER: u64 = 42;
    const OTHER: u64 = 43;
    /// A hold end long after every test time.
    const FOREVER_MS: u64 = u64::MAX;
    /// Coins of the test player, hundredths.
    const COINS: u64 = 5_000;

    fn admitted(numbers: &[u64]) -> (SimWorld, Vec<nw_bus::Admit>) {
        let mut world = world_with_spawns(Vec::new());
        let admits: Vec<nw_bus::Admit> = numbers
            .iter()
            .map(|number| admit_at(*number, 0.0, true))
            .collect();
        for admit in &admits {
            world.admit(admit, NOW, SERVER_TIME).expect("admit");
        }
        world.take_messages();
        (world, admits)
    }

    fn command(action: AdminAction) -> AdminCommand {
        AdminCommand {
            request: Uuid::from_u128(1),
            actor: None,
            action,
        }
    }

    fn position(world: &mut SimWorld, number: u64) -> Position {
        let entity = world.player_by_number(number).expect("player");
        world
            .world
            .get::<Body>(entity)
            .expect("body")
            .motion
            .position()
    }

    fn player(world: &mut SimWorld, number: u64) -> &Player {
        let entity = world.player_by_number(number).expect("player");
        world.world.get::<Player>(entity).expect("player")
    }

    #[test]
    fn a_warning_reaches_only_the_player_of_its_character() {
        let (mut world, admits) = admitted(&[PLAYER, OTHER]);
        let warn = command(AdminAction::WarnCharacter {
            character: admits[0].character,
            text: "no spam".to_owned(),
        });
        assert_eq!(world.admin(&warn, NOW), AdminReply::Done);
        let lines = answers(&mut world, PLAYER);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].body, format!("{WARNING_PREFIX}no spam"));
        let elsewhere = command(AdminAction::WarnCharacter {
            character: Uuid::from_u128(999),
            text: "no spam".to_owned(),
        });
        assert_eq!(world.admin(&elsewhere, NOW), AdminReply::NotMine);
    }

    #[test]
    fn an_announcement_reaches_every_player() {
        let (mut world, _) = admitted(&[PLAYER, OTHER]);
        let announce = command(AdminAction::Announce {
            text: "The world restarts in 5 minutes.".to_owned(),
        });
        for number in [PLAYER, OTHER] {
            // `answers` takes every queued message, so each player is checked on its own send.
            assert_eq!(world.admin(&announce, NOW), AdminReply::Done);
            let lines = answers(&mut world, number);
            assert_eq!(lines.len(), 1);
            assert_eq!(
                lines[0].body,
                format!("{ANNOUNCEMENT_PREFIX}The world restarts in 5 minutes.")
            );
        }
        let (mut empty, _) = admitted(&[]);
        assert_eq!(empty.admin(&announce, NOW), AdminReply::NotMine);
    }

    #[test]
    fn holds_reach_the_players_of_the_account_and_a_handoff_carries_them() {
        let (mut world, admits) = admitted(&[PLAYER]);
        let holds = StaffHolds {
            chat_muted_until_ms: Some(FOREVER_MS),
            jailed_until_ms: None,
        };
        let set = command(AdminAction::SetHolds {
            account: admits[0].account,
            holds,
        });
        assert_eq!(world.admin(&set, NOW), AdminReply::Done);
        assert_eq!(player(&mut world, PLAYER).holds, holds);
        let entity = world.player_by_number(PLAYER).expect("player");
        let offer = crate::world::handoff_offer(
            world.world.get::<Player>(entity).expect("player"),
            world.world.get::<Body>(entity).expect("body"),
            world
                .world
                .get::<crate::world::attack::Vitals>(entity)
                .expect("vitals"),
            NOW,
            None,
            nw_bus::PlayerQuests::default(),
            false,
        );
        assert_eq!(offer.holds, holds);
        let other = command(AdminAction::SetHolds {
            account: Uuid::from_u128(999),
            holds,
        });
        assert_eq!(world.admin(&other, NOW), AdminReply::NotMine);
    }

    #[test]
    fn a_muted_players_line_goes_to_nobody_and_it_hears_why() {
        let (mut world, _) = admitted(&[PLAYER]);
        let admit = nw_bus::Admit {
            holds: StaffHolds {
                chat_muted_until_ms: Some(FOREVER_MS),
                jailed_until_ms: None,
            },
            ..admit_at(OTHER, 0.0, true)
        };
        world.admit(&admit, NOW, SERVER_TIME).expect("muted player");
        world.take_messages();
        let muted = world.player_by_number(OTHER).expect("player");
        assert!(world.muted_chat(muted, &connection(OTHER)));
        let lines = answers(&mut world, OTHER);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].body.starts_with("Staff muted your chat."));
        let free = world.player_by_number(PLAYER).expect("player");
        assert!(!world.muted_chat(free, &connection(PLAYER)));
    }

    #[test]
    fn a_mute_that_ended_and_a_game_master_are_not_muted() {
        let (mut world, _) = admitted(&[]);
        let ended = nw_bus::Admit {
            holds: StaffHolds {
                chat_muted_until_ms: Some(1),
                jailed_until_ms: None,
            },
            ..admit_at(PLAYER, 0.0, true)
        };
        let game_master = nw_bus::Admit {
            game_master: true,
            holds: StaffHolds {
                chat_muted_until_ms: Some(FOREVER_MS),
                jailed_until_ms: None,
            },
            ..admit_at(OTHER, 0.0, true)
        };
        for admit in [&ended, &game_master] {
            world.admit(admit, NOW, SERVER_TIME).expect("admit");
        }
        for number in [PLAYER, OTHER] {
            let entity = world.player_by_number(number).expect("player");
            assert!(!world.muted_chat(entity, &connection(number)));
        }
    }

    #[test]
    fn a_jailed_player_goes_to_the_jail_and_stays_until_the_jail_ends() {
        let (mut world, admits) = admitted(&[PLAYER]);
        let jail = |until| {
            command(AdminAction::SetHolds {
                account: admits[0].account,
                holds: StaffHolds {
                    chat_muted_until_ms: None,
                    jailed_until_ms: Some(until),
                },
            })
        };
        assert_eq!(world.admin(&jail(FOREVER_MS), NOW), AdminReply::Done);
        world.hold_jailed(NOW);
        let at = position(&mut world, PLAYER);
        assert_eq!((at.x, at.y), (JAIL_X_M, JAIL_Y_M));
        let ended = world.unix_ms();
        assert_eq!(world.admin(&jail(ended), NOW), AdminReply::Done);
        let away = Position {
            x: JAIL_X_M + JAIL_RADIUS_M * 2.0,
            ..at
        };
        let entity = world.player_by_number(PLAYER).expect("player");
        world.place_player(entity, away, None, Placement::Stand, NOW);
        world.hold_jailed(NOW);
        assert_eq!(
            position(&mut world, PLAYER).x,
            away.x,
            "a jail that ended holds no one"
        );
    }

    #[test]
    fn a_take_is_all_or_nothing() {
        let (mut world, admits) = admitted(&[PLAYER]);
        let entity = world.player_by_number(PLAYER).expect("player");
        world.world.get_mut::<Player>(entity).expect("player").coins = COINS;
        let take = |coins| {
            command(AdminAction::TakeGoods {
                character: admits[0].character,
                coins,
                items: Vec::new(),
            })
        };
        assert!(matches!(
            world.admin(&take(COINS + 1), NOW),
            AdminReply::Failed { .. }
        ));
        assert_eq!(player(&mut world, PLAYER).coins, COINS, "nothing taken");
        assert_eq!(world.admin(&take(COINS - 1), NOW), AdminReply::Done);
        assert_eq!(player(&mut world, PLAYER).coins, 1);
        let missing_item = command(AdminAction::TakeGoods {
            character: admits[0].character,
            coins: 1,
            items: vec![("OreT1".to_owned(), 1)],
        });
        assert!(matches!(
            world.admin(&missing_item, NOW),
            AdminReply::Failed { .. }
        ));
        assert_eq!(player(&mut world, PLAYER).coins, 1, "nothing taken");
        let elsewhere = command(AdminAction::TakeGoods {
            character: Uuid::from_u128(999),
            coins: 0,
            items: Vec::new(),
        });
        assert_eq!(world.admin(&elsewhere, NOW), AdminReply::NotMine);
    }
}
