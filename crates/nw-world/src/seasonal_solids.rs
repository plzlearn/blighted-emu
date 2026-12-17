// SPDX-License-Identifier: AGPL-3.0-or-later
//! The seasonal solids of a level: the bodies of its collision file that stand only while a
//! seasonal event's schedule is open (the Winter Convergence decorations and villages of the
//! winter pak), and those that stand only while it is closed (the props the winter pak takes out
//! of the towns, the trees and stones its vegetation edits take away).
//!
//! The game has no switch for the holiday map layers: retail shipped them in the build while the
//! event ran and took them out after it (winter convergence findings 2026-12-17: the 2023 build
//! has the `*_holiday_wc_props` layers, today's has none, and today's `Event_TEMP_Hide_Prop`
//! folders are editor folders with no component). A client sees the decorations while it has the
//! winter pak. The server's collision holds both worlds: [`merge`] compares the collision made
//! with the event's pak and the one made without it, lists the level collision's bodies of each
//! side here and adds those of the plain side it lacks (content-tool `seasonal-solids`). The sims
//! turn off the listed bodies of the side that is not showing (`sim` `world::seasonal_solids`).
//!
//! The file is `seasonal-solids.json` beside the level's collision file; a level with none has
//! no seasonal solids.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use nw_content::layout::{COLLISION, ContentLayout, write_atomic};
use serde::{Deserialize, Serialize};

use crate::collision::{Affine, Body, BodyEntity, Geometry, LevelCollision};

/// The file name, beside the level's collision file.
pub const SEASONAL_SOLIDS_FILE: &str = "seasonal-solids.json";

/// A bad seasonal solids file, or collision files that do not merge.
#[derive(Debug, thiserror::Error)]
pub enum SeasonalSolidsError {
    /// The file cannot be read or written.
    #[error("seasonal solids file {path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The file is not the table.
    #[error("seasonal solids file: {0}")]
    Json(#[from] serde_json::Error),
    /// A geometry does not encode.
    #[error("seasonal solids: a geometry does not encode: {0}")]
    Geometry(String),
}

/// The seasonal solids of one level.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeasonalSolids {
    /// The level folder.
    pub level: String,
    /// How many bodies the collision file has that the lists index: a file of another count
    /// (made again since) does not fit them.
    #[serde(default)]
    pub bodies: usize,
    /// One entry per seasonal event.
    pub events: Vec<SeasonalBodies>,
}

/// The bodies of one seasonal event, by index into the level's collision bodies
/// ([`LevelCollision::bodies`]), each list in increasing order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeasonalBodies {
    /// The `ScheduleData` id that opens the event (`EventWinter`).
    pub schedule: String,
    /// The bodies that stand only while the schedule is open.
    pub open_only: Vec<u32>,
    /// The bodies that stand only while the schedule is closed.
    pub closed_only: Vec<u32>,
}

impl SeasonalBodies {
    /// The bodies that stand not while the schedule is `open`.
    pub fn off_while(&self, open: bool) -> &[u32] {
        if open {
            &self.closed_only
        } else {
            &self.open_only
        }
    }
}

impl SeasonalSolids {
    /// The file of level `level` of `layout`.
    pub fn path(layout: &ContentLayout, level: &str) -> PathBuf {
        layout
            .level_file(COLLISION, level)
            .with_file_name(SEASONAL_SOLIDS_FILE)
    }

    /// The file of level `level` of `layout`; `None` when the level has none.
    ///
    /// # Errors
    ///
    /// Returns [`SeasonalSolidsError`] when the file is there but cannot be read or is not the
    /// table.
    pub fn load(layout: &ContentLayout, level: &str) -> Result<Option<Self>, SeasonalSolidsError> {
        let path = Self::path(layout, level);
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(Some(serde_json::from_str(&text)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(SeasonalSolidsError::Io { path, source }),
        }
    }

    /// Writes it to `path`.
    ///
    /// # Errors
    ///
    /// Returns [`SeasonalSolidsError`] when the file cannot be written.
    pub fn write(&self, path: &Path) -> Result<(), SeasonalSolidsError> {
        write_atomic(path, serde_json::to_string(self)?.as_bytes()).map_err(|source| {
            SeasonalSolidsError::Io {
                path: path.to_owned(),
                source,
            }
        })
    }
}

/// What [`merge`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MergeReport {
    /// Bodies of the level's collision before the merge.
    pub base_bodies: usize,
    /// Bodies only the event's collision has.
    pub event_only: usize,
    /// Bodies only the collision without the event has.
    pub plain_only: usize,
    /// Event-only bodies the level's collision has: they stand only while the schedule is open.
    pub open_only: usize,
    /// Plain-only bodies that stand only while the schedule is closed.
    pub closed_only: usize,
    /// Plain-only bodies the level's collision did not have, added to it.
    pub appended: usize,
    /// Geometries added to the level's collision for them.
    pub added_geometries: usize,
    /// Event-only bodies the level's collision does not have (0 when it was made with the
    /// event's pak).
    pub event_missing: usize,
}

