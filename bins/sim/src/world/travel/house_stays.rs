// SPDX-License-Identifier: AGPL-3.0-or-later
//! The house a player is in: a ProjectNP rule, not retail's.
//!
//! - A house is entered from its plot's housing menu (the enter screen's 544), its door's
//!   Enter ([`super::kind::HOUSING_QUICK_ENTER`]) or by a fast travel home, and only a house of
//!   the player's own: another player's house is refused.
//! - The player comes in at the plot's `In - EnterTransform` ([`nw_world::travel_slices`]) and is
//!   alone there: no other player or mob is in its bundles and no other player sees it
//!   (`housed` of the world's bundle step).
//! - It stays in: a walk out through the door or a fall through the floor puts it back at the
//!   enter place. Only the house's exit (2149, from the door or the housing HUD's Leave key,
//!   whatever plot it names) takes it out, to the plot's
//!   `Out - ExitTransform`. A move far away by other means (a fast travel, a respawn, a game
//!   master) ends the stay.
//! - A save while it is in keeps the exit place: the next login is outside the house.
//! - A player not in a house of its own who walks within a house's walls (the plot's `Prism`
//!   polygon prism) from the open world goes out to that house's exit place: the client lets it
//!   through the open door.

use bevy_ecs::entity::Entity;
use nw_messages::RAW_ID_LEN;
use nw_sim_core::Position;
use nw_world::travel_slices::PlotPoint;

use super::super::{Body, Placement, Player, SimWorld, Vitals};
use super::{fast_travel_failed, housing, id_of_raw, position_of};

/// How long after a placement in the house its client's moves may still come from before it
/// (our choice: a loading screen and the moves under way, live round trips are below 1 s).
const SETTLE_MS: u64 = 3_000;
/// Beyond this distance from the enter place (horizontal) a player went elsewhere by other
/// means: its stay ends (our choice: the largest house is about 20 m across).
const AWAY_M: f32 = 40.0;
/// This far below the enter place a player fell through the floor (our choice: two storeys).
const FALL_M: f32 = 6.0;
/// The share of the way from the enter place to the exit place past which a player is out of
/// the door (pak values: the door is 0.65 to 0.8 of the way, between the inner and outer
/// interacts).
const DOOR_SHARE: f32 = 0.9;
/// How far to either side of the door's line a player past the door counts as out of it: the
/// porch (our choice: wider than any door, narrower than a house).
const PORCH_M: f32 = 6.0;
/// The enter and exit places closer than this name no door direction (a plot without them,
/// both at the house's origin).
const MIN_DOOR_M: f32 = 0.5;
/// How far below a house's walls' floor a player still counts as within them (our choice: a
/// player stands a little below a floor the client lifts it onto).
const WALLS_SLACK_M: f32 = 0.5;

/// Where a player in its house came in and goes out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in super::super) struct Stay {
    /// Where it came in, and the facing there.
    enter: Position,
    enter_yaw: Option<f32>,
    /// Where it goes out, and the facing there.
    exit: Position,
    exit_yaw: Option<f32>,
    /// The last placement at the enter place (sim ms).
    since_ms: u64,
}

/// Where a player in a house is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Whereabouts {
    /// In the house.
    Inside,
    /// Out of its door or under its floor.
    Out,
    /// Far away.
    Away,
}

impl Stay {
    /// The exit place.
    pub(in super::super) const fn exit(&self) -> Position {
        self.exit
    }

    /// Where a player at `at` is.
    fn whereabouts(&self, at: Position) -> Whereabouts {
        let (dx, dy) = (at.x - self.enter.x, at.y - self.enter.y);
        if dx.hypot(dy) > AWAY_M {
            return Whereabouts::Away;
        }
        if at.z < self.enter.z - FALL_M {
            return Whereabouts::Out;
        }
        let (ox, oy) = (self.exit.x - self.enter.x, self.exit.y - self.enter.y);
        let door = ox.hypot(oy);
        if door < MIN_DOOR_M {
            return Whereabouts::Inside;
        }
        let (nx, ny) = (ox / door, oy / door);
        let along = dx * nx + dy * ny;
        let across = (dy * nx - dx * ny).abs();
        if along > door * DOOR_SHARE && across <= PORCH_M {
            Whereabouts::Out
        } else {
            Whereabouts::Inside
        }
    }
}

