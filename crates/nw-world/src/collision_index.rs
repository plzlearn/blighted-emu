// SPDX-License-Identifier: AGPL-3.0-or-later
//! The search structure over a [`LevelCollision`]: a grid of the bodies' ground-plane bounds,
//! and a bounding-volume tree over each mesh's triangles. It answers the floor under a body
//! ([`CollisionIndex::floor_at`]) and the first solid surface on a line
//! ([`CollisionIndex::raycast`]).
//!
//! A query takes the line into each candidate body's own space (the inverse of its place), so a
//! shape is stored once and placed many times; a line's parameter is the same in both spaces.
//!
//! A convex shape and a closed mesh (each edge of its triangles shared by exactly two of them,
//! once each way) are solid: [`CollisionIndex::contains`] holds the points inside them. An open
//! mesh (a deck slab of one face) is only its surface.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use nw_formats::rigid::{Vec3, add, cross, dot, length, scale, sub};

use crate::collision::{
    Affine, Body, Geometry, LevelCollision, NavMark, NavMarkKind, invert, transform_point,
    transform_vector,
};

/// The highest surface above a body's feet that can be its floor, m: the highest obstacle the
/// player's character controller detects as a step (`slices/player.dynamicslice`,
/// `m_stepUpMaxDetectionHeight` 1.3). A higher surface is over its head, not under its feet.
pub const FLOOR_SEARCH_ABOVE_M: f32 = 1.3;
/// The steepest surface a player stands on, degrees: the player capsule's `m_maxSlope` 70
/// (`slices/player.dynamicslice`, the shape component with filter `Player`).
pub const MAX_WALKABLE_SLOPE_DEG: f32 = 70.0;
/// The side of a grid cell, m (our choice: a few bodies per cell in the open world's towns).
const CELL_M: f32 = 32.0;
/// Triangles in a tree leaf (our choice).
const LEAF_TRIANGLES: usize = 4;
/// Corners of a box.
const BOX_CORNERS: u32 = 8;
/// Axes of space.
const AXES: usize = 3;
/// Axes of the ground plane (x, y).
const GROUND_AXES: usize = 2;
/// The index of the up axis.
const UP: usize = 2;
/// Sides of the ring that stands for a round shape (sphere, capsule, cylinder) in the triangles
/// of [`CollisionIndex::triangles_in`] (our choice: a low-poly view).
const ROUND_SIDES: u32 = 8;
/// A convex corner is on a face when it is this near the face's plane, m (our choice: well
/// under the millimetre of the asset data, as the hull check of `collision`).
const FACE_TOLERANCE_M: f32 = 1e-3;
/// The direction of the line that counts a closed mesh's faces above a point (a little off the
/// vertical, so that it misses the edges of a grid of faces; our choice).
const PARITY_DIRECTION: Vec3 = [0.000_37, 0.000_71, 1.0];
/// A floor this near the feet is the floor they stand on, m (our choice: under a step).
const ON_TOP_M: f32 = 0.1;
/// How far to each side [`CollisionIndex::floor_at`] looks when no floor is right under the
/// feet, m. Inferred: the boss room of `nw_ori_er_questliang` has cracks 0.05-0.15 m wide
/// between floor pieces that meet edge to edge (x 1039.50 and y 940.00, floor 129.90 on both
/// sides), and 28 retail player places stand on them (`99f_msq_er_fightliang` 254.042 s at
/// 1039.52 949.03 129.99; `MSQ19-lv65` 1735.406 s; `Playthrough_Part_07` 1058.691 s). The
/// player capsule has a radius, so it stands on both sides of such a crack.
const SEAM_REACH_M: f32 = 0.1;
/// How far below the feet a floor beside them may lie to count over a crack, m. Inferred: the
/// floors on both sides of the Liang cracks lie 0.01-0.1 m under the retail feet; a floor far
/// down beside a true hole is no crack's side.
const SEAM_DROP_M: f32 = 0.5;
/// The places beside the feet that [`CollisionIndex::floor_at`] tries over a crack.
const SEAM_STEPS: [(f32, f32); 4] = [
    (SEAM_REACH_M, 0.0),
    (-SEAM_REACH_M, 0.0),
    (0.0, SEAM_REACH_M),
    (0.0, -SEAM_REACH_M),
];

/// An axis-aligned box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    min: Vec3,
    max: Vec3,
}

impl Bounds {
    const EMPTY: Self = Self {
        min: [f32::INFINITY; AXES],
        max: [f32::NEG_INFINITY; AXES],
    };

    /// Whether `point` is in the box (its faces count as in).
    #[must_use]
    pub fn holds(&self, point: Vec3) -> bool {
        (0..AXES).all(|axis| point[axis] >= self.min[axis] && point[axis] <= self.max[axis])
    }

    /// Whether the box covers a finite part of the ground plane (an empty box covers none).
    fn spans_ground(&self) -> bool {
        (0..GROUND_AXES).all(|axis| {
            self.min[axis].is_finite()
                && self.max[axis].is_finite()
                && self.min[axis] <= self.max[axis]
        })
    }

    /// Whether the two boxes share a point.
    fn meets(&self, other: &Self) -> bool {
        (0..AXES).all(|axis| self.min[axis] <= other.max[axis] && self.max[axis] >= other.min[axis])
    }

    fn grow(&mut self, point: Vec3) {
        for ((min, max), value) in self.min.iter_mut().zip(&mut self.max).zip(point) {
            *min = min.min(value);
            *max = max.max(value);
        }
    }

    fn join(mut self, other: &Self) -> Self {
        self.grow(other.min);
        self.grow(other.max);
        self
    }

    /// The bounds of this box after `place`.
    fn placed(&self, place: &Affine) -> Self {
        let mut out = Self::EMPTY;
        for corner in 0..BOX_CORNERS {
            let pick = |axis: usize| {
                if corner & (1 << axis) == 0 {
                    self.min[axis]
                } else {
                    self.max[axis]
                }
            };
            out.grow(transform_point(place, [pick(0), pick(1), pick(2)]));
        }
        out
    }

    /// The part `[enter, leave]` of the line `origin + t * direction`, `t` in `[0, length]`,
    /// inside the box, or `None`.
    fn clip(&self, origin: Vec3, direction: Vec3, length: f32) -> Option<(f32, f32)> {
        let (mut enter, mut leave) = (0.0_f32, length);
        for axis in 0..AXES {
            if direction[axis] == 0.0 {
                if origin[axis] < self.min[axis] || origin[axis] > self.max[axis] {
                    return None;
                }
                continue;
            }
            let inverse = direction[axis].recip();
            let a = (self.min[axis] - origin[axis]) * inverse;
            let b = (self.max[axis] - origin[axis]) * inverse;
            enter = enter.max(a.min(b));
            leave = leave.min(a.max(b));
            if enter > leave {
                return None;
            }
        }
        Some((enter, leave))
    }
}

/// A node of a mesh's tree: its bounds and either two children (`count` 0, children at
/// `first` and `first + 1`) or `count` triangles from `first` of the tree's order.
#[derive(Debug, Clone, Copy)]
struct Node {
    bounds: Bounds,
    first: u32,
    count: u32,
}

/// The bounding-volume tree of one mesh.
#[derive(Debug, Clone)]
struct MeshTree {
    nodes: Vec<Node>,
    /// Triangle indices in tree order.
    order: Vec<u32>,
}

/// A surface a line meets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RayHit {
    /// Where, in the world.
    pub point: Vec3,
    /// The surface's outward unit normal in the world.
    pub normal: Vec3,
    /// How far along the line, as a share of its length (0 at its start, 1 at its end).
    pub share: f32,
    /// The GDE id of the level entity whose body it is ([`crate::collision::BodyEntity`]);
    /// `None` for a body of no entity.
    pub entity: Option<u64>,
}

/// A solid near a capsule ([`CollisionIndex::capsule_contacts`]): the nearest point of one of
/// its faces to the capsule's middle line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CapsuleContact {
    /// The point of the solid nearest the middle line, in the world.
    pub point: Vec3,
    /// The unit vector from that point to the nearest point of the middle line: the way the
    /// solid pushes the capsule.
    pub normal: Vec3,
    /// How far the capsule's surface is from the solid, m: negative where the solid is inside
    /// the capsule.
    pub gap_m: f32,
    /// The unit normal of the solid's face at the point, turned to the capsule's side (a round
    /// shape's is [`Self::normal`]): a face that faces up at least the steepest walkable slope
    /// is a floor, not a side.
    pub face: Vec3,
    /// Whether the solid is a character's body (a player's or a mob's) rather than the
    /// level's; the level's contacts are not.
    pub of_character: bool,
}

/// What a line meets in one shape: the parameter and the outward normal in the shape's space.
#[derive(Debug, Clone, Copy)]
struct LocalHit {
    t: f32,
    normal: Vec3,
}

/// Which surfaces a query takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Faces {
    /// Only surfaces the line enters from outside (a floor seen from above).
    Entering,
    /// Every surface (a wall in either direction).
    Both,
}

/// A body with its bounds and the level entity that places it.
#[derive(Debug, Clone, Copy)]
struct PlacedBody {
    body: Body,
    bounds: Bounds,
    entity: Option<u64>,
    /// Its index among the bodies the index was made from ([`CollisionIndex::floor_body_at`]).
    source: u32,
}

/// The first and last cell of a box along one axis of a [`BoxGrid`].
type CellRange = (usize, usize);

/// A grid of boxes over the ground plane: each cell holds the boxes that reach it, by their
/// index in the list it was made from.
#[derive(Debug, Clone, Default)]
pub struct BoxGrid {
    origin: [f32; 2],
    columns: usize,
    rows: usize,
    /// For each cell, where its boxes start in `items` (one more entry than cells).
    starts: Vec<u32>,
    items: Vec<u32>,
}

impl BoxGrid {
    /// The grid of the boxes of `items`; an item whose box covers no part of the ground plane
    /// is in no cell.
    pub fn of<T>(items: &[T], bounds_of: impl Fn(&T) -> &Bounds) -> Self {
        let boxes = || {
            items
                .iter()
                .map(&bounds_of)
                .enumerate()
                .filter(|(_, bounds)| bounds.spans_ground())
        };
        let mut all = Bounds::EMPTY;
        for (_, bounds) in boxes() {
            all = all.join(bounds);
        }
        if !all.spans_ground() {
            return Self::default();
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "cells of a level of a few thousand metres"
        )]
        let cells = |low: f32, high: f32| (((high - low) / CELL_M).floor() as usize) + 1;
        let mut grid = Self {
            origin: [all.min[0], all.min[1]],
            columns: cells(all.min[0], all.max[0]),
            rows: cells(all.min[1], all.max[1]),
            starts: Vec::new(),
            items: Vec::new(),
        };
        let cell_count = grid.columns * grid.rows;
        let ranges: Vec<(usize, CellRange, CellRange)> = boxes()
            .map(|(index, bounds)| {
                (
                    index,
                    grid.cell_range(bounds.min[0], bounds.max[0], grid.origin[0], grid.columns),
                    grid.cell_range(bounds.min[1], bounds.max[1], grid.origin[1], grid.rows),
                )
            })
            .collect();
        let mut counts = vec![0_u32; cell_count + 1];
        for (_, (first_column, last_column), (first_row, last_row)) in &ranges {
            for row in *first_row..=*last_row {
                for column in *first_column..=*last_column {
                    counts[row * grid.columns + column + 1] += 1;
                }
            }
        }
        for cell in 0..cell_count {
            counts[cell + 1] += counts[cell];
        }
        let mut next = counts.clone();
        let mut cell_items = vec![0_u32; counts[cell_count] as usize];
        for (index, (first_column, last_column), (first_row, last_row)) in &ranges {
            for row in *first_row..=*last_row {
                for column in *first_column..=*last_column {
                    let cell = row * grid.columns + column;
                    cell_items[next[cell] as usize] = small_index(*index);
                    next[cell] += 1;
                }
            }
        }
        grid.starts = counts;
        grid.items = cell_items;
        grid
    }

    /// The boxes that reach the cell of the ground point (`x`, `y`), by index: every box that
    /// holds a point above or below it is there; none when the point is outside the grid.
    #[must_use]
    pub fn at(&self, x: f32, y: f32) -> &[u32] {
        self.cell_of(x, y)
            .map_or(&[], |(column, row)| self.bodies_in(column, row))
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "cells of a level of a few thousand metres"
    )]
    fn cell_of(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        let column = ((x - self.origin[0]) / CELL_M).floor();
        let row = ((y - self.origin[1]) / CELL_M).floor();
        (column >= 0.0
            && row >= 0.0
            && (column as usize) < self.columns
            && (row as usize) < self.rows)
            .then_some((column as usize, row as usize))
    }

    fn cell_range(&self, low: f32, high: f32, origin: f32, cells: usize) -> CellRange {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "cells of a level of a few thousand metres"
        )]
        let index =
            |value: f32| (((value - origin) / CELL_M).floor().max(0.0) as usize).min(cells - 1);
        (index(low), index(high))
    }

    /// The first cell (column, row) of `bounds`: the grid holds a body in every cell from there
    /// to the cell of its far corner.
    fn first_cell(&self, bounds: &Bounds) -> (usize, usize) {
        let column = self.cell_range(bounds.min[0], bounds.min[0], self.origin[0], self.columns);
        let row = self.cell_range(bounds.min[1], bounds.min[1], self.origin[1], self.rows);
        (column.0, row.0)
    }

    fn bodies_in(&self, column: usize, row: usize) -> &[u32] {
        let cell = row * self.columns + column;
        let (start, end) = (self.starts[cell] as usize, self.starts[cell + 1] as usize);
        &self.items[start..end]
    }
}

