// SPDX-License-Identifier: AGPL-3.0-or-later
//! The editor's state and the systems that load the game and a region, draw them, and pick
//! capitals under the pointer.

use std::path::PathBuf;
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::camera::primitives::Aabb;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::tasks::futures::check_ready;
use bevy::tasks::{AsyncComputeTaskPool, Task};

use crate::camera::{FlyCamera, WorldCamera};
use crate::capitals::{Capital, CapitalKind};
use crate::edit::{Drag, Pending};
use crate::game_data::{GameData, RegionKey, region_name};
use crate::ground::{GroundPicture, ground_texture};
use crate::models::engine_image;
use crate::region::{RegionData, load_region};
use crate::scene::{PaletteEntry, Scene, merge_palettes, palette_of};
use crate::script::Script;
use crate::settings::Settings;
use crate::terrain::{PatchGrid, TerrainPatch, build_patch};
use crate::view::to_engine;
use crate::water::WaterSquare;

/// The level shown first when nothing else is asked for.
const DEFAULT_LEVEL: &str = "newworld_vitaeeterna";
/// Side of one drawn ground patch in meters.
const PATCH_M: usize = 256;
/// The choices of meters between drawn ground vertices.
pub const DETAIL_STEPS: [usize; 4] = [1, 2, 4, 8];
/// How far from the camera meshes are drawn at start, and the least and most the panel offers.
const DEFAULT_MESH_RANGE_M: f32 = 400.0;
pub const MESH_RANGE_LIMITS_M: (f32, f32) = (100.0, 2000.0);
/// Longest step between the points of a drawn footprint, in meters.
const OUTLINE_SPACING_M: f32 = 4.0;
/// How far above the ground footprints are drawn, in meters.
const OUTLINE_LIFT_M: f32 = 0.35;
/// How far above its capital a marker line ends, in meters.
const MARKER_ABOVE_M: f32 = 4.0;
/// How far above the water's own height its surface is drawn, to keep it off the shore's ground.
const WATER_LIFT_M: f32 = 0.02;
/// The light of the sun and of the sky. The game's textures are dark (stone is about a
/// twentieth of white), and the game's own exposure lifts them; this light does the same.
const SUN_ILLUMINANCE: f32 = 11500.0;
const AMBIENT_BRIGHTNESS: f32 = 1100.0;
/// What the ground's chosen colors are multiplied by, to look the same under that light.
const GROUND_SHADE: f32 = 0.36;

const SLICE_COLOR: Color = Color::srgb(0.25, 0.9, 1.0);
const SPAWNER_COLOR: Color = Color::srgb(0.55, 1.0, 0.45);
const PLOT_COLOR: Color = Color::srgb(1.0, 0.62, 0.15);
const HOVER_COLOR: Color = Color::srgb(1.0, 1.0, 1.0);
const SELECT_COLOR: Color = Color::srgb(1.0, 0.92, 0.2);
const PLACING_COLOR: Color = Color::srgb(0.4, 1.0, 0.5);

/// Which parts of the region are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layers {
    /// The ground.
    pub terrain: bool,
    /// The water surfaces.
    pub water: bool,
    /// Footprints of capitals that are slices placed by hand.
    pub slices: bool,
    /// Footprints of capitals that are generated spawner slices.
    pub spawners: bool,
    /// Footprints of capitals that are plots.
    pub plots: bool,
    /// Names of the capitals near the camera.
    pub labels: bool,
    /// The meshes of the capitals near the camera.
    pub meshes: bool,
    /// The baked prop chunks near the camera.
    pub props: bool,
    /// The region's scattered trees, bushes and stones near the camera.
    pub nature: bool,
}

impl Default for Layers {
    fn default() -> Self {
        Self {
            terrain: true,
            water: true,
            slices: true,
            spawners: false,
            plots: false,
            labels: true,
            meshes: true,
            props: true,
            nature: true,
        }
    }
}

impl Layers {
    /// Whether a drawn part is on.
    pub fn part_on(&self, part: LayerPart) -> bool {
        match part {
            LayerPart::Terrain => self.terrain,
            LayerPart::Water => self.water,
            LayerPart::Slices => self.slices,
            LayerPart::Spawners => self.spawners,
            LayerPart::Plots => self.plots,
        }
    }

