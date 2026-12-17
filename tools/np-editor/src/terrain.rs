// SPDX-License-Identifier: AGPL-3.0-or-later
//! A region's ground: heights from its heightmap, lookups, a ray test, and the vertex data of the
//! drawn mesh.
//!
//! Places here are in the region's own meters: x east, y north, from the region's south-west
//! corner. A heightmap has one sample per meter and its row 0 is the north edge
//! (`nw_world::height`); [`Terrain`] stores the rows south first.

use nw_formats::heightmap::Heightmap;

/// Heightmap units per meter.
const HEIGHT_UNITS_PER_METER: f32 = 32.0;
/// Step of the ray test in meters.
const RAY_STEP_M: f32 = 1.0;
/// Halvings that refine a ray hit.
const RAY_REFINE_STEPS: usize = 12;

/// A region's heights.
#[derive(Debug, Clone, PartialEq)]
pub struct Terrain {
    /// Samples per side; also the region's side in meters.
    pub size: usize,
    /// Heights in meters, `size` per row, south row first.
    heights: Vec<f32>,
    /// Lowest height.
    pub min_height: f32,
    /// Highest height.
    pub max_height: f32,
}

impl Terrain {
    /// The ground of a parsed heightmap.
    pub fn from_heightmap(map: &Heightmap) -> Self {
        let size = map.size;
        let mut heights = vec![0.0; size * size];
        for row in 0..size {
            let south_first = size - 1 - row;
            for column in 0..size {
                heights[south_first * size + column] =
                    f32::from(map.samples[row * size + column]) / HEIGHT_UNITS_PER_METER;
            }
        }
        Self::from_heights(size, heights)
    }

    /// The ground of `size` x `size` heights, south row first.
    pub fn from_heights(size: usize, heights: Vec<f32>) -> Self {
        assert_eq!(heights.len(), size * size, "one height per sample");
        let (min_height, max_height) = heights
            .iter()
            .fold((f32::MAX, f32::MIN), |(low, high), &height| {
                (low.min(height), high.max(height))
            });
        Self {
            size,
            heights,
            min_height,
            max_height,
        }
    }

    /// The region's side in meters.
    pub fn side_m(&self) -> f32 {
        self.size as f32
    }

    /// The height of the sample at whole meters, clamped into the region.
    pub fn sample(&self, x: i64, y: i64) -> f32 {
        let last = self.size as i64 - 1;
        let (x, y) = (x.clamp(0, last) as usize, y.clamp(0, last) as usize);
        self.heights[y * self.size + x]
    }

    /// The ground height at a place, blended between the four samples around it. Places outside
    /// the region take the height of the nearest edge.
    pub fn height_at(&self, x: f32, y: f32) -> f32 {
        let last = (self.size - 1) as f32;
        let (x, y) = (x.clamp(0.0, last), y.clamp(0.0, last));
        let (x0, y0) = (x.floor(), y.floor());
        let (weight_x, weight_y) = (x - x0, y - y0);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let south = self.sample(x0, y0) * (1.0 - weight_x) + self.sample(x0 + 1, y0) * weight_x;
        let north =
            self.sample(x0, y0 + 1) * (1.0 - weight_x) + self.sample(x0 + 1, y0 + 1) * weight_x;
        south * (1.0 - weight_y) + north * weight_y
    }

    /// The upward unit normal (x east, y north, z up) at whole meters.
    pub fn normal_at(&self, x: i64, y: i64) -> [f32; 3] {
        let slope_x = (self.sample(x + 1, y) - self.sample(x - 1, y)) / 2.0;
        let slope_y = (self.sample(x, y + 1) - self.sample(x, y - 1)) / 2.0;
        let length = (slope_x * slope_x + slope_y * slope_y + 1.0).sqrt();
        [-slope_x / length, -slope_y / length, 1.0 / length]
    }

    /// Whether the place is inside the region.
    pub fn holds(&self, x: f32, y: f32) -> bool {
        let side = self.side_m();
        (0.0..side).contains(&x) && (0.0..side).contains(&y)
    }

