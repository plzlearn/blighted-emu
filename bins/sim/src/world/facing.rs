// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where other players see a player face: the rotation of its ALC state (child 11,
//! [`super::Player::facing`]).
//!
//! The client's own rules (`playeractions_nav.actionlist`, `playeractions_attack.actionlist`):
//! - Its moves turn the body to the move input (`InputRelativeFacing` of `Nav_Start` and `Nav`)
//!   only while `AnyNavInput` holds: a key, or the left stick tilted at least
//!   [`NAV_STICK_MIN_TILT`]. A pad's run faces its stick ([`nw_sim_core::Intent::toward_stick`]),
//!   and a still pad keeps that facing.
//! - The keys and a block face the camera.
//! - An attack turns the body before it lunges (`Character Facing Logic`: `CameraRelativeFacing`
//!   or `InputRelativeFacing`), and the body faces that way after it.
//!
//! Live 2026-12-03 (log `vm-try-20261203-rubber1`, a pad player seen by a keyboard player):
//! - From 18:57:46.275 UTC (records 3958 to 3977) the stick ran the body back, so the facing
//!   turned to the camera's back. The attacks from record 3979 on, with the stick at rest, lunged
//!   along the camera (the pad client's own place, `player pull` lines, went the same way), but
//!   the facing stayed on the run's. The keyboard player's client drew the pad player moving
//!   180 degrees off its facing from 18:57:46.4 to 18:57:52.5 UTC: it walked backwards. Over the
//!   whole try, 197 of 401 moving frames drawn during an attack with the stick at rest were more
//!   than 45 degrees off the facing, against 51 of 1,583 frames of a stick run.
//! - In 12 records a stick tilt under 0.10 turned the facing by 36 to 176 degrees, where the
//!   client's body does not turn. Record 4797 (18:58:14.254 UTC): the left stick read 0.008
//!   back while the right stick turned the camera, and the keyboard player's client drew the pad
//!   player turn from 2.57 to 0.68 rad in 70 ms (18:58:14.33 to 18:58:14.40 UTC).

use nw_sim_core::Intent;

/// The least left stick tilt that moves and turns the client's body
/// (`playeractions_nav.actionlist`, condition `AnyNavInput`:
/// `IfAnalogInput AnalogInput="LeftAnalog" MinInputMagnitude="0.10"`).
pub(super) const NAV_STICK_MIN_TILT: f32 = 0.10;

/// Where a player faces, as other players see it. The player's script runner reads the body's
/// own yaw instead ([`super::cage::runner_facing_yaw`]).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct Facing {
    /// The yaw it faces (the camera yaw convention); `None` before its first view.
    pub(super) yaw: Option<f32>,
    /// The yaw is a pad's: it stays while the stick rests ([`Facing::after`]).
    pub(super) held: bool,
}

