// SPDX-License-Identifier: AGPL-3.0-or-later
//! `content-tool collision` (level-collision note 2026-09-20): builds the collision file of a
//! level from the game paks, as the client places its solid shapes.
//!
//! The level's capitals (`*.capitals.json`) place slices with a position, a rotation and a scale;
//! its chunk lists (`region.chunks`, else the capitals' `.chunks`) place chunk slices at their
//! position. In a slice, an entity's place is its `GameTransformComponent` `m_worldTM` from the
//! slice's top entity, which stands where the slice is put (Observed: `m_localTM` equals it in
//! every entity of the build's slices; a child holds the values of the groups between it and the
//! top entity, so the tutorial's Thorpe arena floor is at the retail own place only without its
//! `Ground` group added again; a dungeon hallway whose top entity is stored turned runs between
//! its doors only with that turn taken back, [`slice_origin`]). A `PrefabSpawnerComponent` that spawns on
//! initialize places its slice at its entity. An entity with a `GameRigidBodyComponent` is
//! solid when its filter blocks the `Player` filter (`sharedassets/physics/default.collisionfilters`):
//! its shape is the configuration's `m_rnrAsset` when set, else its collision shape, else the
//! physics asset of its `MeshComponent`'s mesh (the `.rnr` at the mesh's path, see
//! [`nw_formats::rnr`]; Observed: the tutorial galleon's `galleon_body.cgf` has none in its rigid
//! body and its `galleon_body.rnr` puts the deck at the retail own place, 89.38 m at the
//! tutorial start). An entity whose `IsRuntimeActive` is false does not activate as the level
//! loads: it has no solid, and its spawner spawns nothing then (Observed: the tutorial's
//! `ftue_v2_corruptedwall` slice, whose inactive `mainvfxwall` box stands 82 m wide across the
//! path at 480, 296, which the retail player walked through in both newchar captures).
//!
//! An entity with the engine's static physics component (`EnabledInitially` not 0) and a mesh
//! collider or a primitive collider is solid too, by its `CollisionFilter` (`Static` when it names
//! none): a mesh collider's shape is the physics asset of the entity's mesh, a primitive
//! collider's the entity's box, sphere, cylinder or capsule shape component, at the entity's
//! scale. An engine collider without the static physics component is a trigger: no solid.
//!
//! Each region's `region.distribution` ([`crate::distribution`]) places the trees and stones: a
//! slice and its variant per row, on the terrain or the water.
//!
//! Each solid is kept for the filters it blocks: the `Player` filter and the mobs' `AI` filter.
//! A navigation obstacle component whose `m_navArea` is `UNWALKABLE` (0) or `UNWALKABLE_SOLID`
//! (3) is a [`NavMark`]: with `m_meshSource` 3 the top of its entity's rigid body is no floor for
//! a mob, with 6 its own `m_inlineShape` shapes hold no floor (the area names in the order the
//! client lists them: `UNWALKABLE`, `WATER`, `STEEP_SLOPE`, `UNWALKABLE_SOLID`, the jump links,
//! `WALKABLE_SOLID`, `WALKABLE`).
//!
//! A capital with a `variantName` places its slice as that variant shows it: the slice's
//! `VariationDataComponent` names a variation table (a `VariationData` datasheet) and binds
//! columns to actions on its entities (`Change Mesh` on `StartMesh`); the variant's row gives the
//! values (a tree's own trunk mesh, an ore's own boulder). The gatherable's depleted state
//! ([`DEPLETED_GROUP`]) is not shown as the level loads.
//!
//! A slice that a spawner places later keeps its solids by gatherable state ([`DeferredSlice`]):
//! those in its [`HEALTHY_GROUP`] and [`DEPLETED_GROUP`] apart from those of every state. A
//! solid that one of the slice's timelines binds (`LayerEntityAssignments`), or whose parent one
//! binds, stands where it is stored only while the slice is healthy ([`deferred_state`]): the
//! timeline that plays when it is depleted moves it, and the server does not play timelines
//! (the level-collision note, section 5.2).
//!
//! Each body that a capital's slice places carries the capital's GDE id, and each body of a slice
//! that a spawner places as the level loads that slice's own id ([`BodyEntity`]: what a shot that
//! meets the body names; the ids of the GDE id note, tag 3 and tag 7). The chunks' and the
//! distribution rows' bodies carry none.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nw_content::layout::{COLLISION, ContentLayout, OPEN_WORLD_LEVEL, TOWN_PROPS, TOWN_STATIONS};
use nw_content::station_buildings::{StationBuildings, StationBuildingsError};
use nw_content::town_props::{TownProps, TownPropsError};
use nw_content::town_stations::{TownStations, TownStationsError};
use nw_formats::asset_catalog::{
    ASSET_CATALOG_ENTRY, AssetCatalogError, DYNAMIC_SLICE_EXTENSION, GUID_LEN, SLICE_SUB_ID,
    paths_of, slice_assets_in,
};
use nw_formats::azcs::{AzcsError, decode_azcs, is_azcs};
use nw_formats::cgf::has_physics_geometry;
use nw_formats::chunk_file::ChunkFileError;
use nw_formats::datasheet::{DATASHEET_EXTENSION, Datasheet, DatasheetError};
use nw_formats::objectstream::{Element, ObjectStreamError, lowercase_crc32, parse_object_stream};
use nw_formats::pak::{PakArchive, PakEntry, PakError, find_paks};
use nw_formats::rnr::{RNR_EXTENSION, RnrError, Shape, ShapeKind, parse_rnr};
use nw_oodle::KrakenDecompressor;
use nw_world::capitals::{capital_id, parse_capitals};
use nw_world::collision::{
    Affine, Body, BodyEntity, DeferredSlice, Geometry, IDENTITY_AFFINE, LevelCollision, NavMark,
    NavMarkKind, QuestVolume, SliceState, SolidFor, compose, hull_planes, invert, place_of,
};
use nw_world::collision_index::CollisionIndex;
use nw_world::level_script::{LAYER_ASSIGNMENTS_NAME, TIMELINE_TYPE};
use nw_world::records::WorldFile;
use nw_world::settlements::TRADING_POST_BUILDING;
use nw_world::slice_data::spawned_gde_id;
use nw_world::water::WaterMap;

use crate::distribution::{
    DISTRIBUTION_FILE, DistributionError, parse_distribution, region_cell, region_origin,
};
use crate::slice_meta::{SliceMeta, SliceMetaError, SliceVariant, parse_slice_meta};

use crate::world::{LEVELS_PREFIX, in_parallel};

/// The collision filter file.
const COLLISION_FILTERS_ENTRY: &str = "sharedassets/physics/default.collisionfilters";
/// The filter of the player's character (`slices/player.dynamicslice`: the capsule shape
/// component's `m_strFilter`).
const PLAYER_FILTER: &str = "Player";
/// The filter of a mob (`default.collisionfilters`: `AI`, the filter of the creature slices'
/// character shapes).
const AI_FILTER: &str = "AI";
/// The filter of the engine's static physics component when it names none (Inferred from the
/// filter's name: the static world).
const DEFAULT_ENGINE_FILTER: &str = "Static";
/// A region's trees and stones.
/// A region's slice data: the meshes of its distribution's slice variants.
const REGION_SLICE_DATA_FILE: &str = "region.slicedata";
/// The slices folder a distribution's short slice names lie under.
const SLICES_FOLDER: &str = "slices/";
/// `m_navArea` values that hold no floor (the client's area names: `UNWALKABLE` is 0,
/// `UNWALKABLE_SOLID` 3).
const NO_FLOOR_AREAS: [u64; 2] = [0, 3];
/// `m_meshSource` values a mark is read from: the rigid body of its entity, its inline shapes.
const MARK_SOURCE_RIGID_BODY: u64 = 3;
const MARK_SOURCE_INLINE: u64 = 6;
/// Placements of slices in a capitals file.
const CAPITALS_EXTENSION: &str = ".capitals.json";
/// The chunk lists of capitals.
pub(crate) const CHUNKS_EXTENSION: &str = ".chunks";
/// The union of a region's capital chunk lists (open world only).
const REGION_CHUNKS_FILE: &str = "region.chunks";
const REGIONS_DIR: &str = "regions/";
const PATH_SEPARATOR: char = '/';
/// The capitals entry of a slice placed by a plot (its content is in the chunks).
const PLOT_SLICE: &str = "<PLOT>";
/// How deep spawners may spawn spawners (our choice: the build's deepest chain is far shorter;
/// a cycle stops here).
const MAX_SPAWN_DEPTH: usize = 8;
/// The bytes of an `Asset` value before its path: the GUID, the sub id and padding, the type.
const ASSET_SUB_ID_AT: usize = GUID_LEN;
const ASSET_SUB_ID_END: usize = ASSET_SUB_ID_AT + 4;
/// Floats in a stored `Transform`: the 3 x 3 part by columns, then the translation (Inferred:
/// the order of `AZ::Transform`'s column-major store; a slab rotated about z by a capital puts
/// the tutorial deck at the retail own place either way, so the open-world roofs check it).
const TRANSFORM_FLOATS: usize = 12;
const LINEAR_FLOATS: usize = 9;
const AXES: usize = 3;
/// Half, for half sizes.
const HALF: f32 = 0.5;
/// The entity of a gatherable's master slice that holds its depleted state: shown once it is
/// gathered, not as the level loads (Observed in the build's master gatherable slices: a
/// `Healthy` and a `Depleted` entity under the root, the tree's stump and the ore's fragments in
/// `Depleted`).
const DEPLETED_GROUP: &str = "Depleted";
/// The entity of a gatherable slice that holds its healthy state: shown while the slice is
/// healthy, as it spawns (Observed: the light bridge's `Blocker`, the gates' `Blocker`s and the
/// corruption bridges' floors are in `Healthy`).
const HEALTHY_GROUP: &str = "Healthy";
/// The id of an entity reference that names no entity.
const NO_ENTITY: u64 = 0xffff_ffff;
/// The datasheet type of the variation tables.
const VARIATION_DATA_TYPE: &str = "VariationData";
/// The variation tables' column of the variant id (a capital's `variantName`).
const VARIANT_ID_COLUMN: &str = "VariantID";
/// Variation actions that change a solid entity (the names the build's slices bind).
const CHANGE_MESH: &str = "Change Mesh";
const SET_COLLISION_ASSET: &str = "Set Collision Asset Override";
const SET_STATIC_COLLISION: &str = "Set Should Have Static Collision";
/// `Change Transform Scale Multiplier X` and the translation actions, by axis letter.
const CHANGE_SCALE_PREFIX: &str = "Change Transform Scale Multiplier ";
const CHANGE_TRANSLATION_PREFIX: &str = "Change Transform Translation ";
const AXIS_LETTERS: [&str; AXES] = ["X", "Y", "Z"];
/// A true value of a variation table's flag column.
const TRUE_VALUES: [&str; 2] = ["1", "true"];

/// ObjectStream type UUIDs of the components read here (raw stream order; names from the
/// install's XML ObjectStreams, `mission0.entities_xml`).
pub(crate) mod types {
    pub const GAME_TRANSFORM: [u8; 16] =
        *b"\x48\x4a\xe6\x7d\xab\xd0\x4d\x9c\xb2\xc8\x9b\xb0\xee\xc9\x00\xe0";
    pub const GAME_RIGID_BODY: [u8; 16] =
        *b"\x5b\xa2\xd1\xfc\xdb\x9d\x4b\x81\x88\xc9\x89\x78\x7d\x5c\x19\xf1";
    pub const MESH: [u8; 16] = *b"\x2f\x4b\xad\x46\xc8\x57\x4d\xcb\xa4\x54\xc4\x12\xde\x67\x85\x2a";
    pub const PREFAB_SPAWNER: [u8; 16] =
        *b"\xb5\x2d\x0d\x52\x99\xcd\x41\xbe\xb6\xf7\xd2\x51\x9c\x15\xbf\x14";
    pub const QUERY_SHAPE_SPHERE: [u8; 16] =
        *b"\x7f\x2e\xf3\x12\x40\x89\x45\x82\x89\xc5\x5d\x41\x56\xda\xa7\xfb";
    // The query shapes: names from the client's reflection strings, UUIDs from the build's
    // slices, fields by name CRC (`QueryShapeBox` `m_box`, ...).
    /// `QueryShapeAabb` (`m_aabb`).
    pub const QUERY_SHAPE_AABB: [u8; 16] =
        *b"\x27\x46\x20\x17\xfe\x0f\x4b\x81\x96\xe9\x88\x75\xb7\x50\xec\x69";
    /// `QueryShapeCylinder` (`m_height`, `m_radius`).
    pub const QUERY_SHAPE_CYLINDER: [u8; 16] =
        *b"\x70\x9b\x11\xea\xfd\x56\x4f\xef\xb8\x41\x7c\xea\x54\x93\x68\xe6";
    /// `QueryShapeCapsule` (`m_height`, `m_radius`, `m_axis`).
    pub const QUERY_SHAPE_CAPSULE: [u8; 16] =
        *b"\x74\x95\xc6\x5c\x91\x93\x41\x93\xbb\xb2\xde\x33\x43\xb9\xeb\x03";
    /// `QueryShapeBox` (`m_box`).
    pub const QUERY_SHAPE_BOX: [u8; 16] =
        *b"\xc6\x65\x1a\x66\x23\xd4\x45\x08\xb4\xad\x18\x0c\x51\x66\x55\xa8";
    /// `ObjectiveDetectionVolumeComponent` (`{544D4993-2EC6-4E33-AA92-7B3701981ACD}`,
    /// `FUN_1439f8530`): `m_targetTag`, the `TargetTag` of a `TaskTriggerArea`.
    pub const OBJECTIVE_DETECTION_VOLUME: [u8; 16] =
        *b"\x54\x4d\x49\x93\x2e\xc6\x4e\x33\xaa\x92\x7b\x37\x01\x98\x1a\xcd";
    /// `DetectionVolumeComponent` (`{41BC3BB3-EF30-41E4-B751-12C4EAB97C0E}`,
    /// `FUN_141581680`): its query shapes (`m_shape`).
    pub const DETECTION_VOLUME: [u8; 16] =
        *b"\x41\xbc\x3b\xb3\xef\x30\x41\xe4\xb7\x51\x12\xc4\xea\xb9\x7c\x0e";
    /// `Javelin::VariationDataComponent` ([`nw_world::level_script::VARIATION_DATA_TYPE`]).
    pub const VARIATION_DATA: [u8; 16] = nw_world::level_script::VARIATION_DATA_TYPE;
    /// The engine's static physics component (`95d89791-6397-41bc-aac5-95282c8ad9d4`:
    /// `EnabledInitially`, `CollisionFilter`).
    pub const STATIC_PHYSICS: [u8; 16] =
        *b"\x95\xd8\x97\x91\x63\x97\x41\xbc\xaa\xc5\x95\x28\x2c\x8a\xd9\xd4";
    /// The engine's mesh collider (`2d559eb0-f6fe-46e0-9fce-e8f375177724`).
    pub const MESH_COLLIDER: [u8; 16] =
        *b"\x2d\x55\x9e\xb0\xf6\xfe\x46\xe0\x9f\xce\xe8\xf3\x75\x17\x77\x24";
    /// The engine's primitive collider (`9cb3707a-73b3-4ee5-84ea-3cf86e0e3722`): the shape of
    /// its entity's shape component.
    pub const PRIMITIVE_COLLIDER: [u8; 16] =
        *b"\x9c\xb3\x70\x7a\x73\xb3\x4e\xe5\x84\xea\x3c\xf8\x6e\x0e\x37\x22";
    /// The engine's box shape (`5edf4b9e-0d3d-40b8-8c91-5142bcfc30a6`: `Dimensions`, the full
    /// size).
    pub const BOX_SHAPE: [u8; 16] =
        *b"\x5e\xdf\x4b\x9e\x0d\x3d\x40\xb8\x8c\x91\x51\x42\xbc\xfc\x30\xa6";
    /// The engine's sphere shape (`e24cbff0-2531-4f8d-a8ab-47af4d54bcd2`: `Radius`).
    pub const SPHERE_SHAPE: [u8; 16] =
        *b"\xe2\x4c\xbf\xf0\x25\x31\x4f\x8d\xa8\xab\x47\xaf\x4d\x54\xbc\xd2";
    /// The engine's cylinder shape (`b0c6aa97-e754-4e33-8d32-33e267db622f`: `Height`, `Radius`).
    pub const CYLINDER_SHAPE: [u8; 16] =
        *b"\xb0\xc6\xaa\x97\xe7\x54\x4e\x33\x8d\x32\x33\xe2\x67\xdb\x62\x2f";
    /// The engine's capsule shape (`967ec13d-364d-4696-ab5c-c00cc05a2305`: `Height`, `Radius`).
    pub const CAPSULE_SHAPE: [u8; 16] =
        *b"\x96\x7e\xc1\x3d\x36\x4d\x46\x96\xab\x5c\xc0\x0c\xc0\x5a\x23\x05";
    /// The navigation obstacle mesh component (`500a7bfe-52fe-aa45-6b0e-b1253a4d7bf7`:
    /// `m_navArea`, `m_meshSource`, `m_registerWithNavMesh`, `m_inlineShape`).
    pub const NAV_OBSTACLE: [u8; 16] =
        *b"\x50\x0a\x7b\xfe\x52\xfe\xaa\x45\x6b\x0e\xb1\x25\x3a\x4d\x7b\xf7";
}

/// An asset id: GUID and sub id.
pub type AssetKey = ([u8; GUID_LEN], u32);

