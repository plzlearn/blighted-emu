// SPDX-License-Identifier: AGPL-3.0-or-later
//! The 3D view's place in the window and the math between screen points and world rays.
//!
//! The game's axes are x east, y north, z up. The engine's are x east, y up, z south; both are
//! right-handed, so a game point (x, y, z) is the engine point (x, z, -y).

use bevy::prelude::*;

/// The engine point of a game point.
pub fn to_engine(point: [f32; 3]) -> Vec3 {
    Vec3::new(point[0], point[2], -point[1])
}

/// The game point of an engine point.
pub fn to_game(point: Vec3) -> [f32; 3] {
    [point.x, -point.z, point.y]
}

/// The part of the window the 3D view fills, and what the pointer and keyboard are free for.
#[derive(Resource, Debug, Clone, Copy, Default)]
pub struct ViewArea {
    /// Top-left corner in window points.
    pub min: Vec2,
    /// Size in window points.
    pub size: Vec2,
    /// Whether the pointer is over the view and not over a panel or window.
    pub pointer_free: bool,
    /// Whether no text box wants the keyboard.
    pub keyboard_free: bool,
}

impl ViewArea {
    /// Whether the window point is inside the view.
    pub fn holds(&self, point: Vec2) -> bool {
        let inside = point - self.min;
        inside.x >= 0.0 && inside.y >= 0.0 && inside.x < self.size.x && inside.y < self.size.y
    }
}

/// A camera's place and lens, for the screen math.
#[derive(Debug, Clone, Copy)]
pub struct Lens {
    /// The camera's place and turn in the engine's axes.
    pub transform: Transform,
    /// Vertical field of view in radians.
    pub fov: f32,
}

impl Lens {
    /// Half the view's height and width at distance 1.
    fn half_extent(&self, area: &ViewArea) -> Vec2 {
        let half_height = (self.fov / 2.0).tan();
        Vec2::new(
            half_height * area.size.x / area.size.y.max(1.0),
            half_height,
        )
    }

    /// The world ray (origin, unit direction) through a window point, in the engine's axes.
    pub fn ray(&self, area: &ViewArea, point: Vec2) -> (Vec3, Vec3) {
        let unit = (point - area.min) / area.size.max(Vec2::ONE) * 2.0 - Vec2::ONE;
        let half = self.half_extent(area);
        let in_view = Vec3::new(unit.x * half.x, -unit.y * half.y, -1.0);
        (
            self.transform.translation,
            (self.transform.rotation * in_view).normalize(),
        )
    }

    /// The window point of an engine point and its distance in front of the camera, if it is in
    /// front of it.
    pub fn project(&self, area: &ViewArea, point: Vec3) -> Option<(Vec2, f32)> {
        const NEAREST_M: f32 = 0.1;
        let in_view = self.transform.rotation.inverse() * (point - self.transform.translation);
        let depth = -in_view.z;
        if depth < NEAREST_M {
            return None;
        }
        let half = self.half_extent(area);
        let unit = Vec2::new(in_view.x / (depth * half.x), -in_view.y / (depth * half.y));
        Some((area.min + (unit + Vec2::ONE) / 2.0 * area.size, depth))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_and_engine_points_convert_both_ways() {
        let game = [10.0, 20.0, 30.0];
        assert_eq!(to_engine(game), Vec3::new(10.0, 30.0, -20.0));
        assert_eq!(to_game(to_engine(game)), game);
        // North is the engine's -z, up is its +y.
        assert_eq!(to_engine([0.0, 1.0, 0.0]), Vec3::NEG_Z);
        assert_eq!(to_engine([0.0, 0.0, 1.0]), Vec3::Y);
    }

    #[test]
    fn a_projected_point_gives_a_ray_back_through_it() {
        let area = ViewArea {
            min: Vec2::new(200.0, 40.0),
            size: Vec2::new(1000.0, 600.0),
            pointer_free: true,
            keyboard_free: true,
        };
        let lens = Lens {
            transform: Transform::from_xyz(5.0, 80.0, 30.0)
                .looking_at(Vec3::new(40.0, 0.0, -60.0), Vec3::Y),
            fov: 0.9,
        };
        // The point the camera looks at lands in the middle of the view.
        let (middle, _) = lens
            .project(&area, Vec3::new(40.0, 0.0, -60.0))
            .expect("in front");
        assert!(
            (middle - Vec2::new(700.0, 340.0)).length() < 0.01,
            "{middle}"
        );
        let target = Vec3::new(70.0, 10.0, -90.0);
        let (screen, depth) = lens.project(&area, target).expect("in front");
        assert!(area.holds(screen) && depth > 0.0);
        let (origin, direction) = lens.ray(&area, screen);
        let along = (target - origin).dot(direction);
        assert!((origin + direction * along - target).length() < 0.01);
        // Points behind the camera have no screen place.
        assert!(
            lens.project(&area, Vec3::new(-30.0, 160.0, 120.0))
                .is_none()
        );
    }
}