    /// Where a ray first meets the ground inside the region: the point (x, y, z). `origin` and
    /// `direction` are in the region's meters with z up; `direction` need not be a unit vector.
    pub fn ray_hit(
        &self,
        origin: [f32; 3],
        direction: [f32; 3],
        max_distance: f32,
    ) -> Option<[f32; 3]> {
        let length = direction.iter().map(|part| part * part).sum::<f32>().sqrt();
        if length <= f32::EPSILON || !length.is_finite() {
            return None;
        }
        let unit = direction.map(|part| part / length);
        let at = |distance: f32| {
            [
                origin[0] + unit[0] * distance,
                origin[1] + unit[1] * distance,
                origin[2] + unit[2] * distance,
            ]
        };
        let above = |point: [f32; 3]| point[2] - self.height_at(point[0], point[1]);
        let mut previous = 0.0;
        let mut previous_inside = self.holds(origin[0], origin[1]);
        let mut previous_above = above(origin);
        let mut distance = RAY_STEP_M;
        while distance <= max_distance {
            let point = at(distance);
            let inside = self.holds(point[0], point[1]);
            let now_above = above(point);
            if inside && previous_inside && previous_above >= 0.0 && now_above < 0.0 {
                let (mut near, mut far) = (previous, distance);
                for _ in 0..RAY_REFINE_STEPS {
                    let middle = (near + far) / 2.0;
                    if above(at(middle)) >= 0.0 {
                        near = middle;
                    } else {
                        far = middle;
                    }
                }
                return Some(at((near + far) / 2.0));
            }
            if point[2] < self.min_height && unit[2] <= 0.0 {
                return None;
            }
            (previous, previous_inside, previous_above) = (distance, inside, now_above);
            distance += RAY_STEP_M;
        }
        None
    }
}

/// The vertex data of one square piece of the drawn ground.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TerrainPatch {
    /// Vertex places in the region's meters (x east, y north, z up).
    pub positions: Vec<[f32; 3]>,
    /// Vertex normals in the same axes.
    pub normals: Vec<[f32; 3]>,
    /// Vertex colors, linear RGBA.
    pub colors: Vec<[f32; 4]>,
    /// Vertex texture coordinates across the whole region: u east, v south.
    pub uvs: Vec<[f32; 2]>,
    /// Triangle corners, counterclockwise seen from above.
    pub indices: Vec<u32>,
}

/// How the ground is cut into patches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatchGrid {
    /// Meters between drawn vertices: 1 draws every sample.
    pub step: usize,
    /// Side of one patch in meters; a multiple of `step`.
    pub patch_m: usize,
}

impl PatchGrid {
    /// Patches along one side of a region of `size` meters.
    pub fn patches_per_side(&self, size: usize) -> usize {
        size.div_ceil(self.patch_m)
    }
}

/// The height below which the ground is drawn as shore, given the level's sea height.
const SHORE_BAND_M: f32 = 1.5;
/// Height above the sea where the high ground color is full.
const HIGH_GROUND_M: f32 = 450.0;
/// Height above the sea where the snow color starts and where it is full.
const SNOW_BAND_M: (f32, f32) = (600.0, 800.0);
/// The steepness (1 - upward part of the normal) where rock starts and where it is full.
const ROCK_BAND: (f32, f32) = (0.12, 0.35);

const SAND: [f32; 3] = [0.55, 0.47, 0.30];
const SEABED: [f32; 3] = [0.20, 0.24, 0.22];
const LOW_GROUND: [f32; 3] = [0.16, 0.26, 0.08];
const HIGH_GROUND: [f32; 3] = [0.30, 0.31, 0.17];
const ROCK: [f32; 3] = [0.22, 0.20, 0.18];
const SNOW: [f32; 3] = [0.80, 0.82, 0.85];

fn mix(from: [f32; 3], to: [f32; 3], amount: f32) -> [f32; 3] {
    let amount = amount.clamp(0.0, 1.0);
    [
        from[0] + (to[0] - from[0]) * amount,
        from[1] + (to[1] - from[1]) * amount,
        from[2] + (to[2] - from[2]) * amount,
    ]
}

fn smoothstep(from: f32, to: f32, value: f32) -> f32 {
    let amount = ((value - from) / (to - from)).clamp(0.0, 1.0);
    amount * amount * (3.0 - 2.0 * amount)
}

/// The drawn color of ground at `height` with upward normal part `up`, for a sea at `sea`.
pub fn ground_color(height: f32, up: f32, sea: f32) -> [f32; 4] {
    let above_sea = height - sea;
    let mut color = mix(LOW_GROUND, HIGH_GROUND, above_sea / HIGH_GROUND_M);
    color = mix(
        color,
        SNOW,
        smoothstep(SNOW_BAND_M.0, SNOW_BAND_M.1, above_sea),
    );
    color = mix(color, ROCK, smoothstep(ROCK_BAND.0, ROCK_BAND.1, 1.0 - up));
    color = mix(SAND, color, smoothstep(0.0, SHORE_BAND_M, above_sea));
    color = mix(SEABED, color, smoothstep(-6.0, 0.0, above_sea));
    [color[0], color[1], color[2], 1.0]
}