/// A failure of the collision build.
#[derive(Debug, thiserror::Error)]
pub enum CollisionError {
    /// A pak cannot be read.
    #[error(transparent)]
    Pak(#[from] PakError),
    /// A file the build needs is missing from the paks.
    #[error("{0} is missing from the paks")]
    Missing(String),
    /// The asset catalog cannot be read.
    #[error("asset catalog: {0}")]
    Catalog(#[from] AssetCatalogError),
    /// An AZCS wrapper cannot be decoded.
    #[error("{path}: {source}")]
    Azcs {
        /// The entry.
        path: String,
        /// Why.
        source: AzcsError,
    },
    /// An ObjectStream cannot be read.
    #[error("{path}: {source}")]
    ObjectStream {
        /// The entry.
        path: String,
        /// Why.
        source: ObjectStreamError,
    },
    /// A capitals file cannot be read.
    #[error("{path}: {source}")]
    Json {
        /// The entry.
        path: String,
        /// Why.
        source: serde_json::Error,
    },
    /// A datasheet cannot be read.
    #[error("{path}: {source}")]
    Datasheet {
        /// The entry.
        path: String,
        /// Why.
        source: DatasheetError,
    },
    /// A mesh file cannot be read.
    #[error("{path}: {source}")]
    Mesh {
        /// The entry.
        path: String,
        /// Why.
        source: ChunkFileError,
    },
    /// A physics asset cannot be read.
    #[error("{path}: {source}")]
    Rnr {
        /// The entry.
        path: String,
        /// Why.
        source: RnrError,
    },
    /// A region's distribution file cannot be read.
    #[error("{path}: {source}")]
    Distribution {
        /// The entry.
        path: String,
        /// Why.
        source: DistributionError,
    },
    /// A region's slice data file cannot be read.
    #[error("{path}: {source}")]
    SliceMeta {
        /// The entry.
        path: String,
        /// Why.
        source: SliceMetaError,
    },
    /// The collision filter file has no filter of this name.
    #[error("{COLLISION_FILTERS_ENTRY} has no filter {0}")]
    NoFilter(String),
    /// The level has no capitals.
    #[error("level {0} has no capitals")]
    NoLevel(String),
    /// The collision file cannot be written or read back.
    #[error("collision file: {0}")]
    File(#[from] nw_content::ContainerError),
    /// The town props table cannot be read.
    #[error(transparent)]
    TownProps(#[from] TownPropsError),
    /// The town stations table cannot be read.
    #[error(transparent)]
    TownStations(#[from] TownStationsError),
    /// The station buildings table cannot be read.
    #[error(transparent)]
    StationBuildings(#[from] StationBuildingsError),
}

/// Every pak entry by path.
pub struct PakIndex {
    paks: Vec<PathBuf>,
    entries: HashMap<String, (usize, PakEntry)>,
}

/// Entries read by one worker from one pak (our choice: few central-directory reads, many
/// workers).
const ENTRIES_PER_WORK: usize = 256;

impl PakIndex {
    /// The entries of every pak under `<game_dir>/assets`; the first pak (in path order) of a
    /// path wins.
    ///
    /// # Errors
    ///
    /// Returns [`PakError`] when a pak cannot be listed.
    pub fn open(game_dir: &Path) -> Result<Self, PakError> {
        let paks = find_paks(game_dir)?;
        let listed = in_parallel(&paks, |pak| PakArchive::open(pak)?.entries());
        let mut entries = HashMap::new();
        for (index, listing) in listed.into_iter().enumerate() {
            for entry in listing? {
                entries.entry(entry.path.clone()).or_insert((index, entry));
            }
        }
        Ok(Self { paks, entries })
    }

    /// The paths of the entries that pass `select`.
    pub fn paths(&self, select: impl Fn(&str) -> bool) -> Vec<String> {
        let mut paths: Vec<String> = self
            .entries
            .keys()
            .filter(|path| select(path))
            .cloned()
            .collect();
        paths.sort();
        paths
    }

    /// Reads the entries `paths` on every core and gives each to `visit`; a path that is no
    /// entry is left out.
    pub fn read_each<R: Send>(
        &self,
        paths: &[String],
        visit: impl Fn(&str, Vec<u8>) -> R + Sync,
    ) -> Vec<(String, Result<R, PakError>)> {
        let mut by_pak: BTreeMap<usize, Vec<&PakEntry>> = BTreeMap::new();
        for path in paths {
            if let Some((pak, entry)) = self.entries.get(path) {
                by_pak.entry(*pak).or_default().push(entry);
            }
        }
        let work: Vec<(usize, Vec<&PakEntry>)> = by_pak
            .into_iter()
            .flat_map(|(pak, entries)| {
                entries
                    .chunks(ENTRIES_PER_WORK)
                    .map(|chunk| (pak, chunk.to_vec()))
                    .collect::<Vec<_>>()
            })
            .collect();
        in_parallel(&work, |(pak, entries)| {
            let archive = PakArchive::open(&self.paks[*pak]);
            match archive {
                Ok(mut archive) => entries
                    .iter()
                    .map(|entry| {
                        let read = archive
                            .read(entry, &KrakenDecompressor)
                            .map(|bytes| visit(&entry.path, bytes));
                        (entry.path.clone(), read)
                    })
                    .collect::<Vec<_>>(),
                Err(error) => {
                    let message = error.to_string();
                    entries
                        .iter()
                        .map(|entry| {
                            (
                                entry.path.clone(),
                                Err(PakError::Io {
                                    path: self.paks[*pak].clone(),
                                    source: std::io::Error::other(message.clone()),
                                }),
                            )
                        })
                        .collect()
                }
            }
        })
        .into_iter()
        .flatten()
        .collect()
    }

    /// Reads one entry.
    fn read(&self, path: &str) -> Result<Vec<u8>, CollisionError> {
        let (pak, entry) = self
            .entries
            .get(path)
            .ok_or_else(|| CollisionError::Missing(path.to_owned()))?;
        Ok(PakArchive::open(&self.paks[*pak])?.read(entry, &KrakenDecompressor)?)
    }
}

/// Where a solid entity's shape comes from.
#[derive(Debug, Clone, PartialEq)]
enum ShapeSource {
    /// A physics asset by id.
    Rnr(AssetKey),
    /// The physics asset of a mesh asset.
    Mesh(AssetKey),
    /// The physics asset of the mesh at a pak path (a variant's mesh).
    MeshPath(String),
    /// The rigid body's own query shape, placed in the entity's space.
    Own(Geometry, Affine),
    /// An engine primitive collider's shape, in the entity's space at the entity's scale.
    Engine(Geometry),
}

/// One spawner of a slice: where it places the slice, the slice, and whether it spawns when the
/// level loads (else later: an encounter, an event).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Spawn {
    place: Affine,
    slice: AssetKey,
    on_initialize: bool,
}

/// One solid entity of a slice.
#[derive(Debug, Clone, PartialEq)]
struct SolidEntity {
    /// Its place in the slice.
    place: Affine,
    /// Its shape; `None` when it names none (a variant may give it a mesh).
    source: Option<ShapeSource>,
    /// Its entity id, which a variation binding names.
    entity: Option<u64>,
    /// Its entity's name ([`SolidOrigin::entity`]).
    name: Arc<str>,
    /// The gatherable state it stands in: its group ([`HEALTHY_GROUP`], [`DEPLETED_GROUP`]);
    /// `None` for every state.
    state: Option<SliceState>,
    /// A timeline of its slice binds it or a parent of it: the timeline moves it.
    moving: bool,
    /// The filters it blocks (none for a mark's own volume).
    solid_for: SolidFor,
    /// The navigation mark it carries.
    mark: Option<NavMarkKind>,
    /// [`SolidOrigin::filter`].
    filter: Arc<str>,
    /// [`SolidOrigin::nav_obstacle`].
    nav_obstacle: Option<NavObstacleOrigin>,
}

/// What one slice holds that the collision needs.
#[derive(Debug, Clone, Default)]
struct SliceSolids {
    /// Each solid entity.
    bodies: Vec<SolidEntity>,
    /// Each slice its spawners place.
    spawns: Vec<Spawn>,
    /// Solid entities whose query shape is of a kind no slice of the build uses with a rigid
    /// body (`QueryShapePoint`, `QueryShapePolygonPrismTEMP`).
    unread: usize,
    /// Entities with a rigid body, or an engine collider with static physics, that do not
    /// activate as the level loads.
    inactive: usize,
    /// Engine colliders without the static physics component (triggers: no solid).
    triggers: usize,
    /// Navigation marks of a kind not read (another area, another shape source, not
    /// registered, or a source 3 mark on an entity without a rigid body).
    unread_marks: usize,
    /// The slice's variation data component, when it has one.
    variation: Option<Variation>,
}

/// A slice's `VariationDataComponent`: its variation table and what each column changes.
#[derive(Debug, Clone, Default, PartialEq)]
struct Variation {
    /// The table (a `VariationData` datasheet's id, `Gatherable_Trees`).
    table: String,
    /// Each column's action on an entity.
    bindings: Vec<VariationBinding>,
}

/// One binding of a variation: the entity, the action (`Change Mesh`) and the column.
#[derive(Debug, Clone, PartialEq)]
struct VariationBinding {
    entity: u64,
    action: String,
    column: String,
}

/// Every variation table by id: each variant by id, its values by column.
type VariationTables = HashMap<String, HashMap<String, HashMap<String, String>>>;

/// One entity of a slice as read.
#[derive(Debug, Default)]
struct SliceEntity {
    id: Option<u64>,
    name: String,
    /// Its `IsRuntimeActive` is false: it does not activate as the level loads.
    inactive: bool,
    parent: Option<u64>,
    place: Option<Affine>,
    body: Option<RigidBody>,
    mesh: Option<AssetKey>,
    spawn: Option<(AssetKey, bool)>,
    variation: Option<Variation>,
    /// Its `ObjectiveDetectionVolumeComponent`'s `m_targetTag`.
    volume_tag: Option<String>,
    /// Its `DetectionVolumeComponent`'s first query shape.
    detection: Option<Element>,
    /// Its engine collider parts.
    engine: EngineCollider,
    /// Its navigation obstacle component.
    nav_mark: Option<NavMarkRead>,
    /// The entities its timeline components bind (`LayerEntityAssignments`).
    timeline_bound: Vec<u64>,
}

/// The engine collider components of an entity.
#[derive(Debug, Default)]
struct EngineCollider {
    /// Its static physics component: `Some(filter)` when it is enabled at the start.
    static_filter: Option<String>,
    /// Its static physics component is off at the start (`EnabledInitially` 0).
    static_off: bool,
    /// It has a mesh collider.
    mesh_collider: bool,
    /// It has a primitive collider.
    primitive_collider: bool,
    /// Its shape component's shape, centred on the entity.
    shape: Option<Geometry>,
}

impl EngineCollider {
    const fn has_collider(&self) -> bool {
        self.mesh_collider || self.primitive_collider
    }
}

/// A navigation obstacle component as read.
#[derive(Debug, Clone)]
struct NavMarkRead {
    area: u64,
    source: u64,
    registered: bool,
    inline: Vec<Element>,
}

/// A `GameRigidBodyComponent`'s configuration.
#[derive(Debug, Clone)]
struct RigidBody {
    filter: String,
    rnr: Option<AssetKey>,
    shape: Option<Element>,
    centre: [f32; AXES],
}

/// Name CRCs of the fields read here.
struct Names {
    components: u32,
    entities: u32,
    world_tm: u32,
    configuration: u32,
    rnr_asset: u32,
    collision_shape: u32,
    filter: u32,
    center: u32,
    radius: u32,
    half_box: u32,
    half_aabb: u32,
    height: u32,
    axis: u32,
    render_node: u32,
    static_mesh: u32,
    slice_asset: u32,
    spawn_on_initialize: u32,
    is_runtime_active: u32,
    id: u32,
    entity_name: u32,
    parent_id: u32,
    entity_id: u32,
    binding_entity: u32,
    binding_action: u32,
    target_tag: u32,
    detection_shape: u32,
    enabled_initially: u32,
    collision_filter: u32,
    nav_area: u32,
    mesh_source: u32,
    register_with_nav_mesh: u32,
    inline_shape: u32,
}

impl Names {
    fn new() -> Self {
        Self {
            components: lowercase_crc32("Components"),
            entities: lowercase_crc32("Entities"),
            world_tm: lowercase_crc32("m_worldTM"),
            configuration: lowercase_crc32("m_configuration"),
            rnr_asset: lowercase_crc32("m_rnrAsset"),
            collision_shape: lowercase_crc32("m_collisionShape"),
            filter: lowercase_crc32("m_strFilter"),
            center: lowercase_crc32("m_center"),
            radius: lowercase_crc32("m_radius"),
            half_box: lowercase_crc32("m_box"),
            half_aabb: lowercase_crc32("m_aabb"),
            height: lowercase_crc32("m_height"),
            axis: lowercase_crc32("m_axis"),
            render_node: lowercase_crc32("Static Mesh Render Node"),
            static_mesh: lowercase_crc32("Static Mesh"),
            slice_asset: lowercase_crc32("m_sliceAsset"),
            spawn_on_initialize: lowercase_crc32("m_spawnOnInitialize"),
            is_runtime_active: lowercase_crc32("IsRuntimeActive"),
            id: lowercase_crc32("Id"),
            entity_name: lowercase_crc32("name"),
            parent_id: lowercase_crc32("m_parentId"),
            entity_id: lowercase_crc32("EntityId"),
            binding_entity: lowercase_crc32("m_entity"),
            binding_action: lowercase_crc32("m_action"),
            target_tag: lowercase_crc32("m_targetTag"),
            detection_shape: lowercase_crc32("m_shape"),
            enabled_initially: lowercase_crc32("EnabledInitially"),
            collision_filter: lowercase_crc32("CollisionFilter"),
            nav_area: lowercase_crc32("m_navArea"),
            mesh_source: lowercase_crc32("m_meshSource"),
            register_with_nav_mesh: lowercase_crc32("m_registerWithNavMesh"),
            inline_shape: lowercase_crc32("m_inlineShape"),
        }
    }
}

/// The asset id of an `Asset` value, or `None` for a null asset.
fn asset_key(element: &Element) -> Option<AssetKey> {
    let guid: [u8; GUID_LEN] = element.value.get(..GUID_LEN)?.try_into().ok()?;
    if guid == [0; GUID_LEN] {
        return None;
    }
    let sub: [u8; 4] = element
        .value
        .get(ASSET_SUB_ID_AT..ASSET_SUB_ID_END)?
        .try_into()
        .ok()?;
    Some((guid, u32::from_be_bytes(sub)))
}

/// The [`Affine`] of a stored `Transform` value (big-endian floats; the 3 x 3 part by columns).
pub(crate) fn transform_of(element: &Element) -> Option<Affine> {
    if element.value.len() != TRANSFORM_FLOATS * size_of::<f32>() {
        return None;
    }
    let float = |index: usize| {
        let start = index * size_of::<f32>();
        f32::from_be_bytes([
            element.value[start],
            element.value[start + 1],
            element.value[start + 2],
            element.value[start + 3],
        ])
    };
    let mut out = [[0.0; 4]; AXES];
    for (row, out_row) in out.iter_mut().enumerate() {
        for (column, value) in out_row.iter_mut().enumerate() {
            *value = if column == AXES {
                float(LINEAR_FLOATS + row)
            } else {
                float(column * AXES + row)
            };
        }
    }
    Some(out)
}

/// The entities of a slice root (`AZ::Entity` > `Components` > `SliceComponent` > `Entities`).
fn slice_entities(root: &Element, names: &Names) -> Vec<SliceEntity> {
    let mut entities = Vec::new();
    let lists = root
        .child(names.components)
        .into_iter()
        .flat_map(|components| &components.children)
        .filter_map(|component| component.child(names.entities));
    for list in lists {
        for entity in &list.children {
            let mut read = SliceEntity {
                id: entity
                    .child(names.id)
                    .and_then(|id| id.child(names.id))
                    .and_then(|id| id.as_u64().ok()),
                name: entity
                    .child(names.entity_name)
                    .and_then(|name| name.as_string().ok())
                    .unwrap_or_default()
                    .to_owned(),
                inactive: entity
                    .child(names.is_runtime_active)
                    .and_then(|active| active.as_bool().ok())
                    == Some(false),
                ..SliceEntity::default()
            };
            let components = entity
                .child(names.components)
                .map_or(&[][..], |list| list.children.as_slice());
            for component in components {
                read_component(component, names, &mut read);
            }
            entities.push(read);
        }
    }
    entities
}

/// Reads the parts of `component` this build uses into `entity`.
fn read_component(component: &Element, names: &Names, entity: &mut SliceEntity) {
    if component.type_id == TIMELINE_TYPE {
        entity
            .timeline_bound
            .extend(timeline_bindings(component, names));
    }
    match component.type_id {
        types::GAME_TRANSFORM => {
            entity.place = component.child(names.world_tm).and_then(transform_of);
            entity.parent = component
                .child(names.parent_id)
                .and_then(|parent| parent.child(names.id))
                .and_then(|id| id.as_u64().ok());
        }
        types::VARIATION_DATA => entity.variation = Some(variation_of(component, names)),
        types::OBJECTIVE_DETECTION_VOLUME => {
            entity.volume_tag = descendant(component, names.target_tag)
                .and_then(|tag| tag.as_string().ok())
                .map(|tag| tag.trim().to_owned())
                .filter(|tag| !tag.is_empty());
        }
        types::DETECTION_VOLUME => {
            entity.detection = component
                .child(names.detection_shape)
                .and_then(|shapes| shapes.children.first())
                .cloned();
        }
        types::GAME_RIGID_BODY => {
            let Some(config) = component.child(names.configuration) else {
                return;
            };
            entity.body = Some(RigidBody {
                filter: config
                    .child(names.filter)
                    .and_then(|filter| filter.as_string().ok())
                    .unwrap_or_default()
                    .to_owned(),
                rnr: config.child(names.rnr_asset).and_then(asset_key),
                shape: config
                    .child(names.collision_shape)
                    .and_then(|shape| shape.children.first())
                    .cloned(),
                centre: config
                    .child(names.center)
                    .and_then(|centre| centre.as_vec3().ok())
                    .unwrap_or([0.0; AXES]),
            });
        }
        types::MESH => {
            entity.mesh = component
                .child(names.render_node)
                .and_then(|node| node.child(names.static_mesh))
                .and_then(asset_key);
        }
        types::PREFAB_SPAWNER => {
            let on_initialize = component
                .child(names.spawn_on_initialize)
                .and_then(|flag| flag.as_bool().ok())
                .unwrap_or(false);
            entity.spawn = component
                .child(names.slice_asset)
                .and_then(asset_key)
                .map(|slice| (slice, on_initialize));
        }
        types::STATIC_PHYSICS => {
            let enabled = descendant(component, names.enabled_initially)
                .and_then(unsigned)
                .is_none_or(|enabled| enabled != 0);
            if enabled {
                entity.engine.static_filter = Some(
                    descendant(component, names.collision_filter)
                        .and_then(|filter| filter.as_string().ok())
                        .map(str::trim)
                        .filter(|filter| !filter.is_empty())
                        .unwrap_or(DEFAULT_ENGINE_FILTER)
                        .to_owned(),
                );
            } else {
                entity.engine.static_off = true;
            }
        }
        types::MESH_COLLIDER => entity.engine.mesh_collider = true,
        types::PRIMITIVE_COLLIDER => entity.engine.primitive_collider = true,
        types::BOX_SHAPE | types::SPHERE_SHAPE | types::CYLINDER_SHAPE | types::CAPSULE_SHAPE => {
            entity.engine.shape = engine_shape(component);
        }
        types::NAV_OBSTACLE => {
            let number = |name: u32| component.child(name).and_then(unsigned);
            entity.nav_mark = Some(NavMarkRead {
                area: number(names.nav_area).unwrap_or(u64::MAX),
                source: number(names.mesh_source).unwrap_or(u64::MAX),
                registered: number(names.register_with_nav_mesh).is_none_or(|flag| flag != 0),
                inline: component
                    .child(names.inline_shape)
                    .map(|shapes| shapes.children.clone())
                    .unwrap_or_default(),
            });
        }
        // Other spawners (an encounter's spawn group, an event's) name their slice in their
        // server part and place it on a trigger, not when the level loads.
        _ => {
            if let Some(slice) = slice_asset_in(component, names) {
                entity.spawn = Some((slice, false));
            }
        }
    }
}

/// The entities that timeline component `component` binds: each `LayerEntityAssignments`
/// entry's `EntityId`.
fn timeline_bindings<'a>(
    component: &'a Element,
    names: &'a Names,
) -> impl Iterator<Item = u64> + 'a {
    descendant(component, LAYER_ASSIGNMENTS_NAME)
        .into_iter()
        .flat_map(|list| &list.children)
        .filter_map(|entry| {
            entry
                .child(names.entity_id)
                .and_then(|holder| holder.child(names.id))
                .and_then(|id| id.as_u64().ok())
        })
        .filter(|id| *id != NO_ENTITY)
}

/// The value of an unsigned integer element of 1, 2, 4 or 8 big-endian bytes.
fn unsigned(element: &Element) -> Option<u64> {
    match element.value.len() {
        1 => element.as_u8().ok().map(u64::from),
        2 => element.as_u16().ok().map(u64::from),
        4 => element.as_u32().ok().map(u64::from),
        8 => element.as_u64().ok(),
        _ => None,
    }
}

/// The shape of an engine shape component, centred on its entity
/// ([`nw_world::level_script::engine_shape`]); `None` without its sizes or with an unreadable
/// size.
fn engine_shape(component: &Element) -> Option<Geometry> {
    nw_world::level_script::engine_shape(component)
        .ok()
        .flatten()
}

/// The first element named `name` under `element`, depth first (the `m_targetTag` of an
/// `ObjectiveDetectionVolumeComponent` sits in its base class's data).
fn descendant(element: &Element, name: u32) -> Option<&Element> {
    element.children.iter().find_map(|child| {
        if child.name_crc == Some(name) {
            Some(child)
        } else {
            descendant(child, name)
        }
    })
}

/// The first non-null `m_sliceAsset` under `element`.
fn slice_asset_in(element: &Element, names: &Names) -> Option<AssetKey> {
    element.children.iter().find_map(|child| {
        if child.name_crc == Some(names.slice_asset) {
            asset_key(child)
        } else {
            slice_asset_in(child, names)
        }
    })
}

/// The filters that block each kind of character.
#[derive(Debug, Clone, Default)]
struct SolidFilters {
    player: HashSet<String>,
    ai: HashSet<String>,
}

impl SolidFilters {
    /// Which characters a body of `filter` blocks.
    fn of(&self, filter: &str) -> SolidFor {
        SolidFor {
            player: self.player.contains(filter),
            ai: self.ai.contains(filter),
        }
    }
}

/// The spawner of `entity` at `place` in its slice: it spawns as the level loads only when the
/// entity is active then.
fn spawn_of(entity: &SliceEntity, place: Affine) -> Option<Spawn> {
    entity.spawn.map(|(slice, on_initialize)| Spawn {
        place,
        slice,
        on_initialize: on_initialize && !entity.inactive,
    })
}

/// The solids and spawns of a slice root, for the filters in `filters`.
fn slice_solids(root: &Element, names: &Names, filters: &SolidFilters) -> SliceSolids {
    let entities = slice_entities(root, names);
    let parents: HashMap<u64, (Option<u64>, &str)> = entities
        .iter()
        .filter_map(|entity| Some((entity.id?, (entity.parent, entity.name.as_str()))))
        .collect();
    let origin = slice_origin(&entities);
    let bound: HashSet<u64> = entities
        .iter()
        .flat_map(|entity| entity.timeline_bound.iter().copied())
        .collect();
    let mut solids = SliceSolids::default();
    for entity in &entities {
        if solids.variation.is_none() {
            solids.variation.clone_from(&entity.variation);
        }
        let place = compose(&origin, &entity.place.unwrap_or(IDENTITY_AFFINE));
        solids.spawns.extend(spawn_of(entity, place));
        let state = if in_group(entity, &parents, DEPLETED_GROUP) {
            Some(SliceState::Depleted)
        } else if in_group(entity, &parents, HEALTHY_GROUP) {
            Some(SliceState::Healthy)
        } else {
            None
        };
        let moving = is_bound(entity, &parents, &bound);
        let nav_obstacle = entity.nav_mark.as_ref().map(|mark| NavObstacleOrigin {
            source: mark.source,
            area: mark.area,
            registered: mark.registered,
        });
        let solid = |source, solid_for, mark, filter: &str| SolidEntity {
            place,
            source,
            entity: entity.id,
            name: Arc::from(entity.name.as_str()),
            state,
            moving,
            solid_for,
            mark,
            filter: Arc::from(filter),
            nav_obstacle,
        };
        if entity.inactive {
            if entity.body.is_some() || entity.engine.has_collider() {
                solids.inactive += 1;
            }
            continue;
        }
        let mark = entity
            .nav_mark
            .as_ref()
            .filter(|mark| mark.registered && NO_FLOOR_AREAS.contains(&mark.area));
        let top_mark = mark
            .filter(|mark| mark.source == MARK_SOURCE_RIGID_BODY && entity.body.is_some())
            .map(|_| NavMarkKind::NoFloorTop);
        match mark {
            Some(mark) if mark.source == MARK_SOURCE_INLINE => {
                for shape in &mark.inline {
                    match query_shape(shape, [0.0; AXES], names) {
                        Some(own) => solids.bodies.push(solid(
                            Some(own),
                            SolidFor::default(),
                            Some(NavMarkKind::NoFloorVolume),
                            "",
                        )),
                        None => solids.unread_marks += 1,
                    }
                }
            }
            _ if top_mark.is_some() => {}
            _ => {
                if entity.nav_mark.is_some() {
                    solids.unread_marks += 1;
                }
            }
        }
        if entity.engine.has_collider() {
            match &entity.engine.static_filter {
                Some(filter) => {
                    let solid_for = filters.of(filter);
                    if solid_for.any() {
                        if entity.engine.mesh_collider {
                            solids.bodies.push(solid(
                                entity.mesh.map(ShapeSource::Mesh),
                                solid_for,
                                None,
                                filter,
                            ));
                        }
                        if entity.engine.primitive_collider {
                            match &entity.engine.shape {
                                Some(shape) => solids.bodies.push(solid(
                                    Some(ShapeSource::Engine(shape.clone())),
                                    solid_for,
                                    None,
                                    filter,
                                )),
                                None => solids.unread += 1,
                            }
                        }
                    }
                }
                None if entity.engine.static_off => solids.inactive += 1,
                None => solids.triggers += 1,
            }
        }
        let Some(body) = &entity.body else {
            continue;
        };
        let solid_for = filters.of(&body.filter);
        if !solid_for.any() {
            continue;
        }
        let source = if let Some(rnr) = body.rnr {
            Some(ShapeSource::Rnr(rnr))
        } else if let Some(shape) = &body.shape {
            let own = query_shape(shape, body.centre, names);
            if own.is_none() {
                solids.unread += 1;
                continue;
            }
            own
        } else {
            entity.mesh.map(ShapeSource::Mesh)
        };
        solids
            .bodies
            .push(solid(source, solid_for, top_mark, &body.filter));
    }
    solids
}

/// The place that takes the stored places of a slice's entities to the place the slice is put
/// at: the inverse of the stored place of its top entity, the one entity with a place and no
/// parent in the slice, so the top entity stands where the slice is put and every entity keeps
/// its stored place from it; nothing when the slice has no such single entity (Observed,
/// 2026-11-21: the top entity of `dungeon_hallway_ancient_16m` is stored turned 90 degrees
/// about z; its capital at (798.4, 672.0, 132.0) is turned 180 degrees; only with the top
/// entity's turn taken back does the hallway run east between its door capitals at x 798.0 and
/// 815.3, under the retail own places of x 801 to 813 at 133.1 m; the tutorial's Thorpe arena
/// has an unmoved top entity, and its children hold the values of the groups between them and
/// it, so adding the groups again put the arena floor 2 m too high).
fn slice_origin(entities: &[SliceEntity]) -> Affine {
    let ids: HashSet<u64> = entities.iter().filter_map(|entity| entity.id).collect();
    let mut tops = entities.iter().filter_map(|entity| {
        let in_slice = entity.parent.is_some_and(|parent| ids.contains(&parent));
        entity.place.filter(|_| !in_slice)
    });
    match (tops.next(), tops.next()) {
        (Some(top), None) => invert(&top).unwrap_or(IDENTITY_AFFINE),
        _ => IDENTITY_AFFINE,
    }
}

/// The ids of `entity`'s parents in its slice, nearest first (`parents`: each entity's parent
/// and name by id; a cycle stops after every entity).
fn ancestors<'a>(
    entity: &SliceEntity,
    parents: &'a HashMap<u64, (Option<u64>, &'a str)>,
) -> impl Iterator<Item = (u64, &'a str)> + 'a {
    let mut next = entity.parent;
    std::iter::from_fn(move || {
        let id = next?;
        let (parent, name) = parents.get(&id)?;
        next = *parent;
        Some((id, *name))
    })
    .take(parents.len())
}

/// Whether `entity` is a gatherable's state entity named `group` ([`DEPLETED_GROUP`],
/// [`HEALTHY_GROUP`]) or in it.
fn in_group(
    entity: &SliceEntity,
    parents: &HashMap<u64, (Option<u64>, &str)>,
    group: &str,
) -> bool {
    entity.name == group || ancestors(entity, parents).any(|(_, name)| name == group)
}

/// Whether a timeline of the slice binds `entity` or a parent of it (`bound`).
fn is_bound(
    entity: &SliceEntity,
    parents: &HashMap<u64, (Option<u64>, &str)>,
    bound: &HashSet<u64>,
) -> bool {
    entity.id.is_some_and(|id| bound.contains(&id))
        || ancestors(entity, parents).any(|(id, _)| bound.contains(&id))
}

/// A `VariationDataComponent`'s table and bindings (field names Unknown, meaning from the
/// build's gatherable slices: the table `Gatherable_Trees`, then per binding an entity, an
/// action and a column of the table).
fn variation_of(component: &Element, names: &Names) -> Variation {
    /// The list of bindings.
    const BINDINGS: u32 = 0xaedd_dde9;
    /// A binding's column.
    const COLUMN: u32 = 0xa77a_4396;
    let text = |element: Option<&Element>| {
        element
            .and_then(|value| value.as_string().ok())
            .unwrap_or_default()
            .to_owned()
    };
    let bindings = component
        .child(BINDINGS)
        .into_iter()
        .flat_map(|list| &list.children)
        .filter_map(|binding| {
            Some(VariationBinding {
                entity: binding
                    .child(names.binding_entity)?
                    .child(names.entity_id)?
                    .child(names.id)?
                    .as_u64()
                    .ok()?,
                action: text(binding.child(names.binding_action)),
                column: text(binding.child(COLUMN)),
            })
        })
        .collect();
    Variation {
        table: text(component.child(nw_world::level_script::VARIATION_TABLE_NAME)),
        bindings,
    }
}

/// The shape of a rigid body's own query shape, centred on `centre` (`m_center`), as the
/// client turns it into a physics shape (`QueryShape*` virtual methods, `FUN_14169e770` box and
/// box-like shapes, `FUN_14169ea40` cylinder, `FUN_1416987a0` capsule):
///
/// - sphere: `m_radius`;
/// - box: `m_box`, its half size (the client builds a `QueryShapeBox` from bounds as
///   `(max - min) * 0.5`, `FUN_143534110` with the constant 0.5 at `0x147f41308`, and makes the
///   physics box of the half sizes as they are);
/// - axis-aligned box: `m_aabb`, its half size (the same physics box method);
/// - cylinder: radius `m_radius` from the origin up `m_height`;
/// - capsule: radius `m_radius` around a segment `m_height` long along `m_axis` (up when it is
///   zero); a capsule along x or y lies on the origin (its middle a radius up), any other stands
///   on it (its middle half the length and a radius up).
///
/// `None` for the other kinds.
fn query_shape(shape: &Element, centre: [f32; AXES], names: &Names) -> Option<ShapeSource> {
    let float = |name: u32| shape.child(name).and_then(|value| value.as_f32().ok());
    let vector = |name: u32| shape.child(name).and_then(|value| value.as_vec3().ok());
    let mut place = IDENTITY_AFFINE;
    for (axis, value) in centre.iter().enumerate() {
        place[axis][AXES] = *value;
    }
    let geometry = match shape.type_id {
        types::QUERY_SHAPE_SPHERE => Geometry::Sphere {
            radius: float(names.radius)?,
        },
        types::QUERY_SHAPE_BOX => Geometry::Box {
            half_extents: vector(names.half_box)?,
        },
        types::QUERY_SHAPE_AABB => Geometry::Box {
            half_extents: vector(names.half_aabb)?,
        },
        types::QUERY_SHAPE_CYLINDER => Geometry::Cylinder {
            from: [0.0; AXES],
            to: [0.0, 0.0, float(names.height)?],
            radius: float(names.radius)?,
        },
        types::QUERY_SHAPE_CAPSULE => {
            let (height, radius) = (float(names.height)?, float(names.radius)?);
            capsule(height, radius, vector(names.axis).unwrap_or([0.0; AXES]))
        }
        _ => return None,
    };
    Some(ShapeSource::Own(geometry, place))
}

/// The world volume of a `DetectionVolumeComponent`'s first query shape `shape` with the
/// volume's offset `offset`, on an entity at world place `place`: a box, a sphere, a cylinder or
/// a capsule, without the entity's scale ([`without_scale`]); `None` for another kind.
///
/// A detection cylinder has its middle at the volume's place ([`about_its_middle`]).
pub(crate) fn detector_volume(
    shape: &Element,
    offset: [f32; AXES],
    place: &Affine,
) -> Option<nw_world::dungeon_scripts::Detector> {
    let ShapeSource::Own(geometry, local) = query_shape(shape, offset, &Names::new())? else {
        return None;
    };
    Some(nw_world::dungeon_scripts::Detector {
        shape: about_its_middle(geometry),
        place: compose(&without_scale(place), &local),
    })
}

/// A cylinder `geometry` moved along its axis so that its middle is at its origin; another
/// kind as it is.
///
/// Observed (retail `99a_msq_03_climbarcturus`): the one detection cylinder of the build
/// (`99A_Enc_MSQ_09_Torment`: 10 m high, 40 m round, offset 5 m up, on a tower top at z 153.84)
/// started its encounter 169.4 s into the run, as the player stepped from the stair (z 152.48
/// at 168.9 s) up on the floor (z 154.06 at 169.4 s; the stage states changed 6 s later, after
/// two stages of 3 s). The player was within 40 m of the axis for a minute before, 151.5 m high
/// for 4 s before, and never above z 155.35. So the cylinder's bottom is at the floor: it
/// reaches half its height to each side of its offset. Whether a rigid body's own cylinder
/// ([`query_shape`]) does the same is Unknown.
fn about_its_middle(geometry: Geometry) -> Geometry {
    match geometry {
        Geometry::Cylinder { from, to, radius } => {
            let half: [f32; AXES] = std::array::from_fn(|axis| (to[axis] - from[axis]) * HALF);
            Geometry::Cylinder {
                from: std::array::from_fn(|axis| from[axis] - half[axis]),
                to: std::array::from_fn(|axis| to[axis] - half[axis]),
                radius,
            }
        }
        other => other,
    }
}

/// `place` with each axis column brought to unit length: its rotation and translation, no scale.
///
/// A rigid body's own query shape does not take its entity's scale: the client's query shapes
/// carry one scale factor of their own (`+0xc`), which the copy that makes the shape
/// (`FUN_141686f50` for a box) sets to 1.0 and no method of the shape's vtable (`0x148030298`)
/// changes; the physics shape is that factor times the read sizes (`FUN_14169e770`). The retail
/// tutorial run stands inside the Thorpe arena's gate boxes (`ftue_v2_enc_thorpe_gate_fogwall`,
/// half size 7 x 1 x 10, entity scales 7.6 x 13.2 x 5 and 2.2 x 80 x 5) at 6,652 places when
/// they are scaled and at none when they are not.
fn without_scale(place: &Affine) -> Affine {
    let mut unit = *place;
    for column in 0..AXES {
        let length = (0..AXES)
            .map(|row| place[row][column] * place[row][column])
            .sum::<f32>()
            .sqrt();
        if length > 0.0 {
            for row in unit.iter_mut() {
                row[column] /= length;
            }
        }
    }
    unit
}

/// The physics capsule of a `QueryShapeCapsule` (see [`query_shape`]).
fn capsule(height: f32, radius: f32, axis: [f32; AXES]) -> Geometry {
    const UP: [f32; AXES] = [0.0, 0.0, 1.0];
    const X: [f32; AXES] = [1.0, 0.0, 0.0];
    const Y: [f32; AXES] = [0.0, 1.0, 0.0];
    let length = axis.iter().map(|value| value * value).sum::<f32>().sqrt();
    let axis = if length > 0.0 {
        axis.map(|value| value / length)
    } else {
        UP
    };
    let half = height * HALF;
    let lying = axis == X || axis == Y;
    let middle = if lying { radius } else { half + radius };
    Geometry::Capsule {
        from: [-axis[0] * half, -axis[1] * half, middle - axis[2] * half],
        to: [axis[0] * half, axis[1] * half, middle + axis[2] * half],
        radius,
    }
}

/// The filters that block the filter `mover` (`default.collisionfilters`: `Player` or `AI`): a
/// filter blocks it when the categories it is in meet the categories the mover collides with,
/// each with its base filters' (Inferred from the file's content: per filter its name, its
/// description, its base filters, the categories it is in and the categories it collides with;
/// `Structure` is in `Static` by its base and `Player` collides with `Static` by its base
/// `Character`).
///
/// # Errors
///
/// [`CollisionError::NoFilter`] when the file has no filter `mover`.
fn blocking_filters(root: &Element, mover: &str) -> Result<HashSet<String>, CollisionError> {
    /// Name CRCs of the filter fields (no name in the install; meaning from the content).
    const FILTERS: u32 = 0x7877_678d;
    const BASES: u32 = 0xa1ef_e138;
    const CATEGORIES: u32 = 0x7097_8a1a;
    const COLLIDES: u32 = 0xe6a3_571c;
    let name_crc = lowercase_crc32("name");
    let strings = |element: Option<&Element>| -> Vec<String> {
        element
            .into_iter()
            .flat_map(|list| &list.children)
            .filter_map(|item| item.as_string().ok().map(str::to_owned))
            .collect()
    };
    let mut filters: HashMap<String, FilterLists> = HashMap::new();
    for filter in root
        .child(FILTERS)
        .into_iter()
        .flat_map(|list| &list.children)
    {
        let Some(name) = filter
            .child(name_crc)
            .and_then(|name| name.as_string().ok())
        else {
            continue;
        };
        filters.insert(
            name.to_owned(),
            FilterLists {
                bases: strings(filter.child(BASES)),
                categories: strings(filter.child(CATEGORIES)),
                collides: strings(filter.child(COLLIDES)),
            },
        );
    }
    let resolved = |name: &str, pick: fn(&FilterLists) -> &Vec<String>| {
        let mut out = HashSet::new();
        let mut todo = vec![name.to_owned()];
        let mut seen = HashSet::new();
        while let Some(next) = todo.pop() {
            if !seen.insert(next.clone()) {
                continue;
            }
            if let Some(filter) = filters.get(&next) {
                out.extend(pick(filter).iter().cloned());
                todo.extend(filter.bases.iter().cloned());
            }
        }
        out
    };
    if !filters.contains_key(mover) {
        return Err(CollisionError::NoFilter(mover.to_owned()));
    }
    let collides = resolved(mover, |filter| &filter.collides);
    Ok(filters
        .keys()
        .filter(|name| !resolved(name, |filter| &filter.categories).is_disjoint(&collides))
        .cloned()
        .collect())
}

/// One collision filter's lists, each without its base filters' entries.
struct FilterLists {
    /// The filters it extends.
    bases: Vec<String>,
    /// The categories it is in.
    categories: Vec<String>,
    /// The categories it collides with.
    collides: Vec<String>,
}

/// The root of the ObjectStream `bytes` of entry `path`.
fn stream_of(path: &str, bytes: &[u8]) -> Result<Element, CollisionError> {
    let stream = if is_azcs(bytes) {
        Cow::Owned(decode_azcs(bytes).map_err(|source| CollisionError::Azcs {
            path: path.to_owned(),
            source,
        })?)
    } else {
        Cow::Borrowed(bytes)
    };
    parse_object_stream(&stream).map_err(|source| CollisionError::ObjectStream {
        path: path.to_owned(),
        source,
    })
}

/// The asset id of a capitals `sliceAssetId` text `{GUID}:subIdHex`.
pub(crate) fn capital_asset(text: &str) -> Option<AssetKey> {
    let (guid, sub) = text.strip_prefix('{')?.split_once("}:")?;
    let hex: String = guid.chars().filter(|c| *c != '-').collect();
    let bytes = (0..GUID_LEN)
        .map(|index| u8::from_str_radix(hex.get(index * 2..index * 2 + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    let guid: [u8; GUID_LEN] = bytes.try_into().ok()?;
    (guid != [0; GUID_LEN]).then_some((guid, u32::from_str_radix(sub, 16).ok()?))
}

/// The chunk lists of a level among the paths `files`: each region's `region.chunks` (the union
/// of its capitals' lists), else the capitals' own `.chunks`.
pub(crate) fn chunk_lists<'a>(files: &[&'a str]) -> Vec<&'a str> {
    let region_lists: Vec<&str> = files
        .iter()
        .filter_map(|path| path.strip_suffix(REGION_CHUNKS_FILE))
        .collect();
    files
        .iter()
        .copied()
        .filter(|path| path.ends_with(CHUNKS_EXTENSION))
        .filter(|path| {
            path.ends_with(REGION_CHUNKS_FILE)
                || !region_lists.iter().any(|region| path.starts_with(region))
        })
        .collect()
}

/// The chunk slices of a chunk list root: each slice's asset id and world position.
pub(crate) fn chunk_placements(root: &Element) -> Vec<(AssetKey, [f32; AXES])> {
    let chunks = lowercase_crc32("chunks");
    let asset = lowercase_crc32("assetId");
    let guid = lowercase_crc32("guid");
    let sub = lowercase_crc32("subId");
    let position = lowercase_crc32("worldPosition");
    root.child(chunks)
        .into_iter()
        .flat_map(|list| &list.children)
        .filter_map(|chunk| {
            let id = chunk.child(asset)?;
            let guid: [u8; GUID_LEN] = id.child(guid)?.as_uuid().ok()?;
            let sub = id.child(sub)?.as_u32().ok()?;
            let at = chunk.child(position)?.as_vec3().ok()?;
            (guid != [0; GUID_LEN]).then_some(((guid, sub), at))
        })
        .collect()
}

/// The shapes of a physics asset, flattened: each solid shape with its place in the asset's
/// space; and the count of shapes of kinds the server does not read.
fn flatten_shapes(shape: &Shape, parent: &Affine, out: &mut Vec<(Affine, Geometry)>) -> usize {
    let place = shape
        .pose
        .as_ref()
        .map_or(*parent, |pose| compose(parent, pose));
    match &shape.kind {
        ShapeKind::Box { half_extents, .. } => out.push((
            place,
            Geometry::Box {
                half_extents: *half_extents,
            },
        )),
        ShapeKind::Sphere { radius } => out.push((place, Geometry::Sphere { radius: *radius })),
        ShapeKind::Capsule { from, to, radius } => out.push((
            place,
            Geometry::Capsule {
                from: *from,
                to: *to,
                radius: *radius,
            },
        )),
        ShapeKind::Cylinder {
            from, to, radius, ..
        } => out.push((
            place,
            Geometry::Cylinder {
                from: *from,
                to: *to,
                radius: *radius,
            },
        )),
        ShapeKind::ConvexHull { points, .. } => out.push((
            place,
            Geometry::Convex {
                planes: hull_planes(points),
                points: points.clone(),
            },
        )),
        ShapeKind::TriangleMesh { points, triangles } => out.push((
            place,
            Geometry::Mesh {
                points: points.clone(),
                triangles: triangles.clone(),
            },
        )),
        ShapeKind::Compound(children) => {
            return children
                .iter()
                .map(|(child_place, child)| {
                    flatten_shapes(child, &compose(&place, child_place), out)
                })
                .sum();
        }
        ShapeKind::Transformed(child_place, child) => {
            return flatten_shapes(child, &compose(&place, child_place), out);
        }
        ShapeKind::Scaled(scale, child) => {
            let mut scaled = IDENTITY_AFFINE;
            for axis in 0..AXES {
                scaled[axis][axis] = scale[axis];
            }
            return flatten_shapes(child, &compose(&place, &scaled), out);
        }
        ShapeKind::Unsupported { .. } => return 1,
    }
    0
}

/// What a level's collision build found.
#[derive(Debug, Clone, Default)]
pub struct CollisionReport {
    /// The level.
    pub level: String,
    /// The file written.
    pub path: PathBuf,
    /// Its size in bytes.
    pub file_bytes: u64,
    /// Slice placements read (capitals, chunks and spawns).
    pub placements: usize,
    /// Capitals that place a variant of their slice.
    pub variant_placements: usize,
    /// Of those, the ones whose variant no variation table of their slice holds and no region
    /// slice data names (placed as the slice is).
    pub unknown_variants: usize,
    /// Distribution rows whose variant only the region's slice data names: placed with its
    /// meshes.
    pub slice_data_variants: usize,
    /// Of those, the ones whose variant has no collision (`hasCollision` 0).
    pub slice_data_without_collision: usize,
    /// Distinct slices read.
    pub slices: usize,
    /// Solid entities placed when the level loads.
    pub solid_entities: usize,
    /// Solid entities that name no shape (no physics asset, query shape or mesh, and no mesh
    /// from a variant).
    pub shapeless_entities: usize,
    /// Solid entities whose query shape is of a kind the server does not read.
    pub unread_entities: usize,
    /// Entities with a rigid body that do not activate as the level loads (no solid).
    pub inactive_entities: usize,
    /// Solid entities whose mesh carries no physics geometry (no `.rnr` either).
    pub meshes_without_physics: usize,
    /// Solid entities whose mesh carries physics geometry but has no `.rnr`.
    pub meshes_with_physics_without_rnr: usize,
    /// Solid entities whose physics asset or mesh is not in the catalog or no `.rnr`.
    pub missing_assets: usize,
    /// Physics shapes of kinds the server does not read.
    pub unsupported_shapes: usize,
    /// Distinct physics assets read.
    pub assets: usize,
    /// Shapes in the file.
    pub geometries: usize,
    /// Placed shapes of the level as it loads.
    pub bodies: usize,
    /// Slices with solids that spawners place later.
    pub deferred_slices: usize,
    /// Their placed shapes.
    pub deferred_bodies: usize,
    /// Triangles over all placed meshes (as it loads).
    pub placed_triangles: usize,
    /// The bytes the loaded index holds.
    pub index_bytes: usize,
    /// Engine colliders without static physics (triggers: no solid).
    pub triggers: usize,
    /// Navigation marks not read (see `SliceSolids::unread_marks`).
    pub unread_marks: usize,
    /// Placed shapes that block only the mobs.
    pub ai_bodies: usize,
    /// Placed shapes that block only the players.
    pub player_only: usize,
    /// Navigation marks placed.
    pub nav_marks: usize,
    /// Rows of the regions' distribution files.
    pub distribution_rows: usize,
    /// Of those, rows whose slice is not in the catalog or whose place has no terrain.
    pub distribution_unplaced: usize,
}

/// One slice to place: the slice, its place, its spawn depth, and the deferred slice it belongs
/// to (`None`: the level as it loads).
#[derive(Debug, Clone)]
struct Pending {
    slice: AssetKey,
    place: Affine,
    depth: usize,
    deferred: Option<usize>,
    /// The variant the capital or the distribution row places (`variantName`).
    variant: Option<Arc<str>>,
    /// The region's slice data of a distribution row's slice and variant: its meshes when no
    /// variation table holds the variant.
    meta: Option<Arc<SliceMeta>>,
    /// The GDE id of the level entity it is: a capital's, or a slice's that a spawner places as
    /// the level loads ([`BodyEntity`]); `None` for a chunk, a distribution row and a slice
    /// placed later.
    entity: Option<u64>,
    /// How it comes into the level.
    kind: PlacementKind,
    /// [`PlacementOrigin::distribution_row`].
    distribution_row: Option<DistributionRow>,
}

/// A solid entity placed in the world.
#[derive(Debug, Clone)]
struct PlacedSolid {
    place: Affine,
    source: ShapeSource,
    /// The deferred slice it belongs to (`None`: the level as it loads).
    deferred: Option<usize>,
    /// [`SolidEntity::state`].
    state: Option<SliceState>,
    /// [`SolidEntity::moving`].
    moving: bool,
    solid_for: SolidFor,
    mark: Option<NavMarkKind>,
    /// [`Pending::entity`] of the slice that places it.
    entity: Option<u64>,
    /// [`SolidOrigin::placement`].
    placement: u32,
    /// [`SolidOrigin::entity`].
    name: Arc<str>,
    /// [`SolidOrigin::filter`].
    filter: Arc<str>,
    /// [`SolidOrigin::nav_obstacle`].
    nav_obstacle: Option<NavObstacleOrigin>,
}

/// Where each placed shape of a level as it loads comes from ([`level_collision_with_origins`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BodyOrigins {
    /// Each slice placement, in the order the build reads them.
    pub placements: Vec<PlacementOrigin>,
    /// The pak path of each placed slice that the asset catalog names.
    pub slice_paths: HashMap<AssetKey, String>,
    /// Where each body of [`LevelCollision::bodies`] comes from, by the same index.
    pub bodies: Vec<SolidOrigin>,
    /// Where each body of [`LevelCollision::ai_bodies`] comes from, by the same index.
    pub ai_bodies: Vec<SolidOrigin>,
}

/// One slice placement of a collision build.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacementOrigin {
    /// The slice.
    pub slice: AssetKey,
    /// How it comes into the level.
    pub kind: PlacementKind,
    /// The variant it places (a capital's or a distribution row's `variantName`).
    pub variant: Option<Arc<str>>,
    /// The GDE id of the level entity it is ([`BodyEntity`]).
    pub entity: Option<u64>,
    /// The row of a distribution row placement.
    pub distribution_row: Option<DistributionRow>,
}

