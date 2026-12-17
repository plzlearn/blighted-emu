// SPDX-License-Identifier: AGPL-3.0-or-later
//! The fly camera: hold the right mouse button to look, W A S D to move, Q and E to go down and
//! up, Shift to go fast, Alt to go slow, and the wheel or the plus and minus keys to change the
//! speed. The speed is remembered between runs.

use bevy::camera::visibility::RenderLayers;
use bevy::camera::{CameraOutputMode, ClearColorConfig};
use bevy::core_pipeline::tonemapping::Tonemapping;
use bevy::input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll, MouseScrollUnit};
use bevy::prelude::*;
use bevy::render::render_resource::BlendState;
use bevy_egui::PrimaryEguiContext;

use crate::app::Editor;
use crate::view::ViewArea;

/// The camera that draws the world.
#[derive(Component)]
pub struct WorldCamera;

/// The fly camera's speed.
#[derive(Component, Debug, Clone, Copy)]
pub struct FlyCamera {
    /// Meters per second at normal pace.
    pub speed: f32,
}

impl FlyCamera {
    /// Slowest normal pace in meters per second.
    pub const MIN_SPEED: f32 = 2.0;
    /// Fastest normal pace in meters per second.
    pub const MAX_SPEED: f32 = 2000.0;
    /// Speed at start.
    pub const START_SPEED: f32 = 150.0;
    /// Factor of the fast pace (Shift).
    const FAST: f32 = 5.0;
    /// Factor of the slow pace (Alt).
    const SLOW: f32 = 0.2;
    /// Speed change per wheel notch.
    const WHEEL_FACTOR: f32 = 1.2;
    /// Speed change per press of the plus or the minus key.
    const KEY_FACTOR: f32 = 1.5;
    /// Seconds a changed speed stays the same before it is written to the settings.
    const REMEMBER_AFTER_S: f32 = 1.0;
    /// Radians turned per point of mouse travel.
    const LOOK_SENSITIVITY: f32 = 0.0028;
    /// The steepest look up or down, in radians: just short of straight.
    const MAX_PITCH: f32 = 1.54;
    /// Pixels of wheel travel that count as one notch.
    const PIXELS_PER_NOTCH: f32 = 40.0;
}

/// Vertical field of view in radians.
const FIELD_OF_VIEW: f32 = 1.0;
/// The nearest and the farthest distance drawn, in meters.
const DRAWN_RANGE_M: (f32, f32) = (0.5, 40_000.0);
/// The color behind the world.
const SKY: Color = Color::srgb(0.53, 0.68, 0.84);

/// Spawns the world camera and the camera that draws the panels over it.
pub fn setup_cameras(mut commands: Commands, editor: Res<Editor>) {
    commands.insert_resource(ClearColor(SKY));
    commands.spawn((
        WorldCamera,
        FlyCamera {
            speed: editor
                .settings
                .fly_speed
                .filter(|speed| speed.is_finite())
                .unwrap_or(FlyCamera::START_SPEED)
                .clamp(FlyCamera::MIN_SPEED, FlyCamera::MAX_SPEED),
        },
        Camera3d::default(),
        // A film-like curve, so that sunlit bright surfaces keep their shading.
        Tonemapping::ReinhardLuminance,
        Projection::Perspective(PerspectiveProjection {
            fov: FIELD_OF_VIEW,
            near: DRAWN_RANGE_M.0,
            far: DRAWN_RANGE_M.1,
            ..default()
        }),
        Transform::from_xyz(0.0, 600.0, 0.0).looking_at(Vec3::new(0.0, 0.0, -800.0), Vec3::Y),
    ));
    // The panels get a camera of their own: the world camera draws into a part of the window
    // only, and the panels must cover all of it.
    commands.spawn((
        PrimaryEguiContext,
        Camera2d,
        RenderLayers::none(),
        Camera {
            order: 1,
            output_mode: CameraOutputMode::Write {
                blend_state: Some(BlendState::ALPHA_BLENDING),
                clear_color: ClearColorConfig::None,
            },
            clear_color: ClearColorConfig::Custom(Color::NONE),
            ..default()
        },
    ));
}