/// The vertex data of the patch at (`patch_x`, `patch_y`) of the grid, counted from the
/// south-west corner. `sea` is the level's sea height, for the colors.
pub fn build_patch(
    terrain: &Terrain,
    grid: PatchGrid,
    patch_x: usize,
    patch_y: usize,
    sea: f32,
) -> TerrainPatch {
    let last = terrain.size - 1;
    let (west, south) = (patch_x * grid.patch_m, patch_y * grid.patch_m);
    // The last patch of a side ends on the last sample.
    let east = (west + grid.patch_m).min(last);
    let north = (south + grid.patch_m).min(last);
    let line = |from: usize, to: usize| -> Vec<usize> {
        let mut places: Vec<usize> = (from..to).step_by(grid.step).collect();
        places.push(to);
        places
    };
    let (columns, rows) = (line(west, east), line(south, north));
    let mut patch = TerrainPatch::default();
    let side = terrain.side_m();
    for &y in &rows {
        for &x in &columns {
            let height = terrain.sample(x as i64, y as i64);
            let normal = terrain.normal_at(x as i64, y as i64);
            patch.positions.push([x as f32, y as f32, height]);
            patch.normals.push(normal);
            patch.colors.push(ground_color(height, normal[2], sea));
            patch.uvs.push([x as f32 / side, 1.0 - y as f32 / side]);
        }
    }
    let width = columns.len() as u32;
    for row in 0..rows.len() as u32 - 1 {
        for column in 0..width - 1 {
            let south_west = row * width + column;
            let south_east = south_west + 1;
            let north_west = south_west + width;
            let north_east = north_west + 1;
            patch.indices.extend([
                south_west, south_east, north_east, south_west, north_east, north_west,
            ]);
        }
    }
    patch
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A slope that rises 1 m per meter east and 2 m per meter north.
    fn slope(size: usize) -> Terrain {
        let heights = (0..size * size)
            .map(|index| (index % size) as f32 + 2.0 * (index / size) as f32)
            .collect();
        Terrain::from_heights(size, heights)
    }

    #[test]
    fn heightmap_rows_flip_to_south_first() {
        let size = nw_formats::heightmap::SMALL_HEIGHTMAP_SIZE;
        let mut samples = vec![0u16; size * size];
        // Column 3 of the north row, and column 5 of the south row.
        samples[3] = 64;
        samples[(size - 1) * size + 5] = 320;
        let terrain = Terrain::from_heightmap(&Heightmap { size, samples });
        assert_eq!(terrain.sample(3, size as i64 - 1), 2.0);
        assert_eq!(terrain.sample(5, 0), 10.0);
        assert_eq!((terrain.min_height, terrain.max_height), (0.0, 10.0));
    }

    #[test]
    fn heights_blend_between_samples_and_clamp_at_the_edges() {
        let terrain = slope(8);
        assert_eq!(terrain.height_at(2.5, 1.25), 2.5 + 2.5);
        assert_eq!(terrain.height_at(-10.0, 0.0), 0.0);
        assert_eq!(terrain.height_at(100.0, 100.0), 7.0 + 14.0);
    }

    #[test]
    fn a_ray_from_above_lands_on_the_slope() {
        let terrain = slope(64);
        let hit = terrain
            .ray_hit([20.0, 10.0, 500.0], [0.0, 0.0, -1.0], 1000.0)
            .expect("hit");
        assert!((hit[2] - 40.0).abs() < 0.01, "{hit:?}");
        // A slanted ray lands where its height equals the ground's.
        let hit = terrain
            .ray_hit([10.0, 10.0, 200.0], [1.0, 0.5, -4.0], 1000.0)
            .expect("hit");
        assert!((hit[2] - (hit[0] + 2.0 * hit[1])).abs() < 0.01, "{hit:?}");
        // Upward rays and rays that start outside and never enter miss.
        assert!(
            terrain
                .ray_hit([20.0, 10.0, 500.0], [0.0, 0.0, 1.0], 1000.0)
                .is_none()
        );
        assert!(
            terrain
                .ray_hit([-50.0, 10.0, 500.0], [0.0, 0.0, -1.0], 1000.0)
                .is_none()
        );
    }

    #[test]
    fn patches_share_their_edges_and_end_on_the_last_sample() {
        let terrain = slope(64);
        let grid = PatchGrid {
            step: 4,
            patch_m: 32,
        };
        assert_eq!(grid.patches_per_side(64), 2);
        let first = build_patch(&terrain, grid, 0, 0, 0.0);
        let second = build_patch(&terrain, grid, 1, 1, 0.0);
        // 0, 4, .. 32: nine per side.
        assert_eq!(first.positions.len(), 81);
        assert_eq!(first.indices.len(), 8 * 8 * 6);
        assert_eq!(first.positions[80], [32.0, 32.0, 96.0]);
        // 32, 36, .. 60, then the last sample 63.
        assert_eq!(second.positions[0], [32.0, 32.0, 96.0]);
        assert_eq!(second.positions.last(), Some(&[63.0, 63.0, 189.0]));
        // The normal leans against the rise.
        let normal = first.normals[40];
        assert!(normal[0] < 0.0 && normal[1] < 0.0 && normal[2] > 0.0);
        // Triangles wind counterclockwise seen from above.
        let [a, b, c] = [0, 1, 2].map(|corner| first.positions[first.indices[corner] as usize]);
        let cross = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        assert!(cross > 0.0);
    }
}