/// The position and facing of a plot place, else the house's own position.
fn place_of(point: Option<PlotPoint>, home: Position) -> (Position, Option<f32>) {
    point.map_or((home, None), |point| {
        let [x, y, z] = point.position;
        (Position { x, y, z }, Some(point.yaw_rad))
    })
}

impl SimWorld {
    /// The stay of the player of `entity` in its house on plot `plot`, from `now_ms`; `None`
    /// when it owns no house there.
    fn stay_in(&self, entity: Entity, plot: [u8; RAW_ID_LEN], now_ms: u64) -> Option<Stay> {
        let player = self.world.get::<Player>(entity)?;
        let home = position_of(player.travel.home(&plot)?.position);
        let level = self
            .content
            .travel
            .plot(id_of_raw(&plot), [home.x, home.y, home.z]);
        let (enter, enter_yaw) = place_of(level.and_then(|level| level.enter), home);
        let (exit, exit_yaw) = place_of(level.and_then(|level| level.exit), home);
        Some(Stay {
            enter,
            enter_yaw,
            exit,
            exit_yaw,
            since_ms: now_ms,
        })
    }

    /// The player of `entity` comes into its house on plot `plot` at `now_ms`: where it stands
    /// and faces there; `None` (nothing changes) when it owns no house there. The caller moves
    /// it.
    pub(super) fn settle_in_house(
        &mut self,
        entity: Entity,
        plot: [u8; RAW_ID_LEN],
        now_ms: u64,
    ) -> Option<(Position, Option<f32>)> {
        let stay = self.stay_in(entity, plot, now_ms)?;
        let mut player = self.world.get_mut::<Player>(entity)?;
        player.travel.plot = Some(plot);
        player.travel.inside = Some(plot);
        player.travel.stay = Some(stay);
        player.travel.due.housing = true;
        tracing::info!(
            player = player.number,
            x = stay.enter.x,
            y = stay.enter.y,
            z = stay.enter.z,
            "came into its house"
        );
        Some((stay.enter, stay.enter_yaw))
    }

    /// Player `number` (`entity`) asks from the housing menu to enter the house of house data
    /// facet `facet` (544): it goes in when the house is its own; another's is refused.
    pub(super) fn enter_house(&mut self, entity: Entity, number: u64, facet: u64, now_ms: u64) {
        let plot = self.world.get::<Player>(entity).and_then(|player| {
            player
                .travel
                .homes()
                .iter()
                .find(|home| home.record.house_data_facet == facet)
                .map(|home| home.plot)
        });
        if !plot.is_some_and(|plot| self.enter_own_house(entity, number, plot, now_ms)) {
            tracing::info!(
                player = number,
                facet,
                "house entry refused: not its own house"
            );
            self.send_travel(entity, &[housing(number, fast_travel_failed)]);
        }
    }

    /// Player `number` (`entity`) goes into its house on plot `plot` (from the housing menu or
    /// the plot door's quick enter): whether it went in; `false` (nothing changes) when the
    /// house is not its own.
    pub(super) fn enter_own_house(
        &mut self,
        entity: Entity,
        number: u64,
        plot: [u8; RAW_ID_LEN],
        now_ms: u64,
    ) -> bool {
        let Some(facet) = self
            .world
            .get::<Player>(entity)
            .and_then(|player| player.travel.home(&plot))
            .map(|home| home.record.house_data_facet)
        else {
            return false;
        };
        let Some((to, facing)) = self.settle_in_house(entity, plot, now_ms) else {
            return false;
        };
        self.note_house_visit(entity, facet);
        self.send_plot_transition(entity, number);
        self.mount_teleported(entity, now_ms);
        self.place_player(entity, to, facing, Placement::Stand, now_ms);
        true
    }

    /// Player `number` (`entity`) leaves the house it is in (2149) for the house's exit place.
    pub(super) fn leave_house(&mut self, entity: Entity, number: u64, now_ms: u64) {
        let stay = self.end_stay(entity);
        self.send_plot_transition(entity, number);
        if let Some(stay) = stay {
            tracing::info!(player = number, "left its house");
            self.place_player(entity, stay.exit, stay.exit_yaw, Placement::Drop, now_ms);
        }
    }

    /// The stay of the player of `entity` ends: its client gets the housing state without the
    /// house. Gives the stay it had.
    pub(super) fn end_stay(&mut self, entity: Entity) -> Option<Stay> {
        let mut player = self.world.get_mut::<Player>(entity)?;
        player.travel.inside = None;
        player.travel.due.housing = true;
        player.travel.stay.take()
    }