    /// Whether the capital's footprint is drawn.
    pub fn shows(&self, capital: &Capital) -> bool {
        match capital.kind() {
            CapitalKind::Slice => self.slices,
            CapitalKind::Spawner => self.spawners,
            CapitalKind::Plot => self.plots,
        }
    }
}

/// Something the panels or the command line ask the editor to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Index the game install at the folder.
    OpenGame(PathBuf),
    /// Show a region. `move_camera` puts the camera over it.
    LoadRegion {
        /// The level's name.
        level: String,
        /// The region's place in the level's grid.
        key: RegionKey,
        /// Whether the camera moves to the region.
        move_camera: bool,
    },
    /// Open the area folder over the game.
    OpenArea(PathBuf),
    /// Find the slices that the capitals of the shown level place, for the Add list.
    LoadPalette,
    /// Move the camera to look at a world point (game axes) from `distance` meters.
    FlyTo {
        /// The point to look at.
        target: [f32; 3],
        /// The camera's distance from it.
        distance: f32,
    },
}

/// The editor's state.
#[derive(Resource)]
pub struct Editor {
    /// The indexed game, once it is open.
    pub game: Option<Arc<GameData>>,
    /// The text of the game folder box.
    pub game_dir_input: String,
    /// What the editor is doing or did last.
    pub status: String,
    /// The last failure, shown until the next success.
    pub error: Option<String>,
    /// The level whose regions are listed.
    pub level: String,
    /// The region shown.
    pub region: Option<Arc<RegionData>>,
    /// The capitals of the region, as edited.
    pub scene: Scene,
    /// The selected capital while it follows the pointer.
    pub drag: Option<Drag>,
    /// Whether a number field of the selection panel is being dragged.
    pub field_drag: bool,
    /// The slice of the Add list that the next click places.
    pub placing: Option<PaletteEntry>,
    /// The slices of the Add list, with the level they are of.
    pub palette: Option<(String, Arc<Vec<PaletteEntry>>)>,
    /// The text of the Add list's search box.
    pub palette_filter: String,
    /// Whether the left panel shows the Add list in place of the capital list.
    pub add_list: bool,
    /// Whether the area window is open, and the text of its folder box.
    pub area_window: bool,
    pub area_input: String,
    /// What waits for the answer to "save the changes?".
    pub pending: Option<Pending>,
    /// Set to load another region or game although there are unsaved changes, once.
    pub discard: bool,
    /// Set to close the editor.
    pub quit: bool,
    /// Index of the selected capital in the region.
    pub selected: Option<usize>,
    /// Index of the capital under the pointer.
    pub hovered: Option<usize>,
    /// The ground point under the pointer, in world meters (game axes).
    pub cursor_ground: Option<[f32; 3]>,
    /// What is drawn.
    pub layers: Layers,
    /// Meters between drawn ground vertices.
    pub detail_step: usize,
    /// How far from the camera meshes are drawn, in meters.
    pub mesh_range: f32,
    /// The text of the capital search box.
    pub filter: String,
    /// Requests waiting for [`run_actions`].
    pub actions: Vec<Action>,
    /// What is remembered between runs.
    pub settings: Settings,
    /// A camera place asked for on the command line, used once: (eye, target) in game axes.
    pub start_camera: Option<([f32; 3], [f32; 3])>,
    /// Smoothed frame time in milliseconds.
    pub frame_ms: f32,
}

impl Editor {
    /// The state at start, before anything is loaded.
    pub fn new(settings: Settings, game_dir: Option<PathBuf>) -> Self {
        let game_dir = game_dir.or_else(|| settings.game_dir.clone());
        Self {
            game: None,
            game_dir_input: game_dir
                .as_ref()
                .map(|dir| dir.display().to_string())
                .unwrap_or_default(),
            status: "Choose the New World folder to begin.".to_owned(),
            error: None,
            level: settings
                .level
                .clone()
                .unwrap_or_else(|| DEFAULT_LEVEL.to_owned()),
            region: None,
            scene: Scene::default(),
            drag: None,
            field_drag: false,
            placing: None,
            palette: None,
            palette_filter: String::new(),
            add_list: false,
            area_window: false,
            area_input: settings
                .area_dir
                .as_ref()
                .map(|dir| dir.display().to_string())
                .unwrap_or_default(),
            pending: None,
            discard: false,
            quit: false,
            selected: None,
            hovered: None,
            cursor_ground: None,
            layers: Layers::default(),
            detail_step: 2,
            mesh_range: DEFAULT_MESH_RANGE_M,
            filter: String::new(),
            actions: game_dir.into_iter().map(Action::OpenGame).collect(),
            settings,
            start_camera: None,
            frame_ms: 0.0,
        }
    }
}

