// SPDX-License-Identifier: AGPL-3.0-or-later
//! The obstacles a player's body may climb ahead of it: the character controller's traversal
//! detection (step-up, vault, mantle) and the `IfTraversal` test of the player action lists
//! that reads it. One home for the sim's runner, its body and the replay tool.
//!
//! The detection limits are the client's `slices/player.dynamicslice` `m_traversalRaycastParams`
//! (Observed). The client casts spheres from the body; the server stands in for the casts with
//! the floors and walls of its [`Ground`] (Inferred): a face is a wall at half the obstacle's
//! rise, a top is the floor there. Client: `FUN_1441601e0` detects the step-up, `FUN_144160ad0`
//! the vault; `FUN_142c55630` reads the test's attributes and `FUN_142c53d10` gives their
//! defaults; the test's own evaluation function is Unknown.

use crate::character::{PLAYER_RADIUS_M, WALL_HEIGHT_M};
use crate::movement::{Ground, Position};
use nw_formats::mannequin::EngineTest;
use nw_formats::mannequin_motion::Traversal;
use nw_world::collision_index::FLOOR_SEARCH_ABOVE_M;

/// The test name.
pub(crate) const TRAVERSAL_TEST: &str = "IfTraversal";
const TRAVERSAL_TYPE_ATTRIBUTE: &str = "TraversalType";
const CHECK_RANGE_ATTRIBUTE: &str = "CheckRange";
const MAX_XY_RANGE_ATTRIBUTE: &str = "MaxXYRange";
const CHECK_HEIGHT_ATTRIBUTE: &str = "CheckHeight";
const MIN_HEIGHT_ATTRIBUTE: &str = "MinHeight";
const MAX_HEIGHT_ATTRIBUTE: &str = "MaxHeight";
const CHECK_LENGTH_ATTRIBUTE: &str = "CheckLength";
const MIN_LENGTH_ATTRIBUTE: &str = "MinLength";
const MAX_LENGTH_ATTRIBUTE: &str = "MaxLength";
const TRUE_TEXT: &str = "true";
const FALSE_TEXT: &str = "false";

/// The test's defaults (Observed: `FUN_142c53d10` builds the condition from the .rdata block at
/// `0x14812d940`, 0.75, 0.25, 1.5, 0.75, then 1.5 and the flag bytes `00 01 01 03`: no length
/// check, a height check, a range check, the type `invalid`).
const DEFAULT_MAX_XY_RANGE_M: f32 = 0.75;
/// See [`DEFAULT_MAX_XY_RANGE_M`].
const DEFAULT_MIN_HEIGHT_M: f32 = 0.25;
/// See [`DEFAULT_MAX_XY_RANGE_M`].
const DEFAULT_MAX_HEIGHT_M: f32 = 1.5;
/// See [`DEFAULT_MAX_XY_RANGE_M`].
const DEFAULT_MIN_LENGTH_M: f32 = 0.75;
/// See [`DEFAULT_MAX_XY_RANGE_M`].
const DEFAULT_MAX_LENGTH_M: f32 = 1.5;
/// See [`DEFAULT_MAX_XY_RANGE_M`].
const DEFAULT_CHECK_RANGE: bool = true;
/// See [`DEFAULT_MAX_XY_RANGE_M`].
const DEFAULT_CHECK_HEIGHT: bool = true;
/// See [`DEFAULT_MAX_XY_RANGE_M`].
const DEFAULT_CHECK_LENGTH: bool = false;