/// A level's shapes with their bounds and trees, shared by the indexes over its bodies.
#[derive(Debug, Default)]
struct Shapes {
    geometries: Vec<Geometry>,
    local_bounds: Vec<Bounds>,
    trees: Vec<Option<MeshTree>>,
    /// Each mesh is closed (a solid); `false` for the other kinds.
    closed: Vec<bool>,
}

/// Placed shapes as world-space triangles, for a view of the level.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorldTriangles {
    /// The corners, in world metres.
    pub points: Vec<Vec3>,
    /// The corners of each triangle, as indices into `points`.
    pub triangles: Vec<[u32; 3]>,
    /// False when the triangle limit left bodies out.
    pub complete: bool,
}

/// The searchable collision of a level.
#[derive(Debug, Clone, Default)]
pub struct CollisionIndex {
    shapes: Arc<Shapes>,
    bodies: Vec<PlacedBody>,
    grid: BoxGrid,
    /// Per body, whether it is off ([`Self::set_off`]): no query meets it. Shared by the
    /// clones of the index.
    off: Arc<[AtomicBool]>,
}

impl CollisionIndex {
    /// The index of `collision`, each body with its level entity. A body whose geometry index is
    /// out of range or whose place cannot be inverted is left out.
    pub fn new(collision: LevelCollision) -> Self {
        let entities: Vec<Option<u64>> = (0u32..)
            .take(collision.bodies.len())
            .map(|body| collision.entity_of(body))
            .collect();
        let LevelCollision {
            geometries, bodies, ..
        } = collision;
        let shapes = Shapes {
            local_bounds: geometries.iter().map(geometry_bounds).collect(),
            trees: geometries.iter().map(mesh_tree).collect(),
            closed: geometries.iter().map(is_closed_mesh).collect(),
            geometries,
        };
        Self::over(Arc::new(shapes), bodies.into_iter().zip(entities))
    }

    /// The number of closed meshes among the shapes.
    pub fn closed_mesh_count(&self) -> usize {
        self.shapes.closed.iter().filter(|closed| **closed).count()
    }

    /// Whether `point` is inside a solid body: a box, sphere, capsule, cylinder, convex hull or
    /// closed mesh (an open mesh holds no inside).
    pub fn contains(&self, point: Vec3) -> bool {
        let Some((column, row)) = self.grid.cell_of(point[0], point[1]) else {
            return false;
        };
        self.live_in(column, row).any(|index| {
            let placed = &self.bodies[index as usize];
            let bounds = &placed.bounds;
            (0..AXES).all(|axis| (bounds.min[axis]..=bounds.max[axis]).contains(&point[axis]))
                && self.body_contains(placed, point)
        })
    }

    /// Whether `point` is inside the solid of `placed`.
    fn body_contains(&self, placed: &PlacedBody, point: Vec3) -> bool {
        let Some(inverse) = invert(&placed.body.place) else {
            return false;
        };
        let local = transform_point(&inverse, point);
        let index = placed.body.geometry as usize;
        match self.shapes.geometries.get(index) {
            Some(Geometry::Mesh { points, triangles }) => {
                let (Some(true), Some(Some(tree))) =
                    (self.shapes.closed.get(index), self.shapes.trees.get(index))
                else {
                    return false;
                };
                let reach = Cell::new(f32::INFINITY);
                let mut crossings = 0_u32;
                mesh_hits(
                    tree,
                    points,
                    triangles,
                    local,
                    PARITY_DIRECTION,
                    &reach,
                    Faces::Both,
                    &mut |hit| {
                        if hit.t > 0.0 {
                            crossings += 1;
                        }
                    },
                );
                crossings % 2 == 1
            }
            Some(geometry) => shape_contains(geometry, local),
            None => false,
        }
    }

    /// An index over other `bodies` of this index's level, sharing its shapes (the solids of a
    /// deferred slice the server shows).
    pub fn with_bodies(&self, bodies: Vec<Body>) -> Self {
        Self::over(
            Arc::clone(&self.shapes),
            bodies.into_iter().map(|body| (body, None)),
        )
    }

    /// The index of `bodies` (each with its level entity) over `shapes`.
    fn over(shapes: Arc<Shapes>, bodies: impl Iterator<Item = (Body, Option<u64>)>) -> Self {
        let bodies: Vec<PlacedBody> = (0u32..)
            .zip(bodies)
            .filter(|(_, (body, _))| invert(&body.place).is_some())
            .filter_map(|(source, (body, entity))| {
                let bounds = shapes
                    .local_bounds
                    .get(body.geometry as usize)?
                    .placed(&body.place);
                Some(PlacedBody {
                    body,
                    bounds,
                    entity,
                    source,
                })
            })
            .collect();
        let grid = BoxGrid::of(&bodies, |placed| &placed.bounds);
        let off = bodies.iter().map(|_| AtomicBool::new(false)).collect();
        Self {
            shapes,
            bodies,
            grid,
            off,
        }
    }

