// SPDX-License-Identifier: AGPL-3.0-or-later
//! The meshes of a region: what its capitals' slices, its baked prop chunks and its distribution
//! (trees, bushes, stones) show, loaded in the background and drawn around the camera.
//!
//! A region holds far more meshes than fit on a graphics card at once, so the region is cut into
//! square cells and only the cells within the mesh range of the camera are drawn. A cell appears
//! once every mesh and material file it needs has been read; textures follow when they arrive.
//! The scattered meshes are drawn in the game's lower-detail copies away from the camera: a region
//! scatters about a hundred thousand of them, and a tree alone has up to 15,000 triangles.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::camera::primitives::Aabb;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::math::{Affine2, Affine3A, Mat3A, Vec3A};
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::render::render_resource::{
    Extent3d, TextureDescriptor, TextureDimension, TextureFormat, TextureUsages,
};
use bevy::tasks::futures::check_ready;
use bevy::tasks::{AsyncComputeTaskPool, Task};

use crate::app::{Editor, RegionRoot};
use crate::camera::WorldCamera;
use crate::capitals::{Capital, CapitalKind};
use crate::catalog::{AssetPaths, parse_asset_id, parse_guid};
use crate::commands::asset_paths;
use crate::distribution::{DISTRIBUTION_FILE, HeightSource, parse_distribution};
use crate::game_data::{GameData, game_path, region_folder};
use crate::material::{SubMaterial, parse_material};
use crate::mesh::{MeshPart, heap_path, read_mesh};
use crate::region::RegionData;
use crate::scene::Scene;
use crate::slice::{FlatSlice, SliceLibrary, slice_path};
use crate::slice_data::{
    CHUNKS_EXTENSION, SLICE_DATA_FILE, SliceData, chunk_lists, parse_chunk_list, parse_slice_data,
    slice_key,
};
use crate::texture::{TexelFormat, TextureData, read_texture};
use crate::water::surface_at;

/// Side of a cell in meters.
const CELL_M: f32 = 64.0;
/// A drawn cell is dropped when it is this many times the mesh range away.
const DROP_FACTOR: f32 = 1.25;
/// Files being read at once.
const MAX_LOADS: usize = 48;
/// Cells that may appear in one frame.
const CELLS_PER_FRAME: usize = 8;
/// Waiting cells checked in one frame.
const CELLS_CHECKED_PER_FRAME: usize = 48;
/// The largest side of a loaded texture, in pixels.
const TEXTURE_SIZE: u32 = 512;
/// Problems kept for the panels.
const MAX_PROBLEMS: usize = 200;
/// The extension of a material file.
const MATERIAL_EXTENSION: &str = ".mtl";
/// The extension of a mesh file.
const MESH_EXTENSION: &str = ".cgf";

/// Cell distances from the camera where scattered meshes step down to their next lower-detail
/// copy; past the last one they are drawn as their lowest.
const DETAIL_EDGES_M: [f32; 3] = [90.0, 200.0, 420.0];
/// A drawn cell keeps its detail until the camera is this far past an edge.
const DETAIL_SLACK_M: f32 = 16.0;
/// The detail level that stands for a mesh's lowest copy.
const LOWEST_DETAIL: u8 = DETAIL_EDGES_M.len() as u8;
/// The most lower-detail copies looked for (`_lod1.cgf` and so on).
const MAX_DETAIL_COPIES: usize = 6;

/// A place in the region's grid of cells: east, then south (the engine's x and z).
type Grid = (i32, i32);

/// What places a mesh. Each kind has its own box under Show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A capital's slice.
    Capital,
    /// A baked prop chunk of the region's chunk lists.
    Chunk,
    /// A row of the region's distribution: a tree, a bush, a stone.
    Scatter,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Capital, Self::Chunk, Self::Scatter];
}

/// The meshes of one kind in one grid cell: what appears and goes together.
type Cell = (Kind, Grid);

/// What the meshes are read from.
pub struct ModelSource {
    pub game: Arc<GameData>,
    pub assets: AssetPaths,
    pub slices: SliceLibrary,
}

/// One mesh placed in a region.
#[derive(Debug, Clone)]
pub struct Instance {
    /// What places it.
    pub kind: Kind,
    /// Index of the capital in the region, for a capital's mesh.
    pub capital: Option<u32>,
    /// The mesh file.
    pub mesh: Arc<str>,
    /// For a scattered mesh: the mesh file and its lower-detail copies, best first.
    pub details: Option<Arc<[Arc<str>]>>,
    /// The material file that replaces the mesh's own, if any.
    pub material: Option<Arc<str>>,
    /// Its place under the region's root, in the engine's axes.
    pub transform: Transform,
}

impl Instance {
    /// The mesh file drawn at detail `level` (0 is the best).
    fn mesh_at(&self, level: u8) -> &Arc<str> {
        match &self.details {
            Some(details) if level >= LOWEST_DETAIL => details.last().unwrap_or(&self.mesh),
            Some(details) => details
                .get(usize::from(level))
                .or(details.last())
                .unwrap_or(&self.mesh),
            None => &self.mesh,
        }
    }
}

/// How many of a region's meshes each source places.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Placed {
    /// Meshes of capitals, and the capitals that show at least one.
    pub capital_meshes: usize,
    pub capitals: usize,
    /// Meshes of baked chunks, and the chunks.
    pub chunk_meshes: usize,
    pub chunks: usize,
    /// Meshes of distribution rows, and the rows.
    pub scatter_meshes: usize,
    pub scatter_rows: usize,
}

/// Every mesh of a region, by cell.
pub struct RegionPlan {
    region: Arc<RegionData>,
    pub instances: Vec<Instance>,
    cells: HashMap<Cell, Vec<u32>>,
    pub placed: Placed,
    pub problems: Vec<String>,
    /// References to meshes and slices that the game does not have.
    pub dangling: usize,
}

impl RegionPlan {
    fn add(&mut self, instance: Instance) {
        self.cells
            .entry((instance.kind, cell_of(instance.transform.translation)))
            .or_default()
            .push(self.instances.len() as u32);
        self.instances.push(instance);
    }

    fn problem(&mut self, text: String) {
        if self.problems.len() < MAX_PROBLEMS && !self.problems.contains(&text) {
            self.problems.push(text);
        }
    }
}

/// The detail level of a scattered cell `distance` meters from the camera.
fn detail_at(distance: f32) -> u8 {
    DETAIL_EDGES_M
        .iter()
        .take_while(|edge| distance > **edge)
        .count() as u8
}

/// The detail level a cell drawn at `current` should have at `distance`: it changes only once the
/// camera is clearly past an edge.
fn detail_kept(current: u8, distance: f32) -> u8 {
    let near = detail_at((distance - DETAIL_SLACK_M).max(0.0));
    let far = detail_at(distance + DETAIL_SLACK_M);
    if (near..=far).contains(&current) {
        current
    } else {
        detail_at(distance)
    }
}