/// A region read and turned into drawable parts, off the main thread.
struct RegionBuild {
    data: RegionData,
    patches: Vec<(Mesh, Aabb)>,
    /// The game's picture of the ground, if it has one for the region.
    ground_picture: Option<GroundPicture>,
    water: Option<(Mesh, Aabb)>,
    outlines: Vec<(LayerPart, GizmoAsset)>,
    move_camera: bool,
}

/// Work running off the main thread.
#[derive(Resource, Default)]
pub struct Loading {
    index: Option<Task<Result<GameData, String>>>,
    region: Option<Task<Result<RegionBuild, String>>>,
    palette: Option<Task<(String, Vec<PaletteEntry>)>>,
}

impl Loading {
    /// Whether anything is being loaded.
    pub fn busy(&self) -> bool {
        self.index.is_some() || self.region.is_some()
    }

    /// Whether the Add list is being read.
    pub fn palette_busy(&self) -> bool {
        self.palette.is_some()
    }
}

/// The materials every region shares.
#[derive(Resource)]
pub struct SceneMaterials {
    terrain: Handle<StandardMaterial>,
    water: Handle<StandardMaterial>,
}

/// The parent of everything drawn for the loaded region; it stands on the region's south-west
/// corner, so its children hold small numbers.
#[derive(Component)]
pub struct RegionRoot;

/// The layer a drawn entity belongs to.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerPart {
    /// A ground patch.
    Terrain,
    /// The water surfaces.
    Water,
    /// The footprints of slices placed by hand.
    Slices,
    /// The footprints of generated spawner slices.
    Spawners,
    /// The footprints of plots.
    Plots,
}

/// The footprint lines of a layer, kept while the layer is hidden.
#[derive(Component)]
pub struct Lines(Handle<GizmoAsset>);

impl Lines {
    /// The lines of a drawing.
    pub fn new(handle: Handle<GizmoAsset>) -> Self {
        Self(handle)
    }

    /// The drawing.
    pub fn handle(&self) -> &Handle<GizmoAsset> {
        &self.0
    }

    /// The component that draws the lines.
    pub fn gizmo(&self) -> Gizmo {
        Gizmo {
            handle: self.0.clone(),
            line_config: GizmoLineConfig {
                width: 1.5,
                ..default()
            },
            depth_bias: -0.002,
        }
    }
}

/// A picture to save once a region is on screen, then quit: the editor's self-check.
#[derive(Resource)]
pub struct Shot {
    /// Where the picture goes.
    pub path: PathBuf,
    /// Frames drawn since the region appeared.
    pub frames: u32,
    /// Whether the picture has been asked for.
    pub taken: bool,
}

/// Creates the shared materials and the light.
pub fn setup_scene(mut commands: Commands, mut materials: ResMut<Assets<StandardMaterial>>) {
    commands.insert_resource(SceneMaterials {
        terrain: materials.add(StandardMaterial {
            // The ground's colors are chosen for a white surface in full sun; the light is
            // stronger than that, for the game's dark textures.
            base_color: Color::linear_rgb(GROUND_SHADE, GROUND_SHADE, GROUND_SHADE),
            perceptual_roughness: 0.95,
            reflectance: 0.15,
            ..default()
        }),
        water: materials.add(StandardMaterial {
            base_color: Color::srgba(0.04, 0.15, 0.25, 0.72),
            perceptual_roughness: 0.25,
            reflectance: 0.4,
            alpha_mode: AlphaMode::Blend,
            ..default()
        }),
    });
    commands.insert_resource(GlobalAmbientLight {
        color: Color::srgb(0.75, 0.85, 1.0),
        brightness: AMBIENT_BRIGHTNESS,
        ..default()
    });
    // A mid-afternoon sun from the south-west.
    commands.spawn((
        DirectionalLight {
            illuminance: SUN_ILLUMINANCE,
            shadow_maps_enabled: false,
            ..default()
        },
        Transform::from_xyz(-0.5, 1.0, 0.7).looking_at(Vec3::ZERO, Vec3::Y),
    ));
}