    /// The bodies that reach the cell (`column`, `row`), by index, but those that are off.
    fn live_in(&self, column: usize, row: usize) -> impl Iterator<Item = u32> + '_ {
        self.grid
            .bodies_in(column, row)
            .iter()
            .copied()
            .filter(|index| !self.is_off(*index))
    }

    /// Whether body `index` is off ([`Self::set_off`]).
    fn is_off(&self, index: u32) -> bool {
        self.off
            .get(index as usize)
            .is_some_and(|off| off.load(Ordering::Relaxed))
    }

    /// Turns body `index` (an index of [`Self::bodies_placed_at`]) off or on again: while it is
    /// off, no query of this index or of its clones meets it (a gathered tree's trunk).
    pub fn set_off(&self, index: u32, off: bool) {
        if let Some(flag) = self.off.get(index as usize) {
            flag.store(off, Ordering::Relaxed);
        }
    }

    /// The index ([`Self::set_off`]) of body `source` of the bodies the index was made from (an
    /// index of [`LevelCollision::bodies`] for [`Self::new`]); `None` for a body it left out.
    pub fn index_of_source(&self, source: u32) -> Option<u32> {
        self.bodies
            .binary_search_by_key(&source, |placed| placed.source)
            .ok()
            .and_then(|index| u32::try_from(index).ok())
    }

    /// The bodies, by index, whose own origin stands at most `across_m` across and `rise_m`
    /// up or down from `at`: those that a level entity placed there (a tree's trunk, an ore's
    /// boulder, placed at its gatherable point).
    pub fn bodies_placed_at(&self, at: Vec3, across_m: f32, rise_m: f32) -> Vec<u32> {
        if self.grid.columns == 0 || self.grid.rows == 0 {
            return Vec::new();
        }
        let (first_column, last_column) = self.grid.cell_range(
            at[0] - across_m,
            at[0] + across_m,
            self.grid.origin[0],
            self.grid.columns,
        );
        let (first_row, last_row) = self.grid.cell_range(
            at[1] - across_m,
            at[1] + across_m,
            self.grid.origin[1],
            self.grid.rows,
        );
        let mut found: Vec<u32> = (first_row..=last_row)
            .flat_map(|row| {
                (first_column..=last_column)
                    .flat_map(move |column| self.grid.bodies_in(column, row).iter().copied())
            })
            .filter(|index| {
                let place = &self.bodies[*index as usize].body.place;
                let origin = [place[0][3], place[1][3], place[2][3]];
                (origin[0] - at[0]).hypot(origin[1] - at[1]) <= across_m
                    && (origin[2] - at[2]).abs() <= rise_m
            })
            .collect();
        found.sort_unstable();
        found.dedup();
        found
    }

    /// The number of placed bodies.
    pub fn body_count(&self) -> usize {
        self.bodies.len()
    }

    /// The number of shapes.
    pub fn geometry_count(&self) -> usize {
        self.shapes.geometries.len()
    }

    /// The bytes the index holds (shapes, trees, bodies and grid), for the size report.
    pub fn memory_bytes(&self) -> usize {
        let geometry: usize = self
            .shapes
            .geometries
            .iter()
            .map(|geometry| match geometry {
                Geometry::Mesh { points, triangles } => {
                    size_of_val(points.as_slice()) + size_of_val(triangles.as_slice())
                }
                Geometry::Convex { points, planes } => {
                    size_of_val(points.as_slice()) + size_of_val(planes.as_slice())
                }
                _ => 0,
            })
            .sum::<usize>()
            + size_of_val(self.shapes.geometries.as_slice())
            + size_of_val(self.shapes.local_bounds.as_slice());
        let trees: usize = self
            .shapes
            .trees
            .iter()
            .flatten()
            .map(|tree| size_of_val(tree.nodes.as_slice()) + size_of_val(tree.order.as_slice()))
            .sum();
        geometry
            + trees
            + size_of_val(self.bodies.as_slice())
            + size_of_val(self.grid.starts.as_slice())
            + size_of_val(self.grid.items.as_slice())
    }

    /// The bodies whose ground-plane bounds meet the box from `min` to `max` (x, y), as
    /// world-space triangles, at most `max_triangles` of them, the largest bodies first. A round
    /// shape is a ring of [`ROUND_SIDES`] sides; a body that does not fit whole under the limit
    /// is left out, and the answer is then not complete.
    pub fn triangles_in(
        &self,
        min: [f32; 2],
        max: [f32; 2],
        max_triangles: usize,
    ) -> WorldTriangles {
        let mut out = WorldTriangles {
            complete: true,
            ..WorldTriangles::default()
        };
        if self.grid.columns == 0 || self.grid.rows == 0 || min[0] > max[0] || min[1] > max[1] {
            return out;
        }
        let (first_column, last_column) =
            self.grid
                .cell_range(min[0], max[0], self.grid.origin[0], self.grid.columns);
        let (first_row, last_row) =
            self.grid
                .cell_range(min[1], max[1], self.grid.origin[1], self.grid.rows);
        let mut seen = HashSet::new();
        let mut found: Vec<&PlacedBody> = Vec::new();
        for row in first_row..=last_row {
            for column in first_column..=last_column {
                for index in self.live_in(column, row) {
                    let placed = &self.bodies[index as usize];
                    let meets = (0..2).all(|axis| {
                        placed.bounds.min[axis] <= max[axis] && placed.bounds.max[axis] >= min[axis]
                    });
                    if meets && seen.insert(index) {
                        found.push(placed);
                    }
                }
            }
        }
        let size = |placed: &PlacedBody| length(sub(placed.bounds.max, placed.bounds.min));
        found.sort_by(|a, b| size(b).total_cmp(&size(a)));
        for placed in found {
            let Some(geometry) = self.shapes.geometries.get(placed.body.geometry as usize) else {
                continue;
            };
            let (points, triangles) = local_triangles(geometry);
            if out.triangles.len() + triangles.len() > max_triangles {
                out.complete = false;
                continue;
            }
            let base = small_index(out.points.len());
            out.points.extend(
                points
                    .iter()
                    .map(|&point| transform_point(&placed.body.place, point)),
            );
            out.triangles.extend(
                triangles
                    .iter()
                    .map(|triangle| triangle.map(|corner| corner + base)),
            );
        }
        out
    }

    /// The height of the floor under a body whose feet are at (`x`, `y`, `z`): the highest
    /// surface at most [`FLOOR_SEARCH_ABOVE_M`] above the feet that faces up at most
    /// [`MAX_WALKABLE_SLOPE_DEG`] from level, or `None` where no solid is under it. Over a
    /// crack between floor pieces (no floor at all right under the feet), the highest floor
    /// [`SEAM_REACH_M`] to a side and at most [`SEAM_DROP_M`] under the feet.
    pub fn floor_at(&self, x: f32, y: f32, z: f32) -> Option<f32> {
        let floor_under = |x, y| self.floor_body_at(x, y, z).map(|(floor, _)| floor);
        floor_under(x, y).or_else(|| {
            SEAM_STEPS
                .iter()
                .filter_map(|(dx, dy)| floor_under(x + dx, y + dy))
                .filter(|floor| z - floor <= SEAM_DROP_M)
                .reduce(f32::max)
        })
    }

    /// The floor right under feet at (`x`, `y`, `z`) ([`Self::floor_at`] without the crack
    /// rule) and the body whose top it is, by its index among the bodies the index was made
    /// from (the census of the walk map tools names the body under or over a retail mob's feet).
    pub fn floor_body_at(&self, x: f32, y: f32, z: f32) -> Option<(f32, u32)> {
        let (column, row) = self.grid.cell_of(x, y)?;
        let top = z + FLOOR_SEARCH_ABOVE_M;
        let min_up = MAX_WALKABLE_SLOPE_DEG.to_radians().cos();
        let mut best: Option<(f32, u32)> = None;
        for index in self.live_in(column, row) {
            let placed = &self.bodies[index as usize];
            let bounds = &placed.bounds;
            if x < bounds.min[0]
                || x > bounds.max[0]
                || y < bounds.min[1]
                || y > bounds.max[1]
                || bounds.min[UP] > top
                || best.is_some_and(|(floor, _)| bounds.max[UP] <= floor)
            {
                continue;
            }
            let length = top - bounds.min[UP];
            let reach = best.map_or(length, |(floor, _)| top - floor);
            let origin = [x, y, top];
            let down = [0.0, 0.0, -1.0];
            let hits =
                self.hits_in_body(placed, origin, down, reach, Faces::Entering, Some(min_up));
            for (t, normal) in hits {
                if normal[UP] >= min_up && best.is_none_or(|(floor, _)| top - t > floor) {
                    best = Some((top - t, placed.source));
                }
            }
        }
        best
    }

    /// The feet of a body whose round bottom, a sphere of radius `radius`, rests on the
    /// structures over (`x`, `y`): let down from above, the sphere's lowest point where it first
    /// touches a surface, at most [`FLOOR_SEARCH_ABOVE_M`] over the feet `z`; or `None` where no
    /// surface is under it. It touches a face that faces up at most [`MAX_WALKABLE_SLOPE_DEG`]
    /// from level, or an edge or a corner of one, where the contact pushes it up as steeply at
    /// most; a rest on an edge or a corner counts only with its feet at most `tops.rim_feet` and
    /// that rim at most `tops.rim`. A round primitive (sphere, capsule, cylinder) gives the floor
    /// right under the centre ([`Self::floor_body_at`]'s).
    ///
    /// Observed (recheck 2026-12-11, 60 retail open world ledgers, 71,811 own places, tool
    /// `floorat` of the walk map tools): retail's own place stands over our floor right under
    /// the feet by as much as a sphere of the player capsule's radius rises there: binned by that
    /// rise, the median of the place over the line floor goes from +0.03 m (no rise) to +0.13 m
    /// (rise 0.10 to 0.15 m) and +0.42 m (rise 0.25 to 1 m) on structures, while the place over
    /// the rest of the round bottom stays at +0.01 to +0.03 m in every bin (on the terrain, the
    /// mounted places and the client's own stairs on a horse alike: patched client trace
    /// 2026-12-11 21:33:17 to 21:33:19, 0.10 to 0.11 m over the line floor, 0.00 to 0.01 m over
    /// the round bottom's rest). The character controller's capsule rests its round bottom on
    /// the floor: on a slope and on a stair's nose it stands higher than the floor under its
    /// centre.
    ///
    /// Observed (live 2026-12-11 21:09:55.9 to 21:09:56.1, patched client trace, a house roof
    /// at 10074.8, 9144.6): beside a ledge 0.7 m over the roof, 0.2 to 0.4 m from the centre,
    /// the client stood 0.07 to 0.21 m over the floor under its centre; a rest on the ledge's
    /// edge would put its feet 0.43 to 0.58 m higher. The capsule's side meets such a rim; its
    /// bottom does not rest on it. Observed (live 2026-12-03 17:33:04, a loot crate
    /// 0.50 m high): strafing along it the client stayed on the ground; a rest on its top edge,
    /// over the centre of the capsule's bottom sphere at the feet, would put the feet 0.26 m up.
    /// Such a rim meets the sphere's upper half, which a floor does not. Observed (the 71,811
    /// retail places above): with these two rules no place matches the rest worse than with the
    /// first alone, and 6 more match it within 0.08 m; a cap on the rests on faces too lost 137
    /// matching places. The caller gives the tops ([`RestTops`]).
    pub fn round_floor_at(
        &self,
        x: f32,
        y: f32,
        z: f32,
        radius: f32,
        tops: RestTops,
    ) -> Option<f32> {
        if self.grid.columns == 0 || self.grid.rows == 0 {
            return None;
        }
        let search_top = z + FLOOR_SEARCH_ABOVE_M;
        let top = search_top;
        let min_up = MAX_WALKABLE_SLOPE_DEG.to_radians().cos();
        let (first_column, last_column) = self.grid.cell_range(
            x - radius,
            x + radius,
            self.grid.origin[0],
            self.grid.columns,
        );
        let (first_row, last_row) =
            self.grid
                .cell_range(y - radius, y + radius, self.grid.origin[1], self.grid.rows);
        let mut candidates: Vec<u32> = (first_row..=last_row)
            .flat_map(|row| {
                (first_column..=last_column).flat_map(move |column| self.live_in(column, row))
            })
            .collect();
        candidates.sort_unstable();
        candidates.dedup();
        let mut best: Option<f32> = None;
        for index in candidates {
            let placed = &self.bodies[index as usize];
            let bounds = &placed.bounds;
            if x + radius < bounds.min[0]
                || x - radius > bounds.max[0]
                || y + radius < bounds.min[1]
                || y - radius > bounds.max[1]
                || bounds.min[UP] > top
                || best.is_some_and(|floor| bounds.max[UP] <= floor)
            {
                continue;
            }
            if let Some(feet) = self.round_rest_on_body(placed, [x, y], radius, (top, tops), min_up)
                && best.is_none_or(|floor| feet > floor)
            {
                best = Some(feet);
            }
        }
        best
    }

    /// The highest rest of a round bottom of radius `radius` over `centre` on the body `placed`
    /// ([`Self::round_floor_at`]), its feet at most `top`, on a rim under `tops`.
    fn round_rest_on_body(
        &self,
        placed: &PlacedBody,
        centre: [f32; GROUND_AXES],
        radius: f32,
        (top, tops): (f32, RestTops),
        min_up: f32,
    ) -> Option<f32> {
        let inverse = invert(&placed.body.place)?;
        let geometry = self.shapes.geometries.get(placed.body.geometry as usize)?;
        let mut best: Option<f32> = None;
        let mut touch = |corners: [Vec3; 3]| {
            let normal = world_normal(
                &inverse,
                cross(sub(corners[1], corners[0]), sub(corners[2], corners[0])),
            );
            if normal[UP] < min_up {
                return;
            }
            let world = corners.map(|corner| transform_point(&placed.body.place, corner));
            if let Some(feet) = triangle_rest(world, normal, centre, radius, min_up, (top, tops))
                && best.is_none_or(|floor| feet > floor)
            {
                best = Some(feet);
            }
        };
        match geometry {
            Geometry::Mesh { points, triangles } => {
                let Some(Some(tree)) = self.shapes.trees.get(placed.body.geometry as usize) else {
                    return None;
                };
                let column = Bounds {
                    min: [
                        centre[0] - radius,
                        centre[1] - radius,
                        placed.bounds.min[UP],
                    ],
                    max: [centre[0] + radius, centre[1] + radius, top + radius],
                };
                let local = column.placed(&inverse);
                for triangle in tree_triangles_in(tree, &local) {
                    touch(triangles[triangle as usize].map(|corner| points[corner as usize]));
                }
            }
            Geometry::Box { .. } | Geometry::Convex { .. } => {
                let (points, triangles) = local_triangles(geometry);
                for triangle in triangles {
                    touch(triangle.map(|corner| points[corner as usize]));
                }
            }
            Geometry::Sphere { .. } | Geometry::Capsule { .. } | Geometry::Cylinder { .. } => {
                let origin = [centre[0], centre[1], top];
                let reach = top - placed.bounds.min[UP];
                let hits = self.hits_in_body(
                    placed,
                    origin,
                    [0.0, 0.0, -1.0],
                    reach,
                    Faces::Entering,
                    Some(min_up),
                );
                best = hits
                    .into_iter()
                    .filter(|(_, normal)| normal[UP] >= min_up)
                    .map(|(t, _)| top - t)
                    .reduce(f32::max);
            }
        }
        best
    }

    /// The first solid surface on the line from `from` to `to`, either side of it.
    pub fn raycast(&self, from: Vec3, to: Vec3) -> Option<RayHit> {
        self.first_hit(from, to, Faces::Both)
    }

    /// The first solid surface the line from `from` to `to` enters from outside: a line that
    /// starts inside a solid meets none of that solid's faces on its way out.
    pub fn entering_hit(&self, from: Vec3, to: Vec3) -> Option<RayHit> {
        self.first_hit(from, to, Faces::Entering)
    }

    /// Every face of the solids within `reach` of the capsule of radius `radius` around the
    /// middle line from `from` to `to`: for each face (a mesh's or a box's triangle, a convex
    /// solid's face, a cylinder's side as [`ROUND_SIDES`] faces) and each sphere and capsule, its
    /// point nearest the middle line ([`CapsuleContact`]), added to `contacts`. The answer of a
    /// character controller's shape cast: the planes a capsule slides along.
    pub fn capsule_contacts(
        &self,
        [from, to]: [Vec3; 2],
        radius: f32,
        reach: f32,
        contacts: &mut Vec<CapsuleContact>,
    ) {
        if self.grid.columns == 0 || self.grid.rows == 0 {
            return;
        }
        let near = radius + reach;
        let around = Bounds {
            min: [0, 1, 2].map(|axis| from[axis].min(to[axis]) - near),
            max: [0, 1, 2].map(|axis| from[axis].max(to[axis]) + near),
        };
        let (first_column, last_column) = self.grid.cell_range(
            around.min[0],
            around.max[0],
            self.grid.origin[0],
            self.grid.columns,
        );
        let (first_row, last_row) = self.grid.cell_range(
            around.min[1],
            around.max[1],
            self.grid.origin[1],
            self.grid.rows,
        );
        let one_cell = first_column == last_column && first_row == last_row;
        for row in first_row..=last_row {
            for column in first_column..=last_column {
                for index in self.live_in(column, row) {
                    let placed = &self.bodies[index as usize];
                    if !placed.bounds.meets(&around) {
                        continue;
                    }
                    if !one_cell {
                        let (body_column, body_row) = self.grid.first_cell(&placed.bounds);
                        if column != body_column.max(first_column) || row != body_row.max(first_row)
                        {
                            continue;
                        }
                    }
                    self.body_contacts(placed, [from, to], radius, &around, contacts);
                }
            }
        }
        contacts.retain(|contact| contact.gap_m <= reach);
    }

    /// The contacts of [`Self::capsule_contacts`] with the solid of `placed`, whose faces are
    /// looked for in the box `around`.
    fn body_contacts(
        &self,
        placed: &PlacedBody,
        line: [Vec3; 2],
        radius: f32,
        around: &Bounds,
        contacts: &mut Vec<CapsuleContact>,
    ) {
        let index = placed.body.geometry as usize;
        let place = &placed.body.place;
        let Some(geometry) = self.shapes.geometries.get(index) else {
            return;
        };
        let faces = |points: &[Vec3], triangle: [u32; 3]| {
            let corners = triangle.map(|corner| transform_point(place, points[corner as usize]));
            triangle_contact(corners, line, radius)
        };
        match geometry {
            Geometry::Mesh { points, triangles } => {
                let Some(Some(tree)) = self.shapes.trees.get(index) else {
                    return;
                };
                let Some(inverse) = invert(place) else {
                    return;
                };
                let local = around.placed(&inverse);
                contacts.extend(
                    tree_triangles_in(tree, &local)
                        .into_iter()
                        .filter_map(|triangle| triangles.get(triangle as usize))
                        .filter(|corners| {
                            corners
                                .iter()
                                .all(|&corner| usize::from(corner) < points.len())
                        })
                        .filter_map(|corners| faces(points, corners.map(u32::from))),
                );
            }
            Geometry::Sphere { radius: own } => {
                let centre = transform_point(place, [0.0; AXES]);
                contacts.extend(round_contact(
                    [centre, centre],
                    own * place_scale(place),
                    line,
                    radius,
                ));
            }
            Geometry::Capsule {
                from,
                to,
                radius: own,
            } => {
                let ends = [transform_point(place, *from), transform_point(place, *to)];
                contacts.extend(round_contact(ends, own * place_scale(place), line, radius));
            }
            Geometry::Box { .. } | Geometry::Cylinder { .. } | Geometry::Convex { .. } => {
                let (points, triangles) = local_triangles(geometry);
                contacts.extend(
                    triangles
                        .into_iter()
                        .filter_map(|triangle| faces(&points, triangle)),
                );
            }
        }
    }

    /// The first surface of `faces` on the line from `from` to `to`.
    fn first_hit(&self, from: Vec3, to: Vec3, faces: Faces) -> Option<RayHit> {
        let direction = sub(to, from);
        let length = dot(direction, direction).sqrt();
        if length <= f32::EPSILON {
            return None;
        }
        let unit = scale(direction, length.recip());
        let low = [from[0].min(to[0]), from[1].min(to[1])];
        let high = [from[0].max(to[0]), from[1].max(to[1])];
        if self.grid.columns == 0 {
            return None;
        }
        let (first_column, last_column) =
            self.grid
                .cell_range(low[0], high[0], self.grid.origin[0], self.grid.columns);
        let (first_row, last_row) =
            self.grid
                .cell_range(low[1], high[1], self.grid.origin[1], self.grid.rows);
        let one_cell = first_column == last_column && first_row == last_row;
        let mut best: Option<(f32, Vec3, Option<u64>)> = None;
        for row in first_row..=last_row {
            for column in first_column..=last_column {
                for index in self.live_in(column, row) {
                    let placed = &self.bodies[index as usize];
                    let reach = best.map_or(length, |(t, _, _)| t);
                    if placed.bounds.clip(from, unit, reach).is_none() {
                        continue;
                    }
                    // A body of several cells is taken once, in the first of its cells that the
                    // line's cells reach: the cell where a set of the bodies seen would first
                    // take it.
                    if !one_cell {
                        let (body_column, body_row) = self.grid.first_cell(&placed.bounds);
                        if column != body_column.max(first_column) || row != body_row.max(first_row)
                        {
                            continue;
                        }
                    }
                    for (t, normal) in self.hits_in_body(placed, from, unit, reach, faces, None) {
                        if best.is_none_or(|(known, _, _)| t < known) {
                            best = Some((t, normal, placed.entity));
                        }
                    }
                }
            }
        }
        best.map(|(t, normal, entity)| RayHit {
            point: add(from, scale(unit, t)),
            normal,
            share: t / length,
            entity,
        })
    }

    /// The surfaces of one body on the line `origin + t * direction` (`direction` of unit
    /// length), `t` in `[0, reach]`: each `t` with the world's outward unit normal. The search of
    /// a mesh stops past the nearest hit that faces up at least `stop_up` (any hit without one):
    /// the callers take the nearest such hit only.
    fn hits_in_body(
        &self,
        placed: &PlacedBody,
        origin: Vec3,
        direction: Vec3,
        reach: f32,
        faces: Faces,
        stop_up: Option<f32>,
    ) -> Vec<(f32, Vec3)> {
        let Some(inverse) = invert(&placed.body.place) else {
            return Vec::new();
        };
        let local_origin = transform_point(&inverse, origin);
        let local_direction = transform_vector(&inverse, direction);
        let index = placed.body.geometry as usize;
        let (Some(geometry), Some(tree)) = (
            self.shapes.geometries.get(index),
            self.shapes.trees.get(index),
        ) else {
            return Vec::new();
        };
        let mut hits = Vec::new();
        let limit = Cell::new(reach);
        let mut take = |hit: LocalHit| {
            if (0.0..=limit.get()).contains(&hit.t) {
                let normal = world_normal(&inverse, hit.normal);
                hits.push((hit.t, normal));
                if stop_up.is_none_or(|min_up| normal[UP] >= min_up) {
                    limit.set(hit.t);
                }
            }
        };
        match geometry {
            Geometry::Mesh { points, triangles } => {
                if let Some(tree) = tree {
                    mesh_hits(
                        tree,
                        points,
                        triangles,
                        local_origin,
                        local_direction,
                        &limit,
                        faces,
                        &mut take,
                    );
                }
            }
            Geometry::Box { half_extents } => {
                let bounds = Bounds {
                    min: scale(*half_extents, -1.0),
                    max: *half_extents,
                };
                box_hits(&bounds, local_origin, local_direction, faces, &mut take);
            }
            Geometry::Sphere { radius } => {
                sphere_hits(
                    [0.0; AXES],
                    *radius,
                    local_origin,
                    local_direction,
                    faces,
                    &mut take,
                );
            }
            Geometry::Capsule { from, to, radius } => {
                sphere_hits(
                    *from,
                    *radius,
                    local_origin,
                    local_direction,
                    faces,
                    &mut |hit| {
                        if dot(
                            sub(add(local_origin, scale(local_direction, hit.t)), *from),
                            sub(*to, *from),
                        ) <= 0.0
                        {
                            take(hit);
                        }
                    },
                );
                sphere_hits(
                    *to,
                    *radius,
                    local_origin,
                    local_direction,
                    faces,
                    &mut |hit| {
                        if dot(
                            sub(add(local_origin, scale(local_direction, hit.t)), *to),
                            sub(*from, *to),
                        ) <= 0.0
                        {
                            take(hit);
                        }
                    },
                );
                tube_hits(
                    *from,
                    *to,
                    *radius,
                    local_origin,
                    local_direction,
                    faces,
                    &mut take,
                );
            }
            Geometry::Cylinder { from, to, radius } => {
                tube_hits(
                    *from,
                    *to,
                    *radius,
                    local_origin,
                    local_direction,
                    faces,
                    &mut take,
                );
                cap_hits(
                    *from,
                    *to,
                    *radius,
                    local_origin,
                    local_direction,
                    faces,
                    &mut take,
                );
            }
            Geometry::Convex { planes, .. } => {
                convex_hits(planes, local_origin, local_direction, faces, &mut take);
            }
        }
        hits
    }
}