/// The radius of the spheres the detection casts, m (`m_sphereRadius` 0.14).
pub(crate) const TRAVERSAL_SPHERE_RADIUS_M: f32 = 0.14;
/// How far over the highest detection height the high cast runs, m (`m_sphereCastBuffer` 0.14).
pub(crate) const TRAVERSAL_SPHERE_BUFFER_M: f32 = 0.14;
/// How far along its way the controller looks for a step-up or a vault, m
/// (`m_stepUpDetectionRange` 0.75, `m_vaultDetectionRange` 0.75; the client casts its sphere
/// that far, `FUN_1441601e0`).
pub(crate) const STEP_UP_DETECTION_RANGE_M: f32 = 0.75;
/// The lowest top a step-up or a vault detects over the feet, m (`m_stepUpMinDetectionHeight`
/// 0.25, `m_vaultMinDetectionHeight` 0.25).
const STEP_UP_MIN_HEIGHT_M: f32 = 0.25;
/// The highest top a step-up or a vault detects over the feet, m ([`WALL_HEIGHT_M`],
/// `m_stepUpMaxDetectionHeight` 1.3, `m_vaultMaxDetectionHeight` 1.3).
const STEP_UP_MAX_HEIGHT_M: f32 = WALL_HEIGHT_M;
/// The height over the feet of the high cast, m: the highest detection height and the buffer.
/// Observed in the client (`FUN_1441601e0`): a solid that the cast meets within the range ends
/// the step-up.
pub(crate) const STEP_UP_HIGH_CAST_M: f32 = WALL_HEIGHT_M + TRAVERSAL_SPHERE_BUFFER_M;
/// The thinnest and thickest obstacle a vault crosses, m (`m_vaultMinDistance` 0.2,
/// `m_vaultMaxDistance` 1.75).
const VAULT_MIN_LENGTH_M: f32 = 0.2;
/// See [`VAULT_MIN_LENGTH_M`].
const VAULT_MAX_LENGTH_M: f32 = 1.75;
/// How far the vault's landing may lie from the feet's height, m
/// (`m_vaultMaxLandingHeightDiff` 0.2). Inferred: the landing is the floor a capsule radius past
/// the obstacle's far side, measured against the feet before the vault.
const VAULT_MAX_LANDING_DIFF_M: f32 = 0.2;
/// How far along its way the controller looks for a mantle, m (`m_mantleDetectionRange` 1.0).
const MANTLE_DETECTION_RANGE_M: f32 = 1.0;
/// The radius of the mantle's ledge cast, m (`m_mantleLedgeCastRadius` 0.5).
const MANTLE_LEDGE_CAST_RADIUS_M: f32 = 0.5;
/// The lowest and highest top a mantle detects over the feet, m (`m_mantlingMinDetectionHeight`
/// 1.2, `m_mantlingMaxDetectionHeight` 3.0).
const MANTLE_MIN_HEIGHT_M: f32 = 1.2;
/// See [`MANTLE_MIN_HEIGHT_M`].
const MANTLE_MAX_HEIGHT_M: f32 = 3.0;
/// How far past the step's edge the middle of the standing space lies, m
/// (`m_platformCenterDistance` 0.25; client `FUN_144168a60`).
const PLATFORM_CENTER_M: f32 = 0.25;
/// How far from the middle the standing space's samples lie, m (`m_platformSphereRadius` 0.3).
const PLATFORM_RADIUS_M: f32 = 0.3;
/// How far the floor at a sample may lie from the step's top, m (`m_platformHeightThreshold`
/// 0.35).
pub(crate) const PLATFORM_HEIGHT_M: f32 = 0.35;
/// How high over the step's top the standing space's casts start down, m: twice the buffer and
/// the samples' radius (client `FUN_144168a60`).
const PLATFORM_CAST_ABOVE_M: f32 = 2.0 * (TRAVERSAL_SPHERE_BUFFER_M + PLATFORM_RADIUS_M);
/// The standing space's samples: shares of [`PLATFORM_RADIUS_M`] along the body's way and to its
/// side from the middle (client `FUN_144168a60`: the middle, a whole and a half radius ahead, a
/// radius to each side and the two forward diagonals; its constants 0.5 at `0x147efb368` and
/// ±0.7071068 at `0x1483164d0` and `0x148316500`).
const PLATFORM_SAMPLES: [[f32; 2]; 7] = [
    [0.0, 0.0],
    [1.0, 0.0],
    [0.0, 1.0],
    [0.0, -1.0],
    [0.5, 0.0],
    [
        std::f32::consts::FRAC_1_SQRT_2,
        std::f32::consts::FRAC_1_SQRT_2,
    ],
    [
        std::f32::consts::FRAC_1_SQRT_2,
        -std::f32::consts::FRAC_1_SQRT_2,
    ],
];
/// The height over its feet of the middle of a standing body, m (half the player capsule's
/// 1.8 m).
pub(crate) const BODY_MIDDLE_M: f32 = 0.9;
/// The spacing of the samples along the way that look for a face and for the far side of a
/// top, m. Inferred: an own choice, finer than the sphere's radius.
const PROBE_STEP_M: f32 = 0.05;
/// How often the way to a face or a far side is halved to find it ([`edge_between`]).
/// Inferred: an own choice; 4 halvings leave a sixteenth of [`PROBE_STEP_M`].
const EDGE_HALVINGS: u8 = 4;