/// The game-axes transform `place` in the engine's axes (x east, y up, z south).
pub fn engine_affine(place: Affine3A) -> Affine3A {
    let turn = Mat3A::from_cols(Vec3A::X, Vec3A::NEG_Z, Vec3A::Y);
    Affine3A {
        matrix3: turn * place.matrix3 * turn.transpose(),
        translation: turn * place.translation,
    }
}

/// Where a capital puts its slice, in game axes relative to the region's corner `origin`.
pub fn capital_place(capital: &Capital, origin: [f32; 2]) -> Affine3A {
    let [x, y, z, w] = capital.rotation;
    let rotation = Quat::from_xyzw(x, y, z, w);
    let rotation = if rotation.length_squared() > 1e-12 {
        rotation.normalize()
    } else {
        Quat::IDENTITY
    };
    Affine3A::from_scale_rotation_translation(
        Vec3::splat(capital.scale.unwrap_or(1.0)),
        rotation,
        Vec3::new(
            capital.position[0] - origin[0],
            capital.position[1] - origin[1],
            capital.position[2],
        ),
    )
}

/// The cell of a point under the region's root.
fn cell_of(point: Vec3) -> Grid {
    (
        (point.x / CELL_M).floor() as i32,
        (point.z / CELL_M).floor() as i32,
    )
}

/// The middle of a cell, on the ground plane.
fn cell_middle(cell: Grid) -> Vec2 {
    Vec2::new(
        (cell.0 as f32 + 0.5) * CELL_M,
        (cell.1 as f32 + 0.5) * CELL_M,
    )
}

/// The slice file of a capital: by its name, else by its asset id.
fn capital_slice(source: &ModelSource, capital: &Capital) -> Option<String> {
    let by_name = slice_path(&capital.slice_name);
    if source.game.has(&by_name) {
        return Some(by_name);
    }
    parse_asset_id(&capital.slice_asset_id)
        .and_then(|key| source.assets.path(&key))
        .map(str::to_owned)
}

/// Reads the different slices among `paths` on every core; later lookups then find them read.
fn read_slices<'a>(source: &ModelSource, paths: impl Iterator<Item = &'a str>) {
    let different: Vec<&str> = paths.collect::<HashSet<_>>().into_iter().collect();
    let workers = std::thread::available_parallelism().map_or(4, |count| count.get());
    std::thread::scope(|scope| {
        for some in different.chunks(different.len().div_ceil(workers).max(1)) {
            scope.spawn(move || {
                for path in some {
                    source.slices.flat(&source.game, &source.assets, path);
                }
            });
        }
    });
}

/// A mesh file and its lower-detail copies (`_lod1.cgf` and so on), best first.
fn detail_chain(game: &GameData, mesh: &str) -> Arc<[Arc<str>]> {
    let stem = mesh.strip_suffix(MESH_EXTENSION).unwrap_or(mesh);
    let mut chain: Vec<Arc<str>> = vec![Arc::from(mesh)];
    for copy in 1..=MAX_DETAIL_COPIES {
        let path = format!("{stem}_lod{copy}{MESH_EXTENSION}");
        if !game.has(&path) {
            break;
        }
        chain.push(path.into());
    }
    chain.into()
}

/// Adds a mesh at `place` (game axes, from the region's corner) to the plan; `false` when the
/// place is no place.
fn place_mesh(
    plan: &mut RegionPlan,
    kind: Kind,
    capital: Option<u32>,
    place: Affine3A,
    mesh: &Arc<str>,
    details: Option<&Arc<[Arc<str>]>>,
    material: Option<&Arc<str>>,
) -> bool {
    let world = engine_affine(place);
    if !world.is_finite() {
        return false;
    }
    plan.add(Instance {
        kind,
        capital,
        mesh: mesh.clone(),
        details: details.cloned(),
        material: material.cloned(),
        transform: Transform::from_matrix(Mat4::from(world)),
    });
    true
}

/// Takes the flattened slice's problems into the plan.
fn note_slice(plan: &mut RegionPlan, flat: &FlatSlice) {
    plan.dangling += flat.dangling;
    for problem in &flat.problems {
        plan.problem(problem.clone());
    }
}

/// The meshes of the capitals that are slices placed by hand.
fn plan_capitals(source: &ModelSource, region: &RegionData, plan: &mut RegionPlan) {
    let placed: Vec<(u32, String)> = region
        .capitals
        .iter()
        .enumerate()
        .filter(|(_, capital)| capital.kind() == CapitalKind::Slice)
        .filter_map(|(index, capital)| Some((index as u32, capital_slice(source, capital)?)))
        .collect();
    read_slices(source, placed.iter().map(|(_, path)| path.as_str()));
    for (index, path) in &placed {
        let flat = source.slices.flat(&source.game, &source.assets, path);
        note_slice(plan, &flat);
        let place = capital_place(&region.capitals[*index as usize], region.origin);
        let mut shown = false;
        for mesh in &flat.meshes {
            let added = place_mesh(
                plan,
                Kind::Capital,
                Some(*index),
                place * mesh.place,
                &mesh.mesh,
                None,
                mesh.material.as_ref(),
            );
            plan.placed.capital_meshes += usize::from(added);
            shown |= added;
        }
        plan.placed.capitals += usize::from(shown);
    }
}

/// The meshes of the baked prop chunks: the chunk slices of the region's chunk lists, each at
/// its world position.
fn plan_chunks(source: &ModelSource, region: &RegionData, plan: &mut RegionPlan) {
    let folder = region_folder(&region.level, region.key);
    let files = source
        .game
        .paths(|path| path.starts_with(&folder) && path.ends_with(CHUNKS_EXTENSION));
    let mut placed: Vec<(&str, [f32; 3])> = Vec::new();
    for list in chunk_lists(&files) {
        let chunks = source
            .game
            .read(list)
            .map_err(|error| error.to_string())
            .and_then(|bytes| parse_chunk_list(&bytes));
        match chunks {
            Ok(chunks) => {
                for (slice, at) in chunks {
                    match source.assets.path(&slice) {
                        Some(path) => placed.push((path, at)),
                        None => plan.dangling += 1,
                    }
                }
            }
            Err(error) => plan.problem(format!("{list}: {error}")),
        }
    }
    read_slices(source, placed.iter().map(|(path, _)| *path));
    for (path, at) in placed {
        let flat = source.slices.flat(&source.game, &source.assets, path);
        note_slice(plan, &flat);
        let place = Affine3A::from_translation(Vec3::new(
            at[0] - region.origin[0],
            at[1] - region.origin[1],
            at[2],
        ));
        let mut shown = false;
        for mesh in &flat.meshes {
            let added = place_mesh(
                plan,
                Kind::Chunk,
                None,
                place * mesh.place,
                &mesh.mesh,
                None,
                mesh.material.as_ref(),
            );
            plan.placed.chunk_meshes += usize::from(added);
            shown |= added;
        }
        plan.placed.chunks += usize::from(shown);
    }
}