/// Where a distribution row placement is in the level's distribution files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DistributionRow {
    /// The cell of its region (`r_+XX_+YY`: XX and YY).
    pub region: [i16; 2],
    /// Its index among the rows of the region's file.
    pub row: u32,
}

/// How a slice placement comes into a level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementKind {
    /// A capital of the level's regions.
    Capital,
    /// A slice of a region's chunk list.
    Chunk,
    /// A row of a region's `region.distribution`.
    Distribution,
    /// A slice that a spawner of another placement's slice places.
    Spawned {
        /// The placement of the spawner's slice, by index into [`BodyOrigins::placements`].
        by: u32,
    },
    /// A slice the server places itself: a piece of a generated level
    /// ([`build_slices_collision`]), or a building the open world's sim spawns
    /// ([`server_placed_slices`]).
    Generated,
}

/// Where one placed shape comes from.
#[derive(Debug, Clone, PartialEq)]
pub struct SolidOrigin {
    /// The placement whose slice holds its solid, by index into [`BodyOrigins::placements`].
    pub placement: u32,
    /// The name of its solid's entity in that slice; empty for a mesh of the region's slice
    /// data.
    pub entity: Arc<str>,
    /// What gives its shape.
    pub shape: ShapeOrigin,
    /// The collision filter of its rigid body or engine collider (`m_strFilter`,
    /// `CollisionFilter`).
    pub filter: Arc<str>,
    /// The navigation obstacle component of its entity, of any source and area.
    pub nav_obstacle: Option<NavObstacleOrigin>,
}