/// Moves and turns the world camera from the mouse and the keyboard.
pub fn fly(
    mut camera: Single<(&mut Transform, &mut FlyCamera), With<WorldCamera>>,
    area: Res<ViewArea>,
    keys: Res<ButtonInput<KeyCode>>,
    buttons: Res<ButtonInput<MouseButton>>,
    motion: Res<AccumulatedMouseMotion>,
    scroll: Res<AccumulatedMouseScroll>,
    time: Res<Time>,
    mut looking: Local<bool>,
) {
    let (transform, fly) = &mut *camera;
    if buttons.just_pressed(MouseButton::Right) && area.pointer_free {
        *looking = true;
    }
    if !buttons.pressed(MouseButton::Right) {
        *looking = false;
    }
    if *looking && motion.delta != Vec2::ZERO {
        let (yaw, pitch, _) = transform.rotation.to_euler(EulerRot::YXZ);
        let yaw = yaw - motion.delta.x * FlyCamera::LOOK_SENSITIVITY;
        let pitch = (pitch - motion.delta.y * FlyCamera::LOOK_SENSITIVITY)
            .clamp(-FlyCamera::MAX_PITCH, FlyCamera::MAX_PITCH);
        transform.rotation = Quat::from_euler(EulerRot::YXZ, yaw, pitch, 0.0);
    }
    if area.pointer_free && scroll.delta.y != 0.0 {
        let notches = match scroll.unit {
            MouseScrollUnit::Line => scroll.delta.y,
            MouseScrollUnit::Pixel => scroll.delta.y / FlyCamera::PIXELS_PER_NOTCH,
        };
        fly.speed = (fly.speed * FlyCamera::WHEEL_FACTOR.powf(notches))
            .clamp(FlyCamera::MIN_SPEED, FlyCamera::MAX_SPEED);
    }
    if !area.keyboard_free {
        return;
    }
    // With Ctrl held, the letter keys are editing shortcuts (Ctrl+S, Ctrl+D).
    if keys.pressed(KeyCode::ControlLeft) || keys.pressed(KeyCode::ControlRight) {
        return;
    }
    let any_pressed = |these: [KeyCode; 2]| keys.any_just_pressed(these);
    let mut steps = 0;
    if any_pressed([KeyCode::Equal, KeyCode::NumpadAdd]) {
        steps += 1;
    }
    if any_pressed([KeyCode::Minus, KeyCode::NumpadSubtract]) {
        steps -= 1;
    }
    if steps != 0 {
        fly.speed = (fly.speed * FlyCamera::KEY_FACTOR.powi(steps))
            .clamp(FlyCamera::MIN_SPEED, FlyCamera::MAX_SPEED);
    }
    let pressed = |key: KeyCode| if keys.pressed(key) { 1.0 } else { 0.0 };
    let forward = pressed(KeyCode::KeyW) - pressed(KeyCode::KeyS);
    let right = pressed(KeyCode::KeyD) - pressed(KeyCode::KeyA);
    let up = pressed(KeyCode::KeyE) - pressed(KeyCode::KeyQ);
    let direction = transform.forward() * forward + transform.right() * right + Vec3::Y * up;
    if direction == Vec3::ZERO {
        return;
    }
    let mut pace = fly.speed;
    if keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight) {
        pace *= FlyCamera::FAST;
    }
    if keys.pressed(KeyCode::AltLeft) || keys.pressed(KeyCode::AltRight) {
        pace *= FlyCamera::SLOW;
    }
    transform.translation += direction.normalize() * pace * time.delta_secs();
}

/// Tells when a changed speed has stayed the same long enough to be written to the settings.
#[derive(Debug, Default)]
pub struct SpeedMemory {
    /// The speed seen last.
    last: Option<f32>,
    /// Seconds the speed has stayed the same; `None` when there is nothing to write.
    settled_s: Option<f32>,
}

impl SpeedMemory {
    /// Takes the speed of this frame, `delta_s` seconds after the last one. True when the
    /// speed is to be written now.
    fn settled(&mut self, speed: f32, delta_s: f32) -> bool {
        if self.last != Some(speed) {
            // The speed at start is the remembered one: nothing to write.
            self.settled_s = self.last.is_some().then_some(0.0);
            self.last = Some(speed);
            return false;
        }
        let Some(settled_s) = &mut self.settled_s else {
            return false;
        };
        *settled_s += delta_s;
        if *settled_s < FlyCamera::REMEMBER_AFTER_S {
            return false;
        }
        self.settled_s = None;
        true
    }
}