/// The world's outward unit normal of a shape-space normal (the inverse's transpose).
fn world_normal(inverse: &Affine, normal: Vec3) -> Vec3 {
    let world = [
        inverse[0][0] * normal[0] + inverse[1][0] * normal[1] + inverse[2][0] * normal[2],
        inverse[0][1] * normal[0] + inverse[1][1] * normal[1] + inverse[2][1] * normal[2],
        inverse[0][2] * normal[0] + inverse[1][2] * normal[1] + inverse[2][2] * normal[2],
    ];
    let length = dot(world, world).sqrt();
    if length <= f32::EPSILON {
        world
    } else {
        scale(world, length.recip())
    }
}

/// Whether a surface with outward `normal` met by a line along `direction` counts.
fn counts(faces: Faces, normal: Vec3, direction: Vec3) -> bool {
    faces == Faces::Both || dot(normal, direction) < 0.0
}

/// The triangles of a mesh on the line, out to `reach`; `take` may shorten it.
#[allow(
    clippy::too_many_arguments,
    reason = "the line, the mesh and its tree, read in one walk"
)]
fn mesh_hits(
    tree: &MeshTree,
    points: &[Vec3],
    triangles: &[[u16; 3]],
    origin: Vec3,
    direction: Vec3,
    reach: &Cell<f32>,
    faces: Faces,
    take: &mut impl FnMut(LocalHit),
) {
    let mut stack = vec![0_usize];
    while let Some(index) = stack.pop() {
        let Some(node) = tree.nodes.get(index) else {
            continue;
        };
        if node.bounds.clip(origin, direction, reach.get()).is_none() {
            continue;
        }
        if node.count == 0 {
            stack.push(node.first as usize);
            stack.push(node.first as usize + 1);
            continue;
        }
        let first = node.first as usize;
        for &triangle in &tree.order[first..first + node.count as usize] {
            let corners = triangles[triangle as usize].map(|corner| points[corner as usize]);
            if let Some(hit) = triangle_hit(corners, origin, direction)
                && counts(faces, hit.normal, direction)
            {
                take(hit);
            }
        }
    }
}

/// The triangles of a mesh's tree whose bounds meet `bounds` (the mesh's own space).
fn tree_triangles_in(tree: &MeshTree, bounds: &Bounds) -> Vec<u32> {
    let mut found = Vec::new();
    let mut stack = vec![0_usize];
    while let Some(index) = stack.pop() {
        let Some(node) = tree.nodes.get(index) else {
            continue;
        };
        if !node.bounds.meets(bounds) {
            continue;
        }
        if node.count == 0 {
            stack.push(node.first as usize);
            stack.push(node.first as usize + 1);
            continue;
        }
        let first = node.first as usize;
        found.extend_from_slice(&tree.order[first..first + node.count as usize]);
    }
    found
}

/// The highest a round bottom's rest may be ([`CollisionIndex::round_floor_at`]), m.
#[derive(Debug, Clone, Copy)]
pub struct RestTops {
    /// The feet of a rest on an edge or a corner.
    pub rim_feet: f32,
    /// The rim (an edge or a corner) a rest on it sits on.
    pub rim: f32,
}

/// The feet of a round bottom of radius `radius` over `centre`, let down onto the world
/// triangle `corners` whose outward unit normal is `normal` (facing up): the highest of its
/// rests on the face, on each edge and on each corner where the contact pushes it up at least
/// `min_up` (the up part of the contact's normal), its feet at most `top` and on a rim under
/// `tops`; `None` where it touches none.
fn triangle_rest(
    corners: [Vec3; 3],
    normal: Vec3,
    centre: [f32; GROUND_AXES],
    radius: f32,
    min_up: f32,
    (top, tops): (f32, RestTops),
) -> Option<f32> {
    let [x, y] = centre;
    let mut best: Option<f32> = None;
    // A rest counts with its feet at most `top` and, on a rim, under `tops`.
    let mut keep = |centre_z: f32, rim: Option<f32>| {
        let feet = centre_z - radius;
        if feet <= top
            && rim.is_none_or(|rim| feet <= tops.rim_feet && rim <= tops.rim)
            && best.is_none_or(|known| feet > known)
        {
            best = Some(feet);
        }
    };
    // The face: the centre a radius off its plane, the contact inside the triangle.
    let a = corners[0];
    let face_z = a[UP] + (radius - normal[0] * (x - a[0]) - normal[1] * (y - a[1])) / normal[UP];
    let contact = [
        x - radius * normal[0],
        y - radius * normal[1],
        face_z - radius * normal[UP],
    ];
    let inside = (0..3).all(|edge| {
        let (from, to) = (corners[edge], corners[(edge + 1) % 3]);
        dot(cross(sub(to, from), sub(contact, from)), normal) >= -FACE_TOLERANCE_M
    });
    if inside {
        keep(face_z, None);
    }
    for edge in 0..3 {
        if let Some(centre_z) = edge_rest(corners[edge], corners[(edge + 1) % 3], centre, radius) {
            let along = edge_contact(corners[edge], corners[(edge + 1) % 3], [x, y, centre_z]);
            if (centre_z - along[UP]) / radius >= min_up {
                keep(centre_z, Some(along[UP]));
            }
        }
    }
    for corner in corners {
        let apart = (x - corner[0]).powi(2) + (y - corner[1]).powi(2);
        if apart <= radius * radius {
            let rise = (radius * radius - apart).sqrt();
            if rise / radius >= min_up {
                keep(corner[UP] + rise, Some(corner[UP]));
            }
        }
    }
    best
}

/// The highest centre height over `centre` at which a sphere of radius `radius` touches the
/// segment from `from` to `to` at a point between its ends, or `None` (an upright segment, or
/// one out of reach).
fn edge_rest(from: Vec3, to: Vec3, centre: [f32; GROUND_AXES], radius: f32) -> Option<f32> {
    let span = sub(to, from);
    let span_m = length(span);
    if span_m <= f32::EPSILON {
        return None;
    }
    let way = scale(span, span_m.recip());
    let level = 1.0 - way[UP] * way[UP];
    if level <= f32::EPSILON {
        return None;
    }
    // The centre's offset from `from` is (dx, dy, t) with t the height over `from`; its
    // distance to the line is the radius: level t² - 2 b w t + (a - b² - r²) = 0.
    let (dx, dy) = (centre[0] - from[0], centre[1] - from[1]);
    let flat = dx * dx + dy * dy;
    let ground_along = dx * way[0] + dy * way[1];
    let half_b = ground_along * way[UP];
    let c = flat - ground_along * ground_along - radius * radius;
    let reach = half_b * half_b - level * c;
    if reach < 0.0 {
        return None;
    }
    let t = (half_b + reach.sqrt()) / level;
    let along = ground_along + t * way[UP];
    (0.0..=span_m).contains(&along).then_some(from[UP] + t)
}

/// The largest stretch of `place` along an axis: the factor of a placed sphere's or capsule's
/// radius (a shape stretched unevenly is taken at its widest).
fn place_scale(place: &Affine) -> f32 {
    (0..AXES)
        .map(|axis| {
            let mut unit = [0.0; AXES];
            unit[axis] = 1.0;
            length(transform_vector(place, unit))
        })
        .fold(0.0, f32::max)
}

/// The contact of a round solid (the points within `own` of the segment `ends`) with the
/// capsule of radius `radius` around `line`; `None` where the two middle lines meet.
fn round_contact(
    ends: [Vec3; 2],
    own: f32,
    line: [Vec3; 2],
    radius: f32,
) -> Option<CapsuleContact> {
    let (on_line, on_solid) = segments_nearest(line, ends);
    let apart = sub(on_line, on_solid);
    let distance = length(apart);
    if distance <= f32::EPSILON {
        return None;
    }
    let normal = scale(apart, distance.recip());
    Some(CapsuleContact {
        point: add(on_solid, scale(normal, own)),
        normal,
        gap_m: distance - own - radius,
        face: normal,
        of_character: false,
    })
}

/// The contact of the triangle `corners` (world, outward by its winding) with the capsule of
/// radius `radius` around `line`; `None` for a triangle with no area. Where the middle line
/// passes through the triangle, the push is the face's normal toward the side that holds more
/// of the line.
fn triangle_contact(corners: [Vec3; 3], line: [Vec3; 2], radius: f32) -> Option<CapsuleContact> {
    let plane = cross(sub(corners[1], corners[0]), sub(corners[2], corners[0]));
    let area = length(plane);
    if area <= f32::EPSILON {
        return None;
    }
    let plane = scale(plane, area.recip());
    let (on_line, on_face) = segment_triangle_nearest(line, corners);
    let apart = sub(on_line, on_face);
    let distance = length(apart);
    let normal = if distance > f32::EPSILON {
        scale(apart, distance.recip())
    } else {
        let side = |point: Vec3| dot(sub(point, corners[0]), plane);
        let (low, high) = (side(line[0]), side(line[1]));
        let more = if high.abs() >= low.abs() { high } else { low };
        if more >= 0.0 {
            plane
        } else {
            scale(plane, -1.0)
        }
    };
    let face = if dot(plane, normal) >= 0.0 {
        plane
    } else {
        scale(plane, -1.0)
    };
    Some(CapsuleContact {
        point: on_face,
        normal,
        gap_m: distance - radius,
        face,
        of_character: false,
    })
}