/// A navigation obstacle component as read ([`SolidOrigin::nav_obstacle`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NavObstacleOrigin {
    /// Its `m_meshSource` (`u64::MAX`: the field is missing).
    pub source: u64,
    /// Its `m_navArea` (`u64::MAX`: the field is missing).
    pub area: u64,
    /// Its `m_registerWithNavMesh` (true when the field is missing).
    pub registered: bool,
}

/// What gives the shape of a solid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeOrigin {
    /// Its rigid body's physics asset (`m_rnrAsset`).
    Rnr,
    /// The physics asset of its entity's mesh, or of a mesh of the region's slice data.
    Mesh,
    /// The physics asset of the mesh that its variant names (`Change Mesh`, `Set Collision
    /// Asset Override`).
    VariantMesh,
    /// Its rigid body's own query shape.
    Own,
    /// Its engine primitive collider's shape.
    Engine,
}

impl ShapeOrigin {
    const fn of(source: &ShapeSource) -> Self {
        match source {
            ShapeSource::Rnr(_) => Self::Rnr,
            ShapeSource::Mesh(_) => Self::Mesh,
            ShapeSource::MeshPath(_) => Self::VariantMesh,
            ShapeSource::Own(..) => Self::Own,
            ShapeSource::Engine(_) => Self::Engine,
        }
    }
}

/// The GDE id of slice `slice` that a spawner places at `place` (world from the slice's space)
/// as the level loads: its packed place, yaw and asset ([`spawned_gde_id`]).
fn spawned_entity(place: &Affine, slice: &AssetKey) -> u64 {
    let position = [place[0][AXES], place[1][AXES], place[2][AXES]].map(f64::from);
    let yaw_deg = f64::from(place[1][0])
        .atan2(f64::from(place[0][0]))
        .to_degrees();
    spawned_gde_id(position, yaw_deg, &slice.0)
}

/// Builds, writes and reloads the collision file of `level`.
///
/// # Errors
///
/// Returns [`CollisionError`] when a needed file is missing or cannot be read, or the file
/// cannot be written.
pub fn build_level_collision(
    index: &PakIndex,
    level: &str,
    layout: &ContentLayout,
) -> Result<CollisionReport, CollisionError> {
    let (collision, _, report) = level_collision(index, level, layout)?;
    save_collision(&collision, layout, report)
}

/// The collision of `level` as [`build_level_collision`] builds it, without writing it, and
/// where each of its bodies comes from (for a census of the bodies).
///
/// # Errors
///
/// Returns [`CollisionError`] when a needed file is missing or cannot be read.
pub fn level_collision_with_origins(
    index: &PakIndex,
    level: &str,
    layout: &ContentLayout,
) -> Result<(LevelCollision, BodyOrigins), CollisionError> {
    let (collision, origins, _) = level_collision(index, level, layout)?;
    Ok((collision, origins))
}

/// The collision of `level`'s capitals, chunks and distribution rows and of the slices they
/// spawn, where each of its bodies comes from, and the report of the build without the file
/// ([`save_collision`] completes it).
fn level_collision(
    index: &PakIndex,
    level: &str,
    layout: &ContentLayout,
) -> Result<(LevelCollision, BodyOrigins, CollisionReport), CollisionError> {
    let catalog = index.read(ASSET_CATALOG_ENTRY)?;
    let mut placements = level_placements(index, level)?;
    let mut report = CollisionReport {
        level: level.to_owned(),
        ..CollisionReport::default()
    };
    let rows = distribution_placements(index, level, &catalog, layout, &mut report)?;
    placements.extend(rows);
    let server_placed = server_placed_slices(level, layout)?;
    placements.extend(at_own_origins(&server_placed));
    let (collision, origins) = collide(
        index,
        &catalog,
        level,
        placements,
        own_origins(&server_placed),
        &mut report,
    )?;
    Ok((collision, origins, report))
}

/// The slices the sim of `level` spawns itself by a card with a place state: each is a deferred
/// slice of the level's collision at the origin of its own frame, and the sim moves and turns
/// its solids to the place its card sends, as the client places the slice it shows. The open
/// world's ([`open_world_card_slices`]) come from the layout's town props and town stations
/// tables; a table the layout does not hold adds none, as the sim then spawns none of its
/// cards.
///
/// # Errors
///
/// Returns [`CollisionError`] when a table the layout holds cannot be read.
fn server_placed_slices(
    level: &str,
    layout: &ContentLayout,
) -> Result<Vec<AssetKey>, CollisionError> {
    if level != OPEN_WORLD_LEVEL {
        return Ok(Vec::new());
    }
    let props = if layout.file(TOWN_PROPS).exists() {
        TownProps::load(layout, TOWN_PROPS)?
    } else {
        TownProps::default()
    };
    let stations = if layout.file(TOWN_STATIONS).exists() {
        TownStations::load(layout)?
    } else {
        TownStations::default()
    };
    let buildings = StationBuildings::load(layout)?;
    Ok(open_world_card_slices(&props, &stations, &buildings))
}

/// The slices of the open world's cards whose solids the sim places at the card's place: the
/// trading post building ([`TRADING_POST_BUILDING`]), every town prop of `props` (station
/// buildings, lights, fireplaces, armories, house plots) and every settlement station slice of
/// `stations` (each tier), then every station building of `buildings` (the sim shows a slot's
/// building by its station's tier), once each, in order.
///
/// Observed (live 2026-12-09, Monarch's Bluffs, patched client trace): the client stood on the
/// trading post building's floors at the place and turn its card sent, not on the level's
/// `settlement_trading_post_master` slice on that point. A town prop and a station slot come
/// to the client the same way, as a card of their slice with a place state (retail cards of the
/// town props and town stations tables); the level places neither slice at their places.
fn open_world_card_slices(
    props: &TownProps,
    stations: &TownStations,
    buildings: &StationBuildings,
) -> Vec<AssetKey> {
    let cards = std::iter::once(TRADING_POST_BUILDING.id)
        .chain(props.iter().map(|prop| prop.asset))
        .chain(
            stations
                .slots()
                .iter()
                .flat_map(|slot| stations.slices_of(slot.upgrade))
                .map(|slice| slice.asset),
        )
        .chain(buildings.iter().map(|building| building.building));
    let mut seen = HashSet::new();
    cards
        .filter(|asset| seen.insert(*asset))
        .map(|asset| (asset, SLICE_SUB_ID))
        .collect()
}

/// `slices` to place, each the deferred slice of its index at the origin of its own frame
/// (with the slices it spawns).
fn at_own_origins(slices: &[AssetKey]) -> impl Iterator<Item = Pending> + '_ {
    slices.iter().enumerate().map(|(deferred, slice)| Pending {
        slice: *slice,
        place: IDENTITY_AFFINE,
        depth: 0,
        deferred: Some(deferred),
        variant: None,
        meta: None,
        entity: None,
        kind: PlacementKind::Generated,
        distribution_row: None,
    })
}

/// The deferred slices of `slices` ([`at_own_origins`]): each at the origin.
fn own_origins(slices: &[AssetKey]) -> Vec<(AssetKey, [f32; AXES])> {
    slices.iter().map(|slice| (*slice, [0.0; AXES])).collect()
}

/// Builds, writes and reloads the collision file of `level` whose solids are those of the
/// slices `slices` only, each a deferred slice at the origin of its own frame (with the slices
/// it spawns): a generated level's pieces, which the server places itself (the catacombs' art
/// tiles, [`crate::catacomb_tiles`]).
///
/// # Errors
///
/// Returns [`CollisionError`] when a needed file is missing or cannot be read, or the file
/// cannot be written.
pub fn build_slices_collision(
    index: &PakIndex,
    level: &str,
    slices: &[AssetKey],
    layout: &ContentLayout,
) -> Result<CollisionReport, CollisionError> {
    let catalog = index.read(ASSET_CATALOG_ENTRY)?;
    let mut report = CollisionReport {
        level: level.to_owned(),
        ..CollisionReport::default()
    };
    let (collision, _) = collide(
        index,
        &catalog,
        level,
        at_own_origins(slices).collect(),
        own_origins(slices),
        &mut report,
    )?;
    save_collision(&collision, layout, report)
}

/// Reads each slice of `slices` that `read_by_slice` has not yet with `read`; a slice that the
/// catalog or the paks do not hold reads as the default.
fn read_new_slices<T: Default + Send>(
    index: &PakIndex,
    catalog: &[u8],
    slices: impl Iterator<Item = AssetKey>,
    read_by_slice: &mut HashMap<AssetKey, T>,
    read: impl Fn(&Element) -> T + Sync,
) -> Result<(), CollisionError> {
    let wanted: HashSet<AssetKey> = slices
        .filter(|slice| !read_by_slice.contains_key(slice))
        .collect();
    let paths = paths_of(catalog, &wanted)?;
    let by_path: HashMap<&String, AssetKey> =
        paths.iter().map(|(key, path)| (path, *key)).collect();
    let mut path_list: Vec<String> = by_path.keys().map(|path| (*path).clone()).collect();
    path_list.sort();
    for (path, slice) in index.read_each(&path_list, |path, bytes| {
        stream_of(path, &bytes).map(|root| read(&root))
    }) {
        read_by_slice.insert(by_path[&path], slice??);
    }
    for slice in wanted {
        read_by_slice.entry(slice).or_default();
    }
    Ok(())
}

/// The tagged quest volume entities and the spawners of one slice.
#[derive(Debug, Default)]
struct SliceVolumes {
    /// Each active entity with an `ObjectiveDetectionVolumeComponent` tag: the tag, the
    /// entity's place in the slice, and its detection shape when it is of a kind that is read.
    tagged: Vec<(String, Affine, Option<DetectionShape>)>,
    spawns: Vec<Spawn>,
}

/// The first query shape of a `DetectionVolumeComponent`.
#[derive(Debug, Clone, PartialEq)]
struct DetectionShape {
    geometry: Geometry,
    /// It is a `QueryShapeAabb`: a box along the world's axes.
    world_box: bool,
}

/// The tagged quest volume entities and the spawners of a slice root.
fn slice_volumes(root: &Element, names: &Names) -> SliceVolumes {
    let entities = slice_entities(root, names);
    let origin = slice_origin(&entities);
    let mut volumes = SliceVolumes::default();
    for entity in &entities {
        let place = compose(&origin, &entity.place.unwrap_or(IDENTITY_AFFINE));
        volumes.spawns.extend(spawn_of(entity, place));
        if let Some(tag) = entity.volume_tag.as_ref().filter(|_| !entity.inactive) {
            let shape = entity.detection.as_ref().and_then(|shape| {
                let ShapeSource::Own(geometry, _) = query_shape(shape, [0.0; AXES], names)? else {
                    return None;
                };
                Some(DetectionShape {
                    geometry,
                    world_box: shape.type_id == types::QUERY_SHAPE_AABB,
                })
            });
            volumes.tagged.push((tag.clone(), place, shape));
        }
    }
    volumes
}

/// The quest volume of tag `tag` whose entity stands at `world` (world from the entity's space)
/// with the detection shape `shape`.
///
/// The level data stores the shape's sizes in world metres, with the entity's scale in them
/// (build 25810808: each sphere's `m_radius` is its engine sphere's `Radius` times the entity's
/// scale; each `m_aabb` is the half size of the world bounding box of the entity's engine box
/// or cylinder at the entity's scale and turn). So the volume takes no scale. Observed (1,109
/// ends of `TaskTriggerArea` steps in 1,220 retail ledgers, the player's own place at the end):
///
/// - The volume's centre is the entity's place. The component's `m_center` moves nothing: 29
///   ends in 5 m high spheres and 3 in a box with an `m_center` came with the player at the
///   edge of the volume around the entity, 1 to 10 m outside the volume moved by `m_center`.
/// - A sphere has its stored radius (613 ends: the player within 1 m of the edge at 549).
/// - An `m_aabb` box lies along the world's axes, and on a turned entity it is the bounding box
///   of the stored box turned once more with the entity (229 ends on turned entities: the
///   player was up to 10 m outside the stored box at 96 ends, and within 1 m of the edge of the
///   turned box's bounding box at 180). 266 ends on entities with no turn agree with both.
///
/// Another query shape (`QueryShapeBox`: 11 volumes of the build, none turned or scaled) keeps
/// the entity's turn (Inferred, as a dungeon detector, [`detector_volume`]).
fn quest_volume(tag: &str, world: &Affine, shape: &DetectionShape) -> QuestVolume {
    let turned = without_scale(world);
    let mut place = turned;
    let mut geometry = shape.geometry.clone();
    if let (true, Geometry::Box { half_extents }) = (shape.world_box, &mut geometry) {
        let stored = *half_extents;
        for (axis, half) in half_extents.iter_mut().enumerate() {
            *half = (0..AXES)
                .map(|column| turned[axis][column].abs() * stored[column])
                .sum();
        }
        place = IDENTITY_AFFINE;
        for axis in 0..AXES {
            place[axis][AXES] = world[axis][AXES];
        }
    }
    QuestVolume {
        tag: tag.to_owned(),
        shape: geometry,
        place,
    }
}