/// Writes a changed speed to the settings once it has stayed the same for a moment.
pub fn remember_speed(
    camera: Single<&FlyCamera, With<WorldCamera>>,
    mut editor: ResMut<Editor>,
    time: Res<Time>,
    mut memory: Local<SpeedMemory>,
) {
    let speed = camera.speed;
    if !memory.settled(speed, time.delta_secs()) || editor.settings.fly_speed == Some(speed) {
        return;
    }
    editor.settings.fly_speed = Some(speed);
    if let Err(error) = editor.settings.save() {
        warn!("settings not saved: {error}");
    }
}

#[cfg(test)]
mod tests {
    use bevy::ecs::system::RunSystemOnce;

    use super::*;

    /// A world with a camera at `speed` and nothing pressed.
    fn world(speed: f32) -> World {
        let mut world = World::new();
        world.init_resource::<ButtonInput<KeyCode>>();
        world.init_resource::<ButtonInput<MouseButton>>();
        world.init_resource::<AccumulatedMouseMotion>();
        world.init_resource::<AccumulatedMouseScroll>();
        world.init_resource::<Time>();
        world.insert_resource(ViewArea {
            min: Vec2::ZERO,
            size: Vec2::new(800.0, 600.0),
            pointer_free: true,
            keyboard_free: true,
        });
        world.spawn((WorldCamera, FlyCamera { speed }, Transform::default()));
        world
    }

    /// The camera's speed after a frame in which `keys` went down.
    fn speed_after(world: &mut World, keys: &[KeyCode]) -> f32 {
        let mut input = world.resource_mut::<ButtonInput<KeyCode>>();
        input.reset_all();
        for key in keys {
            input.press(*key);
        }
        world.run_system_once(fly).expect("fly runs");
        let mut cameras = world.query::<&FlyCamera>();
        cameras.single(world).expect("one camera").speed
    }

    #[test]
    fn plus_and_minus_change_the_speed() {
        let mut world = world(100.0);
        assert_eq!(speed_after(&mut world, &[KeyCode::Equal]), 150.0);
        assert_eq!(speed_after(&mut world, &[KeyCode::NumpadAdd]), 225.0);
        assert_eq!(speed_after(&mut world, &[KeyCode::Minus]), 150.0);
        assert_eq!(speed_after(&mut world, &[KeyCode::NumpadSubtract]), 100.0);
        // A key that stays down counts once; other keys leave the speed alone.
        world.resource_mut::<ButtonInput<KeyCode>>().clear();
        world.run_system_once(fly).expect("fly runs");
        assert_eq!(speed_after(&mut world, &[KeyCode::KeyW]), 100.0);
    }

    #[test]
    fn the_speed_stays_within_its_limits() {
        let mut world = world(FlyCamera::MAX_SPEED);
        assert_eq!(
            speed_after(&mut world, &[KeyCode::Equal]),
            FlyCamera::MAX_SPEED
        );
        let mut world = self::world(FlyCamera::MIN_SPEED);
        assert_eq!(
            speed_after(&mut world, &[KeyCode::Minus]),
            FlyCamera::MIN_SPEED
        );
    }

    #[test]
    fn the_speed_keys_wait_for_ctrl_and_text_boxes() {
        let mut world = world(100.0);
        let with_ctrl = [KeyCode::ControlLeft, KeyCode::Equal];
        assert_eq!(speed_after(&mut world, &with_ctrl), 100.0);
        world.resource_mut::<ViewArea>().keyboard_free = false;
        assert_eq!(speed_after(&mut world, &[KeyCode::Equal]), 100.0);
    }

    #[test]
    fn a_changed_speed_is_written_once_it_has_settled() {
        let mut memory = SpeedMemory::default();
        // The speed at start is not written.
        assert!(!memory.settled(150.0, 0.5));
        assert!(!memory.settled(150.0, 5.0));
        // A change waits until it has stayed for a moment, and is written once.
        assert!(!memory.settled(225.0, 0.5));
        assert!(!memory.settled(225.0, 0.6));
        assert!(!memory.settled(337.5, 0.6));
        assert!(!memory.settled(337.5, 0.6));
        assert!(memory.settled(337.5, 0.6));
        assert!(!memory.settled(337.5, 5.0));
    }
}