/// The nearest points of the segment `line` and the triangle `corners`: (on the line, on the
/// triangle). Where the line passes through the triangle, both are where it does.
fn segment_triangle_nearest(line: [Vec3; 2], corners: [Vec3; 3]) -> (Vec3, Vec3) {
    let direction = sub(line[1], line[0]);
    if let Some(hit) = triangle_hit(corners, line[0], direction)
        && (0.0..=1.0).contains(&hit.t)
    {
        let at = add(line[0], scale(direction, hit.t));
        return (at, at);
    }
    let ends = line.map(|end| (end, triangle_nearest(corners, end)));
    let edges =
        [0, 1, 2].map(|edge| segments_nearest(line, [corners[edge], corners[(edge + 1) % 3]]));
    let distance = |(a, b): &(Vec3, Vec3)| {
        let apart = sub(*a, *b);
        dot(apart, apart)
    };
    ends.into_iter()
        .chain(edges)
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
        .unwrap_or((line[0], corners[0]))
}

/// The point of the triangle `corners` nearest `point` (by the triangle's regions: a corner, an
/// edge or the face).
fn triangle_nearest([a, b, c]: [Vec3; 3], point: Vec3) -> Vec3 {
    let (ab, ac, ap) = (sub(b, a), sub(c, a), sub(point, a));
    let (d1, d2) = (dot(ab, ap), dot(ac, ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = sub(point, b);
    let (d3, d4) = (dot(ab, bp), dot(ac, bp));
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return add(a, scale(ab, d1 / (d1 - d3)));
    }
    let cp = sub(point, c);
    let (d5, d6) = (dot(ab, cp), dot(ac, cp));
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return add(a, scale(ac, d2 / (d2 - d6)));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        return add(b, scale(sub(c, b), (d4 - d3) / ((d4 - d3) + (d5 - d6))));
    }
    let total = (va + vb + vc).recip();
    add(a, add(scale(ab, vb * total), scale(ac, vc * total)))
}

/// The nearest points of the segments `first` and `second`: (on the first, on the second).
fn segments_nearest(first: [Vec3; 2], second: [Vec3; 2]) -> (Vec3, Vec3) {
    let (d1, d2) = (sub(first[1], first[0]), sub(second[1], second[0]));
    let r = sub(first[0], second[0]);
    let (a, e, f) = (dot(d1, d1), dot(d2, d2), dot(d2, r));
    let (s, t) = if a <= f32::EPSILON && e <= f32::EPSILON {
        (0.0, 0.0)
    } else if a <= f32::EPSILON {
        (0.0, (f / e).clamp(0.0, 1.0))
    } else {
        let c = dot(d1, r);
        if e <= f32::EPSILON {
            ((-c / a).clamp(0.0, 1.0), 0.0)
        } else {
            let b = dot(d1, d2);
            let denominator = a * e - b * b;
            let mut s = if denominator > f32::EPSILON {
                ((b * f - c * e) / denominator).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mut t = (b * s + f) / e;
            if t < 0.0 {
                t = 0.0;
                s = (-c / a).clamp(0.0, 1.0);
            } else if t > 1.0 {
                t = 1.0;
                s = ((b - c) / a).clamp(0.0, 1.0);
            }
            (s, t)
        }
    };
    (add(first[0], scale(d1, s)), add(second[0], scale(d2, t)))
}

/// The point of the segment from `from` to `to` nearest `point`.
fn edge_contact(from: Vec3, to: Vec3, point: Vec3) -> Vec3 {
    let span = sub(to, from);
    let share = (dot(sub(point, from), span) / dot(span, span)).clamp(0.0, 1.0);
    add(from, scale(span, share))
}

/// Where the line meets the triangle `corners` (Möller-Trumbore), with the triangle's normal
/// by its winding.
fn triangle_hit(corners: [Vec3; 3], origin: Vec3, direction: Vec3) -> Option<LocalHit> {
    let edge1 = sub(corners[1], corners[0]);
    let edge2 = sub(corners[2], corners[0]);
    let p = cross(direction, edge2);
    let determinant = dot(edge1, p);
    if determinant.abs() <= f32::EPSILON * dot(edge1, edge1).max(dot(edge2, edge2)) {
        return None;
    }
    let inverse = determinant.recip();
    let to_origin = sub(origin, corners[0]);
    let u = dot(to_origin, p) * inverse;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = cross(to_origin, edge1);
    let v = dot(direction, q) * inverse;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    Some(LocalHit {
        t: dot(edge2, q) * inverse,
        normal: cross(edge1, edge2),
    })
}

/// The faces of a box on the line: where it enters and leaves the box.
fn box_hits(
    bounds: &Bounds,
    origin: Vec3,
    direction: Vec3,
    faces: Faces,
    take: &mut impl FnMut(LocalHit),
) {
    let (mut enter, mut leave) = (f32::NEG_INFINITY, f32::INFINITY);
    let (mut enter_normal, mut leave_normal) = ([0.0; AXES], [0.0; AXES]);
    for axis in 0..AXES {
        if direction[axis] == 0.0 {
            if origin[axis] < bounds.min[axis] || origin[axis] > bounds.max[axis] {
                return;
            }
            continue;
        }
        let inverse = direction[axis].recip();
        let to_min = (bounds.min[axis] - origin[axis]) * inverse;
        let to_max = (bounds.max[axis] - origin[axis]) * inverse;
        let (near, far, near_sign) = if to_min < to_max {
            (to_min, to_max, -1.0)
        } else {
            (to_max, to_min, 1.0)
        };
        if near > enter {
            enter = near;
            enter_normal = [0.0; AXES];
            enter_normal[axis] = near_sign;
        }
        if far < leave {
            leave = far;
            leave_normal = [0.0; AXES];
            leave_normal[axis] = -near_sign;
        }
    }
    if enter > leave {
        return;
    }
    take(LocalHit {
        t: enter,
        normal: enter_normal,
    });
    if faces == Faces::Both {
        take(LocalHit {
            t: leave,
            normal: leave_normal,
        });
    }
}

/// The surface of a sphere on the line.
fn sphere_hits(
    centre: Vec3,
    radius: f32,
    origin: Vec3,
    direction: Vec3,
    faces: Faces,
    take: &mut impl FnMut(LocalHit),
) {
    let offset = sub(origin, centre);
    let a = dot(direction, direction);
    let b = dot(offset, direction);
    let c = dot(offset, offset) - radius * radius;
    let discriminant = b * b - a * c;
    if a <= 0.0 || discriminant < 0.0 {
        return;
    }
    let root = discriminant.sqrt();
    for (t, keep) in [
        ((-b - root) / a, true),
        ((-b + root) / a, faces == Faces::Both),
    ] {
        if keep {
            let normal = add(offset, scale(direction, t));
            take(LocalHit { t, normal });
        }
    }
}

/// The side of the tube around the segment from `from` to `to`, between its ends.
fn tube_hits(
    from: Vec3,
    to: Vec3,
    radius: f32,
    origin: Vec3,
    direction: Vec3,
    faces: Faces,
    take: &mut impl FnMut(LocalHit),
) {
    let axis = sub(to, from);
    let offset = sub(origin, from);
    let axis_axis = dot(axis, axis);
    let axis_direction = dot(axis, direction);
    let axis_offset = dot(axis, offset);
    let k2 = axis_axis * dot(direction, direction) - axis_direction * axis_direction;
    let k1 = axis_axis * dot(offset, direction) - axis_offset * axis_direction;
    let k0 =
        axis_axis * dot(offset, offset) - axis_offset * axis_offset - radius * radius * axis_axis;
    let discriminant = k1 * k1 - k2 * k0;
    if k2 <= 0.0 || discriminant < 0.0 {
        return;
    }
    let root = discriminant.sqrt();
    for (t, keep) in [
        ((-k1 - root) / k2, true),
        ((-k1 + root) / k2, faces == Faces::Both),
    ] {
        let along = axis_offset + t * axis_direction;
        if keep && along > 0.0 && along < axis_axis {
            let point = add(offset, scale(direction, t));
            let normal = sub(point, scale(axis, along / axis_axis));
            take(LocalHit { t, normal });
        }
    }
}

/// The two flat caps of the cylinder from `from` to `to`.
fn cap_hits(
    from: Vec3,
    to: Vec3,
    radius: f32,
    origin: Vec3,
    direction: Vec3,
    faces: Faces,
    take: &mut impl FnMut(LocalHit),
) {
    let axis = sub(to, from);
    for (centre, outward) in [(from, scale(axis, -1.0)), (to, axis)] {
        let towards = dot(outward, direction);
        if towards == 0.0 || (faces == Faces::Entering && towards > 0.0) {
            continue;
        }
        let t = dot(outward, sub(centre, origin)) / towards;
        let off_axis = sub(add(origin, scale(direction, t)), centre);
        if dot(off_axis, off_axis) <= radius * radius {
            take(LocalHit { t, normal: outward });
        }
    }
}

/// Where the line enters (and leaves) a convex solid of `planes`.
fn convex_hits(
    planes: &[[f32; 4]],
    origin: Vec3,
    direction: Vec3,
    faces: Faces,
    take: &mut impl FnMut(LocalHit),
) {
    let (mut enter, mut leave) = (f32::NEG_INFINITY, f32::INFINITY);
    let (mut enter_normal, mut leave_normal) = (None, None);
    for plane in planes {
        let normal = [plane[0], plane[1], plane[2]];
        let towards = dot(normal, direction);
        let outside = dot(normal, origin) - plane[3];
        if towards == 0.0 {
            if outside > 0.0 {
                return;
            }
            continue;
        }
        let t = -outside / towards;
        if towards < 0.0 {
            if t > enter {
                enter = t;
                enter_normal = Some(normal);
            }
        } else if t < leave {
            leave = t;
            leave_normal = Some(normal);
        }
    }
    if enter > leave {
        return;
    }
    if let Some(normal) = enter_normal {
        take(LocalHit { t: enter, normal });
    }
    if faces == Faces::Both
        && let Some(normal) = leave_normal
    {
        take(LocalHit { t: leave, normal });
    }
}

/// The bounds of a geometry in its own space.
/// The world box around `geometry` placed by `place`: a point outside it is outside the shape.
#[must_use]
pub fn shape_bounds(geometry: &Geometry, place: &Affine) -> Bounds {
    geometry_bounds(geometry).placed(place)
}

fn geometry_bounds(geometry: &Geometry) -> Bounds {
    let mut bounds = Bounds::EMPTY;
    let spread = |bounds: &mut Bounds, centre: Vec3, radius: f32| {
        bounds.grow(sub(centre, [radius; AXES]));
        bounds.grow(add(centre, [radius; AXES]));
    };
    match geometry {
        Geometry::Mesh { points, .. } | Geometry::Convex { points, .. } => {
            points.iter().for_each(|&point| bounds.grow(point));
        }
        Geometry::Box { half_extents } => {
            bounds.grow(scale(*half_extents, -1.0));
            bounds.grow(*half_extents);
        }
        Geometry::Sphere { radius } => spread(&mut bounds, [0.0; AXES], *radius),
        Geometry::Capsule { from, to, radius } | Geometry::Cylinder { from, to, radius } => {
            spread(&mut bounds, *from, *radius);
            spread(&mut bounds, *to, *radius);
        }
    }
    bounds
}

/// A shape as triangles in its own space: a mesh as it is (leaving out a triangle with a corner
/// out of range), a box as 12 triangles, a sphere as an octahedron, a capsule or a cylinder as a
/// capped prism of [`ROUND_SIDES`] sides, and a convex solid as a fan over each face.
fn local_triangles(geometry: &Geometry) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    match geometry {
        Geometry::Mesh { points, triangles } => {
            let corners = points.len();
            let kept = triangles
                .iter()
                .filter(|triangle| triangle.iter().all(|&corner| usize::from(corner) < corners))
                .map(|triangle| triangle.map(u32::from))
                .collect();
            (points.clone(), kept)
        }
        Geometry::Box { half_extents } => box_triangles(*half_extents),
        Geometry::Sphere { radius } => sphere_triangles(*radius),
        Geometry::Capsule { from, to, radius } | Geometry::Cylinder { from, to, radius } => {
            prism_triangles(*from, *to, *radius)
        }
        Geometry::Convex { points, planes } => convex_triangles(points, planes),
    }
}

fn box_triangles(half: Vec3) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let points = (0..BOX_CORNERS)
        .map(|corner| {
            [0, 1, 2].map(|axis| {
                if corner & (1 << axis) == 0 {
                    -half[axis]
                } else {
                    half[axis]
                }
            })
        })
        .collect();
    // Corner bits: x 1, y 2, z 4; each face as two triangles turning outward.
    let triangles = vec![
        [0, 2, 3],
        [0, 3, 1],
        [4, 5, 7],
        [4, 7, 6],
        [0, 1, 5],
        [0, 5, 4],
        [2, 6, 7],
        [2, 7, 3],
        [0, 4, 6],
        [0, 6, 2],
        [1, 3, 7],
        [1, 7, 5],
    ];
    (points, triangles)
}

fn sphere_triangles(radius: f32) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let points = vec![
        [radius, 0.0, 0.0],
        [-radius, 0.0, 0.0],
        [0.0, radius, 0.0],
        [0.0, -radius, 0.0],
        [0.0, 0.0, radius],
        [0.0, 0.0, -radius],
    ];
    let triangles = vec![
        [0, 2, 4],
        [2, 1, 4],
        [1, 3, 4],
        [3, 0, 4],
        [2, 0, 5],
        [1, 2, 5],
        [3, 1, 5],
        [0, 3, 5],
    ];
    (points, triangles)
}

