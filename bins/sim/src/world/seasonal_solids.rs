// SPDX-License-Identifier: AGPL-3.0-or-later
//! The open world's seasonal solids follow their event's schedule: while `EventWinter` is open
//! the Winter Convergence decorations and villages are solid and the props the winter pak takes
//! out of the towns are not; while it is closed it is the other way round
//! ([`nw_world::seasonal_solids`], content-tool `seasonal-solids`).
//!
//! Before this switch the level collision was made with the winter pak, so the holiday solids
//! stood all year, and a player without the pak walked into walls that were not there.
//!
//! **Our choice**: the solids follow the schedule as this sim sees it ([`SimWorld::schedule_open`],
//! a game master's `!schedule` opening included), checked with the world events. They change in
//! the players' index of the level collision, which the mobs share while the level has no
//! mob-only or player-only bodies (`run`): a level with such bodies keeps its mobs' solids as
//! the file has them.

use std::collections::HashMap;

use super::SimWorld;

/// Which side of each seasonal event's solids stands on this sim.
#[derive(Debug, Default)]
pub(super) struct SeasonalSolidsShown {
    /// Whether the open side of each event's solids stands, by lower case schedule id.
    open: HashMap<String, bool>,
}

impl SimWorld {
    /// Turns each seasonal event's solids on or off when its schedule opened or closed since the
    /// last call (module doc).
    pub(super) fn tick_seasonal_solids(&mut self) {
        let Some(level) = self.content.level_solids.0.clone() else {
            return;
        };
        let content = std::sync::Arc::clone(&self.content);
        let unix_ms = self.unix_now_ms();
        for event in &content.seasonal_solids.events {
            let open = self.schedule_open(&event.schedule, unix_ms);
            let key = event.schedule.to_lowercase();
            if self.seasonal_solids.open.get(&key) == Some(&open) {
                continue;
            }
            let set = |bodies: &[u32], off: bool| {
                bodies
                    .iter()
                    .filter_map(|body| level.index_of_source(*body))
                    .inspect(|index| level.set_off(*index, off))
                    .count()
            };
            let off = set(event.off_while(open), true);
            let on = set(event.off_while(!open), false);
            tracing::info!(
                schedule = %event.schedule,
                open,
                bodies_on = on,
                bodies_off = off,
                "seasonal solids"
            );
            self.seasonal_solids.open.insert(key, open);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use nw_world::collision::{Body, Geometry, IDENTITY_AFFINE, LevelCollision};
    use nw_world::collision_index::CollisionIndex;
    use nw_world::seasonal_solids::{SeasonalBodies, SeasonalSolids};

    use crate::player_content::LevelSolids;
    use crate::world::tests::world_with_spawns;

    /// A box at `x`.
    fn body_at(x: f32) -> Body {
        let mut place = IDENTITY_AFFINE;
        place[0][3] = x;
        Body { geometry: 0, place }
    }

    /// Body 1 stands only with the event, body 2 only without it; body 0 always. The schedule
    /// opens by a game master's `!schedule`, then closes again.
    #[test]
    fn the_seasonal_solids_follow_the_schedule() {
        let index = Arc::new(CollisionIndex::new(LevelCollision {
            geometries: vec![Geometry::Box {
                half_extents: [1.0; 3],
            }],
            bodies: vec![body_at(0.0), body_at(10.0), body_at(20.0)],
            ..LevelCollision::default()
        }));
        let mut world = world_with_spawns(Vec::new());
        let mut content = (*world.content).clone();
        content.level_solids = LevelSolids(Some(Arc::clone(&index)));
        content.seasonal_solids = SeasonalSolids {
            level: "test".into(),
            bodies: 3,
            events: vec![SeasonalBodies {
                schedule: "EventWinter".into(),
                open_only: vec![1],
                closed_only: vec![2],
            }],
        };
        world.content = Arc::new(content);
        let standing = |x: f32| index.contains([x, 0.0, 0.0]);
        world.tick_seasonal_solids();
        assert!(standing(0.0));
        assert!(!standing(10.0), "closed: the event's own solids are off");
        assert!(standing(20.0));
        let now = world.unix_now_ms();
        world.open_schedule("EventWinter", 1, now);
        world.tick_seasonal_solids();
        assert!(standing(0.0));
        assert!(standing(10.0));
        assert!(!standing(20.0), "open: the event takes the props away");
        world.open_schedule("EventWinter", 0, now);
        world.tick_seasonal_solids();
        assert!(!standing(10.0));
        assert!(standing(20.0));
    }
}
