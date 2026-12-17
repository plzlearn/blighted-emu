// SPDX-License-Identifier: AGPL-3.0-or-later
//! Slices (`.dynamicslice`): what a capital places. This reader takes from a slice the meshes it
//! shows and the slices it spawns in turn, and flattens both into one list of meshes with their
//! places.
//!
//! The rules follow `content-tool collision`, which builds the server's collision from the same
//! files and was checked against retail positions:
//! - an entity's place is its `GameTransformComponent`'s `m_worldTM`, which already holds its
//!   parents' transforms;
//! - a slice with exactly one top entity stands where that entity is put, so the places of its
//!   entities are taken relative to it;
//! - a `PrefabSpawnerComponent` that spawns on initialize places its slice at its entity;
//! - an entity whose `IsRuntimeActive` is false shows nothing as the level loads.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use bevy::math::{Affine3A, Mat3A, Vec3A};
use nw_formats::azcs::{decode_azcs, is_azcs};
use nw_formats::objectstream::{Element, lowercase_crc32, parse_object_stream};

use crate::catalog::{AssetKey, AssetPaths, GUID_LEN};
use crate::game_data::GameData;

/// How deep slices may spawn slices before the reader stops.
const MAX_SPAWN_DEPTH: usize = 8;
/// The most meshes one placed slice may flatten to: a guard against a slice that spawns itself.
const MAX_MESHES: usize = 200_000;
const TRANSFORM_FLOATS: usize = 12;

/// `GameTransformComponent`.
const GAME_TRANSFORM: [u8; 16] =
    *b"\x48\x4a\xe6\x7d\xab\xd0\x4d\x9c\xb2\xc8\x9b\xb0\xee\xc9\x00\xe0";
/// `MeshComponent`.
const MESH: [u8; 16] = *b"\x2f\x4b\xad\x46\xc8\x57\x4d\xcb\xa4\x54\xc4\x12\xde\x67\x85\x2a";
/// The instanced mesh component of the baked prop chunks: one mesh at many places.
const INSTANCED_MESH: [u8; 16] =
    *b"\x6b\x5f\xca\x5e\xd1\x12\x41\x14\x8d\x77\x5c\xec\xc0\x07\x8a\xca";
/// `PrefabSpawnerComponent`.
const PREFAB_SPAWNER: [u8; 16] =
    *b"\xb5\x2d\x0d\x52\x99\xcd\x41\xbe\xb6\xf7\xd2\x51\x9c\x15\xbf\x14";

/// Name CRCs of the fields read here.
struct Names {
    components: u32,
    entities: u32,
    id: u32,
    is_runtime_active: u32,
    world_tm: u32,
    parent_id: u32,
    render_node: u32,
    static_mesh: u32,
    material_override: u32,
    instanced_node: u32,
    base_class: u32,
    instance_transforms: u32,
    visible: u32,
    slice_asset: u32,
    spawn_on_initialize: u32,
}

impl Names {
    fn new() -> Self {
        Self {
            components: lowercase_crc32("Components"),
            entities: lowercase_crc32("Entities"),
            id: lowercase_crc32("Id"),
            is_runtime_active: lowercase_crc32("IsRuntimeActive"),
            world_tm: lowercase_crc32("m_worldTM"),
            parent_id: lowercase_crc32("m_parentId"),
            render_node: lowercase_crc32("Static Mesh Render Node"),
            static_mesh: lowercase_crc32("Static Mesh"),
            // `Material Override` beside it is a path that the game's slices leave empty.
            material_override: lowercase_crc32("Material Override Asset"),
            instanced_node: lowercase_crc32("Instanced Mesh Render Node"),
            base_class: lowercase_crc32("BaseClass1"),
            instance_transforms: lowercase_crc32("Instance Transforms"),
            visible: lowercase_crc32("Visible"),
            slice_asset: lowercase_crc32("m_sliceAsset"),
            spawn_on_initialize: lowercase_crc32("m_spawnOnInitialize"),
        }
    }
}