/// Makes the lines drawn each frame (hover and selection) show through the ground.
pub fn setup_gizmos(mut store: ResMut<GizmoConfigStore>) {
    let (config, _) = store.config_mut::<DefaultGizmoConfigGroup>();
    config.line.width = 3.0;
    config.depth_bias = -1.0;
}

/// Starts what the panels and the command line asked for.
pub fn run_actions(
    mut editor: ResMut<Editor>,
    mut loading: ResMut<Loading>,
    mut camera: Single<(&mut Transform, &mut FlyCamera), With<WorldCamera>>,
) {
    let editor = &mut *editor;
    let discard = std::mem::take(&mut editor.discard);
    for action in std::mem::take(&mut editor.actions) {
        // Loading another region or game drops the changes: ask first.
        let drops = matches!(action, Action::OpenGame(_) | Action::LoadRegion { .. });
        if drops && editor.scene.unsaved() && !discard {
            editor.pending = Some(Pending::Action(action));
            continue;
        }
        match action {
            Action::OpenGame(dir) => {
                editor.status = format!("Reading the paks of {} ...", dir.display());
                editor.error = None;
                loading.index = Some(AsyncComputeTaskPool::get().spawn(async move {
                    let started = std::time::Instant::now();
                    let game = GameData::open(&dir).map_err(|error| error.to_string());
                    info!("game index: {:.1} s", started.elapsed().as_secs_f32());
                    game
                }));
            }
            Action::LoadRegion {
                level,
                key,
                move_camera,
            } => {
                let Some(game) = editor.game.clone() else {
                    continue;
                };
                editor.status = format!("Loading {} of {level} ...", region_name(key));
                editor.level.clone_from(&level);
                let step = editor.detail_step;
                loading.region = Some(
                    AsyncComputeTaskPool::get()
                        .spawn(async move { build_region(&game, &level, key, step, move_camera) }),
                );
            }
            Action::OpenArea(dir) => {
                editor.open_area(&dir);
            }
            Action::LoadPalette => {
                let Some(game) = editor.game.clone() else {
                    continue;
                };
                let level = editor.level.clone();
                loading.palette = Some(AsyncComputeTaskPool::get().spawn(async move {
                    let started = std::time::Instant::now();
                    let palette = level_palette(&game, &level);
                    info!(
                        "slices placed in {level}: {} in {:.1} s",
                        palette.len(),
                        started.elapsed().as_secs_f32()
                    );
                    (level, palette)
                }));
            }
            Action::FlyTo { target, distance } => {
                let (transform, _) = &mut *camera;
                let target = to_engine(target);
                // From the south and above, looking north at the target.
                let eye = target + Vec3::new(0.0, distance * 0.65, distance * 0.76);
                **transform = Transform::from_translation(eye).looking_at(target, Vec3::Y);
            }
        }
    }
}