    /// A player who is not in a house of its own but within a house's walls (walked in through
    /// the open-world door) goes out to that house's exit place at `now_ms`.
    fn keep_out_of_houses(&mut self, now_ms: u64) {
        let rules = &self.content.travel;
        let mut out = Vec::new();
        let mut query = self.world.query::<(Entity, &Player, &Body, &Vitals)>();
        for (entity, player, body, vitals) in query.iter(&self.world) {
            if player.travel.stay.is_some() || vitals.health.is_dead() {
                continue;
            }
            let at = body.motion.position();
            let Some(plot) = rules.walled_plot([at.x, at.y, at.z], WALLS_SLACK_M) else {
                continue;
            };
            let Some(exit) = plot.exit else {
                continue;
            };
            out.push((entity, player.number, plot.id, exit));
        }
        for (entity, number, plot, exit) in out {
            tracing::info!(
                player = number,
                plot,
                "walked into a house from the open world: put out"
            );
            let [x, y, z] = exit.position;
            let to = Position { x, y, z };
            let facing = Some(exit.yaw_rad);
            self.place_player(entity, to, facing, Placement::Drop, now_ms);
        }
    }

    /// The players in their houses at `now_ms`: one out of the door or under the floor goes
    /// back to the enter place; one far away ended its stay by other means.
    pub(super) fn tick_house_stays(&mut self, now_ms: u64) {
        let mut back = Vec::new();
        let mut query = self.world.query::<(Entity, &mut Player, &Body, &Vitals)>();
        for (entity, mut player, body, vitals) in query.iter_mut(&mut self.world) {
            let Some(stay) = player.travel.stay else {
                continue;
            };
            if vitals.health.is_dead() || now_ms < stay.since_ms.saturating_add(SETTLE_MS) {
                continue;
            }
            match stay.whereabouts(body.motion.position()) {
                Whereabouts::Inside => {}
                Whereabouts::Out => back.push((entity, player.number, stay)),
                Whereabouts::Away => {
                    tracing::info!(player = player.number, "house stay ended by a move away");
                    player.travel.inside = None;
                    player.travel.stay = None;
                    player.travel.due.housing = true;
                }
            }
        }
        self.keep_out_of_houses(now_ms);
        for (entity, number, stay) in back {
            tracing::info!(player = number, "out of its house: put back in");
            self.place_player(entity, stay.enter, stay.enter_yaw, Placement::Stand, now_ms);
            if let Some(mut player) = self.world.get_mut::<Player>(entity)
                && let Some(stay) = player.travel.stay.as_mut()
            {
                stay.since_ms = now_ms;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The windsward tier 1 plot's places, from a house at the origin (pak values).
    fn stay() -> Stay {
        Stay {
            enter: Position {
                x: -6.79,
                y: 0.66,
                z: 1.18,
            },
            enter_yaw: None,
            exit: Position {
                x: -9.37,
                y: 0.64,
                z: 0.10,
            },
            exit_yaw: None,
            since_ms: 0,
        }
    }

    fn at(x: f32, y: f32, z: f32) -> Position {
        Position { x, y, z }
    }

    #[test]
    fn a_player_past_the_door_or_under_the_floor_is_out_and_far_away_is_away() {
        let stay = stay();
        // The house's middle and its far wall.
        assert_eq!(stay.whereabouts(at(0.0, 0.0, 1.2)), Whereabouts::Inside);
        assert_eq!(stay.whereabouts(at(8.0, 5.0, 4.0)), Whereabouts::Inside);
        // The inner interact, before the door.
        assert_eq!(stay.whereabouts(at(-7.58, 0.64, 1.18)), Whereabouts::Inside);
        // On the porch and beside it.
        assert_eq!(stay.whereabouts(at(-9.5, 0.6, 0.1)), Whereabouts::Out);
        assert_eq!(stay.whereabouts(at(-10.0, 4.0, 0.1)), Whereabouts::Out);
        // Under the floor.
        assert_eq!(stay.whereabouts(at(0.0, 0.0, -6.0)), Whereabouts::Out);
        // Far away: a fast travel or a respawn.
        assert_eq!(stay.whereabouts(at(100.0, 0.0, 1.2)), Whereabouts::Away);
        // Without a door direction only a fall counts.
        let doorless = Stay {
            exit: stay.enter,
            ..stay
        };
        assert_eq!(
            doorless.whereabouts(at(-12.0, 0.6, 1.0)),
            Whereabouts::Inside
        );
    }
}