/// The quest volumes of a level as it loads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LevelVolumes {
    /// The volumes, in the order the level places them.
    pub volumes: Vec<QuestVolume>,
    /// The tag of each tagged entity with no detection shape of a kind that is read.
    pub unread: Vec<String>,
    /// Slice placements read (capitals, chunks and the slices they spawn as the level loads).
    pub placements: usize,
    /// Distinct slices read.
    pub slices: usize,
}

/// The quest volumes of `level`: the tagged entities of the slices that its capitals and chunk
/// lists place, and of the slices those spawn as the level loads.
///
/// # Errors
///
/// Returns [`CollisionError`] when the level has no capitals or chunks, or a file cannot be
/// read.
pub fn level_quest_volumes(index: &PakIndex, level: &str) -> Result<LevelVolumes, CollisionError> {
    let catalog = index.read(ASSET_CATALOG_ENTRY)?;
    let names = Names::new();
    let mut pending: Vec<(AssetKey, Affine, usize)> = level_placements(index, level)?
        .into_iter()
        .map(|placed| (placed.slice, placed.place, 0))
        .collect();
    let mut read_by_slice: HashMap<AssetKey, SliceVolumes> = HashMap::new();
    let mut found = LevelVolumes::default();
    while !pending.is_empty() {
        read_new_slices(
            index,
            &catalog,
            pending.iter().map(|(slice, _, _)| *slice),
            &mut read_by_slice,
            |root| slice_volumes(root, &names),
        )?;
        found.placements += pending.len();
        for (slice, place, depth) in std::mem::take(&mut pending) {
            let read = &read_by_slice[&slice];
            for (tag, in_slice, shape) in &read.tagged {
                match shape {
                    Some(shape) => {
                        let world = compose(&place, in_slice);
                        found.volumes.push(quest_volume(tag, &world, shape));
                    }
                    None => found.unread.push(tag.clone()),
                }
            }
            if depth >= MAX_SPAWN_DEPTH {
                continue;
            }
            pending.extend(
                read.spawns
                    .iter()
                    .filter(|spawn| spawn.on_initialize)
                    .map(|spawn| (spawn.slice, compose(&place, &spawn.place), depth + 1)),
            );
        }
    }
    found.slices = read_by_slice.len();
    Ok(found)
}

/// The solids of the placements `to_read` and of the slices they spawn, with the deferred slices
/// `deferred_slices` that some of them belong to (more are added for the slices spawners place
/// later), and where each body of the level as it loads comes from.
fn collide(
    index: &PakIndex,
    catalog: &[u8],
    level: &str,
    mut to_read: Vec<Pending>,
    mut deferred_slices: Vec<(AssetKey, [f32; AXES])>,
    report: &mut CollisionReport,
) -> Result<(LevelCollision, BodyOrigins), CollisionError> {
    let names = Names::new();
    let filters_root = stream_of(
        COLLISION_FILTERS_ENTRY,
        &index.read(COLLISION_FILTERS_ENTRY)?,
    )?;
    let filters = SolidFilters {
        player: blocking_filters(&filters_root, PLAYER_FILTER)?,
        ai: blocking_filters(&filters_root, AI_FILTER)?,
    };
    let variation_tables = variation_tables(index)?;
    let mut solids_by_slice: HashMap<AssetKey, SliceSolids> = HashMap::new();
    let mut placed_solids: Vec<PlacedSolid> = Vec::new();
    let mut placement_origins: Vec<PlacementOrigin> = Vec::new();
    let no_entity: Arc<str> = Arc::from("");
    while !to_read.is_empty() {
        read_new_slices(
            index,
            catalog,
            to_read.iter().map(|pending| pending.slice),
            &mut solids_by_slice,
            |root| slice_solids(root, &names, &filters),
        )?;
        for pending in std::mem::take(&mut to_read) {
            let placement = small_index(placement_origins.len());
            placement_origins.push(PlacementOrigin {
                slice: pending.slice,
                kind: pending.kind,
                variant: pending.variant.clone(),
                entity: pending.entity,
                distribution_row: pending.distribution_row,
            });
            let solids = &solids_by_slice[&pending.slice];
            report.unread_entities += solids.unread;
            report.inactive_entities += solids.inactive;
            report.triggers += solids.triggers;
            report.unread_marks += solids.unread_marks;
            let row = pending.variant.as_ref().map(|variant| {
                report.variant_placements += 1;
                let row = solids
                    .variation
                    .as_ref()
                    .and_then(|variation| variation_tables.get(&variation.table))
                    .and_then(|table| table.get(&**variant));
                if row.is_none() && pending.meta.is_none() {
                    report.unknown_variants += 1;
                }
                row
            });
            // A variant that only the region's slice data names: its meshes take the place of the
            // slice's mesh entities, and block whom those entities block.
            if let (Some(None), Some(meta)) = (row, &pending.meta) {
                report.slice_data_variants += 1;
                if !meta.has_collision {
                    report.slice_data_without_collision += 1;
                }
                let mesh_slot = |body: &&SolidEntity| {
                    body.state != Some(SliceState::Depleted)
                        && matches!(
                            body.source,
                            None | Some(ShapeSource::Mesh(_) | ShapeSource::MeshPath(_))
                        )
                };
                let slot = solids.bodies.iter().find(mesh_slot);
                for body in solids
                    .bodies
                    .iter()
                    .filter(|body| body.state != Some(SliceState::Depleted) && !mesh_slot(body))
                {
                    if let Some(source) = &body.source {
                        placed_solids.push(PlacedSolid {
                            place: compose(&pending.place, &body.place),
                            source: source.clone(),
                            deferred: pending.deferred,
                            state: body.state,
                            moving: body.moving,
                            solid_for: body.solid_for,
                            mark: body.mark,
                            entity: pending.entity,
                            placement,
                            name: Arc::clone(&body.name),
                            filter: Arc::clone(&body.filter),
                            nav_obstacle: body.nav_obstacle,
                        });
                    }
                }
                if let Some(slot) = slot.filter(|_| meta.has_collision) {
                    for mesh in &meta.meshes {
                        placed_solids.push(PlacedSolid {
                            place: compose(&pending.place, &mesh.place),
                            source: ShapeSource::Mesh(mesh.mesh),
                            deferred: pending.deferred,
                            state: None,
                            moving: false,
                            solid_for: slot.solid_for,
                            mark: None,
                            entity: pending.entity,
                            placement,
                            name: Arc::clone(&no_entity),
                            filter: Arc::clone(&slot.filter),
                            nav_obstacle: slot.nav_obstacle,
                        });
                    }
                }
                continue;
            }
            for body in &solids.bodies {
                let body = match (row, &solids.variation) {
                    (Some(Some(row)), Some(variation)) => varied(body, variation, row),
                    _ => Some(body.clone()),
                };
                let Some(body) = body else {
                    continue;
                };
                match body.source {
                    Some(source) => placed_solids.push(PlacedSolid {
                        place: compose(&pending.place, &body.place),
                        source,
                        deferred: pending.deferred,
                        state: body.state,
                        moving: body.moving,
                        solid_for: body.solid_for,
                        mark: body.mark,
                        entity: pending.entity,
                        placement,
                        name: body.name,
                        filter: body.filter,
                        nav_obstacle: body.nav_obstacle,
                    }),
                    None => report.shapeless_entities += 1,
                }
            }
            if pending.depth >= MAX_SPAWN_DEPTH {
                continue;
            }
            for spawn in &solids.spawns {
                let place = compose(&pending.place, &spawn.place);
                let deferred = if spawn.on_initialize {
                    pending.deferred
                } else {
                    deferred_slices.push((
                        spawn.slice,
                        [place[0][AXES], place[1][AXES], place[2][AXES]],
                    ));
                    Some(deferred_slices.len() - 1)
                };
                let entity = deferred
                    .is_none()
                    .then(|| spawned_entity(&place, &spawn.slice));
                to_read.push(Pending {
                    slice: spawn.slice,
                    place,
                    depth: pending.depth + 1,
                    deferred,
                    variant: None,
                    meta: None,
                    entity,
                    kind: PlacementKind::Spawned { by: placement },
                    distribution_row: None,
                });
            }
        }
    }
    report.placements = placement_origins.len();
    report.slices = solids_by_slice.len();
    report.solid_entities = placed_solids
        .iter()
        .filter(|solid| solid.deferred.is_none() && solid.solid_for.any())
        .count();
    let slices = placement_origins
        .iter()
        .map(|origin| origin.slice)
        .collect();
    let slice_paths = paths_of(catalog, &slices)?;
    let (collision, body_origins, ai_body_origins) = place_solids(
        index,
        catalog,
        level,
        &placed_solids,
        &deferred_slices,
        report,
    )?;
    let origins = BodyOrigins {
        placements: placement_origins,
        slice_paths,
        bodies: body_origins,
        ai_bodies: ai_body_origins,
    };
    Ok((collision, origins))
}

/// Writes `collision` to its level's file, reloads it and completes `report` with what the
/// file holds.
fn save_collision(
    collision: &LevelCollision,
    layout: &ContentLayout,
    mut report: CollisionReport,
) -> Result<CollisionReport, CollisionError> {
    let path = layout.level_file(COLLISION, &collision.level);
    collision.save(&path, layout.client_build())?;
    let reloaded = LevelCollision::load(layout, &collision.level)?;
    report.file_bytes = std::fs::metadata(&path)
        .map_err(|source| PakError::Io {
            path: path.clone(),
            source,
        })?
        .len();
    report.geometries = reloaded.geometries.len();
    report.bodies = reloaded.bodies.len();
    report.ai_bodies = reloaded.ai_bodies.len();
    report.player_only = reloaded.player_only.len();
    report.nav_marks = reloaded.nav_marks.len();
    report.deferred_slices = reloaded.deferred.len();
    report.deferred_bodies = reloaded
        .deferred
        .iter()
        .map(|slice| slice.bodies.len() + slice.healthy.len() + slice.depleted.len())
        .sum();
    report.placed_triangles = reloaded
        .bodies
        .iter()
        .map(|body| match &reloaded.geometries[body.geometry as usize] {
            Geometry::Mesh { triangles, .. } => triangles.len(),
            _ => 0,
        })
        .sum();
    report.index_bytes = CollisionIndex::new(reloaded).memory_bytes();
    report.path = path;
    Ok(report)
}

/// The variation tables of the paks: every `VariationData` datasheet by its id.
fn variation_tables(index: &PakIndex) -> Result<VariationTables, CollisionError> {
    let paths = index.paths(|path| path.ends_with(DATASHEET_EXTENSION));
    let mut tables = VariationTables::new();
    for (_, read) in index.read_each(&paths, |path, bytes| {
        Datasheet::parse(&bytes).map_err(|source| CollisionError::Datasheet {
            path: path.to_owned(),
            source,
        })
    }) {
        let sheet = read??;
        if sheet.type_name != VARIATION_DATA_TYPE {
            continue;
        }
        let Some(id_column) = sheet
            .columns
            .iter()
            .position(|column| column.name == VARIANT_ID_COLUMN)
        else {
            continue;
        };
        let table = tables.entry(sheet.unique_id.clone()).or_default();
        for row in &sheet.rows {
            let values = sheet
                .columns
                .iter()
                .zip(row)
                .map(|(column, value)| (column.name.clone(), value.clone()))
                .collect();
            table.insert(row[id_column].clone(), values);
        }
    }
    Ok(tables)
}

/// `body` as variant `row` of `variation` shows it: `None` when the variant has it hidden (the
/// depleted state, or no static collision); its mesh, collision asset, scale and translation as
/// the variant's columns set them (`VariationDataComponent` bindings; an empty value keeps the
/// slice's).
fn varied(
    body: &SolidEntity,
    variation: &Variation,
    row: &HashMap<String, String>,
) -> Option<SolidEntity> {
    if body.state == Some(SliceState::Depleted) {
        return None;
    }
    let bindings = || {
        variation
            .bindings
            .iter()
            .filter(|binding| Some(binding.entity) == body.entity)
    };
    let value_of = |binding: &VariationBinding| {
        row.get(&binding.column)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    };
    // A body with the static-collision flag has collision only when its variant sets it.
    let hidden = bindings()
        .filter(|binding| binding.action == SET_STATIC_COLLISION)
        .any(|flag| {
            !value_of(flag).is_some_and(|value| {
                TRUE_VALUES
                    .iter()
                    .any(|truth| value.eq_ignore_ascii_case(truth))
            })
        });
    if hidden {
        return None;
    }
    let mut varied = body.clone();
    for binding in bindings() {
        let Some(value) = value_of(binding) else {
            continue;
        };
        let action = binding.action.as_str();
        match action {
            CHANGE_MESH => {
                if matches!(
                    varied.source,
                    None | Some(ShapeSource::Mesh(_) | ShapeSource::MeshPath(_))
                ) {
                    varied.source = Some(ShapeSource::MeshPath(pak_path(value)));
                }
            }
            SET_COLLISION_ASSET => varied.source = Some(ShapeSource::MeshPath(pak_path(value))),
            _ => {
                let Ok(number) = value.parse::<f32>() else {
                    continue;
                };
                for (axis, letter) in AXIS_LETTERS.iter().enumerate() {
                    if action.strip_prefix(CHANGE_SCALE_PREFIX) == Some(letter) {
                        for line in &mut varied.place {
                            line[axis] *= number;
                        }
                    }
                    if action.strip_prefix(CHANGE_TRANSLATION_PREFIX) == Some(letter) {
                        varied.place[axis][AXES] = number;
                    }
                }
            }
        }
    }
    Some(varied)
}

/// A variation table's asset path as a pak path (`Objects\Nature\...cgf` is
/// `objects/nature/...cgf`; the paks' paths are lowercase with forward slashes).
fn pak_path(value: &str) -> String {
    value.replace('\\', "/").to_lowercase()
}

/// The slices that `level`'s capitals and chunk lists place, each with its world place
/// ([`level_placements`]).
pub(crate) fn level_slice_places(
    index: &PakIndex,
    level: &str,
) -> Result<Vec<(AssetKey, Affine)>, CollisionError> {
    Ok(level_placements(index, level)?
        .into_iter()
        .map(|placed| (placed.slice, placed.place))
        .collect())
}

/// The slice placements of a level: its capitals and its chunks.
fn level_placements(index: &PakIndex, level: &str) -> Result<Vec<Pending>, CollisionError> {
    let folder = format!("{LEVELS_PREFIX}{level}{PATH_SEPARATOR}{REGIONS_DIR}");
    let files = index.paths(|path| {
        path.starts_with(&folder)
            && (path.ends_with(CAPITALS_EXTENSION) || path.ends_with(CHUNKS_EXTENSION))
    });
    if files.is_empty() {
        return Err(CollisionError::NoLevel(level.to_owned()));
    }
    let names: Vec<&str> = files.iter().map(String::as_str).collect();
    let chunk_files: Vec<String> = chunk_lists(&names).into_iter().map(str::to_owned).collect();
    let capital_files: Vec<String> = files
        .iter()
        .filter(|path| path.ends_with(CAPITALS_EXTENSION))
        .cloned()
        .collect();
    let mut pending = Vec::new();
    for (_, read) in index.read_each(&capital_files, |path, bytes| {
        parse_capitals(&bytes).map_err(|source| CollisionError::Json {
            path: path.to_owned(),
            source,
        })
    }) {
        for capital in read?? {
            if capital.slice_name == PLOT_SLICE {
                continue;
            }
            if let Some(slice) = capital_asset(&capital.slice_asset_id) {
                let place = place_of(
                    capital.rotation,
                    capital.scale.unwrap_or(1.0),
                    capital.position,
                );
                pending.push(Pending {
                    slice,
                    place,
                    depth: 0,
                    deferred: None,
                    variant: capital.variant_name.as_deref().map(Arc::from),
                    meta: None,
                    entity: capital_id(&capital.id),
                    kind: PlacementKind::Capital,
                    distribution_row: None,
                });
            }
        }
    }
    for (_, read) in index.read_each(&chunk_files, |path, bytes| {
        stream_of(path, &bytes).map(|root| chunk_placements(&root))
    }) {
        for (slice, at) in read?? {
            let mut place = IDENTITY_AFFINE;
            for axis in 0..AXES {
                place[axis][AXES] = at[axis];
            }
            pending.push(Pending {
                slice,
                place,
                depth: 0,
                deferred: None,
                variant: None,
                meta: None,
                entity: None,
                kind: PlacementKind::Chunk,
                distribution_row: None,
            });
        }
    }
    Ok(pending)
}

/// The placements of the trees and stones of `level`'s regions (their `region.distribution`
/// files): each row's slice (by its path among the catalog's slices) and variant, on the terrain
/// of the level's world file or on its water (the world and water files of `layout`, which the
/// `world` and `water` builds write first; a level without a water file has only its terrain).
///
/// # Errors
///
/// Returns [`CollisionError`] when a distribution file does not read, or a level with rows has
/// no world file.
fn distribution_placements(
    index: &PakIndex,
    level: &str,
    catalog: &[u8],
    layout: &ContentLayout,
    report: &mut CollisionReport,
) -> Result<Vec<Pending>, CollisionError> {
    let folder = format!("{LEVELS_PREFIX}{level}{PATH_SEPARATOR}{REGIONS_DIR}");
    let files = index.paths(|path| path.starts_with(&folder) && path.ends_with(DISTRIBUTION_FILE));
    let mut files_with_rows = Vec::new();
    for (path, read) in index.read_each(&files, |path, bytes| {
        parse_distribution(&bytes).map_err(|source| CollisionError::Distribution {
            path: path.to_owned(),
            source,
        })
    }) {
        let file = read??;
        if !file.rows.is_empty() {
            files_with_rows.push((path, file));
        }
    }
    if files_with_rows.is_empty() {
        return Ok(Vec::new());
    }
    let world = WorldFile::load(layout, level)?;
    let water = WaterMap::load(layout, level).ok();
    let slices = slice_assets_in(catalog, "")?;
    let region_of = |path: &str| {
        path.strip_prefix(&folder)
            .and_then(|rest| rest.split(PATH_SEPARATOR).next())
            .map(str::to_owned)
    };
    let meta_files =
        index.paths(|path| path.starts_with(&folder) && path.ends_with(REGION_SLICE_DATA_FILE));
    let mut metas_by_region = HashMap::new();
    for (path, read) in index.read_each(&meta_files, |path, bytes| {
        parse_slice_meta(&bytes).map_err(|source| CollisionError::SliceMeta {
            path: path.to_owned(),
            source,
        })
    }) {
        if let Some(region) = region_of(&path) {
            metas_by_region.insert(region, read??);
        }
    }
    let mut pending = Vec::new();
    for (path, file) in files_with_rows {
        let Some(region) = region_of(&path) else {
            continue;
        };
        let (Some(origin), Some(cell)) = (region_origin(&region), region_cell(&region)) else {
            continue;
        };
        let metas: Vec<Option<Arc<SliceMeta>>> = file
            .slices
            .iter()
            .zip(&file.variants)
            .map(|(slice, variant)| {
                metas_by_region
                    .get(&region)
                    .and_then(|metas| metas.get(&SliceVariant::of(slice, variant)))
                    .filter(|_| !variant.is_empty())
                    .cloned()
                    .map(Arc::new)
            })
            .collect();
        let keys: Vec<Option<AssetKey>> = file
            .slices
            .iter()
            .map(|name| slice_key_of(&slices, name))
            .collect();
        let variants: Vec<Option<Arc<str>>> = file
            .variants
            .iter()
            .map(|variant| (!variant.is_empty()).then(|| Arc::from(variant.as_str())))
            .collect();
        report.distribution_rows += file.rows.len();
        for (index, row) in file.rows.iter().enumerate() {
            let slice_index = usize::from(row.slice);
            let x = origin[0] + row.at[0];
            let y = origin[1] + row.at[1];
            let (Some(slice), Some(terrain)) = (keys[slice_index], world.height_at(x, y)) else {
                report.distribution_unplaced += 1;
                continue;
            };
            let z = row.height.height(
                terrain,
                water.as_ref().and_then(|water| water.surface_at(x, y)),
            );
            pending.push(Pending {
                slice,
                place: place_of(row.rotation, row.scale, [x, y, z]),
                depth: 0,
                deferred: None,
                variant: variants[slice_index].clone(),
                meta: metas[slice_index].clone(),
                entity: None,
                kind: PlacementKind::Distribution,
                distribution_row: Some(DistributionRow {
                    region: cell,
                    row: small_index(index),
                }),
            });
        }
    }
    Ok(pending)
}