/// A mesh an entity shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshUse {
    /// The entity's place, relative to where the slice is put.
    pub place: Affine3A,
    /// The mesh asset.
    pub mesh: AssetKey,
    /// The material asset that replaces the mesh's own, if any.
    pub material: Option<AssetKey>,
}

/// What one slice file holds, before its spawned slices are followed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SliceContent {
    /// The meshes its own entities show.
    pub meshes: Vec<MeshUse>,
    /// The slices it spawns as the level loads, each with its place.
    pub spawns: Vec<(Affine3A, AssetKey)>,
    /// Entities in the slice.
    pub entities: usize,
    /// Entities that are not active as the level loads.
    pub inactive: usize,
    /// Mesh components that are switched off or name no mesh.
    pub hidden_meshes: usize,
    /// Spawners that do not spawn as the level loads.
    pub later_spawns: usize,
}

#[derive(Default)]
struct Entity {
    id: Option<u64>,
    parent: Option<u64>,
    inactive: bool,
    place: Option<Affine3A>,
    mesh: Option<(AssetKey, Option<AssetKey>)>,
    /// The places of an instanced mesh, relative to the entity; `None` for a mesh shown once.
    instances: Option<Vec<Affine3A>>,
    hidden_mesh: bool,
    spawn: Option<(AssetKey, bool)>,
}

/// The asset id of an `Asset` value, or `None` for a null asset.
pub(crate) fn asset_key(element: &Element) -> Option<AssetKey> {
    let guid: [u8; GUID_LEN] = element.value.get(..GUID_LEN)?.try_into().ok()?;
    if guid == [0; GUID_LEN] {
        return None;
    }
    let sub_id: [u8; 4] = element.value.get(GUID_LEN..GUID_LEN + 4)?.try_into().ok()?;
    Some((guid, u32::from_be_bytes(sub_id)))
}

/// The transform of a stored `Transform` value: twelve big-endian floats, the three axes and then
/// the translation.
pub(crate) fn transform_of(element: &Element) -> Option<Affine3A> {
    if element.value.len() != TRANSFORM_FLOATS * size_of::<f32>() {
        return None;
    }
    let mut floats = [0.0; TRANSFORM_FLOATS];
    for (slot, bytes) in floats.iter_mut().zip(element.value.as_chunks::<4>().0) {
        *slot = f32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    }
    let axis = |at: usize| Vec3A::new(floats[at], floats[at + 1], floats[at + 2]);
    Some(Affine3A {
        matrix3: Mat3A::from_cols(axis(0), axis(3), axis(6)),
        translation: axis(9),
    })
}

fn read_component(component: &Element, names: &Names, entity: &mut Entity) {
    match component.type_id {
        GAME_TRANSFORM => {
            entity.place = component.child(names.world_tm).and_then(transform_of);
            entity.parent = component
                .child(names.parent_id)
                .and_then(|parent| parent.child(names.id))
                .and_then(|id| id.as_u64().ok());
        }
        MESH | INSTANCED_MESH => {
            let instanced = component.type_id == INSTANCED_MESH;
            let outer = component.child(if instanced {
                names.instanced_node
            } else {
                names.render_node
            });
            let Some(outer) = outer else {
                return;
            };
            // The instanced node keeps the mesh node's fields in its base class.
            let node = outer
                .child(names.base_class)
                .filter(|_| instanced)
                .unwrap_or(outer);
            if instanced {
                entity.instances = Some(
                    outer
                        .child(names.instance_transforms)
                        .into_iter()
                        .flat_map(|list| &list.children)
                        .filter_map(transform_of)
                        .collect(),
                );
            }
            let visible = node
                .child(names.visible)
                .and_then(|flag| flag.as_bool().ok())
                .unwrap_or(true);
            let mesh = node.child(names.static_mesh).and_then(asset_key);
            match mesh {
                Some(mesh) if visible => {
                    let material = node.child(names.material_override).and_then(asset_key);
                    entity.mesh = Some((mesh, material));
                }
                _ => entity.hidden_mesh = true,
            }
        }
        PREFAB_SPAWNER => {
            let on_initialize = component
                .child(names.spawn_on_initialize)
                .and_then(|flag| flag.as_bool().ok())
                .unwrap_or(false);
            entity.spawn = component
                .child(names.slice_asset)
                .and_then(asset_key)
                .map(|slice| (slice, on_initialize));
        }
        _ => {}
    }
}

