// SPDX-License-Identifier: AGPL-3.0-or-later
//! The ProjectNP map editor: a 3D view of the New World levels, read from the game's own files.

// Systems take one parameter per thing they touch, and queries spell out their filters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

mod app;
mod area;
mod camera;
mod capitals;
mod catalog;
mod commands;
mod distribution;
mod edit;
mod game_data;
mod ground;
mod material;
mod mesh;
mod models;
mod pak_dir;
mod region;
mod scene;
mod script;
mod settings;
mod slice;
mod slice_data;
mod terrain;
mod texture;
mod ui;
mod view;
mod water;

use std::path::PathBuf;
use std::process::ExitCode;

use bevy::prelude::*;
use bevy::window::WindowResolution;
use bevy_egui::{EguiGlobalSettings, EguiPlugin, EguiPrimaryContextPass};

use crate::app::{Editor, Loading, Shot};
use crate::commands::Command;
use crate::edit::StandIn;
use crate::script::{Script, Step, parse_steps};
use crate::settings::Settings;
use crate::view::ViewArea;

/// The environment variable that names the New World folder.
const GAME_DIR_VARIABLE: &str = "NW_GAME_DIR";
/// The window's size at start, in pixels.
const WINDOW_SIZE: (u32, u32) = (1600, 900);

const USAGE: &str = "\
np-editor: the ProjectNP map editor

Usage: np-editor [options]

  --game-dir <folder>     The New World folder (default: $NW_GAME_DIR, then the folder used last)
  --level <name>          The level to show (default: the one shown last)
  --region <x>,<y>        The region to show, by its place in the level's grid
  --camera <x>,<y>,<z>    Where the camera starts, in world meters (needs --look-at)
  --look-at <x>,<y>,<z>   The point the camera starts looking at
  --screenshot <file>     Save a picture of the first region shown, then quit
  --click <x>,<y>         Act as a pointer that clicks at this window point (the same as the
                          step click x,y before the steps of --do)
  --area <folder>         The area folder to edit: changed and new files are saved there
                          (default: the one used last)
  --do <steps>            Run edit steps once the region is shown, separated by semicolons:
                          select <text>, move <e>,<n>,<up>, moveto <x>,<y>, turn <degrees>,
                          scale <factor>, duplicate, delete, add <slice> <x>,<y>, undo, redo,
                          save, pak <file>, click <x>,<y>, drag <x>,<y> <x>,<y>, dragto <x>,<y>,
                          region <x>,<y>, answer save|discard|cancel, show add|capitals|area, quit
  --mesh-range <meters>   How far from the camera meshes are drawn (100 to 2000)
  --hide <layers>         Start with these layers off, by comma: ground, water, meshes, props,
                          nature, slices, names
  --list-levels           Print the levels of the game and their regions, then quit
  --find <text>           Print the game files whose path holds this text, then quit
  --extract <path>        Write one game file to the file given with --to, then quit
  --to <file>             Where --extract writes
  --slice-info <slice>    Print the meshes a slice shows, then quit
  --mesh-info <mesh>      Print what a mesh file holds, then quit
  --mesh-survey <text>    Read every mesh whose path holds this text and print what fails
  --stream-dump <path>    Print the element tree of a slice or another ObjectStream file
  --meshes-near <x>,<y>,<r>  With --level and --region: print the meshes placed within r meters
  --help                  Show this text
  --region-info           With --level and --region: print what the region's distribution and
                          chunk lists place, then quit

In the 3D view: hold the right mouse button to look, W A S D to move, Q and E for down and up,
Shift for fast, Alt for slow, the wheel or + and - for speed. Click a footprint to select its
capital;
drag the selected capital to move it. [ and ] turn it, the arrow keys and Page Up and Page
Down nudge it (Shift for more, Alt for less), Delete deletes it, Ctrl+D copies it. Ctrl+Z and
Ctrl+Y undo and redo, Ctrl+S saves into the area folder.";

/// What the command line asks for.
#[derive(Debug, Default, PartialEq)]
struct Options {
    game_dir: Option<PathBuf>,
    level: Option<String>,
    region: Option<(i32, i32)>,
    camera: Option<[f32; 3]>,
    look_at: Option<[f32; 3]>,
    screenshot: Option<PathBuf>,
    click: Option<[f32; 2]>,
    area: Option<PathBuf>,
    steps: Vec<Step>,
    mesh_range: Option<f32>,
    hide: Vec<String>,
    command: Option<Command>,
    near: Option<[f32; 3]>,
    region_info: bool,
    extract: Option<String>,
    to: Option<PathBuf>,
    help: bool,
}