/// The key of a body: its geometry (by its index among the distinct geometries of the three
/// files) and the bits of its place.
type BodyKey = (u32, [[u32; 4]; 3]);

/// The bits of `place`.
fn place_bits(place: &Affine) -> [[u32; 4]; 3] {
    place.map(|row| row.map(f32::to_bits))
}

/// The distinct geometries of the files merged: each one's number, by its encoded bytes.
#[derive(Default)]
struct GeometryNames(HashMap<Vec<u8>, u32>);

impl GeometryNames {
    /// The number of each geometry of `geometries`.
    fn of(&mut self, geometries: &[Geometry]) -> Result<Vec<u32>, SeasonalSolidsError> {
        geometries
            .iter()
            .map(|geometry| {
                let bytes = postcard::to_allocvec(geometry)
                    .map_err(|error| SeasonalSolidsError::Geometry(error.to_string()))?;
                let next = u32::try_from(self.0.len()).unwrap_or(u32::MAX);
                Ok(*self.0.entry(bytes).or_insert(next))
            })
            .collect()
    }
}

/// The key of each body of `collision`, whose geometries have the numbers `names`.
fn body_keys(collision: &LevelCollision, names: &[u32]) -> Vec<BodyKey> {
    collision
        .bodies
        .iter()
        .map(|body| {
            let geometry = names
                .get(body.geometry as usize)
                .copied()
                .unwrap_or(u32::MAX);
            (geometry, place_bits(&body.place))
        })
        .collect()
}

/// How many times each key is in `keys`.
fn counted(keys: &[BodyKey]) -> HashMap<BodyKey, u32> {
    let mut counts = HashMap::new();
    for key in keys {
        *counts.entry(*key).or_insert(0u32) += 1;
    }
    counts
}

/// Takes one of `key` out of `counts`; whether there was one.
fn take(counts: &mut HashMap<BodyKey, u32>, key: &BodyKey) -> bool {
    match counts.get_mut(key) {
        Some(count) if *count > 0 => {
            *count -= 1;
            true
        }
        _ => false,
    }
}