/// The slices that the capitals of a level place, read on every core.
fn level_palette(game: &GameData, level: &str) -> Vec<PaletteEntry> {
    let files: Vec<String> = game
        .levels
        .get(level)
        .map(|found| found.regions.keys().copied().collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .flat_map(|key| game.capital_files(level, key))
        .collect();
    let workers = std::thread::available_parallelism().map_or(4, |count| count.get());
    let parts = std::thread::scope(|scope| {
        let readers: Vec<_> =
            files
                .chunks(files.len().div_ceil(workers).max(1))
                .map(|some| {
                    scope.spawn(move || {
                        palette_of(some.iter().filter_map(|path| {
                            game.read(path).ok().map(|bytes| (path.clone(), bytes))
                        }))
                    })
                })
                .collect();
        readers
            .into_iter()
            .map(|reader| reader.join().expect("a capital file reader panicked"))
            .collect()
    });
    merge_palettes(parts)
}

/// Takes finished work: the game index, then a region.
pub fn finish_loading(
    mut commands: Commands,
    mut editor: ResMut<Editor>,
    mut loading: ResMut<Loading>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut gizmo_assets: ResMut<Assets<GizmoAsset>>,
    mut images: ResMut<Assets<Image>>,
    mut standard_materials: ResMut<Assets<StandardMaterial>>,
    materials: Res<SceneMaterials>,
    old_roots: Query<Entity, With<RegionRoot>>,
    mut camera: Single<&mut Transform, With<WorldCamera>>,
) {
    if let Some(result) = loading.index.as_mut().and_then(check_ready) {
        loading.index = None;
        match result {
            Ok(game) => game_opened(&mut editor, game),
            Err(error) => {
                editor.status = "The game could not be opened.".to_owned();
                editor.error = Some(error);
            }
        }
    }
    if let Some((level, palette)) = loading.palette.as_mut().and_then(check_ready) {
        loading.palette = None;
        editor.palette = Some((level, Arc::new(palette)));
    }
    let Some(result) = loading.region.as_mut().and_then(check_ready) else {
        return;
    };
    loading.region = None;
    let build = match result {
        Ok(build) => build,
        Err(error) => {
            editor.status = "The region could not be loaded.".to_owned();
            editor.error = Some(error);
            return;
        }
    };
    for root in &old_roots {
        commands.entity(root).despawn();
    }
    let data = Arc::new(build.data);
    // The ground's material: the game's picture of it, or the colors by height.
    let ground_material = match build.ground_picture {
        Some(GroundPicture { texture, tint }) => standard_materials.add(StandardMaterial {
            // The game multiplies the picture by this tint; alone it is far too bright.
            base_color: Color::linear_rgb(tint[0], tint[1], tint[2]),
            base_color_texture: Some(images.add(engine_image(texture, false))),
            perceptual_roughness: 0.95,
            reflectance: 0.15,
            ..default()
        }),
        None => materials.terrain.clone(),
    };
    let layers = editor.layers;
    let shown = |on: bool| {
        if on {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        }
    };
    commands
        .spawn((
            RegionRoot,
            Transform::from_xyz(data.origin[0], 0.0, -data.origin[1]),
            Visibility::default(),
        ))
        .with_children(|parent| {
            for (mesh, bounds) in build.patches {
                parent.spawn((
                    LayerPart::Terrain,
                    Mesh3d(meshes.add(mesh)),
                    MeshMaterial3d(ground_material.clone()),
                    bounds,
                    shown(layers.terrain),
                ));
            }
            if let Some((mesh, bounds)) = build.water {
                parent.spawn((
                    LayerPart::Water,
                    Mesh3d(meshes.add(mesh)),
                    MeshMaterial3d(materials.water.clone()),
                    bounds,
                    shown(layers.water),
                ));
            }
            for (part, asset) in build.outlines {
                let lines = Lines(gizmo_assets.add(asset));
                let mut entity = parent.spawn((part, Transform::default(), Visibility::default()));
                if layers.part_on(part) {
                    entity.insert(lines.gizmo());
                }
                entity.insert(lines);
            }
        });

    editor.status = format!(
        "{} of {}: {} capitals in {} files, ground {:.0} m to {:.0} m.",
        region_name(data.key),
        data.level,
        data.capitals.len(),
        data.capital_files.len(),
        data.terrain.min_height,
        data.terrain.max_height,
    );
    editor.error = (!data.problems.is_empty()).then(|| data.problems.join("\n"));
    editor.scene = Scene::new(data.capitals.clone(), data.capital_files.clone());
    editor.drag = None;
    editor.placing = None;
    editor.selected = None;
    editor.hovered = None;
    editor.settings.level = Some(data.level.clone());
    editor.settings.region = Some(data.key);
    if let Err(error) = editor.settings.save() {
        warn!("settings not saved: {error}");
    }
    if let Some((eye, target)) = editor.start_camera.take() {
        **camera =
            Transform::from_translation(to_engine(eye)).looking_at(to_engine(target), Vec3::Y);
    } else if build.move_camera {
        let distance = data.terrain.side_m() * 0.3;
        editor.actions.push(Action::FlyTo {
            target: data.center(),
            distance,
        });
    }
    editor.region = Some(data);
}

/// Stores the opened game and asks for the first region.
fn game_opened(editor: &mut Editor, game: GameData) {
    editor.status = format!("{} paks, {} files.", game.pak_count(), game.indexed_files(),);
    editor.error = None;
    editor.settings.game_dir = Some(game.game_dir.clone());
    let level = if game.levels.contains_key(&editor.level) {
        editor.level.clone()
    } else if game.levels.contains_key(DEFAULT_LEVEL) {
        DEFAULT_LEVEL.to_owned()
    } else {
        game.levels.keys().next().cloned().unwrap_or_default()
    };
    let wanted = editor.settings.region;
    let key = game.levels.get(&level).and_then(|found| {
        let has_ground = |key: &RegionKey| {
            found
                .regions
                .get(key)
                .is_some_and(|files| files.heightmap.is_some())
        };
        wanted
            .filter(|key| editor.settings.level.as_deref() == Some(&level) && has_ground(key))
            .or_else(|| first_region(found))
    });
    editor.level.clone_from(&level);
    if let Some(key) = key {
        editor.actions.push(Action::LoadRegion {
            level,
            key,
            move_camera: true,
        });
    }
    if let Some(dir) = editor.settings.area_dir.clone() {
        match crate::area::Area::open(&dir) {
            Ok(area) => {
                editor.status = format!(
                    "{} Area {}: {} files.",
                    editor.status,
                    area.name(),
                    area.len()
                );
                game.set_area(Some(area));
            }
            Err(error) => editor.error = Some(format!("The area could not be opened: {error}")),
        }
    }
    editor.palette = None;
    editor.game = Some(Arc::new(game));
}

/// The region of a level shown when none is asked for: the one with ground and the most capital
/// files, which is where there is most to see.
pub fn first_region(level: &crate::game_data::Level) -> Option<RegionKey> {
    level
        .regions
        .iter()
        .filter(|(_, files)| files.heightmap.is_some())
        .max_by_key(|(_, files)| files.capitals.len())
        .map(|(key, _)| *key)
}

/// Reads a region and builds its drawable parts.
fn build_region(
    game: &GameData,
    level: &str,
    key: RegionKey,
    step: usize,
    move_camera: bool,
) -> Result<RegionBuild, String> {
    let started = std::time::Instant::now();
    let data = load_region(game, level, key)?;
    let ground_picture = ground_texture(game, level, key).unwrap_or_else(|error| {
        warn!("ground picture not read: {error}");
        None
    });
    match &ground_picture {
        Some(GroundPicture { texture, tint }) => info!(
            "ground picture: {} x {} pixels, {:?}, tint {tint:?}",
            texture.width, texture.height, texture.format
        ),
        None => info!("the game has no ground picture for this region"),
    }
    let read_s = started.elapsed().as_secs_f32();
    let grid = PatchGrid {
        step,
        patch_m: PATCH_M,
    };
    let per_side = grid.patches_per_side(data.terrain.size);
    let mut patches = Vec::with_capacity(per_side * per_side);
    for patch_y in 0..per_side {
        for patch_x in 0..per_side {
            let patch = build_patch(&data.terrain, grid, patch_x, patch_y, data.sea);
            if !patch.indices.is_empty() {
                patches.push(patch_mesh(patch, ground_picture.is_none()));
            }
        }
    }
    let water = water_mesh(&data.water);
    let ground_s = started.elapsed().as_secs_f32();
    let outlines = outline_assets(&data, &data.capitals);
    info!(
        "region {}: files {read_s:.2} s, ground and water {:.2} s, footprints {:.2} s",
        region_name(key),
        ground_s - read_s,
        started.elapsed().as_secs_f32() - ground_s,
    );
    Ok(RegionBuild {
        data,
        patches,
        ground_picture,
        water,
        outlines,
        move_camera,
    })
}

/// The footprints and marker lines of the capitals, one drawing for each kind of capital.
pub fn outline_assets(data: &RegionData, capitals: &[Capital]) -> Vec<(LayerPart, GizmoAsset)> {
    let mut outlines = vec![
        (LayerPart::Slices, GizmoAsset::new()),
        (LayerPart::Spawners, GizmoAsset::new()),
        (LayerPart::Plots, GizmoAsset::new()),
    ];
    for capital in capitals.iter().filter(|capital| !capital.deleted) {
        let (slot, color) = match capital.kind() {
            CapitalKind::Slice => (0, SLICE_COLOR),
            CapitalKind::Spawner => (1, SPAWNER_COLOR),
            CapitalKind::Plot => (2, PLOT_COLOR),
        };
        let lines = &mut outlines[slot].1;
        let [local_x, local_y] = data.to_local(capital.position[0], capital.position[1]);
        let ground = data.terrain.height_at(local_x, local_y);
        let outline = outline_points(data, capital);
        if !outline.is_empty() {
            lines.lineloop(outline, color);
        }
        let top = capital.position[2].max(ground) + MARKER_ABOVE_M;
        lines.line(
            Vec3::new(local_x, ground, -local_y),
            Vec3::new(local_x, top, -local_y),
            color,
        );
    }
    outlines
}

/// A capital's footprint laid on the ground, as engine points under the region's root.
fn outline_points(data: &RegionData, capital: &Capital) -> Vec<Vec3> {
    capital
        .outline(OUTLINE_SPACING_M)
        .into_iter()
        .map(|[x, y]| {
            let [local_x, local_y] = data.to_local(x, y);
            let ground = data.terrain.height_at(local_x, local_y);
            Vec3::new(local_x, ground + OUTLINE_LIFT_M, -local_y)
        })
        .collect()
}

/// The mesh of one ground patch in the engine's axes, with its bounds. `colored` gives it the
/// colors by height; a ground with a picture has none.
fn patch_mesh(patch: TerrainPatch, colored: bool) -> (Mesh, Aabb) {
    let positions: Vec<[f32; 3]> = patch
        .positions
        .iter()
        .map(|&[x, y, z]| [x, z, -y])
        .collect();
    let normals: Vec<[f32; 3]> = patch.normals.iter().map(|&[x, y, z]| [x, z, -y]).collect();
    let bounds = bounds_of(&positions);
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, patch.uvs)
    .with_inserted_indices(Indices::U32(patch.indices));
    if colored {
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, patch.colors);
    }
    (mesh, bounds)
}

