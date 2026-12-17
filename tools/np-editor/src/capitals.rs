// SPDX-License-Identifier: AGPL-3.0-or-later
//! Capitals as the editor shows them: the placements of a `*.capitals.json` file, with the
//! footprint that the server's reader (`nw_world::capitals`) leaves out.

use serde::Deserialize;

/// The slice name of a capital that is a plot, not a slice.
pub const PLOT_SLICE: &str = "<PLOT>";

/// The folder of slices the level build generated: the point spawners of a region.
const GENERATED_FOLDER: &str = "coatgen";
/// The file ending of a slice, left out of short names.
const SLICE_SUFFIX: &str = ".dynamicslice";

/// What a capital places.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapitalKind {
    /// A slice placed by hand: a building, a camp, a prop group.
    Slice,
    /// A generated slice: a point spawner of creatures, loot or gatherables.
    Spawner,
    /// A plot: claimed ground with no slice of its own.
    Plot,
}

/// The ground shape a capital claims.
#[derive(Debug, Clone, PartialEq)]
pub enum Footprint {
    /// A circle around the capital.
    Circle {
        /// Radius in meters.
        radius: f32,
    },
    /// A rectangle around the capital, turned with it.
    Rectangle {
        /// Size along the capital's own x axis, in meters.
        width: f32,
        /// Size along the capital's own y axis, in meters.
        height: f32,
    },
    /// A shape the editor does not know.
    Unknown,
}

impl Footprint {
    /// The radius of the circle that holds the shape.
    pub fn reach(&self) -> f32 {
        match self {
            Self::Circle { radius } => *radius,
            Self::Rectangle { width, height } => width.hypot(*height) / 2.0,
            Self::Unknown => 0.0,
        }
    }

    /// The ground area of the shape, in square meters.
    pub fn area(&self) -> f32 {
        match self {
            Self::Circle { radius } => std::f32::consts::PI * radius * radius,
            Self::Rectangle { width, height } => width * height,
            Self::Unknown => 0.0,
        }
    }
}

/// One placement.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Capital {
    /// The capital's GUID.
    pub id: String,
    /// World position in the game's axes: x east, y north, z up.
    pub position: [f32; 3],
    /// Rotation quaternion (x, y, z, w) in the game's axes.
    pub rotation: [f32; 4],
    /// Uniform scale, if the file gives one.
    pub scale: Option<f32>,
    /// The slice path, or [`PLOT_SLICE`].
    pub slice_name: String,
    /// The slice variant, if the file gives one.
    pub variant_name: Option<String>,
    /// The slice's asset id text.
    pub slice_asset_id: String,
    /// The ground shape, if the file gives one.
    pub footprint: Option<Footprint>,
    /// Index of the capital's file in its region's file list.
    pub file: usize,
    /// Whether the capital was deleted in the editor; a deleted capital keeps its place in the
    /// list so that the others keep their indexes.
    pub deleted: bool,
}

impl Capital {
    /// Whether the capital is a plot.
    pub fn is_plot(&self) -> bool {
        self.slice_name == PLOT_SLICE
    }

    /// What the capital places.
    pub fn kind(&self) -> CapitalKind {
        let folder = self
            .slice_name
            .split(['/', '\\'])
            .next()
            .unwrap_or_default();
        if self.is_plot() {
            CapitalKind::Plot
        } else if folder.eq_ignore_ascii_case(GENERATED_FOLDER) {
            CapitalKind::Spawner
        } else {
            CapitalKind::Slice
        }
    }