/// Reads the slice file `bytes`.
pub fn read_slice(bytes: &[u8]) -> Result<SliceContent, String> {
    let decoded;
    let stream = if is_azcs(bytes) {
        decoded = decode_azcs(bytes).map_err(|error| error.to_string())?;
        decoded.as_slice()
    } else {
        bytes
    };
    let root = parse_object_stream(stream).map_err(|error| error.to_string())?;
    Ok(content_of(&root, &Names::new()))
}

/// The content of a slice root (`AZ::Entity` > `Components` > `SliceComponent` > `Entities`).
fn content_of(root: &Element, names: &Names) -> SliceContent {
    let mut entities = Vec::new();
    let lists = root
        .child(names.components)
        .into_iter()
        .flat_map(|components| &components.children)
        .filter_map(|component| component.child(names.entities));
    for list in lists {
        for stored in &list.children {
            let mut entity = Entity {
                id: stored
                    .child(names.id)
                    .and_then(|id| id.child(names.id))
                    .and_then(|id| id.as_u64().ok()),
                inactive: stored
                    .child(names.is_runtime_active)
                    .and_then(|active| active.as_bool().ok())
                    == Some(false),
                ..Entity::default()
            };
            for component in stored
                .child(names.components)
                .map_or(&[][..], |list| list.children.as_slice())
            {
                read_component(component, names, &mut entity);
            }
            entities.push(entity);
        }
    }

    let ids: HashSet<u64> = entities.iter().filter_map(|entity| entity.id).collect();
    let mut tops = entities.iter().filter_map(|entity| {
        let in_slice = entity.parent.is_some_and(|parent| ids.contains(&parent));
        entity.place.filter(|_| !in_slice)
    });
    let origin = match (tops.next(), tops.next()) {
        (Some(top), None) if top.matrix3.determinant().abs() > f32::EPSILON => top.inverse(),
        _ => Affine3A::IDENTITY,
    };

    let mut content = SliceContent {
        entities: entities.len(),
        ..SliceContent::default()
    };
    for entity in &entities {
        if entity.inactive {
            content.inactive += 1;
            continue;
        }
        if entity.hidden_mesh {
            content.hidden_meshes += 1;
        }
        let Some(place) = entity.place.map(|place| origin * place) else {
            continue;
        };
        if let Some((mesh, material)) = entity.mesh {
            let one = [Affine3A::IDENTITY];
            for instance in entity.instances.as_deref().unwrap_or(&one) {
                content.meshes.push(MeshUse {
                    place: place * *instance,
                    mesh,
                    material,
                });
            }
        }
        match entity.spawn {
            Some((slice, true)) => content.spawns.push((place, slice)),
            Some((_, false)) => content.later_spawns += 1,
            None => {}
        }
    }
    content
}

/// One mesh of a placed slice.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedMesh {
    /// Its place, relative to where the slice is put.
    pub place: Affine3A,
    /// The mesh file.
    pub mesh: Arc<str>,
    /// The material file that replaces the mesh's own, if any.
    pub material: Option<Arc<str>>,
}

/// A slice with its spawned slices followed: every mesh it shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FlatSlice {
    /// The meshes.
    pub meshes: Vec<PlacedMesh>,
    /// Slices or meshes that could not be read or found, with the reason; each once.
    pub problems: Vec<String>,
    /// Meshes and slices it names that the game's asset catalog does not have; the game shows
    /// nothing for them.
    pub dangling: usize,
}

/// The slices read so far, by path.
#[derive(Default)]
pub struct SliceLibrary {
    read: Mutex<HashMap<String, Arc<SliceContent>>>,
    flat: Mutex<HashMap<String, Arc<FlatSlice>>>,
    names: Mutex<HashSet<Arc<str>>>,
}

