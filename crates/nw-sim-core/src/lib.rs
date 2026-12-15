// SPDX-License-Identifier: AGPL-3.0-or-later
//! World simulation rules of M4 (M4 spec section 7), with no I/O and no clock reads: the caller
//! passes positions and times in. `sim` runs them. The one exception is the way search pool
//! ([`way_search::PathPool`]): it searches on threads of its own and drops asks older than its
//! life by the monotonic clock.

pub mod among;
pub mod brain;
pub mod cage_body;
pub mod cage_runner;
pub mod cage_sources;
pub mod camera_check;
pub mod cells;
pub mod character;
pub mod combat;
pub mod equip_load;
pub mod footing;
pub mod grid;
pub mod interest;
pub mod level_ground;
pub mod movement;
pub mod new_player;
mod round_bottom;
pub mod steering;
#[cfg(any(test, feature = "test-util"))]
pub mod test_support;
pub mod tick;
pub mod tracking;
pub mod traversal;
pub mod walk_map;
pub mod way_search;

pub use among::{AmongCharacters, CharacterBody};
pub use brain::{BrainAction, ChaseBrain, ChaseSettings, Gait, MobState, Seen, walk_within};
pub use camera_check::CameraView;
pub use cells::{
    CellGrid, CellGridError, CellId, CellOwners, MAX_CELLS, assign_columns, checkerboard_owner,
    level_bounds,
};
pub use character::{
    Character, CharacterInput, Intent, JumpScale, MountPace, MountPaces, Posture, Sprint180Root,
    TraversalClip, landing_place,
};
pub use combat::{
    Damage, Dice, Health, Hit, MIN_HIT, MobAttack, PlayerAttack, Threat, armor_rating, armor_share,
    mob_base_hit, mob_hit, mob_max_health, player_hit, player_max_health, weapon_damage_scale,
    weighted,
};
pub use equip_load::{EquipLoad, EquipLoadLimits};
pub use footing::{Footing, WaterDepth};
pub use grid::SpatialGrid;
pub use interest::{Interest, InterestChanges};
pub use level_ground::{LevelGround, player_level_ground};
pub use movement::{
    CapsuleContact, CellBounds, Ground, GroundCheck, Jump, Motion, MotionState, MoveLimits,
    MoveLimitsError, MoveRefusal, NoGround, Position,
};
pub use new_player::{
    StartBeach, TUTORIAL_EXIT, TUTORIAL_EXIT_RADIUS_M, TUTORIAL_FOLDER, TUTORIAL_START,
    TUTORIAL_START_FLOOR, at_tutorial_exit,
};
pub use steering::{Mover, Steering, turn_toward, yaw_gap, yaw_toward};
pub use tick::{DueTicks, TICKS_PER_SECOND, TickClock};
pub use tracking::{TrackInput, Tracked, TrackedBody};