/// An obstacle the body may climb.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Ledge {
    /// How far the obstacle's face lies from the middle of the body along its way, m.
    pub face_m: f32,
    /// How high its top stands over the feet, m.
    pub rise_m: f32,
    /// How far its top runs along the way before it drops (a vault's obstacle), m; `None` for a
    /// step-up's or a mantle's.
    pub length_m: Option<f32>,
}

impl Ledge {
    /// How far the detection's sphere travels to the face, m: the test's `MaxXYRange` reads it.
    /// Inferred: the sphere starts at the middle of the body and stops a radius short of the face.
    #[must_use]
    pub fn reach_m(self) -> f32 {
        (self.face_m - TRAVERSAL_SPHERE_RADIUS_M).max(0.0)
    }
}

/// The obstacles of each traversal type ahead of a body ([`TraversalFacts::ahead`]).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TraversalFacts {
    /// The step-up's obstacle.
    pub step_up: Option<Ledge>,
    /// The vault's obstacle.
    pub vault: Option<Ledge>,
    /// The mantle's obstacle.
    pub mantle: Option<Ledge>,
}

impl TraversalFacts {
    /// The obstacles of `ground` ahead of a body whose feet stand at `feet` and whose way is
    /// `way` (a unit vector in the ground plane; a zero way finds none). The face is the first
    /// place along the way, within the mantle's range, where the floor stands at least the
    /// step-up's lowest height over the feet and a wall stands at half that rise. Its rise is
    /// then measured against each type's own limits (Observed params, Inferred tests):
    /// - a step-up: [`STEP_UP_MIN_HEIGHT_M`] to [`STEP_UP_MAX_HEIGHT_M`] within
    ///   [`STEP_UP_DETECTION_RANGE_M`], the high cast free, the top holds the body;
    /// - a vault: the same heights and range, the high cast free, a top [`VAULT_MIN_LENGTH_M`] to
    ///   [`VAULT_MAX_LENGTH_M`] long, and a landing past it within [`VAULT_MAX_LANDING_DIFF_M`]
    ///   of the feet's height;
    /// - a mantle: the top its cast down finds [`MANTLE_DETECTION_RANGE_M`] ahead
    ///   ([`mantle_top`]), its edge at that top ([`mantle_edge`]), and that top holds a body
    ///   that moves into the face from that edge
    ///   (`m_checkMantleStandingSpace`; Observed: `FUN_14415f540` gives the standing space
    ///   `FUN_144168a60` the face's normal, negated, as its way, and the top's height), and a
    ///   body there stands in no solid ([`top_is_open`]).
    #[must_use]
    pub fn ahead(ground: &(impl Ground + ?Sized), feet: Position, way: [f32; 2]) -> Self {
        let Some((edge, rise_m, into_face)) = face_ahead(ground, feet, way) else {
            return Self::default();
        };
        let face_m = (edge.x - feet.x).hypot(edge.y - feet.y);
        let ledge = Ledge {
            face_m,
            rise_m,
            length_m: None,
        };
        let top_m = feet.z + rise_m;
        let within = |range_m: f32| ledge.reach_m() <= range_m;
        let low = (STEP_UP_MIN_HEIGHT_M..=STEP_UP_MAX_HEIGHT_M).contains(&rise_m)
            && within(STEP_UP_DETECTION_RANGE_M)
            && high_cast_free(ground, feet, way);
        let step_up = (low && top_holds_body(ground, edge, way, top_m)).then_some(ledge);
        let vault = low
            .then(|| vault_length(ground, feet, edge, way, top_m))
            .flatten()
            .map(|length_m| Ledge {
                length_m: Some(length_m),
                ..ledge
            });
        let mantle = mantle_top(ground, feet, way).and_then(|top_m| {
            let edge = mantle_edge(ground, feet, way, top_m)?;
            (top_holds_body(ground, edge, into_face, top_m)
                && top_is_open(ground, edge, into_face, top_m))
            .then(|| Ledge {
                face_m: (edge.x - feet.x).hypot(edge.y - feet.y),
                rise_m: top_m - feet.z,
                length_m: None,
            })
        });
        Self {
            step_up,
            vault,
            mantle,
        }
    }