impl SliceLibrary {
    /// One shared copy of a path.
    fn name(&self, path: &str) -> Arc<str> {
        let mut names = self.names.lock().unwrap_or_else(|lock| lock.into_inner());
        if let Some(name) = names.get(path) {
            return name.clone();
        }
        let name: Arc<str> = path.into();
        names.insert(name.clone());
        name
    }

    /// The content of the slice file `path`, read once.
    pub fn content(&self, game: &GameData, path: &str) -> Result<Arc<SliceContent>, String> {
        let cached = self
            .read
            .lock()
            .unwrap_or_else(|lock| lock.into_inner())
            .get(path)
            .cloned();
        if let Some(content) = cached {
            return Ok(content);
        }
        let bytes = game.read(path).map_err(|error| error.to_string())?;
        let content = Arc::new(read_slice(&bytes).map_err(|error| format!("{path}: {error}"))?);
        self.read
            .lock()
            .unwrap_or_else(|lock| lock.into_inner())
            .insert(path.to_owned(), content.clone());
        Ok(content)
    }

    /// Every mesh the slice file `path` shows, with the slices it spawns followed.
    pub fn flat(&self, game: &GameData, assets: &AssetPaths, path: &str) -> Arc<FlatSlice> {
        let cached = self
            .flat
            .lock()
            .unwrap_or_else(|lock| lock.into_inner())
            .get(path)
            .cloned();
        if let Some(flat) = cached {
            return flat;
        }
        let mut flat = FlatSlice::default();
        let mut seen_problems = HashSet::new();
        let mut problem = |flat: &mut FlatSlice, text: String| {
            if seen_problems.insert(text.clone()) {
                flat.problems.push(text);
            }
        };
        let mut todo = vec![(Affine3A::IDENTITY, path.to_owned(), 0)];
        while let Some((place, slice, depth)) = todo.pop() {
            let content = match self.content(game, &slice) {
                Ok(content) => content,
                Err(error) => {
                    problem(&mut flat, error);
                    continue;
                }
            };
            for used in &content.meshes {
                let Some(mesh) = assets.path(&used.mesh) else {
                    flat.dangling += 1;
                    continue;
                };
                if flat.meshes.len() >= MAX_MESHES {
                    problem(&mut flat, format!("{path}: more than {MAX_MESHES} meshes"));
                    break;
                }
                flat.meshes.push(PlacedMesh {
                    place: place * used.place,
                    mesh: self.name(mesh),
                    material: used
                        .material
                        .and_then(|material| assets.path(&material))
                        .map(|material| self.name(material)),
                });
            }
            for (spawn_place, spawned) in &content.spawns {
                let Some(spawned) = assets.path(spawned) else {
                    flat.dangling += 1;
                    continue;
                };
                if depth >= MAX_SPAWN_DEPTH {
                    problem(
                        &mut flat,
                        format!("{slice}: slices spawn deeper than {MAX_SPAWN_DEPTH}"),
                    );
                    continue;
                }
                todo.push((place * *spawn_place, spawned.to_owned(), depth + 1));
            }
        }
        let flat = Arc::new(flat);
        self.flat
            .lock()
            .unwrap_or_else(|lock| lock.into_inner())
            .insert(path.to_owned(), flat.clone());
        flat
    }
}