/// One mesh of a distribution's slice variant.
struct Piece {
    place: Affine3A,
    details: Arc<[Arc<str>]>,
    material: Option<Arc<str>>,
}

/// The meshes of the region's distribution: its trees, bushes and stones. Each row puts a slice
/// variant on the ground or the water; the region's slice data names the variant's meshes, and a
/// variant it does not hold shows its slice as it is.
fn plan_scatter(source: &ModelSource, region: &RegionData, plan: &mut RegionPlan) {
    let folder = region_folder(&region.level, region.key);
    let path = format!("{folder}{DISTRIBUTION_FILE}");
    if !source.game.has(&path) {
        return;
    }
    let file = source
        .game
        .read(&path)
        .map_err(|error| error.to_string())
        .and_then(|bytes| parse_distribution(&bytes).map_err(|error| error.to_string()));
    let file = match file {
        Ok(file) => file,
        Err(error) => return plan.problem(format!("{path}: {error}")),
    };
    if file.rows.is_empty() {
        return;
    }
    let data_path = format!("{folder}{SLICE_DATA_FILE}");
    let data = source
        .game
        .read(&data_path)
        .map_err(|error| error.to_string())
        .and_then(|bytes| parse_slice_data(&bytes));
    let data = data.unwrap_or_else(|error| {
        plan.problem(format!("{data_path}: {error}"));
        SliceData::new()
    });

    let mut chains: HashMap<Arc<str>, Arc<[Arc<str>]>> = HashMap::new();
    let mut chain_of = |mesh: &str| {
        chains
            .entry(Arc::from(mesh))
            .or_insert_with(|| detail_chain(&source.game, mesh))
            .clone()
    };
    let mut pieces: Vec<Vec<Piece>> = Vec::with_capacity(file.slices.len());
    for (slice, variant) in file.slices.iter().zip(&file.variants) {
        let key = (slice_key(slice), variant.to_lowercase());
        let mut found = Vec::new();
        if let Some(meshes) = data.get(&key) {
            for mesh in meshes {
                match source.assets.path(&mesh.mesh) {
                    Some(path) => found.push(Piece {
                        place: mesh.place,
                        details: chain_of(path),
                        material: mesh
                            .material
                            .and_then(|material| source.assets.path(&material))
                            .map(Arc::from),
                    }),
                    None => plan.dangling += 1,
                }
            }
        } else {
            let slice = slice_path(&key.0);
            if source.game.has(&slice) {
                let flat = source.slices.flat(&source.game, &source.assets, &slice);
                note_slice(plan, &flat);
                found.extend(flat.meshes.iter().map(|mesh| Piece {
                    place: mesh.place,
                    details: chain_of(&mesh.mesh),
                    material: mesh.material.clone(),
                }));
            } else {
                plan.dangling += 1;
            }
        }
        pieces.push(found);
    }

    for row in &file.rows {
        let pieces = &pieces[usize::from(row.slice)];
        if pieces.is_empty() || row.scale <= 0.0 {
            continue;
        }
        let [x, y] = row.at;
        // Most rows stand on the ground; only the others look the water up.
        let water = (row.height != HeightSource::Terrain)
            .then(|| surface_at(&region.water, x, y))
            .flatten();
        let height = row.height.height(region.terrain.height_at(x, y), water);
        let [qx, qy, qz, qw] = row.rotation;
        let place = Affine3A::from_scale_rotation_translation(
            Vec3::splat(row.scale),
            Quat::from_xyzw(qx, qy, qz, qw),
            Vec3::new(x, y, height),
        );
        let mut shown = false;
        for piece in pieces {
            let added = place_mesh(
                plan,
                Kind::Scatter,
                None,
                place * piece.place,
                &piece.details[0],
                Some(&piece.details),
                piece.material.as_ref(),
            );
            plan.placed.scatter_meshes += usize::from(added);
            shown |= added;
        }
        plan.placed.scatter_rows += usize::from(shown);
    }
}

/// Finds every mesh the region places: those of its capitals' slices, of its baked chunks and of
/// its distribution.
pub fn plan_region(source: &ModelSource, region: Arc<RegionData>) -> RegionPlan {
    let mut plan = RegionPlan {
        region: region.clone(),
        instances: Vec::new(),
        cells: HashMap::new(),
        placed: Placed::default(),
        problems: Vec::new(),
        dangling: 0,
    };
    plan_capitals(source, &region, &mut plan);
    plan_chunks(source, &region, &mut plan);
    plan_scatter(source, &region, &mut plan);
    plan
}

/// A mesh file read and turned into what the graphics card draws.
struct LoadedMesh {
    /// Per drawn part: the sub-material's index, the mesh and its box.
    parts: Vec<(usize, Mesh, Aabb)>,
    /// The mesh's own material file.
    material: Option<Arc<str>>,
}

enum MeshState {
    Loading,
    Ready {
        parts: Vec<(usize, Handle<Mesh>, Aabb)>,
        material: Option<Arc<str>>,
    },
    Failed,
}

enum MaterialState {
    Loading,
    Ready(Arc<Vec<SubMaterial>>),
    Failed,
}

enum TextureState {
    Loading,
    Ready(Handle<Image>),
    Failed,
}

/// The engine mesh of a part: the game's axes turned to the engine's.
fn engine_mesh(part: &MeshPart) -> (Mesh, Aabb) {
    let turn = |point: &[f32; 3]| [point[0], point[2], -point[1]];
    let positions: Vec<[f32; 3]> = part.positions.iter().map(turn).collect();
    let normals: Vec<[f32; 3]> = part.normals.iter().map(turn).collect();
    let mut min = Vec3::splat(f32::MAX);
    let mut max = Vec3::splat(f32::MIN);
    for point in &positions {
        min = min.min(Vec3::from(*point));
        max = max.max(Vec3::from(*point));
    }
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, part.uvs.clone());
    mesh.insert_indices(Indices::U32(part.indices.clone()));
    (mesh, Aabb::from_min_max(min, max))
}

/// The material file a mesh names: an asset GUID as text, or a path with or without extension,
/// which may be relative to the mesh's folder.
pub fn material_file(
    game: &GameData,
    assets: &AssetPaths,
    mesh_path: &str,
    name: &str,
) -> Option<String> {
    if let Some(guid) = parse_guid(name) {
        return assets.path_of_guid(&guid).map(str::to_owned);
    }
    let mut path = game_path(name);
    if path.is_empty() {
        return None;
    }
    if !path.ends_with(MATERIAL_EXTENSION) {
        path.push_str(MATERIAL_EXTENSION);
    }
    if game.has(&path) {
        return Some(path);
    }
    let folder = mesh_path.rsplit_once('/').map_or("", |(folder, _)| folder);
    let beside = format!("{folder}/{}", path.rsplit('/').next().unwrap_or(&path));
    game.has(&beside).then_some(beside)
}