    /// The obstacle of the type `traversal`.
    #[must_use]
    pub const fn of(self, traversal: Traversal) -> Option<Ledge> {
        match traversal {
            Traversal::StepUp => self.step_up,
            Traversal::Vault => self.vault,
            Traversal::Mantle => self.mantle,
            Traversal::Invalid => None,
        }
    }

    /// Its answer to `IfTraversal` `test`: an obstacle of the test's `TraversalType` within its
    /// `MaxXYRange` (with `CheckRange`), its rise within `MinHeight` to `MaxHeight` (with
    /// `CheckHeight`) and its length within `MinLength` to `MaxLength` (with `CheckLength`; an
    /// obstacle with no length fails it). A missing attribute takes the client's default.
    pub(crate) fn holds(self, test: &EngineTest) -> bool {
        let traversal = test
            .attribute(TRAVERSAL_TYPE_ATTRIBUTE)
            .and_then(Traversal::of)
            .unwrap_or_default();
        let Some(ledge) = self.of(traversal) else {
            return false;
        };
        let flag = |name: &str, default: bool| match test.attribute(name) {
            Some(value) if value.eq_ignore_ascii_case(TRUE_TEXT) => true,
            Some(value) if value.eq_ignore_ascii_case(FALSE_TEXT) => false,
            _ => default,
        };
        let number = |name: &str, default: f32| {
            test.attribute(name)
                .and_then(|value| value.trim().parse::<f32>().ok())
                .unwrap_or(default)
        };
        let in_range = !flag(CHECK_RANGE_ATTRIBUTE, DEFAULT_CHECK_RANGE)
            || ledge.reach_m() <= number(MAX_XY_RANGE_ATTRIBUTE, DEFAULT_MAX_XY_RANGE_M);
        let in_height = !flag(CHECK_HEIGHT_ATTRIBUTE, DEFAULT_CHECK_HEIGHT)
            || (number(MIN_HEIGHT_ATTRIBUTE, DEFAULT_MIN_HEIGHT_M)
                ..=number(MAX_HEIGHT_ATTRIBUTE, DEFAULT_MAX_HEIGHT_M))
                .contains(&ledge.rise_m);
        let in_length = !flag(CHECK_LENGTH_ATTRIBUTE, DEFAULT_CHECK_LENGTH)
            || ledge.length_m.is_some_and(|length_m| {
                (number(MIN_LENGTH_ATTRIBUTE, DEFAULT_MIN_LENGTH_M)
                    ..=number(MAX_LENGTH_ATTRIBUTE, DEFAULT_MAX_LENGTH_M))
                    .contains(&length_m)
            });
        in_range && in_height && in_length
    }
}

/// The point `distance_m` along `way` from `from`, at `from`'s height.
fn along(from: Position, way: [f32; 2], distance_m: f32) -> Position {
    Position {
        x: from.x + way[0] * distance_m,
        y: from.y + way[1] * distance_m,
        z: from.z,
    }
}

/// The first place on the way from `from` to `to` (in the ground plane, at `from`'s height)
/// where `holds` does, found by halving the way [`EDGE_HALVINGS`] times; `to` when `holds` holds
/// at none of the halves before it.
pub(crate) fn edge_between(
    from: Position,
    to: Position,
    holds: impl Fn(&Position) -> bool,
) -> Position {
    let at = |share: f32| Position {
        x: from.x + (to.x - from.x) * share,
        y: from.y + (to.y - from.y) * share,
        z: from.z,
    };
    let (mut below, mut above) = (0.0, 1.0);
    for _ in 0..EDGE_HALVINGS {
        let middle = f32::midpoint(below, above);
        if holds(&at(middle)) {
            above = middle;
        } else {
            below = middle;
        }
    }
    at(above)
}

