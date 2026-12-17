// SPDX-License-Identifier: AGPL-3.0-or-later
//! One region as the editor holds it: ground, water and capitals, read from the game's files.

use crate::capitals::{Capital, parse_capitals};
use crate::game_data::{GameData, RegionKey, region_name};
use crate::terrain::Terrain;
use crate::water::{WaterSquare, parse_water};

/// The first byte of a sea square's flags.
const SEA_FLAGS: u32 = 0x0a;
/// Mask of the flag byte that tells the kind of water.
const WATER_KIND_MASK: u32 = 0xff;
/// How far below the lowest ground the sea height is put when a region has no sea: far enough
/// that no ground is drawn as shore.
const NO_SEA_DROP_M: f32 = 100.0;

/// A loaded region.
#[derive(Debug, Clone)]
pub struct RegionData {
    /// The level's name.
    pub level: String,
    /// The region's place in the level's grid.
    pub key: RegionKey,
    /// World place of the region's south-west corner in meters (x east, y north).
    pub origin: [f32; 2],
    /// The ground.
    pub terrain: Terrain,
    /// The water squares, in the region's own meters.
    pub water: Vec<WaterSquare>,
    /// The height of the sea, or a height below all ground when the region has none.
    pub sea: f32,
    /// Paths of the capital files.
    pub capital_files: Vec<String>,
    /// Every capital of the region, as it was read.
    pub capitals: Vec<Capital>,
    /// Files that could not be read, with the reason.
    pub problems: Vec<String>,
}

impl RegionData {
    /// The region's own meters of a world place.
    pub fn to_local(&self, x: f32, y: f32) -> [f32; 2] {
        [x - self.origin[0], y - self.origin[1]]
    }

    /// The ground height at a world place.
    pub fn ground_at(&self, x: f32, y: f32) -> f32 {
        let [local_x, local_y] = self.to_local(x, y);
        self.terrain.height_at(local_x, local_y)
    }

    /// The world place of the region's middle, on the ground.
    pub fn center(&self) -> [f32; 3] {
        let half = self.terrain.side_m() / 2.0;
        let (x, y) = (self.origin[0] + half, self.origin[1] + half);
        [x, y, self.ground_at(x, y)]
    }
}

/// The capital under a world ground point: the smallest footprint that holds it, or else the
/// nearest capital within `near_m`. `shown` says which capitals count.
pub fn capital_at(
    capitals: &[Capital],
    x: f32,
    y: f32,
    near_m: f32,
    shown: impl Fn(&Capital) -> bool,
) -> Option<usize> {
    let mut inside: Option<(usize, f32)> = None;
    let mut nearest: Option<(usize, f32)> = None;
    for (index, capital) in capitals.iter().enumerate() {
        if capital.deleted || !shown(capital) {
            continue;
        }
        let distance = (capital.position[0] - x).hypot(capital.position[1] - y);
        if distance <= near_m && nearest.is_none_or(|(_, best)| distance < best) {
            nearest = Some((index, distance));
        }
        let Some(footprint) = &capital.footprint else {
            continue;
        };
        if distance <= footprint.reach() && capital.footprint_holds(x, y) {
            let area = footprint.area();
            if inside.is_none_or(|(_, best)| area < best) {
                inside = Some((index, area));
            }
        }
    }
    inside.or(nearest).map(|(index, _)| index)
}

/// Reads the region at `key` of `level`.
pub fn load_region(game: &GameData, level: &str, key: RegionKey) -> Result<RegionData, String> {
    let name = region_name(key);
    let files = game
        .levels
        .get(level)
        .and_then(|found| found.regions.get(&key))
        .ok_or_else(|| format!("level {level} has no region {name}"))?;
    let heightmap_path = files
        .heightmap
        .as_ref()
        .ok_or_else(|| format!("region {name} of {level} has no heightmap"))?;
    let bytes = game
        .read(heightmap_path)
        .map_err(|error| error.to_string())?;
    let heightmap = nw_formats::heightmap::parse_heightmap(&bytes)
        .map_err(|error| format!("{heightmap_path}: {error}"))?;
    let terrain = Terrain::from_heightmap(&heightmap);
    let side = terrain.side_m();

    let mut problems = Vec::new();
    let mut water = Vec::new();
    if let Some(path) = &files.water {
        match game
            .read(path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| parse_water(&bytes, side).map_err(|error| error.to_string()))
        {
            Ok(squares) => water = squares,
            Err(error) => problems.push(format!("{path}: {error}")),
        }
    }
    let sea = water
        .iter()
        .find(|square| square.flags & WATER_KIND_MASK == SEA_FLAGS)
        .map_or(terrain.min_height - NO_SEA_DROP_M, |square| square.height);

    let capital_files = game.capital_files(level, key);
    let mut capitals = Vec::new();
    for (index, path) in capital_files.iter().enumerate() {
        match game
            .read(path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| parse_capitals(&bytes, index).map_err(|error| error.to_string()))
        {
            Ok(read) => capitals.extend(read),
            Err(error) => problems.push(format!("{path}: {error}")),
        }
    }
    Ok(RegionData {
        level: level.to_owned(),
        key,
        origin: [key.0 as f32 * side, key.1 as f32 * side],
        terrain,
        water,
        sea,
        capital_files,
        capitals,
        problems,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capitals::Footprint;

    fn capital(x: f32, y: f32, footprint: Option<Footprint>) -> Capital {
        Capital {
            id: String::new(),
            position: [x, y, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: None,
            slice_name: "a/b".to_owned(),
            variant_name: None,
            slice_asset_id: String::new(),
            footprint,
            file: 0,
            deleted: false,
        }
    }

    fn region(capitals: Vec<Capital>) -> RegionData {
        RegionData {
            level: "world".to_owned(),
            key: (1, 0),
            origin: [64.0, 0.0],
            terrain: Terrain::from_heights(64, vec![5.0; 64 * 64]),
            water: Vec::new(),
            sea: 0.0,
            capital_files: vec!["x/town.capitals.json".to_owned()],
            capitals,
            problems: Vec::new(),
        }
    }

    #[test]
    fn the_smallest_footprint_under_the_point_wins_over_a_nearer_capital() {
        let data = region(vec![
            capital(100.0, 30.0, Some(Footprint::Circle { radius: 20.0 })),
            capital(104.0, 30.0, Some(Footprint::Circle { radius: 6.0 })),
            capital(101.0, 30.0, None),
        ]);
        assert_eq!(
            capital_at(&data.capitals, 101.5, 30.0, 3.0, |_| true),
            Some(1)
        );
        // Outside every footprint: the nearest within reach, or none.
        assert_eq!(
            capital_at(&data.capitals, 100.0, 52.0, 30.0, |_| true),
            Some(0)
        );
        assert_eq!(capital_at(&data.capitals, 100.0, 52.0, 3.0, |_| true), None);
        // Hidden capitals do not count.
        assert_eq!(
            capital_at(&data.capitals, 101.5, 30.0, 3.0, |capital| capital
                .footprint
                .is_none()),
            Some(2)
        );
    }

    #[test]
    fn world_places_map_to_the_region() {
        let data = region(Vec::new());
        assert_eq!(data.to_local(70.0, 3.0), [6.0, 3.0]);
        assert_eq!(data.center(), [96.0, 32.0, 5.0]);
    }
}
