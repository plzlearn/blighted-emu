// SPDX-License-Identifier: AGPL-3.0-or-later
//! Static meshes (`.cgf`): the triangles the game draws for a building, a rock or a prop.
//!
//! A mesh file is a chunk file (`nw_formats::chunk_file`). Layout Observed in the install of
//! 2026-12 (`objects/crafting/architecture/ancient_temple/jav_struc_ruins_pyramid_column_a.cgf`
//! and the surveys of `--mesh-survey`):
//! - a node chunk (`0x100b`, version `0x824`) names a mesh chunk and holds a transform;
//! - a mesh chunk (`0x1000`, version `0x802`) holds its vertex and index counts, the id of its
//!   subsets chunk, and a table of stream chunk ids by stream kind (positions, normals, texture
//!   coordinates, colors, a second color set, indices, tangents, ...), eight slots per kind;
//! - the subsets chunk (`0x1017`) splits the indices into runs, one per sub-material;
//! - a stream is either a data stream chunk (`0x1016`) with its bytes in the file, or a stream
//!   reference chunk (`0x300b`) that names a run of bytes in the mesh's heap file (`.cgfheap`,
//!   next to the mesh): its place, its size and the size of one element;
//! - positions, colors and texture coordinates usually share one stream of 16-byte vertices:
//!   four half floats (x, y, z, 1), four color bytes, two half floats (u, v);
//! - the tangent stream holds two vectors of four signed 16-bit values per vertex, the tangent
//!   and the bitangent; the normal is their cross product, turned by the sign of the tangent's
//!   fourth value;
//! - the material name chunk (`0x1014`, version `0x804`) holds the material's asset GUID as text
//!   and, per sub-material, how it is used for physics and its name.

use nw_formats::chunk_file::{Chunk, ChunkFileError, chunks};

const NODE_CHUNK: u16 = 0x100b;
const MESH_CHUNK: u16 = 0x1000;
const MESH_VERSION: u16 = 0x802;
const SUBSETS_CHUNK: u16 = 0x1017;
const DATA_STREAM_CHUNK: u16 = 0x1016;
const HEAP_STREAM_CHUNK: u16 = 0x300b;
const MATERIAL_NAME_CHUNK: u16 = 0x1014;

/// Stream kinds, by their row in a mesh chunk's stream table.
const POSITIONS: usize = 0;
const NORMALS: usize = 1;
const TEXTURE_COORDINATES: usize = 2;
const INDICES: usize = 5;
const TANGENTS: usize = 6;
const QTANGENTS: usize = 12;
#[cfg(test)]
const STREAM_KINDS: usize = 16;
const STREAM_SLOTS: usize = 8;

/// The mesh chunk's "holds no geometry" flag.
const MESH_IS_EMPTY: u32 = 1;
const MESH_VERTICES_AT: usize = 8;
const MESH_INDICES_AT: usize = 12;
const MESH_SUBSETS_ID_AT: usize = 20;
const MESH_STREAMS_AT: usize = 28;

const NODE_NAME_LEN: usize = 64;
const NODE_OBJECT_AT: usize = 64;
const NODE_PARENT_AT: usize = 68;
const NODE_TRANSFORM_AT: usize = 84;
/// Node translations are stored in centimeters.
const NODE_UNITS_PER_METER: f32 = 100.0;
/// Nodes whose name starts with this hold a coarser copy of the mesh.
const LOD_NODE_PREFIX: &str = "$lod";
const NO_CHUNK: u32 = 0xffff_ffff;

const SUBSETS_COUNT_AT: usize = 4;
const SUBSETS_AT: usize = 16;
const SUBSET_LEN: usize = 36;

/// The bytes of the material's name in a material name chunk, by the chunk's version: the older
/// version holds a path, the newer one an asset GUID as text.
const MATERIAL_NAME_LENGTHS: [(u16, usize); 2] = [(0x802, 128), (0x804, 64)];
/// A sub-material used for physics only (the engine's default proxy type): it is not drawn.
const PHYSICS_PROXY: u32 = 0x1100;

/// The most vertices or indices a mesh may hold here.
const MAX_ELEMENTS: usize = 8_000_000;