/// The face of the first obstacle along `way` from `feet` within the mantle's detection range
/// and the sphere's radius: its edge (at the feet's height), its top's rise over the feet and
/// the way into it (its normal in the ground plane, negated).
fn face_ahead(
    ground: &(impl Ground + ?Sized),
    feet: Position,
    way: [f32; 2],
) -> Option<(Position, f32, [f32; 2])> {
    if way == [0.0, 0.0] {
        return None;
    }
    let search_feet_m = feet.z + MANTLE_MAX_HEIGHT_M - FLOOR_SEARCH_ABOVE_M;
    let rise_at = |at: &Position| {
        ground
            .floor_at(at.x, at.y, search_feet_m)
            .map(|floor| floor - feet.z)
    };
    let rises = |at: &Position| rise_at(at).is_some_and(|rise| rise >= STEP_UP_MIN_HEIGHT_M);
    let reach_m = MANTLE_DETECTION_RANGE_M + TRAVERSAL_SPHERE_RADIUS_M;
    let samples = (reach_m / PROBE_STEP_M).ceil() as u16;
    let mut before = feet;
    for sample in 1..=samples {
        let at = along(feet, way, (f32::from(sample) * PROBE_STEP_M).min(reach_m));
        if let Some(rise_m) = rise_at(&at).filter(|rise| *rise >= STEP_UP_MIN_HEIGHT_M) {
            let face = |position: Position| Position {
                z: feet.z + rise_m / 2.0,
                ..position
            };
            if let Some([normal_x, normal_y]) = ground.wall(face(feet), face(at)) {
                let into_face = [-normal_x, -normal_y];
                return Some((edge_between(before, at, rises), rise_m, into_face));
            }
        }
        before = at;
    }
    None
}

/// The top of a mantle ahead of a body whose feet stand at `feet` and whose way is `way`: the
/// floor a cast down finds [`MANTLE_DETECTION_RANGE_M`] along the way, from
/// [`MANTLE_MAX_HEIGHT_M`] and the sphere's buffer and radius over the feet down to
/// [`MANTLE_MIN_HEIGHT_M`] and the sphere's radius over them. Observed (`FUN_14415f540`, the
/// params `m_mantleDetectionRange` +0x40, `m_mantlingMinDetectionHeight` +0x44,
/// `m_mantlingMaxDetectionHeight` +0x48): the client's cast runs from 3.28 m down to 1.34 m over
/// the feet at the full range, and the ledge and its standing space take that hit's height.
/// Live 2026-12-09 (record 5419): a ledge top that slopes up from 124.21 m at its edge to
/// 124.66 m a metre ahead; measured from the edge, two standing space samples lay 0.43 and
/// 0.48 m over the top and the server found no mantle where the client mantled.
fn mantle_top(ground: &(impl Ground + ?Sized), feet: Position, way: [f32; 2]) -> Option<f32> {
    let at = along(feet, way, MANTLE_DETECTION_RANGE_M);
    let cast_to_m = feet.z + MANTLE_MIN_HEIGHT_M + TRAVERSAL_SPHERE_RADIUS_M;
    mantle_floor(ground, feet, &at)
        .filter(|top_m| (cast_to_m..=mantle_cast_from_m(feet)).contains(top_m))
}

/// The height over which the mantle's casts down start: [`MANTLE_MAX_HEIGHT_M`] and the
/// sphere's buffer and radius over the feet `feet` (`FUN_14415f540`).
fn mantle_cast_from_m(feet: Position) -> f32 {
    feet.z + MANTLE_MAX_HEIGHT_M + TRAVERSAL_SPHERE_BUFFER_M + TRAVERSAL_SPHERE_RADIUS_M
}

/// The floor at `at` that a mantle's cast down from over the feet `feet` finds.
fn mantle_floor(ground: &(impl Ground + ?Sized), feet: Position, at: &Position) -> Option<f32> {
    ground.floor_at(at.x, at.y, mantle_cast_from_m(feet) - FLOOR_SEARCH_ABOVE_M)
}

/// The edge of a mantle's top at `top_m` ahead of the feet `feet` along `way`: the first place
/// where the floor stands within [`MANTLE_LEDGE_CAST_RADIUS_M`] of the top (at the feet's
/// height). Observed (`FUN_14415f540`): the client casts its ledge sphere at the top's height
/// from behind the feet towards the top, and its standing space starts from that hit. Inferred:
/// the sphere meets a face where the face stands within its radius of its middle; a straight
/// face gives its own edge, a steep slope a place up the slope. Live 2026-12-09 (record 7756):
/// a box step and a slope from 127.4 to 128.3 m under a 128.3 m top; from the slope's foot the
/// standing space lay 0.9 m under the top, and the server found no mantle where the client
/// mantled.
fn mantle_edge(
    ground: &(impl Ground + ?Sized),
    feet: Position,
    way: [f32; 2],
    top_m: f32,
) -> Option<Position> {
    let reaches = |at: &Position| {
        mantle_floor(ground, feet, at)
            .is_some_and(|floor| floor >= top_m - MANTLE_LEDGE_CAST_RADIUS_M)
    };
    let samples = (MANTLE_DETECTION_RANGE_M / PROBE_STEP_M).ceil() as u16;
    let mut before = feet;
    for sample in 1..=samples {
        let at = along(
            feet,
            way,
            (f32::from(sample) * PROBE_STEP_M).min(MANTLE_DETECTION_RANGE_M),
        );
        if reaches(&at) {
            return Some(edge_between(before, at, reaches));
        }
        before = at;
    }
    None
}

