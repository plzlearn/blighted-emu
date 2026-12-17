// SPDX-License-Identifier: AGPL-3.0-or-later
//! A region's water surfaces, from its water tree (`region.waterqt`). The tree's layout is
//! described in `nw_world::water`: nodes in breadth-first order, a node with the inner height and
//! no flags has four children (low x and low y first), any other node is one square of water
//! where its flags are not 0.

use nw_formats::objectstream::{Element, ObjectStreamError, lowercase_crc32, parse_object_stream};

/// The height that marks a node with children.
const INNER_NODE_HEIGHT: f32 = 65_535.0;
/// Children of an inner node.
const CHILDREN: usize = 4;

/// One square of water.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaterSquare {
    /// West edge in the region's own meters.
    pub x: f32,
    /// South edge in the region's own meters.
    pub y: f32,
    /// Side length in meters.
    pub size: f32,
    /// Height of the surface in meters.
    pub height: f32,
    /// The node's flags (first byte: sea `0x0a`, lake or river `0x07`, pond `0x04`).
    pub flags: u32,
}

/// Error from reading a water tree.
#[derive(Debug)]
pub enum WaterError {
    /// The file is not an object stream.
    Stream(ObjectStreamError),
    /// The stream has no node list.
    NoNodes,
    /// The nodes do not form one whole tree.
    BrokenTree,
}

impl std::fmt::Display for WaterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stream(error) => write!(f, "{error}"),
            Self::NoNodes => write!(f, "the water tree has no node list"),
            Self::BrokenTree => write!(f, "the water tree's nodes do not form one tree"),
        }
    }
}

impl From<ObjectStreamError> for WaterError {
    fn from(error: ObjectStreamError) -> Self {
        Self::Stream(error)
    }
}

/// Reads the nodes (height, flags) of a water tree file.
fn nodes_of(root: &Element) -> Result<Vec<(f32, u32)>, WaterError> {
    let element = lowercase_crc32("element");
    let (height, flags) = (lowercase_crc32("height"), lowercase_crc32("flags"));
    let list = root
        .children
        .iter()
        .max_by_key(|child| child.children.len())
        .ok_or(WaterError::NoNodes)?;
    list.children_named(element)
        .map(|node| {
            Ok((
                node.child(height).ok_or(WaterError::NoNodes)?.as_f32()?,
                node.child(flags).ok_or(WaterError::NoNodes)?.as_u32()?,
            ))
        })
        .collect()
}

/// The water squares of a tree whose root covers `region_size` meters.
pub fn squares_of(nodes: &[(f32, u32)], region_size: f32) -> Result<Vec<WaterSquare>, WaterError> {
    let is_inner = |(height, flags): (f32, u32)| height >= INNER_NODE_HEIGHT && flags == 0;
    // Breadth-first: each node's square, in node order; inner nodes take the next four unused.
    let mut places = vec![(0.0_f32, 0.0_f32, region_size)];
    let mut squares = Vec::new();
    let mut index = 0;
    while index < places.len() {
        let (x, y, size) = places[index];
        let &node = nodes.get(index).ok_or(WaterError::BrokenTree)?;
        if is_inner(node) {
            let half = size / 2.0;
            for child in 0..CHILDREN {
                let east = (child & 1) as f32;
                let north = (child >> 1) as f32;
                places.push((x + east * half, y + north * half, half));
            }
        } else if node.1 != 0 {
            squares.push(WaterSquare {
                x,
                y,
                size,
                height: node.0,
                flags: node.1,
            });
        }
        index += 1;
    }
    if places.len() != nodes.len() {
        return Err(WaterError::BrokenTree);
    }
    Ok(squares)
}

/// Reads the water squares of a `region.waterqt` file.
pub fn parse_water(bytes: &[u8], region_size: f32) -> Result<Vec<WaterSquare>, WaterError> {
    let root = parse_object_stream(bytes)?;
    squares_of(&nodes_of(&root)?, region_size)
}

/// The water surface at a place in the region's own meters, if there is water.
pub fn surface_at(squares: &[WaterSquare], x: f32, y: f32) -> Option<f32> {
    squares
        .iter()
        .find(|square| {
            x >= square.x
                && x < square.x + square.size
                && y >= square.y
                && y < square.y + square.size
        })
        .map(|square| square.height)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INNER: (f32, u32) = (INNER_NODE_HEIGHT, 0);
    const DRY: (f32, u32) = (0.0, 0);

    #[test]
    fn leaves_take_their_quarter_of_the_parent() {
        // Root, then its four children; the north-east child has four children of its own.
        let nodes = [
            INNER,
            (40.0, 0x0a),
            DRY,
            DRY,
            INNER,
            DRY,
            DRY,
            (55.5, 0x07),
            DRY,
        ];
        let squares = squares_of(&nodes, 2048.0).expect("tree");
        assert_eq!(
            squares,
            [
                WaterSquare {
                    x: 0.0,
                    y: 0.0,
                    size: 1024.0,
                    height: 40.0,
                    flags: 0x0a
                },
                WaterSquare {
                    x: 1024.0,
                    y: 1536.0,
                    size: 512.0,
                    height: 55.5,
                    flags: 0x07
                },
            ]
        );
        assert_eq!(surface_at(&squares, 10.0, 10.0), Some(40.0));
        assert_eq!(surface_at(&squares, 1100.0, 1600.0), Some(55.5));
        assert_eq!(surface_at(&squares, 1100.0, 100.0), None);
    }

    #[test]
    fn a_tree_with_missing_or_spare_nodes_is_refused() {
        assert!(squares_of(&[INNER, DRY], 2048.0).is_err());
        assert!(squares_of(&[DRY, DRY], 2048.0).is_err());
    }
}