/// Numbers separated by commas, exactly `N` of them.
fn numbers<T: std::str::FromStr + Copy + Default, const N: usize>(text: &str) -> Option<[T; N]> {
    let mut parsed = [T::default(); N];
    let mut parts = text.split(',');
    for slot in &mut parsed {
        *slot = parts.next()?.trim().parse().ok()?;
    }
    parts.next().is_none().then_some(parsed)
}

fn parse_options(arguments: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut options = Options::default();
    let mut arguments = arguments;
    while let Some(name) = arguments.next() {
        if name == "--help" || name == "-h" {
            options.help = true;
            continue;
        }
        if name == "--region-info" {
            options.region_info = true;
            continue;
        }
        if name == "--list-levels" {
            options.command = Some(Command::ListLevels);
            continue;
        }
        let value = arguments
            .next()
            .ok_or_else(|| format!("{name} needs a value"))?;
        let bad = || format!("{name}: cannot read {value:?}");
        match name.as_str() {
            "--game-dir" => options.game_dir = Some(PathBuf::from(&value)),
            "--level" => options.level = Some(value.to_lowercase()),
            "--region" => {
                options.region = Some(
                    numbers::<i32, 2>(&value)
                        .map(|[x, y]| (x, y))
                        .ok_or_else(bad)?,
                );
            }
            "--camera" => options.camera = Some(numbers::<f32, 3>(&value).ok_or_else(bad)?),
            "--look-at" => options.look_at = Some(numbers::<f32, 3>(&value).ok_or_else(bad)?),
            "--screenshot" => options.screenshot = Some(PathBuf::from(&value)),
            "--click" => options.click = Some(numbers::<f32, 2>(&value).ok_or_else(bad)?),
            "--area" => options.area = Some(PathBuf::from(&value)),
            "--do" => {
                options.steps = parse_steps(&value).map_err(|error| format!("{name}: {error}"))?
            }
            "--mesh-range" => options.mesh_range = Some(value.parse().map_err(|_| bad())?),
            "--hide" => options.hide = value.split(',').map(str::to_owned).collect(),
            "--find" => options.command = Some(Command::Find(value)),
            "--slice-info" => options.command = Some(Command::SliceInfo(value)),
            "--mesh-info" => options.command = Some(Command::MeshInfo(value)),
            "--mesh-survey" => options.command = Some(Command::MeshSurvey(value)),
            "--stream-dump" => options.command = Some(Command::StreamDump(value)),
            "--meshes-near" => options.near = Some(numbers::<f32, 3>(&value).ok_or_else(bad)?),
            "--extract" => options.extract = Some(value),
            "--to" => options.to = Some(PathBuf::from(&value)),
            _ => return Err(format!("unknown option {name}")),
        }
    }
    if options.camera.is_some() != options.look_at.is_some() {
        return Err("--camera and --look-at go together".to_owned());
    }
    if options.extract.is_some() != options.to.is_some() {
        return Err("--extract and --to go together".to_owned());
    }
    Ok(options)
}