/// A mesh file that cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeshError {
    /// The file is not a chunk file, or a chunk is cut short.
    Chunks(ChunkFileError),
    /// A chunk is too short for what it must hold.
    Short(&'static str),
    /// A stream names bytes outside the heap file or the chunk.
    StreamOutside(&'static str),
    /// The mesh needs its heap file, and there is none.
    NoHeap,
    /// A layout this reader does not know.
    Unsupported(String),
}

impl std::fmt::Display for MeshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Chunks(error) => write!(f, "{error}"),
            Self::Short(what) => write!(f, "the {what} chunk is cut short"),
            Self::StreamOutside(what) => write!(f, "the {what} stream lies outside its file"),
            Self::NoHeap => write!(f, "the mesh has no heap file"),
            Self::Unsupported(what) => write!(f, "{what} is not supported"),
        }
    }
}

impl From<ChunkFileError> for MeshError {
    fn from(error: ChunkFileError) -> Self {
        Self::Chunks(error)
    }
}

/// The triangles of one sub-material of a mesh, in the game's axes (x east, y north, z up) and
/// in meters.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MeshPart {
    /// Index of the sub-material in the mesh's material.
    pub material: usize,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    /// Three per triangle, into this part's vertices.
    pub indices: Vec<u32>,
}

/// A sub-material as the mesh file names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubMaterialName {
    pub name: String,
    /// It is used for physics only.
    pub physics_only: bool,
}

/// What a mesh file holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MeshFile {
    /// The drawn parts.
    pub parts: Vec<MeshPart>,
    /// The material: an asset GUID as text, or a path without extension.
    pub material: Option<String>,
    /// The material's sub-materials, as the mesh names them.
    pub sub_materials: Vec<SubMaterialName>,
}

impl MeshFile {
    /// The corners of the box around every part: (min, max).
    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let mut points = self.parts.iter().flat_map(|part| &part.positions);
        let first = *points.next()?;
        Some(points.fold((first, first), |(mut min, mut max), point| {
            for axis in 0..3 {
                min[axis] = min[axis].min(point[axis]);
                max[axis] = max[axis].max(point[axis]);
            }
            (min, max)
        }))
    }

    /// Triangles in all parts.
    pub fn triangles(&self) -> usize {
        self.parts.iter().map(|part| part.indices.len() / 3).sum()
    }
}

fn u32_at(bytes: &[u8], at: usize, what: &'static str) -> Result<u32, MeshError> {
    bytes
        .get(at..at + 4)
        .and_then(|slice| slice.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or(MeshError::Short(what))
}

fn f32_at(bytes: &[u8], at: usize, what: &'static str) -> Result<f32, MeshError> {
    u32_at(bytes, at, what).map(f32::from_bits)
}

/// The value of a 16-bit float.
pub fn half_to_f32(half: u16) -> f32 {
    let sign = if half & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = i32::from((half >> 10) & 0x1f);
    let fraction = f32::from(half & 0x3ff);
    let value = match exponent {
        0 => fraction * 2f32.powi(-24),
        0x1f => {
            if fraction == 0.0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => (1.0 + fraction / 1024.0) * 2f32.powi(exponent - 15),
    };
    sign * value
}

fn half_at(bytes: &[u8], at: usize) -> f32 {
    half_to_f32(u16::from_le_bytes([bytes[at], bytes[at + 1]]))
}

fn float_at(bytes: &[u8], at: usize) -> f32 {
    f32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn snorm_at(bytes: &[u8], at: usize) -> f32 {
    f32::from(i16::from_le_bytes([bytes[at], bytes[at + 1]])) / 32767.0
}

/// One stream: its bytes and the size of one element.
#[derive(Debug, Clone, Copy)]
struct Stream<'a> {
    data: &'a [u8],
    element: usize,
}

impl<'a> Stream<'a> {
    fn count(&self) -> usize {
        self.data.len().checked_div(self.element).unwrap_or(0)
    }

    fn element(&self, index: usize) -> &'a [u8] {
        &self.data[index * self.element..(index + 1) * self.element]
    }
}

/// The stream of chunk `id`.
fn stream_of<'a>(
    all: &[Chunk<'a>],
    heap: Option<&'a [u8]>,
    id: u32,
    what: &'static str,
) -> Result<Option<Stream<'a>>, MeshError> {
    let Some(chunk) = all.iter().find(|chunk| chunk.id == id) else {
        return Ok(None);
    };
    let stream = match chunk.kind {
        HEAP_STREAM_CHUNK => {
            let offset = u32_at(chunk.data, 8, what)? as usize;
            let size = u32_at(chunk.data, 12, what)? as usize;
            let element = u32_at(chunk.data, 16, what)? as usize;
            let heap = heap.ok_or(MeshError::NoHeap)?;
            let data = offset
                .checked_add(size)
                .and_then(|end| heap.get(offset..end))
                .ok_or(MeshError::StreamOutside(what))?;
            Stream { data, element }
        }
        DATA_STREAM_CHUNK => {
            // Flags, stream kind, (from version 0x801) stream index, count, element size, two
            // reserved words, then the bytes.
            let with_index = chunk.version >= 0x801;
            let count_at = if with_index { 12 } else { 8 };
            let count = u32_at(chunk.data, count_at, what)? as usize;
            let element = (u32_at(chunk.data, count_at + 4, what)? & 0xffff) as usize;
            let data_at = count_at + 16;
            let data = count
                .checked_mul(element)
                .and_then(|size| size.checked_add(data_at))
                .and_then(|end| chunk.data.get(data_at..end))
                .ok_or(MeshError::StreamOutside(what))?;
            Stream { data, element }
        }
        other => {
            return Err(MeshError::Unsupported(format!(
                "a {what} stream in a chunk of type {other:#06x}"
            )));
        }
    };
    if stream.element == 0 || stream.count() > MAX_ELEMENTS {
        return Err(MeshError::StreamOutside(what));
    }
    Ok(Some(stream))
}