/// Whether the high cast of a body at `feet` along `way` is free: no solid of `ground` on it
/// ([`STEP_UP_HIGH_CAST_M`] over the feet, [`STEP_UP_DETECTION_RANGE_M`] and the sphere's radius
/// along the way).
pub(crate) fn high_cast_free(
    ground: &(impl Ground + ?Sized),
    feet: Position,
    way: [f32; 2],
) -> bool {
    let high = |reach_m: f32| Position {
        z: feet.z + STEP_UP_HIGH_CAST_M,
        ..along(feet, way, reach_m)
    };
    let high_cast_m = STEP_UP_DETECTION_RANGE_M + TRAVERSAL_SPHERE_RADIUS_M;
    ground.first_solid(high(0.0), high(high_cast_m)).is_none()
}

/// Whether the top at `top_m` past the edge `edge` holds a body that moves along `way` (its
/// standing space, `m_stepUpCheckStandingSpace`, `FUN_144168a60`): at each of
/// [`PLATFORM_SAMPLES`] around the middle [`PLATFORM_CENTER_M`] past the edge, the first floor
/// down from [`PLATFORM_CAST_ABOVE_M`] over the top lies within [`PLATFORM_HEIGHT_M`] of the top.
pub(crate) fn top_holds_body(
    ground: &(impl Ground + ?Sized),
    edge: Position,
    way: [f32; 2],
    top_m: f32,
) -> bool {
    let middle = along(edge, way, PLATFORM_CENTER_M);
    let side = [way[1], -way[0]];
    let search_feet_m = top_m + PLATFORM_CAST_ABOVE_M - FLOOR_SEARCH_ABOVE_M;
    PLATFORM_SAMPLES.iter().all(|[along_share, across]| {
        let x = middle.x + (way[0] * along_share + side[0] * across) * PLATFORM_RADIUS_M;
        let y = middle.y + (way[1] * along_share + side[1] * across) * PLATFORM_RADIUS_M;
        ground
            .floor_at(x, y, search_feet_m)
            .is_some_and(|floor| (floor - top_m).abs() <= PLATFORM_HEIGHT_M)
    })
}

/// Whether the middle of a body that stands past the edge `edge` on the top at `top_m` is in no
/// solid. Observed (live 2026-12-19 23:20 UTC, the tier 2 weaving station
/// `craftingstation_t2_weaving_completes.dynamicslice`): one of its blocks ends at 84.39 m and
/// another stands on it to 86.20 m. The mantle's cast down starts at 86.18 m, in the upper
/// block, and finds the lower one's top: ours climbed into the upper block and its sides held
/// the body there for a minute, while the client jumped on and was taken back each time.
/// Unknown: how the client refuses it (its blocks are `Static_NotTraversable`, "Same as static
/// but not traversable", which the level's collision file does not keep).
fn top_is_open(ground: &(impl Ground + ?Sized), edge: Position, way: [f32; 2], top_m: f32) -> bool {
    !ground.inside_solid(Position {
        z: top_m + BODY_MIDDLE_M,
        ..along(edge, way, PLATFORM_CENTER_M)
    })
}