/// Two unit vectors across `axis` and across each other.
fn across(axis: Vec3) -> (Vec3, Vec3) {
    let helper = if axis[UP].abs() < 0.9 {
        [0.0, 0.0, 1.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let first = cross(axis, helper);
    let first = scale(first, length(first).recip());
    (first, cross(axis, first))
}

fn prism_triangles(from: Vec3, to: Vec3, radius: f32) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let along = sub(to, from);
    let span = length(along);
    let axis = if span > 0.0 {
        scale(along, span.recip())
    } else {
        [0.0, 0.0, 1.0]
    };
    let (first, second) = across(axis);
    let ring = |centre: Vec3| {
        (0..ROUND_SIDES).map(move |side| {
            let angle = std::f32::consts::TAU * side as f32 / ROUND_SIDES as f32;
            add(
                centre,
                add(
                    scale(first, radius * angle.cos()),
                    scale(second, radius * angle.sin()),
                ),
            )
        })
    };
    let mut points: Vec<Vec3> = ring(from).chain(ring(to)).collect();
    points.push(from);
    points.push(to);
    let (low_centre, high_centre) = (2 * ROUND_SIDES, 2 * ROUND_SIDES + 1);
    let mut triangles = Vec::new();
    for side in 0..ROUND_SIDES {
        let next = (side + 1) % ROUND_SIDES;
        let (low, low_next) = (side, next);
        let (high, high_next) = (side + ROUND_SIDES, next + ROUND_SIDES);
        triangles.push([low, low_next, high_next]);
        triangles.push([low, high_next, high]);
        triangles.push([low_centre, low_next, low]);
        triangles.push([high_centre, high, high_next]);
    }
    (points, triangles)
}

fn convex_triangles(points: &[Vec3], planes: &[[f32; 4]]) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let mut triangles = Vec::new();
    for plane in planes {
        let normal = [plane[0], plane[1], plane[2]];
        let mut face: Vec<u32> = (0..points.len())
            .filter(|&corner| (dot(normal, points[corner]) - plane[3]).abs() <= FACE_TOLERANCE_M)
            .map(small_index)
            .collect();
        if face.len() < 3 {
            continue;
        }
        let centre = scale(
            face.iter().fold([0.0; AXES], |sum, &corner| {
                add(sum, points[corner as usize])
            }),
            (face.len() as f32).recip(),
        );
        let (first, second) = across(normal);
        let angle = |corner: u32| {
            let offset = sub(points[corner as usize], centre);
            dot(offset, second).atan2(dot(offset, first))
        };
        face.sort_by(|a, b| angle(*a).total_cmp(&angle(*b)));
        for pair in face[1..].windows(2) {
            triangles.push([face[0], pair[0], pair[1]]);
        }
    }
    (points.to_vec(), triangles)
}

/// The tree of a mesh geometry; `None` for the other kinds.
/// Whether `local` is inside the round or convex `geometry` (a mesh: see
/// [`CollisionIndex::contains`]).
fn shape_contains(geometry: &Geometry, local: Vec3) -> bool {
    let along_segment = |from: Vec3, to: Vec3| {
        let axis = sub(to, from);
        let squared = dot(axis, axis);
        let share = if squared > f32::EPSILON {
            dot(sub(local, from), axis) / squared
        } else {
            0.0
        };
        (
            share,
            sub(local, add(from, scale(axis, share.clamp(0.0, 1.0)))),
        )
    };
    match geometry {
        Geometry::Box { half_extents } => local
            .iter()
            .zip(half_extents)
            .all(|(value, half)| value.abs() <= *half),
        Geometry::Sphere { radius } => dot(local, local) <= radius * radius,
        Geometry::Capsule { from, to, radius } => {
            let (_, away) = along_segment(*from, *to);
            dot(away, away) <= radius * radius
        }
        Geometry::Cylinder { from, to, radius } => {
            let (share, away) = along_segment(*from, *to);
            (0.0..=1.0).contains(&share) && dot(away, away) <= radius * radius
        }
        Geometry::Convex { planes, .. } => planes
            .iter()
            .all(|plane| dot([plane[0], plane[1], plane[2]], local) <= plane[3]),
        Geometry::Mesh { .. } => false,
    }
}

/// Whether `geometry` is a closed mesh: with its corners welded by place, each edge of its
/// triangles is used by exactly two of them, once in each direction. Triangles with two equal
/// corners are left out.
fn is_closed_mesh(geometry: &Geometry) -> bool {
    let Geometry::Mesh { points, triangles } = geometry else {
        return false;
    };
    if triangles.is_empty() {
        return false;
    }
    let mut welded: HashMap<[u32; AXES], u32> = HashMap::new();
    let corner_of: Vec<u32> = points
        .iter()
        .map(|point| {
            let next = small_index(welded.len());
            *welded.entry(point.map(f32::to_bits)).or_insert(next)
        })
        .collect();
    // Per edge (low corner, high corner): the faces on it and their directions' balance.
    let mut edges: HashMap<(u32, u32), (u32, i32)> = HashMap::new();
    for triangle in triangles {
        let Some(corners) = triangle
            .iter()
            .map(|&corner| corner_of.get(corner as usize).copied())
            .collect::<Option<Vec<u32>>>()
        else {
            return false;
        };
        if corners[0] == corners[1] || corners[1] == corners[2] || corners[0] == corners[2] {
            continue;
        }
        for (from, to) in [(0, 1), (1, 2), (2, 0)] {
            let (a, b) = (corners[from], corners[to]);
            let edge = edges.entry((a.min(b), a.max(b))).or_insert((0, 0));
            edge.0 += 1;
            edge.1 += if a < b { 1 } else { -1 };
        }
    }
    !edges.is_empty()
        && edges
            .values()
            .all(|&(faces, balance)| faces == 2 && balance == 0)
}

/// The level designers' navigation marks of a level ([`NavMark`]): where a mob has no floor.
#[derive(Debug, Clone, Default)]
pub struct NavMarkIndex {
    volumes: CollisionIndex,
    tops: CollisionIndex,
}

impl NavMarkIndex {
    /// The marks `marks` over the shapes of `level`'s index.
    pub fn of(level: &CollisionIndex, marks: &[NavMark]) -> Self {
        let of_kind = |kind: NavMarkKind| {
            marks
                .iter()
                .filter(|mark| mark.kind == kind)
                .map(|mark| Body {
                    geometry: mark.geometry,
                    place: mark.place,
                })
                .collect()
        };
        Self {
            volumes: level.with_bodies(of_kind(NavMarkKind::NoFloorVolume)),
            tops: level.with_bodies(of_kind(NavMarkKind::NoFloorTop)),
        }
    }

    /// The number of marks.
    pub fn len(&self) -> usize {
        self.volumes.body_count() + self.tops.body_count()
    }

    /// There are no marks.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether a mark takes away the floor of a body whose feet are at `feet`: they stand in a
    /// mark's volume, or on the top of a marked solid.
    pub fn takes_floor(&self, feet: Vec3) -> bool {
        let above = [feet[0], feet[1], feet[2] + ON_TOP_M];
        self.volumes.contains(above)
            || self
                .tops
                .floor_at(feet[0], feet[1], feet[2])
                .is_some_and(|top| (top - feet[2]).abs() <= ON_TOP_M)
    }
}

fn mesh_tree(geometry: &Geometry) -> Option<MeshTree> {
    let Geometry::Mesh { points, triangles } = geometry else {
        return None;
    };
    let triangle_bounds: Vec<Bounds> = triangles
        .iter()
        .map(|triangle| {
            let mut bounds = Bounds::EMPTY;
            for &corner in triangle {
                if let Some(&point) = points.get(corner as usize) {
                    bounds.grow(point);
                }
            }
            bounds
        })
        .collect();
    let valid = |triangle: &[u16; 3]| {
        triangle
            .iter()
            .all(|&corner| (corner as usize) < points.len())
    };
    let mut order: Vec<u32> = (0..triangles.len())
        .filter(|&index| valid(&triangles[index]))
        .filter_map(|index| u32::try_from(index).ok())
        .collect();
    let mut nodes = Vec::new();
    if !order.is_empty() {
        let count = order.len();
        nodes.push(Node {
            bounds: Bounds::EMPTY,
            first: 0,
            count: 0,
        });
        split(&mut nodes, 0, &mut order, 0, count, &triangle_bounds);
    }
    Some(MeshTree { nodes, order })
}

/// Fills node `node` with the triangles `order[first..first + count]`: a leaf when few, else
/// two children split at the median of the longest axis.
fn split(
    nodes: &mut Vec<Node>,
    node: usize,
    order: &mut [u32],
    first: usize,
    count: usize,
    triangle_bounds: &[Bounds],
) {
    let slice = &mut order[first..first + count];
    let bounds = slice.iter().fold(Bounds::EMPTY, |all, &index| {
        all.join(&triangle_bounds[index as usize])
    });
    if count <= LEAF_TRIANGLES {
        nodes[node] = Node {
            bounds,
            first: small_index(first),
            count: small_index(count),
        };
        return;
    }
    let extent = sub(bounds.max, bounds.min);
    let axis = (0..AXES)
        .max_by(|&a, &b| extent[a].total_cmp(&extent[b]))
        .unwrap_or(0);
    let centre = |index: u32| {
        let bounds = &triangle_bounds[index as usize];
        bounds.min[axis] + bounds.max[axis]
    };
    let half = count / 2;
    slice.select_nth_unstable_by(half, |&a, &b| centre(a).total_cmp(&centre(b)));
    let children = nodes.len();
    nodes[node] = Node {
        bounds,
        first: small_index(children),
        count: 0,
    };
    for _ in 0..2 {
        nodes.push(Node {
            bounds: Bounds::EMPTY,
            first: 0,
            count: 0,
        });
    }
    split(nodes, children, order, first, half, triangle_bounds);
    split(
        nodes,
        children + 1,
        order,
        first + half,
        count - half,
        triangle_bounds,
    );
}