/// A node's transform: the rows of its matrix are the axes and then the translation.
#[derive(Debug, Clone, Copy, PartialEq)]
struct NodeTransform {
    axes: [[f32; 3]; 3],
    translation: [f32; 3],
}

impl NodeTransform {
    #[cfg(test)]
    const IDENTITY: Self = Self {
        axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        translation: [0.0; 3],
    };

    fn point(&self, point: [f32; 3]) -> [f32; 3] {
        let turned = self.vector(point);
        [
            turned[0] + self.translation[0],
            turned[1] + self.translation[1],
            turned[2] + self.translation[2],
        ]
    }

    fn vector(&self, vector: [f32; 3]) -> [f32; 3] {
        let mut out = [0.0; 3];
        for (axis, value) in self.axes.iter().zip(vector) {
            for (slot, part) in out.iter_mut().zip(axis) {
                *slot += part * value;
            }
        }
        out
    }

    /// This transform applied first, then `outer`.
    fn then(&self, outer: &Self) -> Self {
        Self {
            axes: self.axes.map(|axis| outer.vector(axis)),
            translation: outer.point(self.translation),
        }
    }
}

struct Node<'a> {
    id: u32,
    name: &'a str,
    object: u32,
    parent: u32,
    transform: NodeTransform,
}

fn node_of<'a>(chunk: &Chunk<'a>) -> Result<Node<'a>, MeshError> {
    let name = chunk
        .data
        .get(..NODE_NAME_LEN)
        .ok_or(MeshError::Short("node"))?;
    let end = name
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(name.len());
    let mut rows = [[0.0; 3]; 4];
    for (row, values) in rows.iter_mut().enumerate() {
        for (column, value) in values.iter_mut().enumerate() {
            *value = f32_at(
                chunk.data,
                NODE_TRANSFORM_AT + (row * 4 + column) * 4,
                "node",
            )?;
        }
    }
    Ok(Node {
        id: chunk.id,
        name: std::str::from_utf8(&name[..end]).unwrap_or(""),
        object: u32_at(chunk.data, NODE_OBJECT_AT, "node")?,
        parent: u32_at(chunk.data, NODE_PARENT_AT, "node")?,
        transform: NodeTransform {
            axes: [rows[0], rows[1], rows[2]],
            translation: rows[3].map(|value| value / NODE_UNITS_PER_METER),
        },
    })
}

/// The transform of `node` with its parents' applied.
fn world_transform(node: &Node<'_>, nodes: &[Node<'_>]) -> NodeTransform {
    let mut transform = node.transform;
    let mut parent = node.parent;
    for _ in 0..nodes.len() {
        let Some(above) = nodes
            .iter()
            .find(|other| other.id == parent && parent != NO_CHUNK)
        else {
            break;
        };
        transform = transform.then(&above.transform);
        parent = above.parent;
    }
    transform
}