    /// The last part of the slice path without its file ending, for labels.
    pub fn short_name(&self) -> &str {
        let name = self
            .slice_name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&self.slice_name);
        name.strip_suffix(SLICE_SUFFIX).unwrap_or(name)
    }

    /// The turn around the up axis in radians, counterclockwise seen from above.
    pub fn yaw(&self) -> f32 {
        let [x, y, z, w] = self.rotation;
        (2.0 * (w * z + x * y)).atan2(1.0 - 2.0 * (y * y + z * z))
    }

    /// Whether the world point is inside the footprint.
    pub fn footprint_holds(&self, x: f32, y: f32) -> bool {
        let (dx, dy) = (x - self.position[0], y - self.position[1]);
        match self.footprint {
            Some(Footprint::Circle { radius }) => dx.hypot(dy) <= radius,
            Some(Footprint::Rectangle { width, height }) => {
                let (sin, cos) = self.yaw().sin_cos();
                // Into the capital's own axes: turn back by its yaw.
                let (local_x, local_y) = (dx * cos + dy * sin, dy * cos - dx * sin);
                local_x.abs() <= width / 2.0 && local_y.abs() <= height / 2.0
            }
            Some(Footprint::Unknown) | None => false,
        }
    }

    /// The outline of the footprint as world points (x, y), closed by joining last to first.
    /// `spacing` is the longest step between points in meters.
    pub fn outline(&self, spacing: f32) -> Vec<[f32; 2]> {
        const MIN_CIRCLE_POINTS: usize = 8;
        const MAX_CIRCLE_POINTS: usize = 64;
        let [x, y, _] = self.position;
        match self.footprint {
            Some(Footprint::Circle { radius }) => {
                let around = std::f32::consts::TAU * radius;
                let points = ((around / spacing).ceil() as usize)
                    .clamp(MIN_CIRCLE_POINTS, MAX_CIRCLE_POINTS);
                (0..points)
                    .map(|index| {
                        let angle = std::f32::consts::TAU * index as f32 / points as f32;
                        [x + radius * angle.cos(), y + radius * angle.sin()]
                    })
                    .collect()
            }
            Some(Footprint::Rectangle { width, height }) => {
                let (sin, cos) = self.yaw().sin_cos();
                let (half_x, half_y) = (width / 2.0, height / 2.0);
                let corners = [
                    [-half_x, -half_y],
                    [half_x, -half_y],
                    [half_x, half_y],
                    [-half_x, half_y],
                ];
                let mut points = Vec::new();
                for (index, from) in corners.iter().enumerate() {
                    let to = corners[(index + 1) % corners.len()];
                    let length = (to[0] - from[0]).hypot(to[1] - from[1]);
                    let steps = ((length / spacing).ceil() as usize).max(1);
                    for step in 0..steps {
                        let along = step as f32 / steps as f32;
                        let local_x = from[0] + (to[0] - from[0]) * along;
                        let local_y = from[1] + (to[1] - from[1]) * along;
                        points.push([
                            x + local_x * cos - local_y * sin,
                            y + local_x * sin + local_y * cos,
                        ]);
                    }
                }
                points
            }
            Some(Footprint::Unknown) | None => Vec::new(),
        }
    }
}