/// `value` as a `u32` index: the triangles of a mesh (at most 65,536 points), the nodes of its
/// tree and the bodies of a level are far fewer than 4 billion.
#[allow(clippy::cast_possible_truncation, reason = "see the doc comment")]
const fn small_index(value: usize) -> u32 {
    value as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collision::{IDENTITY_AFFINE, place_of};

    const TOLERANCE: f32 = 1e-4;

    #[test]
    fn a_box_grid_finds_each_box_in_the_cells_it_reaches_and_leaves_out_an_empty_box() {
        const NEAR: usize = 0;
        const FAR: usize = 2;
        let boxes = [
            Bounds {
                min: [0.0, 0.0, 0.0],
                max: [CELL_M * 1.5, 1.0, 1.0],
            },
            Bounds::EMPTY,
            Bounds {
                min: [CELL_M * 4.0, CELL_M * 4.0, 0.0],
                max: [CELL_M * 4.5, CELL_M * 4.5, 1.0],
            },
        ];
        let grid = BoxGrid::of(&boxes, |bounds| bounds);
        assert_eq!(grid.at(1.0, 0.5), [small_index(NEAR)]);
        assert_eq!(
            grid.at(CELL_M * 1.2, 0.5),
            [small_index(NEAR)],
            "the box reaches its second cell"
        );
        assert_eq!(grid.at(CELL_M * 4.2, CELL_M * 4.2), [small_index(FAR)]);
        assert!(grid.at(CELL_M * 3.0, CELL_M * 3.0).is_empty());
        assert!(grid.at(-1.0, 0.5).is_empty(), "outside the grid");
        assert!(grid.at(f32::NAN, 0.5).is_empty());
        assert!(
            BoxGrid::of(&[Bounds::EMPTY], |bounds| bounds)
                .at(0.0, 0.0)
                .is_empty()
        );
    }

    /// A deck of two triangles 10 m square at height 0 (facing up) and its underside 0.35 m
    /// lower (facing down), like the tutorial galleon's deck slab.
    fn deck() -> Geometry {
        Geometry::Mesh {
            points: vec![
                [-5.0, -5.0, 0.0],
                [5.0, -5.0, 0.0],
                [5.0, 5.0, 0.0],
                [-5.0, 5.0, 0.0],
                [-5.0, -5.0, -0.35],
                [5.0, -5.0, -0.35],
                [5.0, 5.0, -0.35],
                [-5.0, 5.0, -0.35],
            ],
            triangles: vec![[0, 1, 2], [0, 2, 3], [4, 6, 5], [4, 7, 6]],
        }
    }

    fn moved(x: f32, y: f32, z: f32) -> Affine {
        let mut place = IDENTITY_AFFINE;
        place[0][3] = x;
        place[1][3] = y;
        place[2][3] = z;
        place
    }

    #[test]
    fn triangles_in_place_each_body_once_in_the_world() {
        let index = index(
            vec![Geometry::Box {
                half_extents: [1.0, 1.0, 1.0],
            }],
            vec![
                Body {
                    geometry: 0,
                    place: moved(100.0, 100.0, 5.0),
                },
                Body {
                    geometry: 0,
                    place: moved(900.0, 900.0, 5.0),
                },
            ],
        );
        let shapes = index.triangles_in([0.0, 0.0], [200.0, 200.0], usize::MAX);
        assert!(shapes.complete);
        assert_eq!(shapes.triangles.len(), 12, "one box");
        assert!(
            shapes
                .points
                .iter()
                .all(|point| (point[0] - 100.0).abs() <= 1.0 + TOLERANCE)
        );
        let all = index.triangles_in([0.0, 0.0], [1_000.0, 1_000.0], usize::MAX);
        assert_eq!(all.triangles.len(), 24, "two boxes, each once");
    }

    #[test]
    fn a_body_that_is_off_meets_no_query_until_it_is_on_again() {
        let trunk = Body {
            geometry: 0,
            place: moved(100.0, 100.0, 5.0),
        };
        let index = index(
            vec![Geometry::Box {
                half_extents: [1.0, 1.0, 1.0],
            }],
            vec![
                trunk,
                Body {
                    geometry: 0,
                    place: moved(100.0, 103.0, 5.0),
                },
            ],
        );
        let placed = index.bodies_placed_at([100.0, 100.0, 5.2], 0.05, 0.5);
        assert_eq!(placed, [0], "only the body placed there");
        assert!(
            index
                .bodies_placed_at([100.1, 100.0, 5.0], 0.05, 0.5)
                .is_empty()
        );
        let shared = index.clone();
        assert!(shared.contains([100.0, 100.0, 5.5]));
        index.set_off(0, true);
        assert!(
            !shared.contains([100.0, 100.0, 5.5]),
            "its clones share the switch"
        );
        assert!(shared.floor_at(100.0, 100.0, 6.5).is_none());
        assert!(shared.contains([100.0, 103.0, 5.5]), "the other body stays");
        assert_eq!(index.bodies_placed_at([100.0, 100.0, 5.0], 0.05, 0.5), [0]);
        index.set_off(0, false);
        assert!(shared.contains([100.0, 100.0, 5.5]));
    }

    #[test]
    fn triangles_in_stop_at_the_limit() {
        let index = index(
            vec![deck()],
            vec![
                Body {
                    geometry: 0,
                    place: moved(0.0, 0.0, 0.0),
                },
                Body {
                    geometry: 0,
                    place: moved(20.0, 0.0, 0.0),
                },
            ],
        );
        let shapes = index.triangles_in([-10.0, -10.0], [30.0, 10.0], 6);
        assert!(!shapes.complete);
        assert_eq!(shapes.triangles.len(), 4, "only one deck fits");
    }

    #[test]
    fn triangles_in_take_the_largest_bodies_first() {
        let index = index(
            vec![
                Geometry::Box {
                    half_extents: [0.5, 0.5, 0.5],
                },
                Geometry::Box {
                    half_extents: [20.0, 20.0, 8.0],
                },
            ],
            vec![
                Body {
                    geometry: 0,
                    place: moved(0.0, 0.0, 0.0),
                },
                Body {
                    geometry: 1,
                    place: moved(10.0, 0.0, 0.0),
                },
            ],
        );
        let shapes = index.triangles_in([-50.0, -50.0], [50.0, 50.0], 12);
        assert!(!shapes.complete);
        let widest = shapes
            .points
            .iter()
            .map(|point| point[0])
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(
            (widest - 30.0).abs() <= TOLERANCE,
            "the large box is the one kept"
        );
    }

    #[test]
    fn round_and_convex_shapes_become_closed_low_poly_solids() {
        let (_, cylinder) = local_triangles(&Geometry::Cylinder {
            from: [0.0, 0.0, 0.0],
            to: [0.0, 0.0, 2.0],
            radius: 0.5,
        });
        assert_eq!(cylinder.len(), 4 * ROUND_SIDES as usize);
        let (_, sphere) = local_triangles(&Geometry::Sphere { radius: 1.0 });
        assert_eq!(sphere.len(), 8);
        let cube: Vec<Vec3> = (0..BOX_CORNERS)
            .map(|corner| [0, 1, 2].map(|axis| if corner & (1 << axis) == 0 { -1.0 } else { 1.0 }))
            .collect();
        let planes = crate::collision::hull_planes(&cube);
        let (_, faces) = local_triangles(&Geometry::Convex {
            points: cube,
            planes,
        });
        assert_eq!(faces.len(), 12, "six square faces, two triangles each");
    }

    #[test]
    fn an_empty_index_has_no_triangles() {
        let shapes = index(Vec::new(), Vec::new()).triangles_in([0.0, 0.0], [10.0, 10.0], 10);
        assert!(shapes.complete && shapes.triangles.is_empty());
    }

    fn index(geometries: Vec<Geometry>, bodies: Vec<Body>) -> CollisionIndex {
        CollisionIndex::new(LevelCollision {
            level: "lv".to_owned(),
            geometries,
            bodies,
            ..LevelCollision::default()
        })
    }

    /// The player capsule's radius ([`CollisionIndex::round_floor_at`]'s callers).
    const ROUND_RADIUS_M: f32 = 0.41;
    /// Tops high enough to count every rest.
    const ANY_TOPS: RestTops = RestTops {
        rim_feet: 10.0,
        rim: 10.0,
    };

    /// The deck at height 0 with a step on it: a box 2 m long, 0.2 m high, from x 0 to 2.
    fn deck_and_step() -> CollisionIndex {
        index(
            vec![
                deck(),
                Geometry::Box {
                    half_extents: [1.0, 1.0, 0.1],
                },
            ],
            vec![
                Body {
                    geometry: 0,
                    place: moved(0.0, 0.0, 0.0),
                },
                Body {
                    geometry: 1,
                    place: moved(1.0, 0.0, 0.1),
                },
            ],
        )
    }

    #[test]
    fn a_round_bottom_rests_on_a_level_floor_at_its_top() {
        let rest = deck_and_step().round_floor_at(-2.0, 0.0, 0.5, ROUND_RADIUS_M, ANY_TOPS);
        assert!(rest.is_some_and(|rest| rest.abs() < TOLERANCE), "{rest:?}");
    }

    #[test]
    fn a_round_bottom_stands_higher_on_a_ramp_by_its_slope() {
        const SLOPE_DEG: f32 = 30.0;
        let rise = SLOPE_DEG.to_radians().tan() * 5.0;
        let ramp = Geometry::Mesh {
            points: vec![
                [-5.0, -5.0, -rise],
                [5.0, -5.0, rise],
                [5.0, 5.0, rise],
                [-5.0, 5.0, -rise],
            ],
            triangles: vec![[0, 1, 2], [0, 2, 3]],
        };
        let index = index(
            vec![ramp],
            vec![Body {
                geometry: 0,
                place: moved(0.0, 0.0, 0.0),
            }],
        );
        let expected = ROUND_RADIUS_M * (1.0 / SLOPE_DEG.to_radians().cos() - 1.0);
        let rest = index.round_floor_at(0.0, 0.0, 0.5, ROUND_RADIUS_M, ANY_TOPS);
        assert!(
            rest.is_some_and(|rest| (rest - expected).abs() < TOLERANCE),
            "{rest:?} against {expected}"
        );
        assert!(
            index
                .floor_at(0.0, 0.0, 0.5)
                .is_some_and(|floor| floor.abs() < TOLERANCE),
            "the floor under the centre"
        );
    }

    #[test]
    fn a_round_bottom_rests_on_a_stair_nose_beside_its_centre() {
        // The centre 0.2 m off the step's edge: the sphere touches the edge, 0.2 m high.
        const OFF_EDGE_M: f32 = 0.2;
        const EDGE_M: f32 = 0.2;
        let expected = EDGE_M + (ROUND_RADIUS_M * ROUND_RADIUS_M - OFF_EDGE_M * OFF_EDGE_M).sqrt()
            - ROUND_RADIUS_M;
        let index = deck_and_step();
        let rest = index.round_floor_at(-OFF_EDGE_M, 0.0, 0.0, ROUND_RADIUS_M, ANY_TOPS);
        assert!(
            rest.is_some_and(|rest| (rest - expected).abs() < TOLERANCE),
            "{rest:?} against {expected}"
        );
        // A rim feet top under the rest: the deck under it.
        let low = index.round_floor_at(
            -OFF_EDGE_M,
            0.0,
            0.0,
            ROUND_RADIUS_M,
            RestTops {
                rim_feet: expected / 2.0,
                ..ANY_TOPS
            },
        );
        assert!(
            low.is_some_and(|rest| rest.abs() < TOLERANCE),
            "a rest over the feet's top: the deck under it, {low:?}"
        );
        // A rim top over the feet but under the edge: the edge is an obstacle's top.
        let under_edge = (expected + EDGE_M) / 2.0;
        let capped = index.round_floor_at(
            -OFF_EDGE_M,
            0.0,
            0.0,
            ROUND_RADIUS_M,
            RestTops {
                rim: under_edge,
                ..ANY_TOPS
            },
        );
        assert!(
            capped.is_some_and(|rest| rest.abs() < TOLERANCE),
            "an edge over the top is the obstacle's side: the deck under it, {capped:?}"
        );
    }

    #[test]
    fn a_round_bottom_does_not_rest_on_an_edge_it_meets_too_steeply() {
        // 0.4 m off the edge, the contact's normal rises 13 degrees over level: too steep.
        const OFF_EDGE_M: f32 = 0.4;
        let rest = deck_and_step().round_floor_at(-OFF_EDGE_M, 0.0, 0.0, ROUND_RADIUS_M, ANY_TOPS);
        assert!(rest.is_some_and(|rest| rest.abs() < TOLERANCE), "{rest:?}");
    }

    #[test]
    fn a_round_primitive_gives_the_floor_under_the_centre() {
        const SPHERE_RADIUS_M: f32 = 1.0;
        const OFF_CENTRE_M: f32 = 0.5;
        let index = index(
            vec![Geometry::Sphere {
                radius: SPHERE_RADIUS_M,
            }],
            vec![Body {
                geometry: 0,
                place: moved(0.0, 0.0, 0.0),
            }],
        );
        let expected = (SPHERE_RADIUS_M * SPHERE_RADIUS_M - OFF_CENTRE_M * OFF_CENTRE_M).sqrt();
        let rest = index.round_floor_at(OFF_CENTRE_M, 0.0, 0.5, ROUND_RADIUS_M, ANY_TOPS);
        assert!(
            rest.is_some_and(|rest| (rest - expected).abs() < TOLERANCE),
            "{rest:?} against {expected}"
        );
    }

    #[test]
    fn the_floor_is_the_top_of_the_deck_not_its_underside() {
        let index = index(
            vec![deck()],
            vec![Body {
                geometry: 0,
                place: moved(480.0, 850.0, 89.38),
            }],
        );
        let floor = |z: f32| index.floor_at(479.5, 849.7, z);
        assert!((floor(89.38).expect("on it") - 89.38).abs() < TOLERANCE);
        assert!(
            (floor(88.5).expect("just under the top") - 89.38).abs() < TOLERANCE,
            "within a step of the feet"
        );
        assert!((floor(120.0).expect("from above") - 89.38).abs() < TOLERANCE);
        assert_eq!(floor(80.0), None, "far under the deck: over the head");
        assert_eq!(index.floor_at(470.0, 849.7, 89.38), None, "off the deck");
    }

    #[test]
    fn a_crack_between_two_floor_pieces_has_the_floor_of_its_sides() {
        const CRACK_M: f32 = 0.12;
        const DECK_HALF_M: f32 = 5.0;
        let side = DECK_HALF_M + CRACK_M / 2.0;
        let index = index(
            vec![deck()],
            vec![
                Body {
                    geometry: 0,
                    place: moved(-side, 0.0, 129.90),
                },
                Body {
                    geometry: 0,
                    place: moved(side, 0.0, 129.98),
                },
            ],
        );
        let crack = index
            .floor_at(0.0, 0.0, 130.0)
            .expect("a floor over the crack");
        assert!((crack - 129.98).abs() < TOLERANCE, "the higher side");
        assert!((index.floor_at(-1.0, 0.0, 130.0).expect("left") - 129.90).abs() < TOLERANCE);
        assert_eq!(
            index.floor_at(0.0, DECK_HALF_M + 1.0, 130.0),
            None,
            "past the pieces' far edge"
        );
        assert_eq!(
            index.floor_at(0.0, 0.0, 131.0),
            None,
            "a floor beside a hole far under the feet is no crack's side"
        );
    }

    #[test]
    fn stacked_decks_give_the_one_under_the_feet() {
        let index = index(
            vec![deck()],
            vec![
                Body {
                    geometry: 0,
                    place: moved(0.0, 0.0, 86.18),
                },
                Body {
                    geometry: 0,
                    place: moved(0.0, 0.0, 89.38),
                },
            ],
        );
        assert!((index.floor_at(1.0, 1.0, 86.2).expect("lower") - 86.18).abs() < TOLERANCE);
        assert!((index.floor_at(1.0, 1.0, 89.4).expect("upper") - 89.38).abs() < TOLERANCE);
        assert_eq!(index.body_count(), 2);
        assert_eq!(index.geometry_count(), 1);
        assert!(index.memory_bytes() > 0);
    }

    #[test]
    fn the_floor_body_is_named_by_its_index_among_the_bodies_given() {
        /// A place with no inverse: the index leaves its body out.
        const FLAT: Affine = [[0.0; 4]; 3];
        let lower = Body {
            geometry: 0,
            place: moved(0.0, 0.0, 86.18),
        };
        let upper = Body {
            geometry: 0,
            place: moved(0.0, 0.0, 89.38),
        };
        let flat = Body {
            geometry: 0,
            place: FLAT,
        };
        let index = index(vec![deck()], vec![flat, lower, upper]);
        assert_eq!(index.body_count(), 2, "the flat body is left out");
        let body_at =
            |index: &CollisionIndex, z: f32| index.floor_body_at(1.0, 1.0, z).map(|(_, body)| body);
        assert_eq!(body_at(&index, 86.2), Some(1), "the lower deck");
        assert_eq!(body_at(&index, 89.4), Some(2), "the upper deck");
        assert_eq!(
            index.floor_body_at(1.0, 1.0, 89.4).map(|(floor, _)| floor),
            index.floor_at(1.0, 1.0, 89.4),
            "the floor of `floor_at`"
        );
        assert_eq!(index.floor_body_at(20.0, 1.0, 89.4), None, "off the decks");
        let swapped = index.with_bodies(vec![upper, lower]);
        assert_eq!(body_at(&swapped, 86.2), Some(1), "the lower deck");
        assert_eq!(body_at(&swapped, 89.4), Some(0), "the upper deck");
    }

    #[test]
    fn a_turned_scaled_box_and_a_steep_roof() {
        // A box turned a quarter about z and stretched twice: its top at 2 m, 4 m long in y.
        let turned = place_of(
            [
                0.0,
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
                std::f32::consts::FRAC_1_SQRT_2,
            ],
            2.0,
            [0.0, 0.0, 0.0],
        );
        // A roof plane tilted 80 degrees: too steep to stand on.
        let tilt = 80.0_f32.to_radians();
        let steep = [
            [tilt.cos(), 0.0, -tilt.sin(), 20.0],
            [0.0, 1.0, 0.0, 0.0],
            [tilt.sin(), 0.0, tilt.cos(), 0.0],
        ];
        let index = index(
            vec![
                Geometry::Box {
                    half_extents: [0.5, 2.0, 1.0],
                },
                deck(),
            ],
            vec![
                Body {
                    geometry: 0,
                    place: turned,
                },
                Body {
                    geometry: 1,
                    place: steep,
                },
            ],
        );
        assert!((index.floor_at(3.5, 0.0, 2.0).expect("top") - 2.0).abs() < TOLERANCE);
        assert_eq!(index.floor_at(0.0, 3.5, 2.0), None, "the short side is 1 m");
        assert_eq!(index.floor_at(20.0, 0.0, 0.5), None, "too steep");
    }

    #[test]
    fn spheres_capsules_cylinders_and_hulls_have_tops() {
        let corners: Vec<Vec3> = (0..8)
            .map(|bits| {
                let axis = |bit: u32| if bits & (1 << bit) == 0 { -1.0 } else { 1.0 };
                [axis(0), axis(1), axis(2)]
            })
            .collect();
        let planes = crate::collision::hull_planes(&corners);
        let index = index(
            vec![
                Geometry::Sphere { radius: 1.0 },
                Geometry::Capsule {
                    from: [0.0, 0.0, -0.45],
                    to: [0.0, 0.0, 0.45],
                    radius: 0.45,
                },
                Geometry::Cylinder {
                    from: [0.0, 0.0, -2.0],
                    to: [0.0, 0.0, 2.0],
                    radius: 21.0,
                },
                Geometry::Convex {
                    points: corners,
                    planes,
                },
            ],
            vec![
                Body {
                    geometry: 0,
                    place: moved(0.0, 0.0, 0.0),
                },
                Body {
                    geometry: 1,
                    place: moved(100.0, 0.0, 0.9),
                },
                Body {
                    geometry: 2,
                    place: moved(200.0, 0.0, 0.0),
                },
                Body {
                    geometry: 3,
                    place: moved(300.0, 0.0, 0.0),
                },
            ],
        );
        assert!((index.floor_at(0.0, 0.0, 1.0).expect("sphere") - 1.0).abs() < TOLERANCE);
        assert!((index.floor_at(100.0, 0.0, 1.8).expect("capsule") - 1.8).abs() < TOLERANCE);
        assert!((index.floor_at(215.0, 0.0, 2.0).expect("cylinder") - 2.0).abs() < TOLERANCE);
        assert!((index.floor_at(300.5, 0.5, 1.0).expect("hull") - 1.0).abs() < TOLERANCE);
    }

    #[test]
    fn a_ray_stops_at_the_first_wall_from_either_side() {
        // A wall: a box 0.25 m thick across x at x = 10.
        let index = index(
            vec![Geometry::Box {
                half_extents: [0.125, 5.0, 2.0],
            }],
            vec![Body {
                geometry: 0,
                place: moved(10.0, 0.0, 2.0),
            }],
        );
        let hit = index
            .raycast([0.0, 0.0, 1.0], [20.0, 0.0, 1.0])
            .expect("wall");
        assert!((hit.point[0] - 9.875).abs() < TOLERANCE, "{hit:?}");
        assert!((hit.normal[0] + 1.0).abs() < TOLERANCE);
        assert!((hit.share - 9.875 / 20.0).abs() < TOLERANCE);
        let back = index
            .raycast([20.0, 0.0, 1.0], [0.0, 0.0, 1.0])
            .expect("from the other side");
        assert!((back.point[0] - 10.125).abs() < TOLERANCE);
        assert_eq!(
            index.raycast([0.0, 0.0, 1.0], [5.0, 0.0, 1.0]),
            None,
            "short"
        );
        assert_eq!(
            index.raycast([0.0, 0.0, 9.0], [20.0, 0.0, 9.0]),
            None,
            "over it"
        );
    }

    #[test]
    fn a_ray_names_the_level_entity_of_the_wall_it_meets() {
        use crate::collision::BodyEntity;

        /// The capital id of the OPR Vertical outer perimeter wall (retail 2720 target).
        const PERIMETER: u64 = 0xd266_7a56_6f02_2663;
        let wall = Geometry::Box {
            half_extents: [0.125, 5.0, 2.0],
        };
        let flat = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0; 4]];
        let index = CollisionIndex::new(LevelCollision {
            geometries: vec![wall],
            bodies: vec![
                // Left out (its place flattens space): the entities of the others stay theirs.
                Body {
                    geometry: 0,
                    place: flat,
                },
                Body {
                    geometry: 0,
                    place: moved(10.0, 0.0, 2.0),
                },
                Body {
                    geometry: 0,
                    place: moved(-10.0, 0.0, 2.0),
                },
            ],
            entities: vec![BodyEntity {
                body: 1,
                id: PERIMETER,
            }],
            ..LevelCollision::default()
        });
        let hit = index
            .raycast([0.0, 0.0, 1.0], [20.0, 0.0, 1.0])
            .expect("the perimeter wall");
        assert_eq!(hit.entity, Some(PERIMETER));
        let other = index
            .raycast([0.0, 0.0, 1.0], [-20.0, 0.0, 1.0])
            .expect("the other wall");
        assert_eq!(other.entity, None, "a wall of no entity");
        let shown = index.with_bodies(vec![Body {
            geometry: 0,
            place: moved(10.0, 0.0, 2.0),
        }]);
        assert_eq!(
            shown
                .raycast([0.0, 0.0, 1.0], [20.0, 0.0, 1.0])
                .expect("shown")
                .entity,
            None,
            "the solids of a shown slice name no level entity"
        );
    }

    #[test]
    fn a_ray_over_many_cells_meets_walls_of_many_cells_at_the_nearest() {
        // Walls 0.25 m thick across x, 200 m long in y: each is in several cell rows, and the
        // line starts in a row past their first.
        let index = index(
            vec![Geometry::Box {
                half_extents: [0.125, 100.0, 2.0],
            }],
            vec![
                Body {
                    geometry: 0,
                    place: moved(150.0, 0.0, 2.0),
                },
                Body {
                    geometry: 0,
                    place: moved(70.0, 0.0, 2.0),
                },
            ],
        );
        let hit = index
            .raycast([0.0, 40.0, 1.0], [200.0, 75.0, 1.0])
            .expect("wall");
        assert!((hit.point[0] - 69.875).abs() < TOLERANCE, "{hit:?}");
        let back = index
            .raycast([200.0, -75.0, 1.0], [0.0, -40.0, 1.0])
            .expect("from the other side");
        assert!((back.point[0] - 150.125).abs() < TOLERANCE, "{back:?}");
    }

    #[test]
    fn an_entering_ray_meets_a_wall_from_outside_only() {
        // A box 2 m thick across x from x = 9 to x = 11.
        let index = index(
            vec![Geometry::Box {
                half_extents: [1.0, 5.0, 2.0],
            }],
            vec![Body {
                geometry: 0,
                place: moved(10.0, 0.0, 2.0),
            }],
        );
        let hit = index
            .entering_hit([0.0, 0.0, 1.0], [20.0, 0.0, 1.0])
            .expect("wall");
        assert!((hit.point[0] - 9.0).abs() < TOLERANCE, "{hit:?}");
        assert!((hit.normal[0] + 1.0).abs() < TOLERANCE);
        assert_eq!(
            index.entering_hit([10.0, 0.0, 1.0], [20.0, 0.0, 1.0]),
            None,
            "from inside, out"
        );
        assert!(
            index.raycast([10.0, 0.0, 1.0], [20.0, 0.0, 1.0]).is_some(),
            "the way out is a surface either side"
        );
    }

    #[test]
    fn other_bodies_share_the_shapes() {
        let level = index(vec![deck()], Vec::new());
        assert_eq!(level.floor_at(0.0, 0.0, 1.0), None);
        let shown = level.with_bodies(vec![Body {
            geometry: 0,
            place: moved(0.0, 0.0, 1.0),
        }]);
        assert!((shown.floor_at(0.0, 0.0, 1.0).expect("deck") - 1.0).abs() < TOLERANCE);
        assert_eq!(shown.geometry_count(), 1);
    }

    #[test]
    fn an_empty_level_has_no_floor_and_bad_bodies_are_left_out() {
        let empty = CollisionIndex::default();
        assert_eq!(empty.floor_at(0.0, 0.0, 0.0), None);
        assert_eq!(empty.raycast([0.0; 3], [1.0, 0.0, 0.0]), None);
        let flat = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0; 4]];
        let index = index(
            vec![deck()],
            vec![
                Body {
                    geometry: 0,
                    place: flat,
                },
                Body {
                    geometry: 7,
                    place: IDENTITY_AFFINE,
                },
            ],
        );
        assert_eq!(index.body_count(), 0);
    }

    /// Three mob places of the open world's starting beach (the hunt starts of the tools
    /// repository's test client config), where retail beach mobs walk.
    const BEACH_STARTS: [[f32; 2]; 3] = [[7171.3, 3160.2], [9696.3, 2260.2], [7971.3, 4685.2]];
    /// The half side of the square of points around each place: a mob walks there.
    const BEACH_HALF_SIDE_M: f32 = 96.0;
    /// The spacing of the points, m.
    const BEACH_SPACING_M: f32 = 1.5;
    /// A mob's walk line step (`sim::mob_ai` `FLOOR_STEP_M`).
    const WALK_STEP_M: f32 = 0.5;
    /// A height over the beach's floors, m.
    const ABOVE_BEACH_M: f32 = 120.0;
    /// The knee height of a walk step's wall ray over its floor (`sim::mob_ai` `STEP_UP_M`).
    const KNEE_M: f32 = 0.5;
    /// The longest mean time of one walk step (a floor and a wall ray), µs, on the 28-core
    /// development PC (2026-10-31): 1.82 with the first-cell check on every body of a ray, 1.55
    /// with it only on rays over several cells and a mesh search that stops at the nearest hit.
    const MAX_WALK_STEP_US: f64 = 1.7;
    const US_PER_S: f64 = 1e6;

    /// Run with `NW_CONTENT_DIR` set:
    /// `cargo test --release -p nw-world walk_steps_on_the_beach -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the build 25810808 collision file in NW_CONTENT_DIR; a release timing"]
    fn walk_steps_on_the_beach_are_fast() {
        const LEVEL: &str = "newworld_vitaeeterna";
        let level =
            LevelCollision::load(&nw_content::layout::repo_layout(), LEVEL).expect("collision");

        let index = CollisionIndex::new(LevelCollision {
            deferred: Vec::new(),
            ..level
        });
        // A few hundred points a side.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a few hundred"
        )]
        let side = (2.0 * BEACH_HALF_SIDE_M / BEACH_SPACING_M) as u32;
        let mut points = Vec::new();
        for [x, y] in BEACH_STARTS {
            for row in 0..side {
                for column in 0..side {
                    points.push([
                        x - BEACH_HALF_SIDE_M + column as f32 * BEACH_SPACING_M,
                        y - BEACH_HALF_SIDE_M + row as f32 * BEACH_SPACING_M,
                    ]);
                }
            }
        }
        let started = std::time::Instant::now();
        let (mut floors, mut walls) = (0_u32, 0_u32);
        for [x, y] in &points {
            let floor = index.floor_at(*x, *y, ABOVE_BEACH_M);
            floors += u32::from(floor.is_some());
            let knee = floor.unwrap_or(0.0) + KNEE_M;
            walls += u32::from(
                index
                    .raycast([*x, *y, knee], [*x + WALK_STEP_M, *y, knee])
                    .is_some(),
            );
        }
        let step_us = started.elapsed().as_secs_f64() * US_PER_S / points.len() as f64;
        println!(
            "beach walk steps: {} points, {floors} on a structure, {walls} walls; {step_us:.3} us a step",
            points.len()
        );
        assert!(floors > 0, "the beach has structures");
        assert!(step_us < MAX_WALK_STEP_US, "{step_us:.3} us a step");
    }
}