/// One mesh of every water square of the region, in the engine's axes.
fn water_mesh(squares: &[WaterSquare]) -> Option<(Mesh, Aabb)> {
    if squares.is_empty() {
        return None;
    }
    let mut positions = Vec::with_capacity(squares.len() * 4);
    let mut indices = Vec::with_capacity(squares.len() * 6);
    for square in squares {
        let first = positions.len() as u32;
        let height = square.height + WATER_LIFT_M;
        let (west, south) = (square.x, square.y);
        let (east, north) = (west + square.size, south + square.size);
        positions.extend([
            [west, height, -south],
            [east, height, -south],
            [east, height, -north],
            [west, height, -north],
        ]);
        indices.extend([first, first + 1, first + 2, first, first + 2, first + 3]);
    }
    let bounds = bounds_of(&positions);
    let normals = vec![[0.0, 1.0, 0.0]; positions.len()];
    let uvs = vec![[0.0, 0.0]; positions.len()];
    let mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_indices(Indices::U32(indices));
    Some((mesh, bounds))
}

/// The box around the points.
fn bounds_of(positions: &[[f32; 3]]) -> Aabb {
    let (low, high) = positions.iter().fold(
        (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
        |(low, high), &point| (low.min(Vec3::from(point)), high.max(Vec3::from(point))),
    );
    Aabb::from_min_max(low, high)
}

/// Shows and hides the drawn parts when the layer boxes change.
pub fn apply_layers(
    editor: Res<Editor>,
    mut last: Local<Option<Layers>>,
    mut commands: Commands,
    mut parts: Query<(Entity, &LayerPart, &mut Visibility, Option<&Lines>)>,
) {
    if *last == Some(editor.layers) {
        return;
    }
    *last = Some(editor.layers);
    for (entity, part, mut visibility, lines) in &mut parts {
        let on = editor.layers.part_on(*part);
        // Kept line drawings ignore visibility: they are shown by having the component.
        if let Some(lines) = lines {
            if on {
                commands.entity(entity).insert(lines.gizmo());
            } else {
                commands.entity(entity).remove::<Gizmo>();
            }
        }
        *visibility = if on {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
    }
}

/// Draws the hovered and the selected capital over everything else.
pub fn draw_marks(editor: Res<Editor>, mut gizmos: Gizmos) {
    let Some(data) = &editor.region else {
        return;
    };
    let mark = |gizmos: &mut Gizmos, capital: &Capital, color: Color| {
        let [x, y, z] = capital.position;
        let ground = data.ground_at(x, y);
        let outline: Vec<Vec3> = capital
            .outline(OUTLINE_SPACING_M)
            .into_iter()
            .map(|[x, y]| to_engine([x, y, data.ground_at(x, y) + OUTLINE_LIFT_M]))
            .collect();
        if !outline.is_empty() {
            gizmos.lineloop(outline, color);
        }
        gizmos.line(
            to_engine([x, y, ground]),
            to_engine([x, y, z.max(ground) + MARKER_ABOVE_M]),
            color,
        );
        // The capital's own forward (its y axis), from its point.
        let (sin, cos) = capital.yaw().sin_cos();
        let reach = capital
            .footprint
            .as_ref()
            .map_or(3.0, |footprint| footprint.reach().clamp(2.0, 30.0));
        gizmos.line(
            to_engine([x, y, z]),
            to_engine([x - sin * reach, y + cos * reach, z]),
            color,
        );
    };
    if let Some(hovered) = editor
        .hovered
        .filter(|hovered| Some(*hovered) != editor.selected)
        && let Some(capital) = editor.scene.get(hovered)
    {
        mark(&mut gizmos, capital, HOVER_COLOR);
    }
    if let Some(capital) = editor.selected.and_then(|index| editor.scene.get(index)) {
        mark(&mut gizmos, capital, SELECT_COLOR);
    }
    // The slice being placed, where a click would put it.
    if let (Some(entry), Some([x, y, z])) = (&editor.placing, editor.cursor_ground) {
        let ghost = Capital {
            position: [x, y, z],
            rotation: [0.0, 0.0, 0.0, 1.0],
            ..entry.sample.clone()
        };
        mark(&mut gizmos, &ghost, PLACING_COLOR);
    }
}

/// Saves the self-check picture once a region has been on screen for a while, then quits.
pub fn take_shot(
    mut commands: Commands,
    shot: Option<ResMut<Shot>>,
    editor: Res<Editor>,
    loading: Res<Loading>,
    models: Res<crate::models::Models>,
    script: Option<Res<Script>>,
    mut exit: MessageWriter<AppExit>,
) {
    use bevy::render::view::screenshot::{Screenshot, save_to_disk};
    /// Frames to draw before the picture, so the meshes and lines are on the graphics card.
    const SETTLE_FRAMES: u32 = 90;
    /// Frames to wait for the picture file before giving up.
    const GIVE_UP_FRAMES: u32 = 1200;
    let Some(mut shot) = shot else {
        return;
    };
    if editor.game.is_none() && !loading.busy() && editor.error.is_some() {
        error!(
            "no picture: {}",
            editor.error.as_deref().unwrap_or_default()
        );
        exit.write(AppExit::error());
        return;
    }
    if let Some(script) = &script {
        if let Some(failure) = &script.failed {
            error!("no picture: {failure}");
            exit.write(AppExit::error());
            return;
        }
        if !script.done() {
            return;
        }
    }
    if editor.region.is_none() || loading.busy() || models.busy() {
        return;
    }
    shot.frames += 1;
    if !shot.taken && shot.frames >= SETTLE_FRAMES {
        shot.taken = true;
        let counts = models.counts;
        info!(
            "at the picture: {} of {} meshes drawn in {} cells, {} files failed, {:.1} ms a frame",
            counts.drawn, counts.placed, counts.cells, counts.failed, editor.frame_ms
        );
        commands
            .spawn(Screenshot::primary_window())
            .observe(save_to_disk(shot.path.clone()));
    } else if shot.taken && shot.path.exists() && shot.frames >= SETTLE_FRAMES + 20 {
        info!("picture saved to {}", shot.path.display());
        exit.write(AppExit::Success);
    } else if shot.frames > GIVE_UP_FRAMES {
        error!("the picture was not written");
        exit.write(AppExit::error());
    }
}