/// The slice file of a capital's slice name (`POIs\Ancient\Temple_Master`).
pub fn slice_path(slice_name: &str) -> String {
    let name = crate::game_data::game_path(slice_name);
    let name = name.strip_suffix(".dynamicslice").unwrap_or(&name);
    let name = name.strip_prefix("slices/").unwrap_or(name);
    format!("slices/{name}.dynamicslice")
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::math::Vec3;

    const ENTITY_ID_TYPE: [u8; 16] = [7; 16];

    fn named(name: &str, type_id: [u8; 16], value: Vec<u8>, children: Vec<Element>) -> Element {
        Element {
            name_crc: Some(lowercase_crc32(name)),
            version: None,
            type_id,
            value,
            children,
        }
    }

    fn transform(axes: [[f32; 3]; 3], translation: [f32; 3]) -> Vec<u8> {
        axes.iter()
            .chain([&translation])
            .flatten()
            .flat_map(|value| value.to_be_bytes())
            .collect()
    }

    fn asset(guid: u8, sub_id: u32) -> Vec<u8> {
        let mut value = vec![guid; GUID_LEN];
        value.extend(sub_id.to_be_bytes());
        value.extend([0; 16]);
        value
    }

    fn id(name: &str, id: u64) -> Element {
        named(
            name,
            ENTITY_ID_TYPE,
            Vec::new(),
            vec![named("id", [0; 16], id.to_be_bytes().to_vec(), Vec::new())],
        )
    }

    const UNIT: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    /// A quarter turn to the left about the up axis: x goes to y.
    const TURNED: [[f32; 3]; 3] = [[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]];

    fn entity(entity_id: u64, parent: Option<u64>, place: Vec<u8>, more: Vec<Element>) -> Element {
        let mut transform_parts = vec![named("m_worldTM", [0; 16], place, Vec::new())];
        if let Some(parent) = parent {
            transform_parts.push(id("m_parentId", parent));
        }
        let mut components = vec![named(
            "element",
            GAME_TRANSFORM,
            Vec::new(),
            transform_parts,
        )];
        components.extend(more);
        named(
            "element",
            [0; 16],
            Vec::new(),
            vec![
                id("Id", entity_id),
                named("Components", [0; 16], Vec::new(), components),
            ],
        )
    }

    fn mesh(guid: u8, visible: bool) -> Element {
        named(
            "element",
            MESH,
            Vec::new(),
            vec![named(
                "Static Mesh Render Node",
                [0; 16],
                Vec::new(),
                vec![
                    named("Visible", [0; 16], vec![u8::from(visible)], Vec::new()),
                    named("Static Mesh", [0; 16], asset(guid, 0), Vec::new()),
                    named("Material Override", [0; 16], asset(0, 0), Vec::new()),
                ],
            )],
        )
    }

    fn spawner(guid: u8, on_initialize: bool) -> Element {
        named(
            "element",
            PREFAB_SPAWNER,
            Vec::new(),
            vec![
                named("m_sliceAsset", [0; 16], asset(guid, 2), Vec::new()),
                named(
                    "m_spawnOnInitialize",
                    [0; 16],
                    vec![u8::from(on_initialize)],
                    Vec::new(),
                ),
            ],
        )
    }

    fn slice(entities: Vec<Element>) -> Element {
        Element {
            children: vec![named(
                "Components",
                [0; 16],
                Vec::new(),
                vec![named(
                    "element",
                    [0; 16],
                    Vec::new(),
                    vec![named("Entities", [0; 16], Vec::new(), entities)],
                )],
            )],
            ..Element::default()
        }
    }

    #[test]
    fn places_are_relative_to_the_one_top_entity() {
        let root = slice(vec![
            entity(1, None, transform(TURNED, [10.0, 20.0, 5.0]), Vec::new()),
            entity(
                2,
                Some(1),
                transform(TURNED, [10.0, 23.0, 5.0]),
                vec![mesh(9, true)],
            ),
            entity(
                3,
                Some(1),
                transform(UNIT, [0.0, 0.0, 0.0]),
                vec![mesh(8, false)],
            ),
            entity(
                4,
                Some(1),
                transform(TURNED, [10.0, 20.0, 6.0]),
                vec![spawner(5, true)],
            ),
            entity(
                5,
                Some(1),
                transform(TURNED, [10.0, 20.0, 6.0]),
                vec![spawner(6, false)],
            ),
        ]);
        let content = content_of(&root, &Names::new());
        assert_eq!(content.entities, 5);
        assert_eq!(content.meshes.len(), 1);
        assert_eq!(content.hidden_meshes, 1);
        assert_eq!(content.later_spawns, 1);
        // The top entity is turned, and the child is 3 m along the world's y, which is the top
        // entity's own x.
        let place = content.meshes[0].place;
        assert!(
            place
                .translation
                .abs_diff_eq(Vec3A::new(3.0, 0.0, 0.0), 1e-5)
        );
        assert!(place.matrix3.abs_diff_eq(Mat3A::IDENTITY, 1e-5));
        assert_eq!(content.meshes[0].mesh, ([9; GUID_LEN], 0));
        assert_eq!(content.meshes[0].material, None);
        assert_eq!(content.spawns.len(), 1);
        assert!(
            content.spawns[0]
                .0
                .translation
                .abs_diff_eq(Vec3A::new(0.0, 0.0, 1.0), 1e-5)
        );
    }

    #[test]
    fn two_top_entities_keep_their_stored_places() {
        let root = slice(vec![
            entity(
                1,
                None,
                transform(UNIT, [1.0, 2.0, 3.0]),
                vec![mesh(9, true)],
            ),
            entity(
                2,
                None,
                transform(UNIT, [4.0, 5.0, 6.0]),
                vec![mesh(9, true)],
            ),
        ]);
        let content = content_of(&root, &Names::new());
        let at: Vec<Vec3> = content
            .meshes
            .iter()
            .map(|used| used.place.translation.into())
            .collect();
        assert_eq!(at, [Vec3::new(1.0, 2.0, 3.0), Vec3::new(4.0, 5.0, 6.0)]);
    }

    #[test]
    fn slice_names_become_paths() {
        assert_eq!(
            slice_path("POIs\\Ancient\\Temple_Master"),
            "slices/pois/ancient/temple_master.dynamicslice"
        );
        assert_eq!(
            slice_path("slices/a/b.dynamicslice"),
            "slices/a/b.dynamicslice"
        );
    }

    #[test]
    fn an_instanced_mesh_shows_once_per_place_with_its_material() {
        let instanced = named(
            "element",
            INSTANCED_MESH,
            Vec::new(),
            vec![named(
                "Instanced Mesh Render Node",
                [0; 16],
                Vec::new(),
                vec![
                    named(
                        "BaseClass1",
                        [0; 16],
                        Vec::new(),
                        vec![
                            named("Visible", [0; 16], vec![1], Vec::new()),
                            named("Static Mesh", [0; 16], asset(9, 0), Vec::new()),
                            named("Material Override", [0; 16], Vec::new(), Vec::new()),
                            named("Material Override Asset", [0; 16], asset(4, 0), Vec::new()),
                        ],
                    ),
                    named(
                        "Instance Transforms",
                        [0; 16],
                        Vec::new(),
                        vec![
                            named(
                                "element",
                                [0; 16],
                                transform(UNIT, [1.0, 0.0, 0.0]),
                                Vec::new(),
                            ),
                            named(
                                "element",
                                [0; 16],
                                transform(UNIT, [-1.0, 0.0, 2.0]),
                                Vec::new(),
                            ),
                        ],
                    ),
                ],
            )],
        );
        let root = slice(vec![
            entity(1, None, transform(UNIT, [0.0, 0.0, 0.0]), Vec::new()),
            entity(
                2,
                Some(1),
                transform(UNIT, [10.0, 20.0, 0.0]),
                vec![instanced],
            ),
        ]);
        let content = content_of(&root, &Names::new());
        assert_eq!(content.meshes.len(), 2);
        assert_eq!(content.meshes[0].mesh, ([9; GUID_LEN], 0));
        assert_eq!(content.meshes[0].material, Some(([4; GUID_LEN], 0)));
        let places: Vec<Vec3> = content
            .meshes
            .iter()
            .map(|mesh| Vec3::from(mesh.place.translation))
            .collect();
        assert!(places[0].abs_diff_eq(Vec3::new(11.0, 20.0, 0.0), 1e-5));
        assert!(places[1].abs_diff_eq(Vec3::new(9.0, 20.0, 2.0), 1e-5));
    }
}