fn load_mesh(source: &ModelSource, path: &str) -> Result<LoadedMesh, String> {
    let cgf = source.game.read(path).map_err(|error| error.to_string())?;
    let heap = source.game.read(&heap_path(path)).ok();
    let file = read_mesh(&cgf, heap.as_deref()).map_err(|error| error.to_string())?;
    Ok(LoadedMesh {
        material: file
            .material
            .as_deref()
            .and_then(|name| material_file(&source.game, &source.assets, path, name))
            .map(Arc::from),
        parts: file
            .parts
            .iter()
            .map(|part| {
                let (mesh, bounds) = engine_mesh(part);
                (part.material, mesh, bounds)
            })
            .collect(),
    })
}

fn load_material(source: &ModelSource, path: &str) -> Result<Vec<SubMaterial>, String> {
    let bytes = source.game.read(path).map_err(|error| error.to_string())?;
    parse_material(&String::from_utf8_lossy(&bytes))
}

fn load_texture(source: &ModelSource, path: &str) -> Result<TextureData, String> {
    read_texture(
        &|file| source.game.read(file).ok(),
        &|file| source.game.has(file),
        path,
        TEXTURE_SIZE,
    )
}

fn texture_format(format: TexelFormat) -> TextureFormat {
    match format {
        TexelFormat::Bc1 { srgb: false } => TextureFormat::Bc1RgbaUnorm,
        TexelFormat::Bc1 { srgb: true } => TextureFormat::Bc1RgbaUnormSrgb,
        TexelFormat::Bc2 { srgb: false } => TextureFormat::Bc2RgbaUnorm,
        TexelFormat::Bc2 { srgb: true } => TextureFormat::Bc2RgbaUnormSrgb,
        TexelFormat::Bc3 { srgb: false } => TextureFormat::Bc3RgbaUnorm,
        TexelFormat::Bc3 { srgb: true } => TextureFormat::Bc3RgbaUnormSrgb,
        TexelFormat::Bc4 => TextureFormat::Bc4RUnorm,
        TexelFormat::Bc5 => TextureFormat::Bc5RgUnorm,
        TexelFormat::Bc7 { srgb: false } => TextureFormat::Bc7RgbaUnorm,
        TexelFormat::Bc7 { srgb: true } => TextureFormat::Bc7RgbaUnormSrgb,
        TexelFormat::Rgba8 { srgb: false } => TextureFormat::Rgba8Unorm,
        TexelFormat::Rgba8 { srgb: true } => TextureFormat::Rgba8UnormSrgb,
        TexelFormat::Bgra8 { srgb: false } => TextureFormat::Bgra8Unorm,
        TexelFormat::Bgra8 { srgb: true } => TextureFormat::Bgra8UnormSrgb,
    }
}

/// The engine image of a texture: its sizes as they are stored, repeating or held at its edges.
pub fn engine_image(texture: TextureData, repeat: bool) -> Image {
    let address_mode = if repeat {
        ImageAddressMode::Repeat
    } else {
        ImageAddressMode::ClampToEdge
    };
    Image {
        data: Some(texture.data),
        texture_descriptor: TextureDescriptor {
            label: None,
            size: Extent3d {
                width: texture.width,
                height: texture.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: texture.mips,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: texture_format(texture.format),
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
        },
        sampler: ImageSampler::Descriptor(ImageSamplerDescriptor {
            address_mode_u: address_mode,
            address_mode_v: address_mode,
            mag_filter: ImageFilterMode::Linear,
            min_filter: ImageFilterMode::Linear,
            mipmap_filter: ImageFilterMode::Linear,
            anisotropy_clamp: 8,
            ..default()
        }),
        asset_usage: RenderAssetUsages::RENDER_WORLD,
        ..default()
    }
}

/// Counts for the panels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelCounts {
    /// Meshes placed in the region.
    pub placed: usize,
    /// Meshes drawn now.
    pub drawn: usize,
    /// Cells drawn now.
    pub cells: usize,
    /// Cells in range that wait for their files.
    pub waiting_cells: usize,
    /// Files being read or waiting to be.
    pub loading: usize,
    /// Mesh, material and texture files that could not be read.
    pub failed: usize,
}

/// The parent of every drawn cell of one kind, under the region's root.
#[derive(Component)]
pub struct ModelsRoot(pub Kind);

/// What draws one part of a mesh.
type DrawnPart = (Mesh3d, MeshMaterial3d<StandardMaterial>, Transform, Aabb);

/// A drawn cell.
struct DrawnCell {
    entity: Entity,
    /// Placed meshes it draws.
    meshes: usize,
    /// The detail level it is drawn at (0 is the best; only scattered cells have others).
    level: u8,
}

/// An edited capital, drawn on its own.
struct LiveCapital {
    /// The parent of its meshes; its transform is the capital's place.
    entity: Entity,
    /// The slice it shows, being flattened.
    reading: Option<Task<Option<Arc<FlatSlice>>>>,
    /// The slice it shows, once flattened; `None` for a capital that shows nothing.
    slice: Option<Arc<FlatSlice>>,
    /// Whether its meshes are drawn.
    drawn: bool,
}

/// The meshes of the loaded region and the files read for them.
#[derive(Resource, Default)]
pub struct Models {
    game: Option<Arc<GameData>>,
    source: Option<Arc<ModelSource>>,
    catalog: Option<Task<Result<Arc<ModelSource>, String>>>,
    region: Option<Arc<RegionData>>,
    plan: Option<RegionPlan>,
    planning: Option<Task<RegionPlan>>,
    roots: HashMap<Kind, Entity>,
    cells: HashMap<Cell, DrawnCell>,
    meshes: HashMap<Arc<str>, MeshState>,
    materials: HashMap<Arc<str>, MaterialState>,
    textures: HashMap<Arc<str>, TextureState>,
    /// The engine material of each used sub-material; the file is `None` for a mesh without one.
    handles: HashMap<(Option<Arc<str>>, usize), Handle<StandardMaterial>>,
    /// Engine materials that wait for a texture.
    waiting: HashMap<Arc<str>, Vec<Handle<StandardMaterial>>>,
    mesh_queue: VecDeque<Arc<str>>,
    material_queue: VecDeque<Arc<str>>,
    texture_queue: VecDeque<Arc<str>>,
    mesh_loads: Vec<(Arc<str>, Task<Result<LoadedMesh, String>>)>,
    material_loads: Vec<(Arc<str>, Task<Result<Vec<SubMaterial>, String>>)>,
    texture_loads: Vec<(Arc<str>, Task<Result<TextureData, String>>)>,
    /// The capitals that were edited, by index: each is drawn on its own, so that it follows
    /// the edits, and the region's plan no longer draws it.
    live: HashMap<u32, LiveCapital>,
    /// The scene revision the live capitals were last matched to.
    live_revision: u64,
    /// Drawn cells that hold meshes of a capital that became live: they are drawn again.
    stale: HashSet<Cell>,
    /// For the panels.
    pub counts: ModelCounts,
    /// What the region places, by source.
    pub placed: Placed,
    /// What could not be read, each once.
    pub problems: Vec<String>,
}