/// The asset id of a distribution's slice name `name` among the catalog's slices `slices` (by
/// pak path): the name as a pak path under [`SLICES_FOLDER`] or as it is, with the dynamic slice
/// extension.
fn slice_key_of(slices: &HashMap<String, AssetKey>, name: &str) -> Option<AssetKey> {
    let path = pak_path(name);
    let stem = path.strip_suffix(DYNAMIC_SLICE_EXTENSION).unwrap_or(&path);
    let stem = stem.strip_prefix(SLICES_FOLDER).unwrap_or(stem);
    [
        format!("{SLICES_FOLDER}{stem}{DYNAMIC_SLICE_EXTENSION}"),
        format!("{stem}{DYNAMIC_SLICE_EXTENSION}"),
    ]
    .iter()
    .find_map(|path| slices.get(path).copied())
}

/// The collision of the placed solids: their physics assets read, flattened and shared; the
/// solids of each of `deferred` (a slice and its spawner's place) kept apart (those that block
/// the players); each placed shape kept by the filters it blocks, and the navigation marks.
/// With it, where each of its bodies and of its mob-only bodies comes from
/// ([`BodyOrigins::bodies`], [`BodyOrigins::ai_bodies`]).
fn place_solids(
    index: &PakIndex,
    catalog: &[u8],
    level: &str,
    placed: &[PlacedSolid],
    deferred: &[(AssetKey, [f32; AXES])],
    report: &mut CollisionReport,
) -> Result<(LevelCollision, Vec<SolidOrigin>, Vec<SolidOrigin>), CollisionError> {
    let wanted: HashSet<AssetKey> = placed
        .iter()
        .filter_map(|solid| match &solid.source {
            ShapeSource::Rnr(key) | ShapeSource::Mesh(key) => Some(*key),
            ShapeSource::MeshPath(_) | ShapeSource::Own(..) | ShapeSource::Engine(_) => None,
        })
        .collect();
    let asset_paths = paths_of(catalog, &wanted)?;
    let rnr_path_of = |source: &ShapeSource| match source {
        // A few rigid bodies name an asset that is no physics asset (a `.slice.meta`): no shape.
        ShapeSource::Rnr(key) => asset_paths
            .get(key)
            .filter(|path| path.ends_with(RNR_EXTENSION))
            .cloned(),
        ShapeSource::Mesh(key) => asset_paths.get(key).map(|path| mesh_rnr_path(path)),
        ShapeSource::MeshPath(path) => Some(mesh_rnr_path(path)),
        ShapeSource::Own(..) | ShapeSource::Engine(_) => None,
    };
    let mesh_path_of = |source: &ShapeSource| match source {
        ShapeSource::Mesh(key) => asset_paths.get(key).cloned(),
        ShapeSource::MeshPath(path) => Some(path.clone()),
        ShapeSource::Rnr(_) | ShapeSource::Own(..) | ShapeSource::Engine(_) => None,
    };
    let path_list: Vec<String> = {
        let unique: BTreeSet<String> = placed
            .iter()
            .filter_map(|solid| rnr_path_of(&solid.source))
            .collect();
        unique.into_iter().collect()
    };
    let mut geometries: Vec<Geometry> = Vec::new();
    let mut shapes_by_path: HashMap<String, Vec<(Affine, u32)>> = HashMap::new();
    for (path, read) in index.read_each(&path_list, |path, bytes| {
        parse_rnr(&bytes).map_err(|source| CollisionError::Rnr {
            path: path.to_owned(),
            source,
        })
    }) {
        let asset = read??;
        let mut flat = Vec::new();
        for shape in &asset.shapes {
            report.unsupported_shapes += flatten_shapes(shape, &IDENTITY_AFFINE, &mut flat);
        }
        let shared = flat
            .into_iter()
            .map(|(place, geometry)| {
                geometries.push(geometry);
                (place, small_index(geometries.len() - 1))
            })
            .collect();
        shapes_by_path.insert(path, shared);
    }
    report.assets = shapes_by_path.len();
    let unread_meshes: Vec<String> = placed
        .iter()
        .filter_map(|solid| mesh_path_of(&solid.source))
        .filter(|path| !shapes_by_path.contains_key(&mesh_rnr_path(path)))
        .collect::<BTreeSet<String>>()
        .into_iter()
        .collect();
    let physics_meshes = meshes_with_physics(index, &unread_meshes)?;
    let mut own_shapes: HashMap<String, u32> = HashMap::new();
    let mut sorted = SortedBodies::default();
    let mut deferred_bodies: Vec<StateBodies> = vec![StateBodies::default(); deferred.len()];
    for solid in placed {
        let PlacedSolid {
            place,
            source,
            deferred: group,
            state,
            moving,
            solid_for,
            mark,
            entity,
            placement,
            name,
            filter,
            nav_obstacle,
        } = solid;
        let mut put = |bodies: &mut dyn Iterator<Item = Body>| match group {
            Some(group) => {
                if solid_for.player
                    && let Some(stands) = deferred_state(*state, *moving)
                {
                    deferred_bodies[*group].of(stands).extend(bodies);
                }
            }
            None => {
                let origin = SolidOrigin {
                    placement: *placement,
                    entity: Arc::clone(name),
                    shape: ShapeOrigin::of(source),
                    filter: Arc::clone(filter),
                    nav_obstacle: *nav_obstacle,
                };
                for body in bodies {
                    sorted.put(body, *solid_for, *mark, *entity, &origin);
                }
            }
        };
        let mut own = |shape: &Geometry| {
            *own_shapes.entry(format!("{shape:?}")).or_insert_with(|| {
                geometries.push(shape.clone());
                small_index(geometries.len() - 1)
            })
        };
        match source {
            ShapeSource::Own(shape, local) => {
                let body = Body {
                    geometry: own(shape),
                    place: compose(&without_scale(place), local),
                };
                put(&mut std::iter::once(body));
                continue;
            }
            ShapeSource::Engine(shape) => {
                let body = Body {
                    geometry: own(shape),
                    place: *place,
                };
                put(&mut std::iter::once(body));
                continue;
            }
            ShapeSource::Rnr(_) | ShapeSource::Mesh(_) | ShapeSource::MeshPath(_) => {}
        }
        let shapes = rnr_path_of(source).and_then(|path| shapes_by_path.get(&path));
        let Some(shapes) = shapes else {
            if group.is_none() && solid_for.any() {
                match source {
                    ShapeSource::Mesh(_) | ShapeSource::MeshPath(_) => {
                        match mesh_path_of(source).and_then(|path| physics_meshes.get(&path)) {
                            Some(false) => report.meshes_without_physics += 1,
                            Some(true) => report.meshes_with_physics_without_rnr += 1,
                            None => report.missing_assets += 1,
                        }
                    }
                    _ => report.missing_assets += 1,
                }
            }
            continue;
        };
        put(&mut shapes.iter().map(|(local, geometry)| Body {
            geometry: *geometry,
            place: compose(place, local),
        }));
    }
    let deferred = deferred
        .iter()
        .zip(deferred_bodies)
        .filter(|(_, bodies)| !bodies.is_empty())
        .map(|((slice, origin), bodies)| DeferredSlice {
            slice: slice.0,
            sub_id: slice.1,
            origin: *origin,
            bodies: bodies.always,
            healthy: bodies.healthy,
            depleted: bodies.depleted,
        })
        .collect();
    let collision = LevelCollision {
        level: level.to_owned(),
        geometries,
        bodies: sorted.bodies,
        deferred,
        volumes: Vec::new(),
        ai_bodies: sorted.ai_bodies,
        player_only: sorted.player_only,
        nav_marks: sorted.nav_marks,
        entities: sorted.entities,
    };
    Ok((collision, sorted.origins, sorted.ai_origins))
}

/// The gatherable state a solid of a deferred slice stands in (`Some(None)`: every state): its
/// group's ([`SolidEntity::state`]); a solid that a timeline moves stands only while healthy,
/// as stored, and not at all in the depleted group (`None`). Observed against the retail own
/// places (level-collision note section 5.2): the Edengrove natural bridge's 118 timeline-bound
/// solids held 488 own places, all while the bridge was healthy; the Great Cleave ice door's held
/// none and stood over 63 own places of players who walked through it, all while it was depleted.
const fn deferred_state(state: Option<SliceState>, moving: bool) -> Option<Option<SliceState>> {
    match (state, moving) {
        (Some(SliceState::Depleted), true) => None,
        (None, true) => Some(Some(SliceState::Healthy)),
        (state, _) => Some(state),
    }
}

/// The placed shapes of one deferred slice, by the gatherable state they stand in.
#[derive(Debug, Clone, Default)]
struct StateBodies {
    always: Vec<Body>,
    healthy: Vec<Body>,
    depleted: Vec<Body>,
}

impl StateBodies {
    /// The shapes of state `state` (`None`: every state).
    const fn of(&mut self, state: Option<SliceState>) -> &mut Vec<Body> {
        match state {
            None => &mut self.always,
            Some(SliceState::Healthy) => &mut self.healthy,
            Some(SliceState::Depleted) => &mut self.depleted,
        }
    }

    fn is_empty(&self) -> bool {
        self.always.is_empty() && self.healthy.is_empty() && self.depleted.is_empty()
    }
}

/// The placed shapes of the level as it loads, by the filters they block, where each comes
/// from, and the marks.
#[derive(Debug, Default)]
struct SortedBodies {
    bodies: Vec<Body>,
    ai_bodies: Vec<Body>,
    player_only: Vec<u32>,
    nav_marks: Vec<NavMark>,
    entities: Vec<BodyEntity>,
    /// The origin of each of [`Self::bodies`].
    origins: Vec<SolidOrigin>,
    /// The origin of each of [`Self::ai_bodies`].
    ai_origins: Vec<SolidOrigin>,
}

impl SortedBodies {
    /// Keeps `body` for the filters `solid_for` blocks, with its origin `origin`, and as a mark
    /// of `mark`; a body that blocks the players keeps the level entity `entity` that places it.
    fn put(
        &mut self,
        body: Body,
        solid_for: SolidFor,
        mark: Option<NavMarkKind>,
        entity: Option<u64>,
        origin: &SolidOrigin,
    ) {
        if solid_for.player {
            let index = small_index(self.bodies.len());
            if !solid_for.ai {
                self.player_only.push(index);
            }
            if let Some(id) = entity {
                self.entities.push(BodyEntity { body: index, id });
            }
            self.bodies.push(body);
            self.origins.push(origin.clone());
        } else if solid_for.ai {
            self.ai_bodies.push(body);
            self.ai_origins.push(origin.clone());
        }
        if let Some(kind) = mark {
            self.nav_marks.push(NavMark {
                kind,
                geometry: body.geometry,
                place: body.place,
            });
        }
    }
}

/// The `.rnr` path of the mesh at `mesh_path`: the same path with the physics asset's extension.
fn mesh_rnr_path(mesh_path: &str) -> String {
    let stem = mesh_path
        .rsplit_once('.')
        .map_or(mesh_path, |(stem, _)| stem);
    format!("{stem}{RNR_EXTENSION}")
}

/// For each mesh at `mesh_paths`: whether it carries physics geometry ([`has_physics_geometry`]);
/// a path that is no pak entry is left out.
fn meshes_with_physics(
    index: &PakIndex,
    mesh_paths: &[String],
) -> Result<HashMap<String, bool>, CollisionError> {
    let mut physics = HashMap::new();
    for (path, read) in index.read_each(mesh_paths, |path, bytes| {
        has_physics_geometry(&bytes).map_err(|source| CollisionError::Mesh {
            path: path.to_owned(),
            source,
        })
    }) {
        physics.insert(path, read??);
    }
    Ok(physics)
}