impl Facing {
    /// The facing after a record of intent `intent` (as [`nw_sim_core::Intent::toward_stick`]
    /// left it) and yaw `record_yaw`, with the camera at `view_yaw` and the body lunging along
    /// `attack_yaw` ([`nw_sim_core::TrackedBody::attack_yaw`]): the lunge's way while an attack
    /// moves the body, which a pad keeps after it; a stick tilted past [`NAV_STICK_MIN_TILT`]
    /// with no block turns it to the stick; a key, a block, or a still body that last faced the
    /// camera faces the camera; a still or barely tilted stick keeps it.
    pub(super) fn after(
        self,
        intent: Intent,
        record_yaw: f32,
        view_yaw: Option<f32>,
        attack_yaw: Option<f32>,
    ) -> Self {
        if let Some(yaw) = attack_yaw {
            return Self {
                yaw: Some(yaw),
                ..self
            };
        }
        let stick_tilt = intent.stick.map(|[right, forward]| right.hypot(forward));
        let stick_runs = stick_tilt.is_some_and(|tilt| tilt >= NAV_STICK_MIN_TILT);
        let keys_move = stick_tilt.is_none() && intent.moves();
        if stick_runs && !intent.block {
            Self {
                yaw: Some(record_yaw),
                held: true,
            }
        } else if keys_move || intent.block || !self.held {
            Self {
                yaw: view_yaw,
                held: false,
            }
        } else {
            self
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::{PI, TAU};

    use super::*;

    const CAMERA_YAW: f32 = 1.0;
    const CLOSE: f32 = 1e-4;
    /// A stick pulled fully back, one pushed fully right, and one barely off its rest (the
    /// 0.008 tilt of record 4797 of the live try: scaled bytes 128 and 127).
    const STICK_BACK: [f32; 2] = [0.0, -1.0];
    const STICK_RIGHT: [f32; 2] = [1.0, 0.0];
    const STICK_NOISE: [f32; 2] = [0.0, -0.007_812_5];

    /// A pad record with stick `stick` (`None`: at rest), as the sim reads it.
    fn pad(stick: Option<[f32; 2]>) -> (Intent, f32) {
        Intent::default().with_stick(stick).toward_stick(CAMERA_YAW)
    }

    /// A keyboard record with forward key `forward`.
    fn keys(forward: i8) -> (Intent, f32) {
        (
            Intent {
                forward,
                ..Intent::default()
            },
            CAMERA_YAW,
        )
    }

    fn after(facing: Facing, (intent, yaw): (Intent, f32), attack_yaw: Option<f32>) -> Facing {
        facing.after(intent, yaw, Some(CAMERA_YAW), attack_yaw)
    }

    fn turned_by(facing: Facing) -> f32 {
        let yaw = facing.yaw.expect("a facing");
        (yaw - CAMERA_YAW + PI).rem_euclid(TAU) - PI
    }

    #[test]
    fn a_pad_run_faces_its_stick_and_keeps_it_at_rest() {
        let ran = after(Facing::default(), pad(Some(STICK_BACK)), None);
        assert!((turned_by(ran).abs() - PI).abs() < CLOSE, "{ran:?}");
        assert!(ran.held);
        assert_eq!(after(ran, pad(None), None), ran, "a still stick keeps it");
    }

    #[test]
    fn a_stick_under_the_nav_tilt_turns_nothing() {
        let ran = after(Facing::default(), pad(Some(STICK_RIGHT)), None);
        assert_eq!(after(ran, pad(Some(STICK_NOISE)), None), ran, "a pad run's");
        let still = after(Facing::default(), pad(None), None);
        assert_eq!(
            after(still, pad(Some(STICK_NOISE)), None),
            still,
            "the camera's of a still pad"
        );
    }

    #[test]
    fn an_attack_faces_where_it_lunges_and_a_pad_keeps_it_after() {
        let ran = after(Facing::default(), pad(Some(STICK_BACK)), None);
        let attacking = after(ran, pad(None), Some(CAMERA_YAW));
        assert!(turned_by(attacking).abs() < CLOSE, "{attacking:?}");
        let after_attack = after(attacking, pad(None), None);
        assert_eq!(after_attack, attacking, "the pad keeps the attack's facing");
        let typed = after(Facing::default(), keys(-1), None);
        let swung = after(typed, keys(0), Some(CAMERA_YAW));
        assert!(turned_by(swung).abs() < CLOSE, "keys: {swung:?}");
        assert!(!swung.held);
    }

    #[test]
    fn keys_and_a_block_face_the_camera() {
        let ran = after(Facing::default(), pad(Some(STICK_BACK)), None);
        let (mut blocking, yaw) = pad(Some(STICK_BACK));
        blocking.block = true;
        let blocked = after(ran, (blocking, yaw), None);
        assert!(
            turned_by(blocked).abs() < CLOSE,
            "a pad's block: {blocked:?}"
        );
        for forward in [-1, 1] {
            let typed = after(ran, keys(forward), None);
            assert!(turned_by(typed).abs() < CLOSE, "key {forward}: {typed:?}");
            assert!(!typed.held, "key {forward}");
        }
        let still = after(Facing::default(), keys(0), None);
        assert_eq!(still.yaw, Some(CAMERA_YAW), "a still keyboard player");
    }
}