fn material_of(chunk: &Chunk<'_>, file: &mut MeshFile) -> Result<(), MeshError> {
    let what = "material name";
    let Some(&(_, name_len)) = MATERIAL_NAME_LENGTHS
        .iter()
        .find(|(version, _)| *version == chunk.version)
    else {
        return Err(MeshError::Unsupported(format!(
            "material name chunk version {:#x}",
            chunk.version
        )));
    };
    let name = chunk.data.get(..name_len).ok_or(MeshError::Short(what))?;
    let end = name
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(name.len());
    file.material = Some(String::from_utf8_lossy(&name[..end]).into_owned());
    let count = u32_at(chunk.data, name_len, what)? as usize;
    let uses_at = name_len + 4;
    let names_at = count
        .checked_mul(4)
        .and_then(|size| size.checked_add(uses_at))
        .ok_or(MeshError::Short(what))?;
    let mut names = chunk
        .data
        .get(names_at..)
        .ok_or(MeshError::Short(what))?
        .split(|byte| *byte == 0);
    for index in 0..count {
        let used = u32_at(chunk.data, uses_at + index * 4, what)?;
        file.sub_materials.push(SubMaterialName {
            name: String::from_utf8_lossy(names.next().unwrap_or_default()).into_owned(),
            physics_only: used == PHYSICS_PROXY,
        });
    }
    Ok(())
}

/// The vertices of a mesh chunk: positions, normals (empty when the file has none) and texture
/// coordinates.
struct Vertices {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
}