impl Models {
    /// Whether anything is being read or is about to appear.
    pub fn busy(&self) -> bool {
        self.catalog.is_some()
            || self.planning.is_some()
            || (self.region.is_some() && self.plan.is_none() && self.problems.is_empty())
            || self.counts.loading > 0
            || self.counts.waiting_cells > 0
            || self.live.values().any(|live| !live.drawn)
    }

    fn problem(&mut self, text: String) {
        self.counts.failed += 1;
        if self.problems.len() < MAX_PROBLEMS {
            if self.problems.len() < 12 {
                warn!("{text}");
            }
            self.problems.push(text);
        }
    }

    fn loads(&self) -> usize {
        self.mesh_loads.len() + self.material_loads.len() + self.texture_loads.len()
    }

    /// Forgets everything read for the last game.
    fn reset(&mut self, game: Option<Arc<GameData>>) {
        *self = Self {
            game,
            ..Self::default()
        };
    }

    /// The engine material of sub-material `index` of the material file `file`, or `None` when
    /// the sub-material is not drawn.
    fn material(
        &mut self,
        file: Option<&Arc<str>>,
        index: usize,
        materials: &mut Assets<StandardMaterial>,
    ) -> Option<Handle<StandardMaterial>> {
        let subs = match file.and_then(|file| self.materials.get(file)) {
            Some(MaterialState::Ready(subs)) => Some(subs.clone()),
            _ => None,
        };
        // A mesh may name a sub-material its material file does not have: it is drawn plain.
        let sub = subs.as_ref().and_then(|subs| subs.get(index));
        if sub.is_some_and(|sub| !sub.drawn()) {
            return None;
        }
        let key = (
            file.filter(|_| sub.is_some()).cloned(),
            if sub.is_some() { index } else { 0 },
        );
        if let Some(handle) = self.handles.get(&key) {
            return Some(handle.clone());
        }
        let mut material = StandardMaterial {
            base_color: Color::linear_rgb(0.55, 0.55, 0.55),
            perceptual_roughness: 0.85,
            reflectance: 0.2,
            ..default()
        };
        let mut texture = None;
        if let Some(sub) = sub {
            let [red, green, blue] = sub.diffuse;
            material.base_color = Color::linear_rgba(red, green, blue, sub.opacity.clamp(0.0, 1.0));
            material.uv_transform = Affine2::from_scale(Vec2::from(sub.tiling));
            if let Some([red, green, blue]) = sub.emittance {
                material.emissive = LinearRgba::rgb(red, green, blue);
            }
            if let Some(threshold) = sub.alpha_test {
                material.alpha_mode = AlphaMode::Mask(threshold.clamp(0.0, 1.0));
            } else if sub.opacity < 1.0 || sub.decal {
                material.alpha_mode = AlphaMode::Blend;
            }
            if sub.two_sided() || sub.alpha_test.is_some() {
                material.double_sided = true;
                material.cull_mode = None;
            }
            if sub.decal {
                material.depth_bias = 8.0;
            }
            texture = sub.diffuse_texture.as_deref().map(Arc::<str>::from);
        }
        if let Some(path) = &texture
            && let Some(TextureState::Ready(image)) = self.textures.get(path)
        {
            material.base_color_texture = Some(image.clone());
        }
        let handle = materials.add(material);
        if let Some(path) = texture {
            match self.textures.get(&path) {
                Some(TextureState::Ready(_) | TextureState::Failed) => {}
                Some(TextureState::Loading) => {
                    self.waiting.entry(path).or_default().push(handle.clone());
                }
                None => {
                    self.textures.insert(path.clone(), TextureState::Loading);
                    self.texture_queue.push_back(path.clone());
                    self.waiting.entry(path).or_default().push(handle.clone());
                }
            }
        }
        self.handles.insert(key, handle.clone());
        Some(handle)
    }

    /// Whether every file the cell's meshes need has been read; asks for those not asked for yet.
    fn cell_ready(&mut self, cell: Cell, level: u8) -> bool {
        let Some(plan) = &self.plan else {
            return false;
        };
        let Some(indices) = plan.cells.get(&cell) else {
            return true;
        };
        let wanted: Vec<(Arc<str>, Option<Arc<str>>)> = indices
            .iter()
            .map(|index| &plan.instances[*index as usize])
            .map(|instance| (instance.mesh_at(level).clone(), instance.material.clone()))
            .collect();
        self.files_ready(&wanted)
    }

    /// Whether every file of these meshes (mesh file, material that replaces its own) has been
    /// read; asks for those not asked for yet.
    fn files_ready(&mut self, wanted: &[(Arc<str>, Option<Arc<str>>)]) -> bool {
        let mut ready = true;
        let mut wanted_meshes = Vec::new();
        let mut wanted_materials = Vec::new();
        for (mesh, material) in wanted {
            let own = match self.meshes.get(mesh) {
                None => {
                    wanted_meshes.push(mesh.clone());
                    ready = false;
                    continue;
                }
                Some(MeshState::Loading) => {
                    ready = false;
                    continue;
                }
                Some(MeshState::Failed) => continue,
                Some(MeshState::Ready { material, .. }) => material,
            };
            if let Some(material) = material.as_ref().or(own.as_ref()) {
                match self.materials.get(material) {
                    None => {
                        wanted_materials.push(material.clone());
                        ready = false;
                    }
                    Some(MaterialState::Loading) => ready = false,
                    Some(MaterialState::Ready(_) | MaterialState::Failed) => {}
                }
            }
        }
        for mesh in wanted_meshes {
            if !self.meshes.contains_key(&mesh) {
                self.meshes.insert(mesh.clone(), MeshState::Loading);
                self.mesh_queue.push_back(mesh);
            }
        }
        for material in wanted_materials {
            if !self.materials.contains_key(&material) {
                self.materials
                    .insert(material.clone(), MaterialState::Loading);
                self.material_queue.push_back(material);
            }
        }
        ready
    }