/// The length of the vault's top from the edge `edge` along `way`: the first place within
/// [`VAULT_MAX_LENGTH_M`] where the floor drops more than [`PLATFORM_HEIGHT_M`] below the top at
/// `top_m`, when it is at least [`VAULT_MIN_LENGTH_M`] and the landing a capsule radius past it
/// lies within [`VAULT_MAX_LANDING_DIFF_M`] of the feet at `feet`; `None` otherwise.
fn vault_length(
    ground: &(impl Ground + ?Sized),
    feet: Position,
    edge: Position,
    way: [f32; 2],
    top_m: f32,
) -> Option<f32> {
    let search_feet_m = top_m + PLATFORM_HEIGHT_M - FLOOR_SEARCH_ABOVE_M;
    let floor = |at: &Position| ground.floor_at(at.x, at.y, search_feet_m);
    let drops = |at: &Position| floor(at).is_none_or(|floor| floor < top_m - PLATFORM_HEIGHT_M);
    let samples = (VAULT_MAX_LENGTH_M / PROBE_STEP_M).ceil() as u16;
    let mut before = edge;
    for sample in 1..=samples {
        let at = along(
            edge,
            way,
            (f32::from(sample) * PROBE_STEP_M).min(VAULT_MAX_LENGTH_M),
        );
        if drops(&at) {
            let far = edge_between(before, at, drops);
            let length_m = (far.x - edge.x).hypot(far.y - edge.y);
            let landing = along(far, way, PLAYER_RADIUS_M);
            let lands = floor(&landing)
                .is_some_and(|floor| (floor - feet.z).abs() <= VAULT_MAX_LANDING_DIFF_M);
            return (length_m >= VAULT_MIN_LENGTH_M && lands).then_some(length_m);
        }
        before = at;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::BlockAhead;

    const EAST: [f32; 2] = [1.0, 0.0];

    fn feet_at(x: f32) -> Position {
        Position { x, y: 0.0, z: 0.0 }
    }

    fn test(attributes: &[(&str, &str)]) -> EngineTest {
        EngineTest {
            name: TRAVERSAL_TEST.to_owned(),
            attributes: attributes
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }

    const CLOSE: f32 = 0.05;

    #[test]
    fn a_long_waist_high_top_is_a_step_up_and_no_vault_or_mantle() {
        let ground = BlockAhead {
            height: 1.14,
            length: None,
        };
        let facts = TraversalFacts::ahead(&ground, feet_at(0.5), EAST);
        let step_up = facts.step_up.expect("a step-up");
        assert!((step_up.face_m - 0.5).abs() < CLOSE, "{step_up:?}");
        assert!((step_up.rise_m - 1.14).abs() < CLOSE);
        assert_eq!(facts.vault, None, "no drop past the top");
        assert_eq!(facts.mantle, None, "under the mantle's lowest height");
    }

    #[test]
    fn a_thin_fence_with_a_landing_is_a_vault_with_its_length() {
        let ground = BlockAhead {
            height: 0.9,
            length: Some(0.3),
        };
        let facts = TraversalFacts::ahead(&ground, feet_at(0.5), EAST);
        let vault = facts.vault.expect("a vault");
        let length = vault.length_m.expect("its length");
        assert!((length - 0.3).abs() < CLOSE, "{length}");
        assert_eq!(facts.step_up, None, "the thin top holds no body");
    }

    /// A ledge whose face at [`BlockAhead::FACE_X`] stands `face_m` high and whose top then
    /// rises evenly to `top_m` over `slope_m` east.
    struct SlopedLedge {
        face_m: f32,
        top_m: f32,
        slope_m: f32,
    }

    impl Ground for SlopedLedge {
        fn height_at(&self, x: f32, _: f32) -> Option<f32> {
            let into_m = x - BlockAhead::FACE_X;
            Some(if into_m < 0.0 {
                0.0
            } else {
                self.face_m + (self.top_m - self.face_m) * (into_m / self.slope_m).min(1.0)
            })
        }

        fn wall(&self, from: Position, to: Position) -> Option<[f32; 2]> {
            let face_top_m = self.height_at(to.x, to.y).unwrap_or_default();
            (from.x < BlockAhead::FACE_X && to.x >= BlockAhead::FACE_X && from.z < face_top_m)
                .then_some([-1.0, 0.0])
        }
    }

    #[test]
    fn a_mantle_takes_its_top_a_metre_ahead_and_its_edge_at_that_top() {
        // Live 2026-12-09: records 5419 (a face 1.33 m high whose top rises 0.45 m over the
        // first 0.3 m) and 7756 (in a jump, a step 0.9 m over the feet, then a slope to 1.8 m).
        // The client mantled both; measured from the face's foot, the standing space lay too
        // far under the top.
        const TOP_M: f32 = 1.8;
        let cases = [
            (
                SlopedLedge {
                    face_m: 1.33,
                    top_m: TOP_M,
                    slope_m: 0.3,
                },
                0.5,
            ),
            (
                SlopedLedge {
                    face_m: 0.9,
                    top_m: TOP_M,
                    slope_m: 0.6,
                },
                0.4,
            ),
        ];
        for (ledge, face_ahead_m) in cases {
            let mantle =
                TraversalFacts::ahead(&ledge, feet_at(BlockAhead::FACE_X - face_ahead_m), EAST)
                    .mantle
                    .expect("a mantle");
            assert!(
                (mantle.rise_m - TOP_M).abs() < CLOSE,
                "the top a metre ahead: {mantle:?}"
            );
            assert!(
                mantle.face_m >= face_ahead_m - CLOSE,
                "the edge on the face or up its slope: {mantle:?}"
            );
        }
    }

    #[test]
    fn a_wall_two_metres_high_is_a_mantle_within_a_metre() {
        let ground = BlockAhead {
            height: 2.0,
            length: None,
        };
        assert!(
            TraversalFacts::ahead(&ground, feet_at(0.2), EAST)
                .mantle
                .is_some()
        );
        assert_eq!(
            TraversalFacts::ahead(&ground, feet_at(-0.5), EAST),
            TraversalFacts::default(),
            "out of the mantle's range"
        );
        assert_eq!(
            TraversalFacts::ahead(
                &BlockAhead {
                    height: 3.5,
                    length: None
                },
                feet_at(0.5),
                EAST
            ),
            TraversalFacts::default(),
            "over the mantle's highest top"
        );
    }

    /// A block with a second one on it to `upper_top_m`, whose top the mantle's cast starts
    /// under.
    struct BlockOnBlock {
        lower: BlockAhead,
        upper_top_m: f32,
    }

    impl Ground for BlockOnBlock {
        fn height_at(&self, x: f32, y: f32) -> Option<f32> {
            self.lower.height_at(x, y)
        }

        fn wall(&self, from: Position, to: Position) -> Option<[f32; 2]> {
            self.lower.wall(from, to)
        }

        fn inside_solid(&self, at: Position) -> bool {
            at.x > BlockAhead::FACE_X && at.z < self.upper_top_m
        }
    }

    #[test]
    fn a_top_inside_another_block_is_no_mantle() {
        // The tier 2 weaving station's blocks over feet at 82.95 m (live 2026-12-19).
        const LOWER_M: f32 = 1.44;
        const UPPER_M: f32 = 3.25;
        let mantle = |upper_top_m: f32| {
            let ground = BlockOnBlock {
                lower: BlockAhead::endless(LOWER_M),
                upper_top_m,
            };
            TraversalFacts::ahead(&ground, feet_at(0.5), EAST).mantle
        };
        assert!(mantle(LOWER_M).is_some(), "a free top is a mantle");
        assert_eq!(mantle(UPPER_M), None);
    }

    #[test]
    fn the_test_reads_type_range_height_and_length_with_the_client_s_defaults() {
        let fence = BlockAhead {
            height: 0.9,
            length: Some(0.3),
        };
        let facts = TraversalFacts::ahead(&fence, feet_at(0.5), EAST);
        // Defaults: range 0.75, height 0.25 to 1.5, no length check.
        assert!(facts.holds(&test(&[("TraversalType", "vault")])));
        assert!(!facts.holds(&test(&[("TraversalType", "stepup")])));
        assert!(!facts.holds(&test(&[("TraversalType", "mantle")])));
        assert!(
            !facts.holds(&test(&[])),
            "the type `invalid` holds for nothing"
        );
        assert!(!facts.holds(&test(&[("TraversalType", "vault"), ("MinHeight", "1.05")])));
        assert!(facts.holds(&test(&[
            ("TraversalType", "vault"),
            ("CheckHeight", "false"),
            ("MinHeight", "1.05"),
        ])));
        assert!(facts.holds(&test(&[
            ("TraversalType", "vault"),
            ("CheckLength", "true"),
            ("MinLength", "0.1"),
            ("MaxLength", "0.50"),
        ])));
        assert!(!facts.holds(&test(&[
            ("TraversalType", "vault"),
            ("CheckLength", "true"),
            ("MinLength", "0.50"),
            ("MaxLength", "3.00"),
        ])));
        assert!(!facts.holds(&test(&[("TraversalType", "vault"), ("MaxXYRange", "0.1")])));
    }

    #[test]
    fn a_body_with_no_way_finds_no_obstacle() {
        let ground = BlockAhead {
            height: 1.0,
            length: None,
        };
        assert_eq!(
            TraversalFacts::ahead(&ground, feet_at(0.5), [0.0, 0.0]),
            TraversalFacts::default()
        );
    }
}