fn main() -> ExitCode {
    let options = match parse_options(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}\n\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    if options.help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }

    let mut settings = Settings::load();
    if let Some(level) = options.level {
        if settings.level.as_deref() != Some(&level) {
            settings.region = None;
        }
        settings.level = Some(level);
    }
    if options.region.is_some() {
        settings.region = options.region;
    }
    if let Some(area) = options.area {
        // Kept whole: the editor may be started from another folder next time.
        settings.area_dir = Some(std::path::absolute(&area).unwrap_or(area));
    }
    let game_dir = options
        .game_dir
        .or_else(|| std::env::var_os(GAME_DIR_VARIABLE).map(PathBuf::from));
    let info = options
        .region_info
        .then(|| {
            Some(Command::RegionInfo(
                settings.level.clone()?,
                settings.region?,
            ))
        })
        .flatten();
    let near = options.near.and_then(|at| {
        Some(Command::MeshesNear(
            settings.level.clone()?,
            settings.region?,
            at,
        ))
    });
    let command = options.command.or(near).or(info).or_else(|| {
        options
            .extract
            .zip(options.to)
            .map(|(path, to)| Command::Extract(path, to))
    });
    if let Some(command) = command {
        return commands::run(game_dir.or_else(|| settings.game_dir.clone()), &command);
    }
    let mut editor = Editor::new(settings, game_dir);
    for layer in &options.hide {
        match layer.as_str() {
            "ground" => editor.layers.terrain = false,
            "water" => editor.layers.water = false,
            "meshes" => editor.layers.meshes = false,
            "props" => editor.layers.props = false,
            "nature" => editor.layers.nature = false,
            "slices" => editor.layers.slices = false,
            "names" => editor.layers.labels = false,
            other => {
                eprintln!("--hide: no layer named {other:?}");
                return ExitCode::FAILURE;
            }
        }
    }
    if let Some(range) = options.mesh_range {
        editor.mesh_range = range.clamp(app::MESH_RANGE_LIMITS_M.0, app::MESH_RANGE_LIMITS_M.1);
    }
    editor.start_camera = options.camera.zip(options.look_at);

    let mut app = App::new();
    app.add_plugins(DefaultPlugins.set(WindowPlugin {
        primary_window: Some(Window {
            title: "ProjectNP Map Editor".to_owned(),
            resolution: WindowResolution::new(WINDOW_SIZE.0, WINDOW_SIZE.1),
            ..default()
        }),
        // The editor closes its window itself, after asking about unsaved changes.
        close_when_requested: false,
        ..default()
    }))
    .add_plugins(EguiPlugin::default())
    .insert_resource(editor)
    .init_resource::<Loading>()
    .init_resource::<models::Models>()
    .init_resource::<ViewArea>()
    .init_resource::<StandIn>()
    .add_systems(
        Startup,
        (
            disable_automatic_panel_camera,
            camera::setup_cameras,
            app::setup_scene,
            app::setup_gizmos,
        ),
    )
    .add_systems(
        Update,
        (
            app::run_actions,
            app::finish_loading,
            script::run_script,
            camera::fly,
            camera::remember_speed,
            edit::pointer_work,
            edit::edit_keys,
            models::stream_models,
            edit::refresh_outlines,
            app::draw_marks,
            app::apply_layers,
            edit::close_guard,
            app::take_shot,
        )
            .chain(),
    )
    .add_systems(EguiPrimaryContextPass, ui::panels);
    let mut steps = options.steps;
    if let Some(at) = options.click {
        steps.insert(0, Step::Click(at));
    }
    if !steps.is_empty() {
        app.insert_resource(Script::new(steps));
    }
    if let Some(path) = options.screenshot {
        app.insert_resource(Shot {
            path,
            frames: 0,
            taken: false,
        });
    }
    match app.run() {
        AppExit::Success => ExitCode::SUCCESS,
        AppExit::Error(_) => ExitCode::FAILURE,
    }
}

/// The panels draw through a camera of their own (see `camera::setup_cameras`).
fn disable_automatic_panel_camera(mut settings: ResMut<EguiGlobalSettings>) {
    settings.auto_create_primary_context = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(arguments: &[&str]) -> Result<Options, String> {
        parse_options(arguments.iter().map(|argument| (*argument).to_owned()))
    }

    #[test]
    fn options_read_their_values() {
        let read = options(&[
            "--level",
            "NewWorld_VitaeEterna",
            "--region",
            "4,1",
            "--camera",
            "9293, 3100, 140.5",
            "--look-at",
            "9293,3154,91",
        ])
        .expect("options");
        assert_eq!(read.level.as_deref(), Some("newworld_vitaeeterna"));
        assert_eq!(read.region, Some((4, 1)));
        assert_eq!(read.camera, Some([9293.0, 3100.0, 140.5]));
        assert_eq!(read.look_at, Some([9293.0, 3154.0, 91.0]));
    }

    #[test]
    fn bad_options_are_refused() {
        assert!(options(&["--region", "4"]).is_err());
        assert!(options(&["--region", "4,1,2"]).is_err());
        assert!(options(&["--camera", "1,2,3"]).is_err());
        assert!(options(&["--level"]).is_err());
        assert!(options(&["--speed", "3"]).is_err());
        assert!(options(&["--help"]).expect("help").help);
    }
}