    /// Adds what draws one read mesh file at `transform` to `drawn`: one entry for each of its
    /// parts whose sub-material is drawn.
    fn mesh_parts(
        &mut self,
        mesh: &Arc<str>,
        material: Option<&Arc<str>>,
        transform: Transform,
        materials: &mut Assets<StandardMaterial>,
        drawn: &mut Vec<DrawnPart>,
    ) {
        let Some(MeshState::Ready {
            parts,
            material: own,
        }) = self.meshes.get(mesh)
        else {
            return;
        };
        let parts = parts.clone();
        let file = material.cloned().or_else(|| own.clone());
        for (sub, mesh, bounds) in parts {
            if let Some(material) = self.material(file.as_ref(), sub, materials) {
                drawn.push((Mesh3d(mesh), MeshMaterial3d(material), transform, bounds));
            }
        }
    }

    /// Draws the edited capitals where the scene has them now. A capital becomes live at its
    /// first edit: from then on it is one group of meshes under a parent that moves with it.
    fn follow_edits(
        &mut self,
        scene: &Scene,
        region: &RegionData,
        commands: &mut Commands,
        materials: &mut Assets<StandardMaterial>,
    ) {
        let (Some(root), Some(source)) =
            (self.roots.get(&Kind::Capital).copied(), self.source.clone())
        else {
            return;
        };
        if scene.revision != self.live_revision {
            self.live_revision = scene.revision;
            for &index in &scene.touched {
                let Some(capital) = scene.capitals.get(index) else {
                    continue;
                };
                if capital.kind() != CapitalKind::Slice {
                    continue;
                }
                let place = Transform::from_matrix(Mat4::from(engine_affine(capital_place(
                    capital,
                    region.origin,
                ))));
                let visibility = if capital.deleted {
                    Visibility::Hidden
                } else {
                    Visibility::Inherited
                };
                let key = index as u32;
                if let Some(live) = self.live.get(&key) {
                    commands.entity(live.entity).insert((place, visibility));
                    continue;
                }
                let entity = commands.spawn((place, visibility, ChildOf(root))).id();
                let (source, capital) = (source.clone(), capital.clone());
                let reading = AsyncComputeTaskPool::get().spawn(async move {
                    let path = capital_slice(&source, &capital)?;
                    Some(source.slices.flat(&source.game, &source.assets, &path))
                });
                self.live.insert(
                    key,
                    LiveCapital {
                        entity,
                        reading: Some(reading),
                        slice: None,
                        drawn: false,
                    },
                );
                // The cells that drew the capital as it was read are drawn again without it.
                if let Some(plan) = &self.plan {
                    for instance in &plan.instances {
                        if instance.capital == Some(key) {
                            let cell = (instance.kind, cell_of(instance.transform.translation));
                            if self.cells.contains_key(&cell) {
                                self.stale.insert(cell);
                            }
                        }
                    }
                }
            }
        }

        // Live capitals whose slice or files were still being read.
        let waiting: Vec<u32> = self
            .live
            .iter()
            .filter(|(_, live)| !live.drawn)
            .map(|(key, _)| *key)
            .collect();
        for key in waiting {
            let Some(live) = self.live.get_mut(&key) else {
                continue;
            };
            if let Some(result) = live.reading.as_mut().and_then(check_ready) {
                live.reading = None;
                live.slice = result;
                live.drawn = live.slice.is_none();
            }
            let (Some(slice), entity) = (live.slice.clone(), live.entity) else {
                continue;
            };
            let wanted: Vec<(Arc<str>, Option<Arc<str>>)> = slice
                .meshes
                .iter()
                .map(|mesh| (mesh.mesh.clone(), mesh.material.clone()))
                .collect();
            if !self.files_ready(&wanted) {
                continue;
            }
            let mut drawn = Vec::new();
            for mesh in &slice.meshes {
                let within = engine_affine(mesh.place);
                if within.is_finite() {
                    self.mesh_parts(
                        &mesh.mesh,
                        mesh.material.as_ref(),
                        Transform::from_matrix(Mat4::from(within)),
                        materials,
                        &mut drawn,
                    );
                }
            }
            commands.entity(entity).with_children(|parent| {
                for part in drawn {
                    parent.spawn(part);
                }
            });
            if let Some(live) = self.live.get_mut(&key) {
                live.drawn = true;
            }
        }
    }

    /// Draws the cell at a detail level under its kind's root.
    fn spawn_cell(
        &mut self,
        cell: Cell,
        level: u8,
        root: Entity,
        commands: &mut Commands,
        materials: &mut Assets<StandardMaterial>,
    ) -> DrawnCell {
        let mut drawn = Vec::new();
        let indices = self
            .plan
            .as_ref()
            .and_then(|plan| plan.cells.get(&cell))
            .cloned()
            .unwrap_or_default();
        let mut meshes = 0;
        for index in indices {
            let Some(instance) = self
                .plan
                .as_ref()
                .map(|plan| plan.instances[index as usize].clone())
            else {
                break;
            };
            // An edited capital is drawn on its own.
            if instance
                .capital
                .is_some_and(|capital| self.live.contains_key(&capital))
            {
                continue;
            }
            let before = drawn.len();
            self.mesh_parts(
                instance.mesh_at(level),
                instance.material.as_ref(),
                instance.transform,
                materials,
                &mut drawn,
            );
            meshes += usize::from(drawn.len() > before);
        }
        let entity = commands
            .spawn((Transform::default(), Visibility::default(), ChildOf(root)))
            .with_children(|parent| {
                for part in drawn {
                    parent.spawn(part);
                }
            })
            .id();
        DrawnCell {
            entity,
            meshes,
            level,
        }
    }
}