#[derive(Deserialize)]
struct CapitalsFile {
    #[serde(rename = "Capitals", default)]
    capitals: Vec<CapitalJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapitalJson {
    id: String,
    world_position: Vector3Json,
    rotation: QuaternionJson,
    scale: Option<f32>,
    slice_name: String,
    variant_name: Option<String>,
    #[serde(default)]
    slice_asset_id: String,
    footprint: Option<FootprintJson>,
}

/// A footprint as the file spells it. It is read field by field, not as a tagged choice: the
/// editor keeps the exact text of numbers, and tagged choices cannot be read then.
#[derive(Deserialize)]
struct FootprintJson {
    #[serde(rename = "type", default)]
    kind: String,
    radius: Option<f32>,
    width: Option<f32>,
    height: Option<f32>,
}

impl From<FootprintJson> for Footprint {
    fn from(shape: FootprintJson) -> Self {
        match (shape.kind.as_str(), shape.radius, shape.width, shape.height) {
            ("Circle", Some(radius), _, _) => Self::Circle { radius },
            ("Rectangle", _, Some(width), Some(height)) => Self::Rectangle { width, height },
            _ => Self::Unknown,
        }
    }
}

#[derive(Deserialize)]
struct Vector3Json {
    x: f32,
    y: f32,
    z: f32,
}

#[derive(Deserialize)]
struct QuaternionJson {
    x: f32,
    y: f32,
    z: f32,
    w: f32,
}

/// Reads the capitals of one `*.capitals.json` file; `file` is its index in the region's list.
pub fn parse_capitals(bytes: &[u8], file: usize) -> Result<Vec<Capital>, serde_json::Error> {
    let parsed: CapitalsFile = serde_json::from_slice(bytes)?;
    Ok(parsed
        .capitals
        .into_iter()
        .map(|capital| Capital {
            id: capital.id,
            position: [
                capital.world_position.x,
                capital.world_position.y,
                capital.world_position.z,
            ],
            rotation: [
                capital.rotation.x,
                capital.rotation.y,
                capital.rotation.z,
                capital.rotation.w,
            ],
            scale: capital.scale,
            slice_name: capital.slice_name,
            variant_name: capital.variant_name,
            slice_asset_id: capital.slice_asset_id,
            footprint: capital.footprint.map(Footprint::from),
            file,
            deleted: false,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"{ "Capitals": [
        { "id": "606d8ebd-d45b-d496-6e24-4b5252ffbe0c",
          "worldPosition": { "x": 100.0, "y": 200.0, "z": 50.0 },
          "rotation": { "x": 0.0, "y": 0.0, "z": 0.7071068, "w": 0.7071068 },
          "footprint": { "type": "Rectangle", "id": "a", "width": 30.0, "height": 10.0 },
          "sliceName": "POIs/Ancient/Temple_Master",
          "sliceAssetId": "{CBB4712C-CB06-5AA4-AAC6-7B02791EA649}:2" },
        { "id": "f6954e95-7da2-1a6d-2a04-f31cdde11947",
          "worldPosition": { "x": 0.0, "y": 0.0, "z": 0.0 },
          "rotation": { "x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0 },
          "scale": 2.0,
          "footprint": { "type": "Circle", "id": "b", "radius": 3.0 },
          "sliceName": "<PLOT>",
          "sliceAssetId": "{00000000-0000-0000-0000-000000000000}:0" },
        { "id": "0",
          "worldPosition": { "x": 0.0, "y": 0.0, "z": 0.0 },
          "rotation": { "x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0 },
          "footprint": { "type": "Blob", "id": "c" },
          "sliceName": "x" }
    ] }"#;

    #[test]
    fn a_file_reads_with_its_footprints() {
        let capitals = parse_capitals(FILE.as_bytes(), 7).expect("parse");
        assert_eq!(capitals.len(), 3);
        assert_eq!(capitals[0].short_name(), "Temple_Master");
        assert_eq!(capitals[0].file, 7);
        assert_eq!(
            capitals[0].footprint,
            Some(Footprint::Rectangle {
                width: 30.0,
                height: 10.0
            })
        );
        assert!(capitals[1].is_plot());
        assert_eq!(capitals[1].scale, Some(2.0));
        assert_eq!(capitals[2].footprint, Some(Footprint::Unknown));
        assert_eq!(capitals[0].kind(), CapitalKind::Slice);
        assert_eq!(capitals[1].kind(), CapitalKind::Plot);
        let mut spawner = capitals[0].clone();
        spawner.slice_name =
            r"CoatGen\afd8db3d\PointSpawner_Wolf_787081411.dynamicslice".to_owned();
        assert_eq!(spawner.kind(), CapitalKind::Spawner);
        assert_eq!(spawner.short_name(), "PointSpawner_Wolf_787081411");
    }

    #[test]
    fn a_turned_rectangle_holds_points_along_its_turned_axes() {
        let capitals = parse_capitals(FILE.as_bytes(), 0).expect("parse");
        let temple = &capitals[0];
        // A quarter turn: the 30 m side now runs north to south.
        assert!((temple.yaw() - std::f32::consts::FRAC_PI_2).abs() < 1e-4);
        assert!(temple.footprint_holds(100.0, 214.0));
        assert!(!temple.footprint_holds(114.0, 200.0));
        assert!(temple.footprint_holds(104.0, 200.0));
        let outline = temple.outline(100.0);
        assert_eq!(outline.len(), 4);
        for [x, y] in outline {
            assert!(((x - 100.0).abs() - 5.0).abs() < 1e-3);
            assert!(((y - 200.0).abs() - 15.0).abs() < 1e-3);
        }
    }

    #[test]
    fn a_circle_outline_stays_on_its_radius() {
        let capitals = parse_capitals(FILE.as_bytes(), 0).expect("parse");
        let plot = &capitals[1];
        let outline = plot.outline(1.0);
        assert!(outline.len() >= 8);
        for [x, y] in outline {
            assert!((x.hypot(y) - 3.0).abs() < 1e-4);
        }
        assert!(plot.footprint_holds(2.0, 2.0));
        assert!(!plot.footprint_holds(3.0, 3.0));
    }
}