/// The level's collision `base` with the solids of the seasonal event of `schedule` listed:
/// `event` is the collision made from the game paks and the event's pak, `plain` the one made
/// from the game paks alone. A body is the same in two files when its geometry and its place are
/// the same, bit for bit (the files come from the same game data through the same builder).
///
/// The bodies of `event` that `plain` does not have are the event's own: those of `base` stand
/// only while the schedule is open. The bodies of `plain` that `event` does not have are the
/// ones the event's pak takes away: they stand only while it is closed, added to `base` (with
/// their geometries, entity and player-only mark) when it does not have them. Everything else of
/// `base` stays as it is: its deferred slices, mobs' bodies and navigation marks, and bodies that
/// neither file has (added by another tool).
///
/// # Errors
///
/// Returns [`SeasonalSolidsError::Geometry`] when a geometry does not encode.
pub fn merge(
    mut base: LevelCollision,
    event: &LevelCollision,
    plain: &LevelCollision,
    schedule: &str,
) -> Result<(LevelCollision, SeasonalBodies, MergeReport), SeasonalSolidsError> {
    let mut names = GeometryNames::default();
    let base_names = names.of(&base.geometries)?;
    let event_names = names.of(&event.geometries)?;
    let plain_names = names.of(&plain.geometries)?;
    let base_keys = body_keys(&base, &base_names);
    let event_keys = body_keys(event, &event_names);
    let plain_keys = body_keys(plain, &plain_names);
    // The event's own bodies and the plain file's own bodies, counted.
    let mut plain_left = counted(&plain_keys);
    let mut event_only: HashMap<BodyKey, u32> = HashMap::new();
    for key in &event_keys {
        if !take(&mut plain_left, key) {
            *event_only.entry(*key).or_insert(0) += 1;
        }
    }
    let mut plain_only = plain_left;
    plain_only.retain(|_, count| *count > 0);
    let mut report = MergeReport {
        base_bodies: base.bodies.len(),
        event_only: event_only.values().map(|count| *count as usize).sum(),
        plain_only: plain_only.values().map(|count| *count as usize).sum(),
        ..MergeReport::default()
    };
    let mut seasonal = SeasonalBodies {
        schedule: schedule.to_owned(),
        ..SeasonalBodies::default()
    };
    // The plain-only bodies `base` has (a base made without the event's pak).
    let mut plain_in_base = Vec::new();
    for (index, key) in (0u32..).zip(&base_keys) {
        if take(&mut event_only, key) {
            seasonal.open_only.push(index);
        } else if take(&mut plain_only, key) {
            plain_in_base.push(index);
        }
    }
    report.event_missing = event_only.values().map(|count| *count as usize).sum();
    // The base's geometry of each geometry number, to add each missing geometry once.
    let mut base_geometry: HashMap<u32, u32> = HashMap::new();
    for (index, name) in (0u32..).zip(&base_names) {
        base_geometry.entry(*name).or_insert(index);
    }
    let plain_player_only: std::collections::HashSet<u32> =
        plain.player_only.iter().copied().collect();
    let mut appended = Vec::new();
    for (plain_index, (body, key)) in (0u32..).zip(plain.bodies.iter().zip(&plain_keys)) {
        if !take(&mut plain_only, key) {
            continue;
        }
        let geometry = match base_geometry.get(&key.0) {
            Some(geometry) => *geometry,
            None => {
                let geometry = u32::try_from(base.geometries.len()).unwrap_or(u32::MAX);
                base.geometries
                    .push(plain.geometries[body.geometry as usize].clone());
                base_geometry.insert(key.0, geometry);
                report.added_geometries += 1;
                geometry
            }
        };
        let index = u32::try_from(base.bodies.len()).unwrap_or(u32::MAX);
        base.bodies.push(Body {
            geometry,
            place: body.place,
        });
        if let Some(id) = plain.entity_of(plain_index) {
            base.entities.push(BodyEntity { body: index, id });
        }
        if plain_player_only.contains(&plain_index) {
            base.player_only.push(index);
        }
        appended.push(index);
    }
    report.appended = appended.len();
    seasonal.closed_only = plain_in_base;
    seasonal.closed_only.extend(appended);
    report.open_only = seasonal.open_only.len();
    report.closed_only = seasonal.closed_only.len();
    Ok((base, seasonal, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collision::IDENTITY_AFFINE;

    /// A body of geometry `geometry` at `x`.
    fn body_at(geometry: u32, x: f32) -> Body {
        let mut place = IDENTITY_AFFINE;
        place[0][3] = x;
        Body { geometry, place }
    }

    fn cube(half: f32) -> Geometry {
        Geometry::Box {
            half_extents: [half; 3],
        }
    }

    /// The event adds a box at 10 and takes away the sphere at 20; the box at 0 is in all three
    /// files, under other geometry indexes; the base has a body of its own at 30.
    #[test]
    fn the_merge_lists_both_sides_and_keeps_the_base() {
        let event = LevelCollision {
            geometries: vec![cube(2.0), cube(1.0)],
            bodies: vec![body_at(1, 0.0), body_at(0, 10.0)],
            ..LevelCollision::default()
        };
        let base = LevelCollision {
            level: "test".into(),
            geometries: vec![cube(1.0), cube(2.0), cube(5.0)],
            bodies: vec![body_at(0, 0.0), body_at(2, 30.0), body_at(1, 10.0)],
            entities: vec![BodyEntity { body: 2, id: 7 }],
            ..LevelCollision::default()
        };
        let plain = LevelCollision {
            geometries: vec![Geometry::Sphere { radius: 3.0 }, cube(1.0)],
            bodies: vec![body_at(1, 0.0), body_at(0, 20.0)],
            entities: vec![BodyEntity { body: 1, id: 9 }],
            player_only: vec![1],
            ..LevelCollision::default()
        };
        let (merged, seasonal, report) = merge(base, &event, &plain, "EventWinter").expect("merge");
        assert_eq!(merged.bodies.len(), 4);
        assert_eq!(merged.geometries.len(), 4, "the sphere is added once");
        assert_eq!(seasonal.open_only, vec![2], "the box at 10");
        assert_eq!(seasonal.closed_only, vec![3], "the sphere at 20");
        assert_eq!(merged.bodies[3].geometry, 3);
        assert_eq!(merged.bodies[3].place[0][3], 20.0);
        assert_eq!(merged.entity_of(2), Some(7));
        assert_eq!(merged.entity_of(3), Some(9));
        assert_eq!(merged.player_only, vec![3]);
        assert_eq!(seasonal.off_while(true), &[3]);
        assert_eq!(seasonal.off_while(false), &[2]);
        assert_eq!(
            report,
            MergeReport {
                base_bodies: 3,
                event_only: 1,
                plain_only: 1,
                open_only: 1,
                closed_only: 1,
                appended: 1,
                added_geometries: 1,
                event_missing: 0,
            }
        );
    }

    /// A base made without the event: its plain-only body is listed, not added again, and the
    /// event's body it lacks is counted missing.
    #[test]
    fn a_plain_base_keeps_its_own_bodies() {
        let event = LevelCollision {
            geometries: vec![cube(1.0)],
            bodies: vec![body_at(0, 10.0)],
            ..LevelCollision::default()
        };
        let plain = LevelCollision {
            geometries: vec![cube(1.0)],
            bodies: vec![body_at(0, 20.0), body_at(0, 20.0)],
            ..LevelCollision::default()
        };
        let base = plain.clone();
        let (merged, seasonal, report) = merge(base, &event, &plain, "EventWinter").expect("merge");
        assert_eq!(merged.bodies.len(), 2);
        assert!(seasonal.open_only.is_empty());
        assert_eq!(seasonal.closed_only, vec![0, 1]);
        assert_eq!(report.event_missing, 1);
        assert_eq!(report.appended, 0);
    }
}