/// Reads what the region's capitals show and draws the meshes around the camera.
pub fn stream_models(
    mut commands: Commands,
    editor: Res<Editor>,
    mut models: ResMut<Models>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    camera: Single<&Transform, With<WorldCamera>>,
    region_roots: Query<Entity, With<RegionRoot>>,
    mut root_visibility: Query<(&ModelsRoot, &mut Visibility)>,
) {
    let pool = AsyncComputeTaskPool::get();
    let models = &mut *models;

    // A newly opened game: read its asset catalog.
    let same_game = match (&models.game, &editor.game) {
        (Some(old), Some(new)) => Arc::ptr_eq(old, new),
        (None, None) => true,
        _ => false,
    };
    if !same_game {
        models.reset(editor.game.clone());
        if let Some(game) = editor.game.clone() {
            models.catalog = Some(pool.spawn(async move {
                let started = std::time::Instant::now();
                let assets = asset_paths(&game)?;
                info!(
                    "asset catalog: {} ids in {:.1} s",
                    assets.len(),
                    started.elapsed().as_secs_f32()
                );
                Ok(Arc::new(ModelSource {
                    game,
                    assets,
                    slices: SliceLibrary::default(),
                }))
            }));
        }
    }
    if let Some(result) = models.catalog.as_mut().and_then(check_ready) {
        models.catalog = None;
        match result {
            Ok(source) => models.source = Some(source),
            Err(error) => models.problem(format!("asset catalog: {error}")),
        }
    }

    // A newly loaded region: find its meshes. The old cells went with the old region's root.
    let same_region = match (&models.region, &editor.region) {
        (Some(old), Some(new)) => Arc::ptr_eq(old, new),
        (None, None) => true,
        _ => false,
    };
    if !same_region {
        models.region = editor.region.clone();
        models.plan = None;
        models.planning = None;
        models.roots.clear();
        models.placed = Placed::default();
        models.cells.clear();
        models.live.clear();
        models.live_revision = 0;
        models.stale.clear();
        models.counts = ModelCounts {
            failed: models.counts.failed,
            ..ModelCounts::default()
        };
    }
    if let (None, None, Some(region), Some(source)) = (
        &models.plan,
        &models.planning,
        models.region.clone(),
        models.source.clone(),
    ) {
        models.planning = Some(pool.spawn(async move {
            let started = std::time::Instant::now();
            let plan = plan_region(&source, region);
            info!(
                "meshes of the region: {} of {} capitals, {} of {} chunks, {} of {} scattered rows, in {} cells; {} references to missing files; {:.1} s",
                plan.placed.capital_meshes,
                plan.placed.capitals,
                plan.placed.chunk_meshes,
                plan.placed.chunks,
                plan.placed.scatter_meshes,
                plan.placed.scatter_rows,
                plan.cells.len(),
                plan.dangling,
                started.elapsed().as_secs_f32()
            );
            if let Some((cell, meshes)) = plan.cells.iter().max_by_key(|(_, meshes)| meshes.len()) {
                let middle = cell_middle(cell.1);
                info!(
                    "most meshes in one cell: {} ({:?}) around {:.0} {:.0}",
                    meshes.len(),
                    cell.0,
                    plan.region.origin[0] + middle.x,
                    plan.region.origin[1] - middle.y
                );
            }
            for problem in plan.problems.iter().take(12) {
                warn!("{problem}");
            }
            plan
        }));
    }
    if let Some(plan) = models.planning.as_mut().and_then(check_ready) {
        models.planning = None;
        let current = models
            .region
            .as_ref()
            .is_some_and(|region| Arc::ptr_eq(region, &plan.region));
        if let (true, Ok(region_root)) = (current, region_roots.single()) {
            for problem in &plan.problems {
                if models.problems.len() < MAX_PROBLEMS {
                    models.problems.push(problem.clone());
                }
            }
            models.counts.placed = plan.instances.len();
            models.placed = plan.placed;
            for kind in Kind::ALL {
                let root = commands
                    .spawn((
                        ModelsRoot(kind),
                        Transform::default(),
                        Visibility::default(),
                        ChildOf(region_root),
                    ))
                    .id();
                models.roots.insert(kind, root);
            }
            models.plan = Some(plan);
        }
    }

    // Finished files.
    let mut finished = Vec::new();
    models
        .mesh_loads
        .retain_mut(|(path, task)| match check_ready(task) {
            Some(result) => {
                finished.push((path.clone(), result));
                false
            }
            None => true,
        });
    for (path, result) in finished {
        let state = match result {
            Ok(loaded) => MeshState::Ready {
                parts: loaded
                    .parts
                    .into_iter()
                    .map(|(sub, mesh, bounds)| (sub, meshes.add(mesh), bounds))
                    .collect(),
                material: loaded.material,
            },
            Err(error) => {
                models.problem(format!("{path}: {error}"));
                MeshState::Failed
            }
        };
        models.meshes.insert(path, state);
    }
    let mut finished = Vec::new();
    models
        .material_loads
        .retain_mut(|(path, task)| match check_ready(task) {
            Some(result) => {
                finished.push((path.clone(), result));
                false
            }
            None => true,
        });
    for (path, result) in finished {
        let state = match result {
            Ok(subs) => MaterialState::Ready(Arc::new(subs)),
            Err(error) => {
                models.problem(format!("{path}: {error}"));
                MaterialState::Failed
            }
        };
        models.materials.insert(path, state);
    }
    let mut finished = Vec::new();
    models
        .texture_loads
        .retain_mut(|(path, task)| match check_ready(task) {
            Some(result) => {
                finished.push((path.clone(), result));
                false
            }
            None => true,
        });
    for (path, result) in finished {
        let waiting = models.waiting.remove(&path).unwrap_or_default();
        let state = match result {
            Ok(texture) => {
                let image = images.add(engine_image(texture, true));
                for handle in waiting {
                    if let Some(mut material) = materials.get_mut(&handle) {
                        material.base_color_texture = Some(image.clone());
                    }
                }
                TextureState::Ready(image)
            }
            Err(error) => {
                models.problem(format!("{path}: {error}"));
                TextureState::Failed
            }
        };
        models.textures.insert(path, state);
    }

    // Start waiting reads.
    if let Some(source) = models.source.clone() {
        while models.loads() < MAX_LOADS {
            if let Some(path) = models.material_queue.pop_front() {
                let (source, file) = (source.clone(), path.clone());
                let task = pool.spawn(async move { load_material(&source, &file) });
                models.material_loads.push((path, task));
            } else if let Some(path) = models.mesh_queue.pop_front() {
                let (source, file) = (source.clone(), path.clone());
                let task = pool.spawn(async move { load_mesh(&source, &file) });
                models.mesh_loads.push((path, task));
            } else if let Some(path) = models.texture_queue.pop_front() {
                let (source, file) = (source.clone(), path.clone());
                let task = pool.spawn(async move { load_texture(&source, &file) });
                models.texture_loads.push((path, task));
            } else {
                break;
            }
        }
    }
    models.counts.loading = models.loads()
        + models.mesh_queue.len()
        + models.material_queue.len()
        + models.texture_queue.len();

    // The cells around the camera.
    let Some(region) = models.region.clone() else {
        models.counts.waiting_cells = 0;
        return;
    };
    if models.roots.is_empty() {
        models.counts.waiting_cells = 0;
        return;
    }
    let layers = editor.layers;
    let shown = |kind: Kind| match kind {
        Kind::Capital => layers.meshes,
        Kind::Chunk => layers.props,
        Kind::Scatter => layers.nature,
    };
    for (root, mut visibility) in &mut root_visibility {
        let wanted = if shown(root.0) {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        if *visibility != wanted {
            *visibility = wanted;
        }
    }
    models.follow_edits(&editor.scene, &region, &mut commands, &mut materials);

    let range = editor.mesh_range;
    let eye = Vec2::new(
        camera.translation.x - region.origin[0],
        camera.translation.z + region.origin[1],
    );
    let distance = |cell: Cell| cell_middle(cell.1).distance(eye);
    let far = |cell: Cell, range: f32| distance(cell) > range + CELL_M * 0.71;
    // The cells of a hidden kind stay as they are, and none are added.
    let dropped: Vec<Cell> = models
        .cells
        .keys()
        .copied()
        .filter(|cell| shown(cell.0) && far(*cell, range * DROP_FACTOR))
        .collect();
    for cell in dropped {
        if let Some(drawn) = models.cells.remove(&cell) {
            commands.entity(drawn.entity).despawn();
        }
    }
    // Cells in range that are not drawn, and scattered cells whose detail no longer fits.
    let mut waiting: Vec<(Cell, u8)> = models
        .plan
        .as_ref()
        .map(|plan| {
            plan.cells
                .keys()
                .copied()
                .filter(|cell| shown(cell.0))
                .filter_map(|cell| match models.cells.get(&cell) {
                    None if far(cell, range) => None,
                    None if cell.0 == Kind::Scatter => Some((cell, detail_at(distance(cell)))),
                    None => Some((cell, 0)),
                    Some(drawn) if models.stale.contains(&cell) => Some((cell, drawn.level)),
                    Some(drawn) if cell.0 == Kind::Scatter => {
                        let wanted = detail_kept(drawn.level, distance(cell));
                        (wanted != drawn.level).then_some((cell, wanted))
                    }
                    Some(_) => None,
                })
                .collect()
        })
        .unwrap_or_default();
    waiting.sort_by(|a, b| distance(a.0).total_cmp(&distance(b.0)));
    let mut appeared = 0;
    for (cell, level) in waiting.iter().take(CELLS_CHECKED_PER_FRAME) {
        if !models.cell_ready(*cell, *level) || appeared >= CELLS_PER_FRAME {
            continue;
        }
        let Some(root) = models.roots.get(&cell.0).copied() else {
            continue;
        };
        if let Some(old) = models.cells.remove(cell) {
            commands.entity(old.entity).despawn();
        }
        let drawn = models.spawn_cell(*cell, *level, root, &mut commands, &mut materials);
        models.cells.insert(*cell, drawn);
        models.stale.remove(cell);
        appeared += 1;
    }
    models.counts.waiting_cells = waiting.len() - appeared;
    models.counts.cells = models.cells.len();
    models.counts.drawn = models
        .cells
        .iter()
        .filter(|(cell, _)| shown(cell.0))
        .map(|(_, drawn)| drawn.meshes)
        .sum();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_axes_turn_into_engine_axes() {
        // A quarter turn about the game's up axis (x goes to y), 10 east, 20 north, 5 up.
        let place = Affine3A::from_rotation_translation(
            Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
            Vec3::new(10.0, 20.0, 5.0),
        );
        let engine = engine_affine(place);
        assert!(
            engine
                .translation
                .abs_diff_eq(Vec3A::new(10.0, 5.0, -20.0), 1e-5)
        );
        // The game's east is the engine's x; turned, it points north, the engine's -z.
        let east = engine.transform_vector3(Vec3::X);
        assert!(east.abs_diff_eq(Vec3::NEG_Z, 1e-5));
        // Up stays up.
        assert!(engine.transform_vector3(Vec3::Y).abs_diff_eq(Vec3::Y, 1e-5));
    }

    #[test]
    fn a_capital_places_its_slice_in_the_region() {
        let capital = Capital {
            position: [2100.0, 4200.0, 30.0],
            rotation: [0.0, 0.0, 0.0, 0.0],
            scale: Some(2.0),
            ..Capital::default()
        };
        let place = capital_place(&capital, [2048.0, 4096.0]);
        let point = place.transform_point3(Vec3::new(1.0, 0.0, 0.0));
        assert!(point.abs_diff_eq(Vec3::new(54.0, 104.0, 30.0), 1e-4));
    }

    #[test]
    fn cells_cover_the_ground_in_squares() {
        assert_eq!(cell_of(Vec3::new(0.0, 9.0, 0.0)), (0, 0));
        assert_eq!(cell_of(Vec3::new(63.9, 0.0, -0.1)), (0, -1));
        assert_eq!(cell_of(Vec3::new(64.0, 0.0, -128.0)), (1, -2));
        assert_eq!(cell_middle((1, -2)), Vec2::new(96.0, -96.0));
    }

    #[test]
    fn a_mesh_part_turns_with_its_box() {
        let part = MeshPart {
            material: 0,
            positions: vec![[0.0, 0.0, 0.0], [1.0, 2.0, 3.0], [-1.0, 0.0, 0.5]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            uvs: vec![[0.0, 0.0]; 3],
            indices: vec![0, 1, 2],
        };
        let (mesh, bounds) = engine_mesh(&part);
        assert_eq!(mesh.count_vertices(), 3);
        assert!(Vec3::from(bounds.min()).abs_diff_eq(Vec3::new(-1.0, 0.0, -2.0), 1e-6));
        assert!(Vec3::from(bounds.max()).abs_diff_eq(Vec3::new(1.0, 3.0, 0.0), 1e-6));
    }

    #[test]
    fn scattered_cells_lose_detail_with_distance_and_hold_it_near_an_edge() {
        assert_eq!(detail_at(0.0), 0);
        assert_eq!(detail_at(100.0), 1);
        assert_eq!(detail_at(300.0), 2);
        assert_eq!(detail_at(5000.0), LOWEST_DETAIL);
        // Just past the first edge a cell keeps what it has, either way.
        assert_eq!(detail_kept(0, 95.0), 0);
        assert_eq!(detail_kept(1, 85.0), 1);
        // Clearly past it, it changes.
        assert_eq!(detail_kept(0, 120.0), 1);
        assert_eq!(detail_kept(1, 60.0), 0);
        assert_eq!(detail_kept(0, 1000.0), LOWEST_DETAIL);
    }

    #[test]
    fn a_scattered_mesh_draws_the_copy_of_its_level() {
        let chain: Arc<[Arc<str>]> = [
            "a.cgf",
            "a_lod1.cgf",
            "a_lod2.cgf",
            "a_lod3.cgf",
            "a_lod4.cgf",
        ]
        .map(Arc::<str>::from)
        .into();
        let mut instance = Instance {
            kind: Kind::Scatter,
            capital: None,
            mesh: chain[0].clone(),
            details: Some(chain),
            material: None,
            transform: Transform::default(),
        };
        assert_eq!(&**instance.mesh_at(0), "a.cgf");
        assert_eq!(&**instance.mesh_at(2), "a_lod2.cgf");
        // Past the last edge: the lowest copy, however many there are.
        assert_eq!(&**instance.mesh_at(LOWEST_DETAIL), "a_lod4.cgf");
        // A mesh with one copy draws it from the first edge on.
        instance.details = Some(["b.cgf", "b_lod1.cgf"].map(Arc::<str>::from).into());
        assert_eq!(&**instance.mesh_at(2), "b_lod1.cgf");
        // A mesh that is not scattered has one file.
        instance.details = None;
        assert_eq!(&**instance.mesh_at(LOWEST_DETAIL), "a.cgf");
    }
}