/// `value` as a geometry index (a level has far fewer than 4 billion shapes).
#[allow(clippy::cast_possible_truncation, reason = "see the doc comment")]
const fn small_index(value: usize) -> u32 {
    value as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(name: &str, type_id: [u8; 16], value: Vec<u8>, children: Vec<Element>) -> Element {
        Element {
            name_crc: Some(lowercase_crc32(name)),
            version: None,
            type_id,
            value,
            children,
        }
    }

    fn string(name: &str, text: &str) -> Element {
        element(name, [0; 16], text.as_bytes().to_vec(), Vec::new())
    }

    fn list(name: &str, items: Vec<Element>) -> Element {
        element(name, [0; 16], Vec::new(), items)
    }

    fn transform(columns: [[f32; 3]; 3], translation: [f32; 3]) -> Element {
        let value = columns
            .iter()
            .flatten()
            .chain(&translation)
            .flat_map(|value| value.to_be_bytes())
            .collect();
        element("m_worldTM", [0; 16], value, Vec::new())
    }

    fn asset(name: &str, guid: u8, sub: u32) -> Element {
        let mut value = vec![guid; GUID_LEN];
        value.extend_from_slice(&sub.to_be_bytes());
        value.extend_from_slice(&[0; 36]);
        element(name, [0; 16], value, Vec::new())
    }

    /// A slice: an entity 1 m up (in the slice's space) that has a rigid body of `filter` with a
    /// mesh, and a spawner entity 5 m north.
    fn slice(filter: &str) -> Element {
        let entity = |translation: [f32; 3], components: Vec<Element>| {
            let mut all = vec![element(
                "element",
                types::GAME_TRANSFORM,
                Vec::new(),
                vec![transform(
                    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                    translation,
                )],
            )];
            all.extend(components);
            list("element", vec![list("Components", all)])
        };
        let body = element(
            "element",
            types::GAME_RIGID_BODY,
            Vec::new(),
            vec![list(
                "m_configuration",
                vec![
                    string("m_strFilter", filter),
                    asset("m_rnrAsset", 0, 0),
                    list("m_collisionShape", Vec::new()),
                ],
            )],
        );
        let mesh = element(
            "element",
            types::MESH,
            Vec::new(),
            vec![list(
                "Static Mesh Render Node",
                vec![asset("Static Mesh", 7, 0)],
            )],
        );
        let spawner = element(
            "element",
            types::PREFAB_SPAWNER,
            Vec::new(),
            vec![
                asset("m_sliceAsset", 9, 2),
                element("m_spawnOnInitialize", [0; 16], vec![1], Vec::new()),
            ],
        );
        let entities = vec![
            entity([0.0, 0.0, 1.0], vec![body, mesh]),
            entity([0.0, 5.0, 0.0], vec![spawner]),
        ];
        list(
            "root",
            vec![list(
                "Components",
                vec![list("element", vec![list("Entities", entities)])],
            )],
        )
    }

    /// Filters where only `filter` blocks, and only the players.
    fn player_filters(filter: &str) -> SolidFilters {
        SolidFilters {
            player: [filter.to_owned()].into(),
            ai: HashSet::new(),
        }
    }

    /// A slice of one entity at the origin with `components`.
    fn one_entity(components: Vec<Element>) -> Element {
        let entity = list("element", vec![list("Components", components)]);
        list(
            "root",
            vec![list(
                "Components",
                vec![list("element", vec![list("Entities", vec![entity])])],
            )],
        )
    }

    fn float(name: &str, value: f32) -> Element {
        element(name, [0; 16], value.to_be_bytes().to_vec(), Vec::new())
    }

    fn vector(name: &str, value: [f32; 3]) -> Element {
        let bytes = value.iter().flat_map(|part| part.to_be_bytes()).collect();
        element(name, [0; 16], bytes, Vec::new())
    }

    fn static_physics(enabled: u8, filter: &str) -> Element {
        element(
            "element",
            types::STATIC_PHYSICS,
            Vec::new(),
            vec![list(
                "Configuration",
                vec![
                    element("EnabledInitially", [0; 16], vec![enabled], Vec::new()),
                    string("CollisionFilter", filter),
                ],
            )],
        )
    }

    fn component(type_id: [u8; 16], children: Vec<Element>) -> Element {
        element("element", type_id, Vec::new(), children)
    }

    /// An engine box collider of `size` with static physics of `filter`.
    fn engine_box(enabled: u8, filter: &str, size: [f32; 3]) -> Element {
        one_entity(vec![
            static_physics(enabled, filter),
            component(types::PRIMITIVE_COLLIDER, Vec::new()),
            component(
                types::BOX_SHAPE,
                vec![list("Configuration", vec![vector("Dimensions", size)])],
            ),
        ])
    }

    /// The open world's collision keeps the slice of every card the sim spawns (the trading post
    /// building, each town prop, each station slice of every tier) once, as a deferred slice at
    /// the origin of its own frame; no other level has one.
    #[test]
    fn the_open_world_keeps_each_card_slice_once_at_its_own_origin() {
        /// Two props of one slice (two lanterns) and one of another (a station building).
        const PROPS: &str = r#"{"props": [
            {"asset": "11111111111111111111111111111111", "members": []},
            {"asset": "11111111111111111111111111111111", "members": []},
            {"asset": "22222222222222222222222222222222", "members": []}
        ]}"#;
        /// One smelter slot and its type-3 and type-4 slices.
        const STATIONS: &str = r#"{"slots": [
            {"territory": 6, "upgrade": 9, "place": "020d01034611c11f45284f5b164443f4ee", "alt": false}
          ], "slices": [
            {"upgrade": 9, "station_type": "Smelting3", "name": "@SmeltingT2_MasterName",
             "alt": false, "asset": "33333333333333333333333333333333", "members": []},
            {"upgrade": 9, "station_type": "Smelting4", "name": "@SmeltingT3_MasterName",
             "alt": false, "asset": "44444444444444444444444444444444", "members": []}
        ]}"#;
        let props = TownProps::parse(PROPS).expect("props");
        let stations = TownStations::parse(STATIONS).expect("stations");
        let buildings =
            StationBuildings::of(vec![nw_content::station_buildings::StationBuilding {
                station: [0x33; GUID_LEN],
                station_slice: "settlement_station_smelting_t2.dynamicslice".to_owned(),
                building: [0x55; GUID_LEN],
                building_slice: "craftingstation_t2_smelting_complete.dynamicslice".to_owned(),
            }]);
        let slices = open_world_card_slices(&props, &stations, &buildings);
        let building = (TRADING_POST_BUILDING.id, TRADING_POST_BUILDING.sub_id);
        assert_eq!(
            slices,
            [
                building,
                ([0x11; GUID_LEN], SLICE_SUB_ID),
                ([0x22; GUID_LEN], SLICE_SUB_ID),
                ([0x33; GUID_LEN], SLICE_SUB_ID),
                ([0x44; GUID_LEN], SLICE_SUB_ID),
                ([0x55; GUID_LEN], SLICE_SUB_ID),
            ]
        );
        let pending: Vec<Pending> = at_own_origins(&slices).collect();
        assert_eq!(pending.len(), slices.len());
        assert_eq!(pending[0].slice, building);
        assert_eq!(pending[0].place, IDENTITY_AFFINE);
        assert_eq!(pending[4].deferred, Some(4));
        assert_eq!(own_origins(&slices)[0], (building, [0.0; AXES]));
        let layout = ContentLayout::new("no-content", "0");
        assert!(
            server_placed_slices(nw_content::layout::TUTORIAL_LEVEL, &layout)
                .expect("no tables read")
                .is_empty()
        );
        assert_eq!(
            server_placed_slices(OPEN_WORLD_LEVEL, &layout).expect("no tables"),
            [building],
            "a layout without the tables: the trading post building only"
        );
    }

    #[test]
    fn an_engine_collider_with_static_physics_is_solid_by_its_filter() {
        let names = Names::new();
        let filters = SolidFilters {
            player: ["Structure".to_owned()].into(),
            ai: ["Structure".to_owned(), "Tree".to_owned()].into(),
        };
        let solids = slice_solids(&engine_box(1, "Tree", [2.0, 4.0, 6.0]), &names, &filters);
        assert_eq!(solids.bodies.len(), 1);
        let body = &solids.bodies[0];
        assert_eq!(
            body.source,
            Some(ShapeSource::Engine(Geometry::Box {
                half_extents: [1.0, 2.0, 3.0]
            }))
        );
        assert_eq!(
            body.solid_for,
            SolidFor {
                player: false,
                ai: true
            },
            "a tree stops the mobs only here"
        );
        let off = slice_solids(&engine_box(0, "Tree", [1.0; 3]), &names, &filters);
        assert!(off.bodies.is_empty());
        assert_eq!(off.inactive, 1, "EnabledInitially 0");
        let trigger = one_entity(vec![component(types::MESH_COLLIDER, Vec::new())]);
        let trigger = slice_solids(&trigger, &names, &filters);
        assert!(trigger.bodies.is_empty());
        assert_eq!(trigger.triggers, 1, "no static physics: a trigger");
    }

    #[test]
    fn engine_round_shapes_stand_along_z_on_their_middle() {
        let shape = |type_id, height: f32, radius: f32| {
            engine_shape(&component(
                type_id,
                vec![list(
                    "Configuration",
                    vec![float("Height", height), float("Radius", radius)],
                )],
            ))
        };
        assert_eq!(
            shape(types::CAPSULE_SHAPE, 4.0, 0.5),
            Some(Geometry::Capsule {
                from: [0.0, 0.0, -1.5],
                to: [0.0, 0.0, 1.5],
                radius: 0.5
            })
        );
        assert_eq!(
            shape(types::CYLINDER_SHAPE, 2.0, 1.0),
            Some(Geometry::Cylinder {
                from: [0.0, 0.0, -1.0],
                to: [0.0, 0.0, 1.0],
                radius: 1.0
            })
        );
        assert_eq!(
            shape(types::SPHERE_SHAPE, 0.0, 3.0),
            Some(Geometry::Sphere { radius: 3.0 })
        );
    }

    /// A navigation obstacle of `area` from `source` with one inline box of half size 5.
    fn nav_obstacle(area: u8, source: u8) -> Element {
        component(
            types::NAV_OBSTACLE,
            vec![
                element("m_navArea", [0; 16], vec![area], Vec::new()),
                element("m_meshSource", [0; 16], vec![source], Vec::new()),
                element("m_registerWithNavMesh", [0; 16], vec![1], Vec::new()),
                list(
                    "m_inlineShape",
                    vec![element(
                        "element",
                        types::QUERY_SHAPE_BOX,
                        Vec::new(),
                        vec![vector("m_box", [5.0; 3])],
                    )],
                ),
            ],
        )
    }

    #[test]
    fn a_gate_mark_is_a_volume_without_a_solid_and_a_body_mark_takes_its_top() {
        let names = Names::new();
        let filters = player_filters("Structure");
        let gate = slice_solids(&one_entity(vec![nav_obstacle(3, 6)]), &names, &filters);
        assert_eq!(gate.bodies.len(), 1);
        assert_eq!(gate.bodies[0].mark, Some(NavMarkKind::NoFloorVolume));
        assert!(!gate.bodies[0].solid_for.any(), "the gate stays open");
        let walkable = slice_solids(&one_entity(vec![nav_obstacle(63, 6)]), &names, &filters);
        assert!(walkable.bodies.is_empty());
        assert_eq!(walkable.unread_marks, 1);
        let mut roof = slice("Structure");
        roof.children[0].children[0].children[0].children[0].children[0]
            .children
            .push(nav_obstacle(0, 3));
        let roof = slice_solids(&roof, &names, &filters);
        assert_eq!(roof.bodies.len(), 1);
        assert_eq!(roof.bodies[0].mark, Some(NavMarkKind::NoFloorTop));
    }

    #[test]
    fn placed_bodies_are_sorted_by_the_filters_they_block() {
        let body = |geometry| Body {
            geometry,
            place: IDENTITY_AFFINE,
        };
        let both = SolidFor {
            player: true,
            ai: true,
        };
        /// The capital id of the start beach watchtower.
        const WATCHTOWER: u64 = 0x8c14_619c_4048_5243;
        let origin = |placement| SolidOrigin {
            placement,
            entity: Arc::from("Collision"),
            shape: ShapeOrigin::Mesh,
            filter: Arc::from("Structure"),
            nav_obstacle: None,
        };
        let mut sorted = SortedBodies::default();
        sorted.put(body(0), both, None, None, &origin(0));
        sorted.put(
            body(1),
            SolidFor { ai: false, ..both },
            None,
            Some(WATCHTOWER),
            &origin(1),
        );
        sorted.put(
            body(2),
            SolidFor {
                player: false,
                ..both
            },
            None,
            Some(WATCHTOWER),
            &origin(2),
        );
        sorted.put(
            body(3),
            SolidFor::default(),
            Some(NavMarkKind::NoFloorVolume),
            None,
            &origin(3),
        );
        assert_eq!(sorted.bodies, [body(0), body(1)]);
        assert_eq!(sorted.origins, [origin(0), origin(1)]);
        assert_eq!(sorted.player_only, [1]);
        assert_eq!(sorted.ai_bodies, [body(2)]);
        assert_eq!(sorted.ai_origins, [origin(2)]);
        assert_eq!(sorted.nav_marks.len(), 1);
        assert_eq!(sorted.nav_marks[0].geometry, 3);
        assert_eq!(
            sorted.entities,
            [BodyEntity {
                body: 1,
                id: WATCHTOWER
            }],
            "only the players' bodies keep their entity"
        );
    }

    #[test]
    fn a_slice_spawned_as_the_level_loads_is_the_entity_of_its_packed_place() {
        // A tinderbox spawned at (5510.780, 4359.501, 91.792), yaw 3.1867 rad, asset GUID
        // `b00a…`: the retail id (GDE id note section 4; `nw_world::slice_data` tests).
        const TINDERBOX_ID: u64 = 0x5838_b791_0785_61b7;
        const YAW_RAD: f32 = 3.1867;
        let mut asset = [0; GUID_LEN];
        asset[..2].copy_from_slice(&[0xb0, 0x0a]);
        let half = YAW_RAD * HALF;
        let place = place_of(
            [0.0, 0.0, half.sin(), half.cos()],
            1.0,
            [5_510.78, 4_359.501, 91.792],
        );
        assert_eq!(spawned_entity(&place, &(asset, 2)), TINDERBOX_ID);
    }

    #[test]
    fn a_distribution_slice_name_is_found_by_its_path() {
        let slices: HashMap<String, AssetKey> = [(
            "slices/nature/trees/oak.dynamicslice".to_owned(),
            ([4; GUID_LEN], 2),
        )]
        .into();
        for name in [
            "Slices\\Nature\\Trees\\Oak.dynamicslice",
            "nature/trees/oak",
            "slices/nature/trees/oak.dynamicslice",
        ] {
            assert_eq!(
                slice_key_of(&slices, name),
                Some(([4; GUID_LEN], 2)),
                "{name}"
            );
        }
        assert_eq!(slice_key_of(&slices, "nature/trees/pine"), None);
    }

    #[test]
    fn a_solid_entity_is_placed_by_its_slice_matrix_with_its_mesh_s_physics() {
        let names = Names::new();
        let filters = player_filters("Structure");
        let solids = slice_solids(&slice("Structure"), &names, &filters);
        assert_eq!(solids.bodies.len(), 1);
        let SolidEntity { place, source, .. } = &solids.bodies[0];
        assert_eq!(*source, Some(ShapeSource::Mesh(([7; GUID_LEN], 0))));
        assert_eq!([place[0][3], place[1][3], place[2][3]], [0.0, 0.0, 1.0]);
        assert_eq!(solids.spawns.len(), 1);
        assert_eq!(solids.spawns[0].slice, ([9; GUID_LEN], 2));
        assert_eq!(solids.spawns[0].place[1][3], 5.0);
        assert!(solids.spawns[0].on_initialize);
        let none = slice_solids(&slice("Empty"), &names, &filters);
        assert!(none.bodies.is_empty(), "a filter that does not block");
    }

    #[test]
    fn an_inactive_entity_has_no_solid_and_spawns_nothing_as_the_level_loads() {
        let names = Names::new();
        let filters = player_filters("Structure");
        let mut root = slice("Structure");
        for entity in &mut root.children[0].children[0].children[0].children {
            entity
                .children
                .push(element("IsRuntimeActive", [0; 16], vec![0], Vec::new()));
        }
        let solids = slice_solids(&root, &names, &filters);
        assert!(solids.bodies.is_empty(), "{:?}", solids.bodies);
        assert_eq!(solids.inactive, 1);
        assert_eq!(solids.spawns.len(), 1);
        assert!(!solids.spawns[0].on_initialize, "spawns once it activates");
    }

    /// An element named by its name CRC.
    fn raw(name_crc: u32, value: Vec<u8>, children: Vec<Element>) -> Element {
        Element {
            name_crc: Some(name_crc),
            version: None,
            type_id: [0; 16],
            value,
            children,
        }
    }

    /// An `EntityId` field `name` of `id`.
    fn entity_id(name: &str, id: u64) -> Element {
        list(
            name,
            vec![element(
                "id",
                [0; 16],
                id.to_be_bytes().to_vec(),
                Vec::new(),
            )],
        )
    }

    /// A master gatherable: the root with its variation component (the start mesh and the
    /// depleted mesh change by the columns `StartMesh` and `DepletedMesh`), a `Healthy` group
    /// with the start mesh, and a `Depleted` group with the stump; both meshes are solid.
    fn gatherable() -> Element {
        let entity = |id: u64, name: &str, parent: u64, components: Vec<Element>| {
            tree_entity(id, name, parent, UNTURNED, [0.0; 3], components)
        };
        let solid = |mesh: u8| {
            vec![
                element(
                    "element",
                    types::GAME_RIGID_BODY,
                    Vec::new(),
                    vec![list("m_configuration", vec![string("m_strFilter", "Tree")])],
                ),
                element(
                    "element",
                    types::MESH,
                    Vec::new(),
                    vec![list(
                        "Static Mesh Render Node",
                        vec![asset("Static Mesh", mesh, 0)],
                    )],
                ),
            ]
        };
        let binding = |id: u64, column: &str| {
            list(
                "element",
                vec![
                    list("m_entity", vec![entity_id("EntityId", id)]),
                    string("m_action", CHANGE_MESH),
                    raw(0xa77a_4396, column.as_bytes().to_vec(), Vec::new()),
                ],
            )
        };
        let variation = element(
            "element",
            types::VARIATION_DATA,
            Vec::new(),
            vec![
                raw(0x095a_1d04, b"Gatherable_Trees".to_vec(), Vec::new()),
                raw(
                    0xaedd_dde9,
                    Vec::new(),
                    vec![binding(3, "StartMesh"), binding(5, "DepletedMesh")],
                ),
            ],
        );
        let entities = vec![
            entity(1, "Master_Tree", NO_PARENT, vec![variation]),
            entity(2, HEALTHY_GROUP, 1, Vec::new()),
            entity(3, "StartMesh", 2, solid(7)),
            entity(4, DEPLETED_GROUP, 1, Vec::new()),
            entity(5, "DepletedMesh", 4, solid(8)),
        ];
        slice_of(entities)
    }

    /// The parent id of an entity at the top of its slice.
    const NO_PARENT: u64 = 0xffff_ffff;
    /// The rotation columns of an entity that is not turned.
    const UNTURNED: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    /// The rotation columns of a turn of 90 degrees about z (x to y, y to -x).
    const QUARTER_TURN: [[f32; 3]; 3] = [[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]];

    /// An entity `id` named `name` under `parent`, stored at `columns` and `translation`, with
    /// `components`.
    fn tree_entity(
        id: u64,
        name: &str,
        parent: u64,
        columns: [[f32; 3]; 3],
        translation: [f32; 3],
        components: Vec<Element>,
    ) -> Element {
        let mut all = vec![element(
            "element",
            types::GAME_TRANSFORM,
            Vec::new(),
            vec![
                transform(columns, translation),
                entity_id("m_parentId", parent),
            ],
        )];
        all.extend(components);
        list(
            "element",
            vec![
                entity_id("Id", id),
                string("name", name),
                list("Components", all),
            ],
        )
    }

    /// A slice of `entities`.
    fn slice_of(entities: Vec<Element>) -> Element {
        list(
            "root",
            vec![list(
                "Components",
                vec![list("element", vec![list("Entities", entities)])],
            )],
        )
    }

    /// A rigid body of filter `Structure` with a mesh.
    fn structure_body() -> Vec<Element> {
        vec![
            element(
                "element",
                types::GAME_RIGID_BODY,
                Vec::new(),
                vec![list(
                    "m_configuration",
                    vec![string("m_strFilter", "Structure")],
                )],
            ),
            element(
                "element",
                types::MESH,
                Vec::new(),
                vec![list(
                    "Static Mesh Render Node",
                    vec![asset("Static Mesh", 7, 0)],
                )],
            ),
        ]
    }

    /// A timeline component that binds the entities `bound`.
    fn timeline(bound: &[u64]) -> Element {
        element(
            "element",
            TIMELINE_TYPE,
            Vec::new(),
            vec![list(
                "LayerEntityAssignments",
                bound
                    .iter()
                    .map(|id| list("element", vec![entity_id("EntityId", *id)]))
                    .collect(),
            )],
        )
    }

    #[test]
    fn a_solid_keeps_its_gatherable_group_and_whether_a_timeline_moves_it() {
        // The light bridge (`interactobject_lightbridge`): a blocker in `Healthy`, a floor of
        // every state, and a section mesh under a group that the bridge's timeline binds.
        let entity = |id: u64, name: &str, parent: u64, components: Vec<Element>| {
            tree_entity(id, name, parent, UNTURNED, [0.0; 3], components)
        };
        let entities = vec![
            entity(1, "InteractObject_LightBridge", NO_PARENT, Vec::new()),
            entity(2, HEALTHY_GROUP, 1, Vec::new()),
            entity(3, "Blocker", 2, structure_body()),
            entity(4, "BridgeCollision", 1, structure_body()),
            entity(5, "Timeline_Bridge", 1, vec![timeline(&[6, NO_PARENT])]),
            entity(6, "Bridge_1_sectionA_group", 5, Vec::new()),
            entity(7, "Bridge_1_sectionA_mesh", 6, structure_body()),
            entity(8, DEPLETED_GROUP, 1, Vec::new()),
            entity(9, "Collision", 8, structure_body()),
        ];
        let solids = slice_solids(
            &slice_of(entities),
            &Names::new(),
            &player_filters("Structure"),
        );
        let read: Vec<(Option<u64>, &str, Option<SliceState>, bool)> = solids
            .bodies
            .iter()
            .map(|body| (body.entity, &*body.name, body.state, body.moving))
            .collect();
        assert_eq!(
            read,
            [
                (Some(3), "Blocker", Some(SliceState::Healthy), false),
                (Some(4), "BridgeCollision", None, false),
                (Some(7), "Bridge_1_sectionA_mesh", None, true),
                (Some(9), "Collision", Some(SliceState::Depleted), false),
            ]
        );
    }

    #[test]
    fn a_solid_that_a_timeline_moves_stands_only_while_its_slice_is_healthy() {
        assert_eq!(deferred_state(None, false), Some(None));
        assert_eq!(
            deferred_state(Some(SliceState::Depleted), false),
            Some(Some(SliceState::Depleted))
        );
        assert_eq!(deferred_state(None, true), Some(Some(SliceState::Healthy)));
        assert_eq!(
            deferred_state(Some(SliceState::Healthy), true),
            Some(Some(SliceState::Healthy))
        );
        assert_eq!(deferred_state(Some(SliceState::Depleted), true), None);
    }

    #[test]
    fn a_deferred_slice_s_shapes_go_to_the_state_they_stand_in() {
        let body = |geometry| Body {
            geometry,
            place: IDENTITY_AFFINE,
        };
        let mut bodies = StateBodies::default();
        assert!(bodies.is_empty());
        bodies.of(None).push(body(0));
        bodies.of(Some(SliceState::Healthy)).push(body(1));
        bodies.of(Some(SliceState::Depleted)).push(body(2));
        assert!(!bodies.is_empty());
        assert_eq!(
            (bodies.always, bodies.healthy, bodies.depleted),
            (vec![body(0)], vec![body(1)], vec![body(2)])
        );
    }

    /// The translation of the first body of `solids`.
    fn first_body_at(solids: &SliceSolids) -> [f32; 3] {
        let place = solids.bodies[0].place;
        [place[0][3], place[1][3], place[2][3]]
    }

    #[test]
    fn a_child_keeps_its_place_from_the_top_entity_where_the_slice_is_put() {
        // `dungeon_hallway_ancient_16m`: the top entity is stored turned 90 degrees, a group
        // under it holds the turn, and the floor box under the group is stored 7.7 m south.
        let entities = vec![
            tree_entity(1, "hallway", NO_PARENT, QUARTER_TURN, [0.0; 3], Vec::new()),
            tree_entity(2, "Collision", 1, QUARTER_TURN, [0.0; 3], Vec::new()),
            tree_entity(3, "floor", 2, UNTURNED, [0.0, -7.7, 1.0], structure_body()),
        ];
        let solids = slice_solids(
            &slice_of(entities),
            &Names::new(),
            &player_filters("Structure"),
        );
        assert_eq!(solids.bodies.len(), 1);
        let at = first_body_at(&solids);
        assert!(
            (at[0] + 7.7).abs() < 1e-5 && at[1].abs() < 1e-5 && (at[2] - 1.0).abs() < 1e-5,
            "the turn is taken back: {at:?}"
        );
    }

    #[test]
    fn the_groups_between_a_child_and_its_top_entity_are_not_applied() {
        // The tutorial's Thorpe arena: an unmoved top entity, its `Ground` group 2 m up, and a
        // floor under the group that already holds the group's height.
        let entities = vec![
            tree_entity(1, "arena", NO_PARENT, UNTURNED, [0.0; 3], Vec::new()),
            tree_entity(2, "Ground", 1, UNTURNED, [0.0, 0.0, 2.0], Vec::new()),
            tree_entity(3, "floor", 2, UNTURNED, [0.0, 0.0, 2.5], structure_body()),
        ];
        let solids = slice_solids(
            &slice_of(entities),
            &Names::new(),
            &player_filters("Structure"),
        );
        assert_eq!(first_body_at(&solids), [0.0, 0.0, 2.5]);
    }

    #[test]
    fn a_top_entity_stands_where_its_slice_is_put() {
        let entities = vec![tree_entity(
            1,
            "hallway",
            NO_PARENT,
            QUARTER_TURN,
            [1.0, 2.0, 3.0],
            structure_body(),
        )];
        let solids = slice_solids(
            &slice_of(entities),
            &Names::new(),
            &player_filters("Structure"),
        );
        let place = solids.bodies[0].place;
        for (row, values) in place.iter().enumerate() {
            for (column, value) in values.iter().enumerate() {
                let expected = IDENTITY_AFFINE[row][column];
                assert!((value - expected).abs() < 1e-5, "{place:?}");
            }
        }
    }

    #[test]
    fn a_slice_with_several_top_entities_keeps_their_stored_places() {
        let entities = vec![
            tree_entity(
                1,
                "rock",
                NO_PARENT,
                QUARTER_TURN,
                [4.0, 0.0, 0.0],
                structure_body(),
            ),
            tree_entity(2, "tree", NO_PARENT, UNTURNED, [0.0, 6.0, 0.0], Vec::new()),
        ];
        let solids = slice_solids(
            &slice_of(entities),
            &Names::new(),
            &player_filters("Structure"),
        );
        assert_eq!(first_body_at(&solids), [4.0, 0.0, 0.0]);
    }

    #[test]
    fn a_variant_shows_its_own_start_mesh_and_not_its_depleted_state() {
        let names = Names::new();
        let filters = player_filters("Tree");
        let solids = slice_solids(&gatherable(), &names, &filters);
        let variation = solids.variation.clone().expect("variation component");
        assert_eq!(variation.table, "Gatherable_Trees");
        assert_eq!(variation.bindings.len(), 2);
        assert_eq!(solids.bodies.len(), 2);
        let start = &solids.bodies[0];
        let stump = &solids.bodies[1];
        assert_eq!(
            (start.state, stump.state),
            (Some(SliceState::Healthy), Some(SliceState::Depleted)),
            "{:?}",
            solids.bodies
        );
        let row: HashMap<String, String> = [(
            "StartMesh".to_owned(),
            r"Objects\Trees\Oak\Oak_A.cgf".to_owned(),
        )]
        .into();
        let shown = varied(start, &variation, &row).expect("the start mesh is shown");
        assert_eq!(
            shown.source,
            Some(ShapeSource::MeshPath(
                "objects/trees/oak/oak_a.cgf".to_owned()
            ))
        );
        assert_eq!(varied(stump, &variation, &row), None, "depleted");
        let empty = HashMap::new();
        assert_eq!(
            varied(start, &variation, &empty).and_then(|body| body.source),
            Some(ShapeSource::Mesh(([7; GUID_LEN], 0))),
            "an empty column keeps the slice's mesh"
        );
    }

    #[test]
    fn a_static_collision_flag_shows_a_body_only_when_its_variant_sets_it() {
        let body = SolidEntity {
            place: IDENTITY_AFFINE,
            source: Some(ShapeSource::Rnr(([1; GUID_LEN], 100))),
            entity: Some(9),
            name: Arc::from("Collision"),
            state: None,
            moving: false,
            solid_for: SolidFor {
                player: true,
                ai: true,
            },
            mark: None,
            filter: Arc::from("Structure"),
            nav_obstacle: None,
        };
        let flag = |action: &str, column: &str| VariationBinding {
            entity: 9,
            action: action.to_owned(),
            column: column.to_owned(),
        };
        let variation = Variation {
            table: "Gatherable_Quest_Damageable".to_owned(),
            bindings: vec![
                flag(SET_STATIC_COLLISION, "ShouldHaveStaticCollision"),
                flag(SET_COLLISION_ASSET, "CollisionAssetOverride"),
                flag("Change Transform Scale Multiplier Z", "Collision_Scale_Z"),
                flag("Change Transform Translation Z", "Collision_Offset_Z"),
            ],
        };
        let row = |set: &str| -> HashMap<String, String> {
            [
                ("ShouldHaveStaticCollision".to_owned(), set.to_owned()),
                (
                    "CollisionAssetOverride".to_owned(),
                    r"Objects\Base\Sphere.cgf".to_owned(),
                ),
                ("Collision_Scale_Z".to_owned(), "2".to_owned()),
                ("Collision_Offset_Z".to_owned(), "1.5".to_owned()),
            ]
            .into()
        };
        assert_eq!(varied(&body, &variation, &row("")), None);
        assert_eq!(varied(&body, &variation, &row("0")), None);
        let shown = varied(&body, &variation, &row("1")).expect("static collision");
        assert_eq!(
            shown.source,
            Some(ShapeSource::MeshPath("objects/base/sphere.cgf".to_owned()))
        );
        assert_eq!(shown.place[2][2], 2.0, "scaled up");
        assert_eq!(shown.place[2][AXES], 1.5, "raised");
    }

    #[test]
    fn a_mesh_s_physics_asset_is_at_its_path() {
        assert_eq!(
            mesh_rnr_path("objects/ships/galleon_body.cgf"),
            "objects/ships/galleon_body.rnr"
        );
        assert_eq!(
            mesh_rnr_path("slices/cart/handcart_settlement__28236438930.cgf"),
            "slices/cart/handcart_settlement__28236438930.rnr"
        );
    }

    /// A query shape element of `type_id` with float and vector fields.
    fn query(type_id: [u8; 16], floats: &[(&str, f32)], vectors: &[(&str, [f32; 3])]) -> Element {
        let mut children: Vec<Element> = floats
            .iter()
            .map(|(name, value)| element(name, [0; 16], value.to_be_bytes().to_vec(), Vec::new()))
            .collect();
        children.extend(vectors.iter().map(|(name, values)| {
            let value = values.iter().flat_map(|v| v.to_be_bytes()).collect();
            element(name, [0; 16], value, Vec::new())
        }));
        element("element", type_id, Vec::new(), children)
    }

    /// The geometry and the translation of an own shape.
    fn own(source: Option<ShapeSource>) -> (Geometry, [f32; 3]) {
        let Some(ShapeSource::Own(geometry, place)) = source else {
            panic!("{source:?}");
        };
        (geometry, [place[0][3], place[1][3], place[2][3]])
    }

    /// The id of the top entity of a chunk slice ([`chunk_top`]).
    const CHUNK_TOP: u64 = 1;

    /// The top entity of a chunk slice, not moved.
    fn chunk_top() -> Element {
        tree_entity(
            CHUNK_TOP,
            "Chunk",
            NO_PARENT,
            UNTURNED,
            [0.0; 3],
            Vec::new(),
        )
    }

    /// A tagged quest volume entity `id` under the chunk's top entity, with the detection shape
    /// `shape`.
    fn tagged_volume(
        id: u64,
        tag: &str,
        columns: [[f32; 3]; 3],
        translation: [f32; 3],
        shape: Option<Element>,
    ) -> Element {
        tree_entity(
            id,
            "Volume",
            CHUNK_TOP,
            columns,
            translation,
            vec![
                component(
                    types::DETECTION_VOLUME,
                    vec![
                        vector("m_center", [0.0, 0.0, 5.0]),
                        list("m_shape", shape.into_iter().collect()),
                    ],
                ),
                component(
                    types::OBJECTIVE_DETECTION_VOLUME,
                    vec![list("BaseClass1", vec![string("m_targetTag", tag)])],
                ),
            ],
        )
    }

    /// World from a chunk at (7904, 2736, 92.304).
    fn chunk_place() -> Affine {
        let mut place = IDENTITY_AFFINE;
        for (axis, value) in [7904.0, 2736.0, 92.304].iter().enumerate() {
            place[axis][AXES] = *value;
        }
        place
    }

    /// The first volume of `slice` placed by [`chunk_place`].
    fn placed_volume(slice: &SliceVolumes) -> QuestVolume {
        let (tag, in_slice, shape) = &slice.tagged[0];
        quest_volume(
            tag,
            &compose(&chunk_place(), in_slice),
            shape.as_ref().expect("a shape"),
        )
    }

    /// The crown chamber's hall volume (`12A_EnterSanctum`): an entity of scale (4, 5, 5) with
    /// the stored half box (4, 5, 2.5), the engine box (2, 2, 1) at that scale.
    #[test]
    fn a_stored_box_takes_no_scale_and_no_centre() {
        const SCALED: [[f32; 3]; 3] = [[4.0, 0.0, 0.0], [0.0, 5.0, 0.0], [0.0, 0.0, 5.0]];
        let aabb = query(types::QUERY_SHAPE_AABB, &[], &[("m_aabb", [4.0, 5.0, 2.5])]);
        let slice = slice_volumes(
            &slice_of(vec![
                chunk_top(),
                tagged_volume(
                    2,
                    "12A_EnterSanctum",
                    SCALED,
                    [11.416, 13.801, 0.21],
                    Some(aabb),
                ),
            ]),
            &Names::new(),
        );
        let volume = placed_volume(&slice);
        assert_eq!(volume.tag, "12A_EnterSanctum");
        assert_eq!(
            volume.shape,
            Geometry::Box {
                half_extents: [4.0, 5.0, 2.5]
            }
        );
        let centre = volume.centre();
        for (found, expected) in centre.iter().zip([7915.416, 2749.801, 92.514]) {
            assert!((found - expected).abs() < 1e-3, "{centre:?}");
        }
        assert!(
            volume.contains([7919.3, 2749.8, 92.5]),
            "inside its east face"
        );
        assert!(!volume.contains([7919.5, 2749.8, 92.5]), "no second scale");
        assert!(!volume.contains([7915.4, 2749.8, 95.5]), "not moved up 5 m");
    }

    /// A stored box on a turned entity is the bounding box of the stored box turned with the
    /// entity, along the world's axes.
    #[test]
    fn a_stored_box_on_a_turned_entity_is_the_bounding_box_of_its_turn() {
        const EIGHTH_TURN: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const SCALE: f32 = 15.0;
        let columns = [
            [EIGHTH_TURN * SCALE, EIGHTH_TURN * SCALE, 0.0],
            [-EIGHTH_TURN * SCALE, EIGHTH_TURN * SCALE, 0.0],
            [0.0, 0.0, SCALE],
        ];
        let aabb = query(
            types::QUERY_SHAPE_AABB,
            &[],
            &[("m_aabb", [19.0, 19.0, 5.0])],
        );
        let slice = slice_volumes(
            &slice_of(vec![
                chunk_top(),
                tagged_volume(2, "Turned", columns, [0.0; 3], Some(aabb)),
            ]),
            &Names::new(),
        );
        let volume = placed_volume(&slice);
        let Geometry::Box { half_extents } = volume.shape else {
            panic!("{:?}", volume.shape);
        };
        let expected = 38.0 * EIGHTH_TURN;
        assert!(
            (half_extents[0] - expected).abs() < 1e-3,
            "{half_extents:?}"
        );
        assert!(
            (half_extents[1] - expected).abs() < 1e-3,
            "{half_extents:?}"
        );
        assert!((half_extents[2] - 5.0).abs() < 1e-3, "{half_extents:?}");
        assert_eq!(volume.place, chunk_place(), "along the world's axes");
    }

    /// A stored sphere keeps its radius on a scaled entity (`12A_GraceHelp_Trigger`: the engine
    /// sphere of 8 m at scale 2 is stored as 16 m).
    #[test]
    fn a_stored_sphere_keeps_its_radius() {
        const DOUBLE: [[f32; 3]; 3] = [[2.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 2.0]];
        let sphere = query(types::QUERY_SHAPE_SPHERE, &[("m_radius", 16.0)], &[]);
        let slice = slice_volumes(
            &slice_of(vec![
                chunk_top(),
                tagged_volume(
                    2,
                    "12A_GraceHelp_Trigger",
                    DOUBLE,
                    [8.0, 14.0, 0.0],
                    Some(sphere),
                ),
            ]),
            &Names::new(),
        );
        let volume = placed_volume(&slice);
        assert_eq!(volume.shape, Geometry::Sphere { radius: 16.0 });
        assert!(volume.contains([7927.9, 2750.0, 92.304]));
        assert!(!volume.contains([7928.1, 2750.0, 92.304]));
    }

    /// A tagged entity with no detection shape, or one that is not active, gives no volume.
    #[test]
    fn a_tagged_entity_with_no_shape_is_kept_as_unread() {
        let mut asleep = tagged_volume(3, "Asleep", UNTURNED, [0.0; 3], None);
        asleep
            .children
            .push(element("IsRuntimeActive", [0; 16], vec![0], Vec::new()));
        let slice = slice_volumes(
            &slice_of(vec![
                chunk_top(),
                tagged_volume(2, "No_Shape", UNTURNED, [0.0; 3], None),
                asleep,
            ]),
            &Names::new(),
        );
        assert_eq!(slice.tagged.len(), 1);
        assert_eq!(slice.tagged[0].0, "No_Shape");
        assert_eq!(slice.tagged[0].2, None);
    }

    /// The Arcturus tower fight (`99A_Enc_MSQ_09_Torment`): a detection cylinder 10 m high with
    /// an offset of 5 m up, on a floor at z 153.84. It holds a player on the floor.
    #[test]
    fn a_detection_cylinder_reaches_half_its_height_under_its_offset() {
        const FLOOR: [f32; 3] = [9534.756, 4516.8745, 153.844];
        const FEET_ON_FLOOR_M: f32 = 153.87;
        const UNDER_FLOOR_M: f32 = 152.48;
        const OVER_VOLUME_M: f32 = 164.0;
        let mut place = IDENTITY_AFFINE;
        for (axis, value) in FLOOR.iter().enumerate() {
            place[axis][AXES] = *value;
        }
        let cylinder = query(
            types::QUERY_SHAPE_CYLINDER,
            &[("m_height", 10.0), ("m_radius", 40.0)],
            &[],
        );
        let detector = detector_volume(&cylinder, [0.0, 0.0, 5.0], &place).expect("a volume");
        assert_eq!(
            detector.shape,
            Geometry::Cylinder {
                from: [0.0, 0.0, -5.0],
                to: [0.0, 0.0, 5.0],
                radius: 40.0
            }
        );
        let holds = |z: f32| detector.contains([FLOOR[0], FLOOR[1], z]);
        assert!(holds(FEET_ON_FLOOR_M));
        assert!(!holds(UNDER_FLOOR_M));
        assert!(!holds(OVER_VOLUME_M));
    }

    #[test]
    fn a_rigid_body_s_own_query_shapes_are_read() {
        let names = Names::new();
        let up = [0.0, 0.0, 1.0];
        let shape = |element: Element| own(query_shape(&element, up, &names));
        assert_eq!(
            shape(query(
                types::QUERY_SHAPE_BOX,
                &[],
                &[("m_box", [0.25, 5.0, 3.0])]
            )),
            (
                Geometry::Box {
                    half_extents: [0.25, 5.0, 3.0]
                },
                up
            )
        );
        assert_eq!(
            shape(query(
                types::QUERY_SHAPE_AABB,
                &[],
                &[("m_aabb", [4.7, 5.8, 6.0])]
            ))
            .0,
            Geometry::Box {
                half_extents: [4.7, 5.8, 6.0]
            }
        );
        assert_eq!(
            shape(query(types::QUERY_SHAPE_SPHERE, &[("m_radius", 1.5)], &[])).0,
            Geometry::Sphere { radius: 1.5 }
        );
        assert_eq!(
            shape(query(
                types::QUERY_SHAPE_CYLINDER,
                &[("m_height", 6.5), ("m_radius", 0.15)],
                &[]
            ))
            .0,
            Geometry::Cylinder {
                from: [0.0; 3],
                to: [0.0, 0.0, 6.5],
                radius: 0.15
            }
        );
        // A capsule with no axis stands up on the origin; one along x lies on it.
        let segment = |element: Element| match shape(element).0 {
            Geometry::Capsule { from, to, radius } => {
                [from, to, [radius; 3]].map(|v| v.map(|value| (value * 100.0).round() / 100.0))
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(
            segment(query(
                types::QUERY_SHAPE_CAPSULE,
                &[("m_height", 6.0), ("m_radius", 1.7)],
                &[("m_axis", [0.0; 3])]
            )),
            [[0.0, 0.0, 1.7], [0.0, 0.0, 7.7], [1.7; 3]]
        );
        assert_eq!(
            segment(query(
                types::QUERY_SHAPE_CAPSULE,
                &[("m_height", 2.0), ("m_radius", 0.5)],
                &[("m_axis", [2.0, 0.0, 0.0])]
            )),
            [[-1.0, 0.0, 0.5], [1.0, 0.0, 0.5], [0.5; 3]]
        );
        let other = element("element", [9; 16], Vec::new(), Vec::new());
        assert_eq!(query_shape(&other, up, &names), None);
    }

    #[test]
    fn an_own_query_shape_keeps_its_entity_s_turn_and_place_but_not_its_scale() {
        // The Thorpe gate's first box entity: scales 7.6 x 13.2 x 5, a quarter turn about z.
        let place = [
            [0.0, -13.2, 0.0, 466.0],
            [7.6, 0.0, 0.0, 233.0],
            [0.0, 0.0, 5.0, 23.0],
        ];
        let unit = without_scale(&place);
        assert_eq!(
            unit,
            [
                [0.0, -1.0, 0.0, 466.0],
                [1.0, 0.0, 0.0, 233.0],
                [0.0, 0.0, 1.0, 23.0],
            ]
        );
        assert_eq!(without_scale(&IDENTITY_AFFINE), IDENTITY_AFFINE);
    }

    #[test]
    fn a_stored_transform_is_read_by_columns() {
        // A quarter turn about z: x goes to y.
        let place = transform_of(&transform(
            [[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
            [1.0, 2.0, 3.0],
        ))
        .expect("transform");
        assert_eq!(place[1][0], 1.0, "x's image has a y part");
        assert_eq!(place[0][1], -1.0);
        assert_eq!([place[0][3], place[1][3], place[2][3]], [1.0, 2.0, 3.0]);
    }

    #[test]
    fn the_player_is_blocked_by_filters_in_the_categories_it_collides_with() {
        let filter = |name: &str, bases: &[&str], categories: &[&str], collides: &[&str]| {
            let strings = |crc: u32, items: &[&str]| Element {
                name_crc: Some(crc),
                children: items.iter().map(|item| string("element", item)).collect(),
                ..Element::default()
            };
            list(
                "element",
                vec![
                    string("name", name),
                    strings(0xa1ef_e138, bases),
                    strings(0x7097_8a1a, categories),
                    strings(0xe6a3_571c, collides),
                ],
            )
        };
        let root = Element {
            children: vec![Element {
                name_crc: Some(0x7877_678d),
                children: vec![
                    filter("Character", &[], &["Character"], &["Static", "Terrain"]),
                    filter("Player", &["Character"], &["Player"], &["BossShield"]),
                    filter("Static", &[], &["Static"], &[]),
                    filter("Structure", &["Static"], &["Structure"], &[]),
                    filter("Empty", &[], &[], &[]),
                    filter("Water", &[], &["Water"], &[]),
                ],
                ..Element::default()
            }],
            ..Element::default()
        };
        let blocking = blocking_filters(&root, "Player").expect("a player filter");
        let mut names: Vec<&str> = blocking.iter().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["Static", "Structure"]);
    }

    #[test]
    fn a_capital_asset_text_is_a_guid_and_a_hex_sub_id() {
        let key = capital_asset("{3D51B368-7E53-5FF9-AF51-58FD8602F34B}:709924").expect("asset id");
        assert_eq!(key.0[0], 0x3d);
        assert_eq!(key.0[15], 0x4b);
        assert_eq!(key.1, 0x0070_9924);
        assert_eq!(
            capital_asset("{00000000-0000-0000-0000-000000000000}:0"),
            None
        );
    }

    #[test]
    fn compound_shapes_flatten_with_their_places() {
        let child = Shape {
            kind: ShapeKind::Sphere { radius: 1.0 },
            pose: None,
        };
        let mut moved = IDENTITY_AFFINE;
        moved[0][3] = 4.0;
        let compound = Shape {
            kind: ShapeKind::Compound(vec![
                (moved, child.clone()),
                (
                    IDENTITY_AFFINE,
                    Shape {
                        kind: ShapeKind::Unsupported { kind: 4 },
                        pose: None,
                    },
                ),
            ]),
            pose: Some({
                let mut up = IDENTITY_AFFINE;
                up[2][3] = 1.0;
                up
            }),
        };
        let mut out = Vec::new();
        assert_eq!(flatten_shapes(&compound, &IDENTITY_AFFINE, &mut out), 1);
        assert_eq!(out.len(), 1);
        assert_eq!([out[0].0[0][3], out[0].0[2][3]], [4.0, 1.0]);
    }

    /// The level of the origins test: the tutorial, a small level without distribution rows.
    #[cfg(feature = "local-data")]
    const TUTORIAL_LEVEL: &str = "ftue_v2";

    #[cfg(feature = "local-data")]
    #[test]
    fn the_tutorial_with_origins_is_its_installed_collision_with_an_origin_per_body() {
        let index = PakIndex::open(&nw_formats::local_data::game_dir()).expect("paks");
        let layout = nw_content::layout::repo_layout();
        let (collision, origins) =
            level_collision_with_origins(&index, TUTORIAL_LEVEL, &layout).expect("collision");
        let installed =
            std::fs::read(layout.level_file(COLLISION, TUTORIAL_LEVEL)).expect("installed file");
        assert!(
            collision.to_bytes(layout.client_build()).expect("bytes") == installed,
            "the bytes of the installed file"
        );
        assert_eq!(origins.bodies.len(), collision.bodies.len());
        assert_eq!(origins.ai_bodies.len(), collision.ai_bodies.len());
        let spawned_after_their_spawner = (0u32..).zip(&origins.placements).all(
            |(at, placement)| !matches!(placement.kind, PlacementKind::Spawned { by } if by >= at),
        );
        assert!(spawned_after_their_spawner);
        let slice_of = |origin: &SolidOrigin| {
            origins
                .placements
                .get(origin.placement as usize)
                .map(|placement| placement.slice)
        };
        assert!(
            origins
                .bodies
                .iter()
                .chain(&origins.ai_bodies)
                .all(|origin| slice_of(origin)
                    .is_some_and(|slice| origins.slice_paths.contains_key(&slice))),
            "each body names a placed slice of the catalog"
        );
        let has = |kind: fn(&PlacementKind) -> bool| {
            origins
                .placements
                .iter()
                .any(|placement| kind(&placement.kind))
        };
        assert!(has(|kind| *kind == PlacementKind::Capital), "capitals");
        assert!(
            has(|kind| matches!(kind, PlacementKind::Spawned { .. })),
            "slices that a spawner places"
        );
    }
}