fn normalized(vector: [f32; 3]) -> [f32; 3] {
    let length = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if length > 1e-12 {
        vector.map(|value| value / length)
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn vertices_of<'a>(
    mesh: &Chunk<'a>,
    all: &[Chunk<'a>],
    heap: Option<&'a [u8]>,
    count: usize,
) -> Result<Vertices, MeshError> {
    let stream_id =
        |kind: usize| u32_at(mesh.data, MESH_STREAMS_AT + kind * STREAM_SLOTS * 4, "mesh");
    let stream = |kind: usize, what: &'static str| -> Result<Option<Stream<'a>>, MeshError> {
        match stream_id(kind)? {
            0 => Ok(None),
            id => stream_of(all, heap, id, what),
        }
    };
    let positions = stream(POSITIONS, "position")?.ok_or(MeshError::Short("position stream"))?;
    if positions.count() < count {
        return Err(MeshError::StreamOutside("position"));
    }
    let shared = stream_id(POSITIONS)? == stream_id(TEXTURE_COORDINATES)?;
    let mut out = Vertices {
        positions: Vec::with_capacity(count),
        normals: Vec::new(),
        uvs: Vec::with_capacity(count),
    };
    // Positions, and the texture coordinates when they share the stream.
    for index in 0..count {
        let vertex = positions.element(index);
        let (position, uv) = match (positions.element, shared) {
            (16, true) => (
                [half_at(vertex, 0), half_at(vertex, 2), half_at(vertex, 4)],
                Some([half_at(vertex, 12), half_at(vertex, 14)]),
            ),
            (20, true) => (
                [
                    float_at(vertex, 0),
                    float_at(vertex, 4),
                    float_at(vertex, 8),
                ],
                Some([half_at(vertex, 16), half_at(vertex, 18)]),
            ),
            (24, true) => (
                [
                    float_at(vertex, 0),
                    float_at(vertex, 4),
                    float_at(vertex, 8),
                ],
                Some([float_at(vertex, 16), float_at(vertex, 20)]),
            ),
            (12, false) => (
                [
                    float_at(vertex, 0),
                    float_at(vertex, 4),
                    float_at(vertex, 8),
                ],
                None,
            ),
            (8, false) => (
                [half_at(vertex, 0), half_at(vertex, 2), half_at(vertex, 4)],
                None,
            ),
            (size, _) => {
                return Err(MeshError::Unsupported(format!(
                    "a vertex of {size} bytes ({})",
                    if shared { "shared" } else { "positions only" }
                )));
            }
        };
        out.positions.push(position);
        out.uvs.extend(uv);
    }
    if !shared {
        match stream(TEXTURE_COORDINATES, "texture coordinate")? {
            Some(uvs) if uvs.count() >= count => {
                for index in 0..count {
                    let uv = uvs.element(index);
                    out.uvs.push(match uvs.element {
                        8 => [float_at(uv, 0), float_at(uv, 4)],
                        4 => [half_at(uv, 0), half_at(uv, 2)],
                        size => {
                            return Err(MeshError::Unsupported(format!(
                                "a texture coordinate of {size} bytes"
                            )));
                        }
                    });
                }
            }
            _ => out.uvs.resize(count, [0.0, 0.0]),
        }
    }
    // Normals: their own stream, else from the tangents.
    if let Some(normals) =
        stream(NORMALS, "normal")?.filter(|s| s.element == 12 && s.count() >= count)
    {
        out.normals = (0..count)
            .map(|index| {
                let normal = normals.element(index);
                normalized([
                    float_at(normal, 0),
                    float_at(normal, 4),
                    float_at(normal, 8),
                ])
            })
            .collect();
    } else if let Some(tangents) =
        stream(TANGENTS, "tangent")?.filter(|s| s.element == 16 && s.count() >= count)
    {
        out.normals = (0..count)
            .map(|index| {
                let frame = tangents.element(index);
                let tangent = [snorm_at(frame, 0), snorm_at(frame, 2), snorm_at(frame, 4)];
                let bitangent = [snorm_at(frame, 8), snorm_at(frame, 10), snorm_at(frame, 12)];
                let side = if snorm_at(frame, 6) < 0.0 { -1.0 } else { 1.0 };
                normalized(cross(tangent, bitangent).map(|value| value * side))
            })
            .collect();
    } else if let Some(frames) =
        stream(QTANGENTS, "tangent frame")?.filter(|s| s.element == 8 && s.count() >= count)
    {
        out.normals = (0..count)
            .map(|index| {
                let frame = frames.element(index);
                let [x, y, z, w] = [0, 2, 4, 6].map(|at| snorm_at(frame, at));
                // The frame's third axis, turned by the sign of the quaternion's real part.
                let side = if w < 0.0 { -1.0 } else { 1.0 };
                normalized([
                    2.0 * (x * z + y * w) * side,
                    2.0 * (y * z - x * w) * side,
                    (1.0 - 2.0 * (x * x + y * y)) * side,
                ])
            })
            .collect();
    }
    Ok(out)
}

/// Normals from the triangles, for a mesh that stores none: each vertex gets the sum of the
/// normals of its triangles, weighted by their areas.
fn computed_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut normals = vec![[0.0; 3]; positions.len()];
    for triangle in indices.as_chunks::<3>().0 {
        let [a, b, c] =
            [triangle[0], triangle[1], triangle[2]].map(|index| positions[index as usize]);
        let edge =
            |from: [f32; 3], to: [f32; 3]| [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
        let face = cross(edge(a, b), edge(a, c));
        for index in triangle {
            for (slot, value) in normals[*index as usize].iter_mut().zip(face) {
                *slot += value;
            }
        }
    }
    normals.into_iter().map(normalized).collect()
}

/// Reads the mesh file `cgf` with its heap file `heap`, if it has one.
pub fn read_mesh(cgf: &[u8], heap: Option<&[u8]>) -> Result<MeshFile, MeshError> {
    let all = chunks(cgf)?;
    let mut file = MeshFile::default();
    if let Some(chunk) = all.iter().find(|chunk| chunk.kind == MATERIAL_NAME_CHUNK) {
        material_of(chunk, &mut file)?;
    }
    let nodes: Vec<Node<'_>> = all
        .iter()
        .filter(|chunk| chunk.kind == NODE_CHUNK)
        .map(node_of)
        .collect::<Result<_, _>>()?;
    for node in &nodes {
        if node.name.to_ascii_lowercase().starts_with(LOD_NODE_PREFIX) {
            continue;
        }
        let Some(mesh) = all
            .iter()
            .find(|chunk| chunk.kind == MESH_CHUNK && chunk.id == node.object)
        else {
            continue;
        };
        if mesh.version != MESH_VERSION {
            return Err(MeshError::Unsupported(format!(
                "mesh chunk version {:#x}",
                mesh.version
            )));
        }
        let vertex_count = u32_at(mesh.data, MESH_VERTICES_AT, "mesh")? as usize;
        let index_count = u32_at(mesh.data, MESH_INDICES_AT, "mesh")? as usize;
        let empty = u32_at(mesh.data, 0, "mesh")? & MESH_IS_EMPTY != 0;
        if empty || vertex_count == 0 || index_count == 0 {
            continue;
        }
        if vertex_count > MAX_ELEMENTS || index_count > MAX_ELEMENTS {
            return Err(MeshError::StreamOutside("vertex"));
        }
        let transform = world_transform(node, &nodes);
        let vertices = vertices_of(mesh, &all, heap, vertex_count)?;
        let index_id = u32_at(
            mesh.data,
            MESH_STREAMS_AT + INDICES * STREAM_SLOTS * 4,
            "mesh",
        )?;
        let index_stream = stream_of(&all, heap, index_id, "index")?
            .filter(|stream| stream.count() >= index_count)
            .ok_or(MeshError::StreamOutside("index"))?;
        let index_at = |at: usize| -> Result<u32, MeshError> {
            let index = index_stream.element(at);
            match index_stream.element {
                2 => Ok(u32::from(u16::from_le_bytes([index[0], index[1]]))),
                4 => Ok(u32::from_le_bytes([index[0], index[1], index[2], index[3]])),
                size => Err(MeshError::Unsupported(format!("an index of {size} bytes"))),
            }
        };
        let subsets_id = u32_at(mesh.data, MESH_SUBSETS_ID_AT, "mesh")?;
        let subsets = all
            .iter()
            .find(|chunk| chunk.kind == SUBSETS_CHUNK && chunk.id == subsets_id)
            .ok_or(MeshError::Short("subsets"))?;
        let subset_count = u32_at(subsets.data, SUBSETS_COUNT_AT, "subsets")? as usize;
        for subset in 0..subset_count {
            let at = SUBSETS_AT + subset * SUBSET_LEN;
            let first_index = u32_at(subsets.data, at, "subsets")? as usize;
            let indices = u32_at(subsets.data, at + 4, "subsets")? as usize;
            let material = u32_at(subsets.data, at + 16, "subsets")? as usize;
            let run_end = first_index
                .checked_add(indices)
                .filter(|end| *end <= index_count)
                .ok_or(MeshError::StreamOutside("subset index"))?;
            if indices < 3
                || file
                    .sub_materials
                    .get(material)
                    .is_some_and(|sub| sub.physics_only)
            {
                continue;
            }
            // The part takes only the vertices its triangles use.
            let run: Vec<u32> = (first_index..run_end - indices % 3)
                .map(index_at)
                .collect::<Result<_, _>>()?;
            let (Some(&low), Some(&high)) = (run.iter().min(), run.iter().max()) else {
                continue;
            };
            if high as usize >= vertex_count {
                return Err(MeshError::StreamOutside("subset vertex"));
            }
            let range = low as usize..=high as usize;
            let positions: Vec<[f32; 3]> = vertices.positions[range.clone()]
                .iter()
                .map(|point| transform.point(*point))
                .collect();
            let indices: Vec<u32> = run.iter().map(|index| index - low).collect();
            let normals = if vertices.normals.is_empty() {
                computed_normals(&positions, &indices)
            } else {
                vertices.normals[range.clone()]
                    .iter()
                    .map(|normal| normalized(transform.vector(*normal)))
                    .collect()
            };
            file.parts.push(MeshPart {
                material,
                positions,
                normals,
                uvs: vertices.uvs[range].to_vec(),
                indices,
            });
        }
    }
    Ok(file)
}

/// The share of a part's triangles whose winding agrees with their vertices' normals: near 1 when
/// the front of a triangle is the side its corners run counter-clockwise on.
pub fn winding_agreement(part: &MeshPart) -> f32 {
    let mut agree = 0usize;
    let mut total = 0usize;
    for triangle in part.indices.as_chunks::<3>().0 {
        let [a, b, c] = [triangle[0], triangle[1], triangle[2]].map(|index| index as usize);
        let edge =
            |from: [f32; 3], to: [f32; 3]| [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
        let face = cross(
            edge(part.positions[a], part.positions[b]),
            edge(part.positions[a], part.positions[c]),
        );
        let normal = part.normals[a];
        let dot: f32 = face.iter().zip(normal).map(|(x, y)| x * y).sum();
        if dot != 0.0 {
            total += 1;
            agree += usize::from(dot > 0.0);
        }
    }
    if total == 0 {
        0.0
    } else {
        agree as f32 / total as f32
    }
}

/// The heap file of the mesh file `path`.
pub fn heap_path(path: &str) -> String {
    format!("{path}heap")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A chunk file of `(type, version, id, bytes)` chunks.
    fn chunk_file(parts: &[(u16, u16, u32, Vec<u8>)]) -> Vec<u8> {
        let table_at = 16;
        let mut data_at = table_at + parts.len() * 16;
        let mut bytes = Vec::new();
        bytes.extend(b"CrCh");
        bytes.extend(0x746u32.to_le_bytes());
        bytes.extend((parts.len() as u32).to_le_bytes());
        bytes.extend((table_at as u32).to_le_bytes());
        for (kind, version, id, data) in parts {
            bytes.extend(kind.to_le_bytes());
            bytes.extend(version.to_le_bytes());
            bytes.extend(id.to_le_bytes());
            bytes.extend((data.len() as u32).to_le_bytes());
            bytes.extend((data_at as u32).to_le_bytes());
            data_at += data.len();
        }
        for (_, _, _, data) in parts {
            bytes.extend(data);
        }
        bytes
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    fn half(value: f32) -> u16 {
        // Exact for the small values the tests use.
        let bits = value.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exponent = ((bits >> 23) & 0xff) as i32 - 127 + 15;
        if value == 0.0 {
            return sign;
        }
        sign | ((exponent as u16) << 10) | ((bits >> 13) & 0x3ff) as u16
    }

    fn node(name: &str, object: u32, parent: u32, translation_cm: [f32; 3]) -> Vec<u8> {
        let mut data = vec![0; NODE_NAME_LEN];
        data[..name.len()].copy_from_slice(name.as_bytes());
        data.extend(words(&[object, parent, 0, 0, 0]));
        let rows = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [translation_cm[0], translation_cm[1], translation_cm[2], 1.0],
        ];
        data.extend(
            rows.iter()
                .flatten()
                .flat_map(|value: &f32| value.to_le_bytes()),
        );
        data.extend([0; 60]);
        data
    }

    fn mesh_chunk(vertices: u32, indices: u32, subsets: u32, streams: &[(usize, u32)]) -> Vec<u8> {
        let mut data = words(&[0, 0, vertices, indices, 1, subsets, 0]);
        data.resize(
            MESH_STREAMS_AT + STREAM_KINDS * STREAM_SLOTS * 4 + 16 + 24,
            0,
        );
        for (kind, id) in streams {
            let at = MESH_STREAMS_AT + kind * STREAM_SLOTS * 4;
            data[at..at + 4].copy_from_slice(&id.to_le_bytes());
        }
        data
    }

    fn heap_stream(offset: u32, size: u32, element: u32) -> Vec<u8> {
        words(&[0, 0, offset, size, element, 0, 0, 0])
    }

    fn subsets(runs: &[(u32, u32, u32)]) -> Vec<u8> {
        let mut data = words(&[0, runs.len() as u32, 0, 0]);
        for (first, count, material) in runs {
            data.extend(words(&[*first, *count, 0, 0, *material, 0, 0, 0, 0]));
        }
        data
    }

    fn material(names: &[(&str, u32)]) -> Vec<u8> {
        let mut data = vec![0; 64];
        data[..6].copy_from_slice(b"{GUID}");
        data.extend(words(&[names.len() as u32]));
        for (_, used) in names {
            data.extend(used.to_le_bytes());
        }
        for (name, _) in names {
            data.extend(name.bytes().chain([0]));
        }
        data
    }

    /// A square of two triangles in the ground plane, facing up, as 16-byte vertices, with a
    /// third triangle that belongs to a physics-only sub-material.
    fn square() -> (Vec<u8>, Vec<u8>) {
        let corners = [[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0]];
        let mut heap = Vec::new();
        for index in [0u16, 1, 2, 0, 2, 3, 0, 1, 3] {
            heap.extend(index.to_le_bytes());
        }
        heap.extend([0; 2]);
        let vertices_at = heap.len() as u32;
        for [x, y] in corners {
            for value in [x, y, 0.5, 1.0] {
                heap.extend(half(value).to_le_bytes());
            }
            heap.extend([255; 4]);
            heap.extend(half(x / 2.0).to_le_bytes());
            heap.extend(half(y / 2.0).to_le_bytes());
        }
        let tangents_at = heap.len() as u32;
        for _ in corners {
            for value in [32767i16, 0, 0, 32767, 0, 32767, 0, 32767] {
                heap.extend(value.to_le_bytes());
            }
        }
        let cgf = chunk_file(&[
            (
                MATERIAL_NAME_CHUNK,
                0x804,
                1,
                material(&[("proxy", PHYSICS_PROXY), ("stone", NO_CHUNK)]),
            ),
            (SUBSETS_CHUNK, 0x800, 2, subsets(&[(0, 6, 1), (6, 3, 0)])),
            (
                HEAP_STREAM_CHUNK,
                0x800,
                3,
                heap_stream(vertices_at, 64, 16),
            ),
            (HEAP_STREAM_CHUNK, 0x800, 4, heap_stream(0, 18, 2)),
            (
                HEAP_STREAM_CHUNK,
                0x800,
                5,
                heap_stream(tangents_at, 64, 16),
            ),
            (
                MESH_CHUNK,
                MESH_VERSION,
                6,
                mesh_chunk(
                    4,
                    9,
                    2,
                    &[
                        (POSITIONS, 3),
                        (TEXTURE_COORDINATES, 3),
                        (INDICES, 4),
                        (TANGENTS, 5),
                    ],
                ),
            ),
            (
                NODE_CHUNK,
                0x824,
                7,
                node("Merged", 6, NO_CHUNK, [100.0, 0.0, 0.0]),
            ),
            (NODE_CHUNK, 0x824, 8, node("$lod1_Merged", 6, 7, [0.0; 3])),
        ]);
        (cgf, heap)
    }

    #[test]
    fn half_floats_decode() {
        assert_eq!(half_to_f32(0x3c00), 1.0);
        assert_eq!(half_to_f32(0xc000), -2.0);
        assert_eq!(half_to_f32(0x0000), 0.0);
        assert!((half_to_f32(0x44f3) - 4.949).abs() < 0.001);
        assert_eq!(half_to_f32(half(0.375)), 0.375);
    }

    #[test]
    fn a_heap_mesh_reads_as_its_drawn_parts() {
        let (cgf, heap) = square();
        let file = read_mesh(&cgf, Some(&heap)).expect("mesh");
        assert_eq!(file.material.as_deref(), Some("{GUID}"));
        assert_eq!(file.sub_materials.len(), 2);
        assert!(file.sub_materials[0].physics_only && !file.sub_materials[1].physics_only);
        // The physics-only run and the coarser copy are left out.
        assert_eq!(file.parts.len(), 1);
        let part = &file.parts[0];
        assert_eq!(part.material, 1);
        assert_eq!(part.indices, [0, 1, 2, 0, 2, 3]);
        // The node stands 100 cm east.
        assert_eq!(part.positions[0], [1.0, 0.0, 0.5]);
        assert_eq!(part.positions[2], [3.0, 2.0, 0.5]);
        assert_eq!(part.uvs[2], [1.0, 1.0]);
        assert!(
            part.normals
                .iter()
                .all(|normal| (normal[2] - 1.0).abs() < 1e-3)
        );
        assert_eq!(winding_agreement(part), 1.0);
        assert_eq!(file.bounds(), Some(([1.0, 0.0, 0.5], [3.0, 2.0, 0.5])));
        assert_eq!(file.triangles(), 2);
    }

    #[test]
    fn a_heap_mesh_without_its_heap_is_an_error() {
        let (cgf, heap) = square();
        assert_eq!(read_mesh(&cgf, None), Err(MeshError::NoHeap));
        assert_eq!(
            read_mesh(&cgf, Some(&heap[..40])),
            Err(MeshError::StreamOutside("position"))
        );
    }

    #[test]
    fn missing_normals_are_computed() {
        let positions = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let normals = computed_normals(&positions, &[0, 1, 2]);
        assert_eq!(normals, [[0.0, 0.0, 1.0]; 3]);
    }

    #[test]
    fn node_transforms_chain_child_first() {
        let child = NodeTransform {
            axes: NodeTransform::IDENTITY.axes,
            translation: [1.0, 0.0, 0.0],
        };
        // The parent turns x to y and stands 10 up.
        let parent = NodeTransform {
            axes: [[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
            translation: [0.0, 0.0, 10.0],
        };
        let both = child.then(&parent);
        assert_eq!(both.point([0.0, 0.0, 0.0]), [0.0, 1.0, 10.0]);
        assert_eq!(both.point([1.0, 0.0, 0.0]), [0.0, 2.0, 10.0]);
    }
}
