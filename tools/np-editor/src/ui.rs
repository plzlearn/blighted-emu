// SPDX-License-Identifier: AGPL-3.0-or-later
//! The panels around the 3D view: the level and region pickers, the layer boxes, the capital
//! list, the selected capital, and the status line. The panels also decide which part of the
//! window the 3D view gets.

use std::path::PathBuf;
use std::sync::Arc;

use bevy::camera::Viewport;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use bevy_egui::{EguiContext, EguiContexts, egui};

use crate::app::{Action, DETAIL_STEPS, Editor, Loading, MESH_RANGE_LIMITS_M, first_region};
use crate::camera::{FlyCamera, WorldCamera};
use crate::capitals::{Capital, CapitalKind, Footprint};
use crate::edit::Answer;
use crate::game_data::region_name;
use crate::models::Models;
use crate::region::RegionData;
use crate::scene::{PaletteEntry, scaled, turned};
use crate::view::{Lens, ViewArea, to_engine, to_game};

/// How far from the camera capital names are drawn, in meters.
const LABEL_RANGE_M: f32 = 260.0;
/// Most capital names drawn at once.
const MAX_LABELS: usize = 40;
/// How far above its capital a name is drawn, in meters.
const LABEL_LIFT_M: f32 = 4.5;
/// The camera's distance when it flies to a capital with no footprint, in meters.
const FLY_TO_DISTANCE_M: f32 = 40.0;
/// Width of the left panel at start, in points.
const LEFT_PANEL_WIDTH: f32 = 310.0;
/// Width of the selection panel at start, in points.
const RIGHT_PANEL_WIDTH: f32 = 300.0;

const SLICE_TEXT: egui::Color32 = egui::Color32::from_rgb(150, 235, 255);
const SPAWNER_TEXT: egui::Color32 = egui::Color32::from_rgb(170, 245, 150);
const PLOT_TEXT: egui::Color32 = egui::Color32::from_rgb(255, 190, 110);
const ERROR_TEXT: egui::Color32 = egui::Color32::from_rgb(255, 120, 110);
const EDITED_TEXT: egui::Color32 = egui::Color32::from_rgb(255, 225, 90);

/// The capitals that match the search box, kept until the box or the region changes.
#[derive(Default)]
pub struct FilterCache {
    filter: String,
    region: usize,
    revision: u64,
    layers: Option<crate::app::Layers>,
    matches: Vec<usize>,
}

impl FilterCache {
    fn refresh(&mut self, editor: &Editor, data: &Arc<RegionData>) {
        let region = Arc::as_ptr(data) as usize;
        let layers = editor.layers;
        let revision = editor.scene.revision;
        if self.region == region
            && self.revision == revision
            && self.filter == editor.filter
            && self.layers == Some(layers)
        {
            return;
        }
        let needle = editor.filter.trim().to_lowercase();
        self.matches = editor
            .scene
            .capitals
            .iter()
            .enumerate()
            .filter(|(index, capital)| {
                !capital.deleted
                    && layers.shows(capital)
                    && (needle.is_empty() || editor.scene.search_text[*index].contains(&needle))
            })
            .map(|(index, _)| index)
            .collect();
        self.filter.clone_from(&editor.filter);
        self.region = region;
        self.revision = revision;
        self.layers = Some(layers);
    }
}

/// The distance to fly to a capital from: enough to see its whole footprint.
fn fly_distance(capital: &Capital) -> f32 {
    capital
        .footprint
        .as_ref()
        .map_or(FLY_TO_DISTANCE_M, |footprint| {
            (footprint.reach() * 3.0).max(FLY_TO_DISTANCE_M)
        })
}

/// The chat command that takes a game master to a point.
fn teleport_command(point: [f32; 3]) -> String {
    format!("!tp {:.1} {:.1} {:.1}", point[0], point[1], point[2] + 1.0)
}

/// Draws the panels and gives the rest of the window to the 3D view.
pub fn panels(
    mut contexts: EguiContexts,
    mut editor: ResMut<Editor>,
    mut area: ResMut<ViewArea>,
    loading: Res<Loading>,
    models: Res<Models>,
    mut camera: Single<
        (&mut Camera, &Transform, &Projection, &FlyCamera),
        (With<WorldCamera>, Without<EguiContext>),
    >,
    window: Single<&Window, With<PrimaryWindow>>,
    mut cache: Local<FilterCache>,
) -> Result {
    let ctx = contexts.ctx_mut()?;
    let editor = &mut *editor;
    let whole = ctx.viewport_rect();
    let mut root = egui::Ui::new(
        ctx.clone(),
        "np-editor".into(),
        egui::UiBuilder::new()
            .layer_id(egui::LayerId::background())
            .max_rect(whole),
    );

    let top = egui::Panel::top("top")
        .show(&mut root, |ui| {
            top_bar(ui, editor, loading.busy() || models.busy())
        })
        .response
        .rect;
    let (transform, fly) = (*camera.1, *camera.3);
    let bottom = egui::Panel::bottom("status")
        .show(&mut root, |ui| status_line(ui, editor, &transform, &fly))
        .response
        .rect;
    let left = egui::Panel::left("left")
        .default_size(LEFT_PANEL_WIDTH)
        .min_size(LEFT_PANEL_WIDTH)
        .show(&mut root, |ui| {
            left_panel(ui, editor, &models, &mut cache, loading.palette_busy())
        })
        .response
        .rect;
    // The selection panel is always there: a panel that came and went with the selection would
    // move the 3D view sideways at every click.
    let right_edge = egui::Panel::right("selection")
        .default_size(RIGHT_PANEL_WIDTH)
        .min_size(RIGHT_PANEL_WIDTH)
        .show(&mut root, |ui| selection_panel(ui, editor))
        .response
        .rect
        .left();
    let view = egui::Rect::from_min_max(
        egui::pos2(left.right(), top.bottom()),
        egui::pos2(
            right_edge.max(left.right() + 1.0),
            bottom.top().max(top.bottom() + 1.0),
        ),
    );

    if editor.game.is_none() && !loading.busy() {
        open_game_window(ctx, editor);
    } else if editor.pending.is_some() {
        pending_window(ctx, editor);
    } else if editor.area_window {
        area_window(ctx, editor);
    }

    // The 3D view fills what the panels left.
    area.min = Vec2::new(view.min.x, view.min.y);
    area.size = Vec2::new(view.width(), view.height());
    let pointer = ctx.pointer_latest_pos();
    area.pointer_free = pointer.is_some_and(|point| {
        view.contains(point)
            && ctx
                .layer_id_at(point)
                .is_none_or(|layer| layer == egui::LayerId::background())
    });
    area.keyboard_free = !ctx.egui_wants_keyboard_input();
    let scale = window.scale_factor();
    let window_size = UVec2::new(window.physical_width(), window.physical_height());
    if window_size.x > 1 && window_size.y > 1 {
        let position = (area.min * scale).as_uvec2().min(window_size - UVec2::ONE);
        let size = (area.size * scale)
            .as_uvec2()
            .min(window_size - position)
            .max(UVec2::ONE);
        let wanted = Viewport {
            physical_position: position,
            physical_size: size,
            ..default()
        };
        let unchanged = camera.0.viewport.as_ref().is_some_and(|current| {
            current.physical_position == position && current.physical_size == size
        });
        if !unchanged {
            camera.0.viewport = Some(wanted);
        }
    }

    if editor.layers.labels
        && let (Some(_), Projection::Perspective(perspective)) = (&editor.region, camera.2)
    {
        let lens = Lens {
            transform,
            fov: perspective.fov,
        };
        let painter = ctx
            .layer_painter(egui::LayerId::background())
            .with_clip_rect(view);
        draw_labels(&painter, editor, &lens, &area);
    }
    Ok(())
}

/// The level picker and the game folder.
fn top_bar(ui: &mut egui::Ui, editor: &mut Editor, busy: bool) {
    ui.horizontal(|ui| {
        ui.strong("ProjectNP Map Editor");
        ui.separator();
        let Some(game) = editor.game.clone() else {
            ui.weak("no game open");
            return;
        };
        ui.label("Level");
        let mut chosen = None;
        egui::ComboBox::from_id_salt("level")
            .selected_text(editor.level.as_str())
            .width(260.0)
            .height(500.0)
            .show_ui(ui, |ui| {
                for (name, level) in &game.levels {
                    let regions = level
                        .regions
                        .values()
                        .filter(|files| files.heightmap.is_some())
                        .count();
                    if regions == 0 {
                        continue;
                    }
                    let text = format!("{name}  ({regions})");
                    if ui.selectable_label(*name == editor.level, text).clicked() {
                        chosen = Some(name.clone());
                    }
                }
            });
        if let Some(level) = chosen
            && level != editor.level
            && let Some(key) = game.levels.get(&level).and_then(first_region)
        {
            editor.actions.push(Action::LoadRegion {
                level,
                key,
                move_camera: true,
            });
        }
        if busy {
            ui.spinner();
        }
        ui.separator();
        let (can_undo, can_redo) = editor.scene.can_undo();
        if ui
            .add_enabled(can_undo, egui::Button::new("Undo"))
            .on_hover_text("Ctrl+Z")
            .clicked()
        {
            editor.undo();
        }
        if ui
            .add_enabled(can_redo, egui::Button::new("Redo"))
            .on_hover_text("Ctrl+Y")
            .clicked()
        {
            editor.redo();
        }
        let unsaved = editor.scene.unsaved();
        let save = if unsaved { "Save *" } else { "Save" };
        if ui
            .add_enabled(unsaved, egui::Button::new(save))
            .on_hover_text("Ctrl+S: writes the changed capital files into the area folder")
            .clicked()
        {
            editor.save();
        }
        ui.separator();
        let area = game.area(|area| (area.name(), area.pak_name()));
        let name = area
            .as_ref()
            .map_or("Area: none".to_owned(), |(name, _)| format!("Area: {name}"));
        if ui
            .button(name)
            .on_hover_text("The folder that takes the changed and new files")
            .clicked()
        {
            editor.area_window = true;
        }
        let pack = area.as_ref().map_or(String::new(), |(_, pak)| {
            format!("Saves, then writes {pak} into the game's assets folder")
        });
        if ui
            .add_enabled(area.is_some(), egui::Button::new("Pack"))
            .on_hover_text(pack)
            .clicked()
        {
            editor.build_pak(None);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.weak(game.game_dir.display().to_string());
        });
    });
}

/// The pointer's ground point, the camera, and what the editor did last.
fn status_line(ui: &mut egui::Ui, editor: &Editor, transform: &Transform, fly: &FlyCamera) {
    ui.horizontal(|ui| {
        match editor.cursor_ground {
            Some([x, y, z]) => ui.monospace(format!("ground {x:8.1} {y:8.1} {z:7.1}")),
            None => ui.monospace("ground        -        -       -"),
        };
        ui.separator();
        let [x, y, z] = to_game(transform.translation);
        ui.monospace(format!("camera {x:8.1} {y:8.1} {z:7.1}"));
        ui.separator();
        ui.monospace(format!("{:5.0} m/s", fly.speed))
            .on_hover_text("The camera's speed. The wheel, and the + and - keys, change it.");
        ui.separator();
        if editor.frame_ms > 0.0 {
            ui.monospace(format!("{:4.0} fps", 1000.0 / editor.frame_ms));
            ui.separator();
        }
        if let Some(capital) = editor.hovered.and_then(|hovered| editor.scene.get(hovered)) {
            ui.colored_label(name_color(capital), capital.short_name());
            ui.separator();
        }
        ui.label(&editor.status);
        if let Some(error) = &editor.error {
            ui.colored_label(ERROR_TEXT, error.lines().next().unwrap_or_default())
                .on_hover_text(error.as_str());
        }
    });
}

fn name_color(capital: &Capital) -> egui::Color32 {
    match capital.kind() {
        CapitalKind::Slice => SLICE_TEXT,
        CapitalKind::Spawner => SPAWNER_TEXT,
        CapitalKind::Plot => PLOT_TEXT,
    }
}

/// The region grid, the layer boxes and the capital list.
fn left_panel(
    ui: &mut egui::Ui,
    editor: &mut Editor,
    models: &Models,
    cache: &mut FilterCache,
    palette_busy: bool,
) {
    let Some(game) = editor.game.clone() else {
        ui.weak("Open the game to see its levels.");
        return;
    };
    ui.add_space(4.0);
    ui.strong("Regions");
    let current = editor
        .region
        .as_ref()
        .filter(|data| data.level == editor.level)
        .map(|data| data.key);
    if let Some(level) = game.levels.get(&editor.level)
        && let Some((west, south, east, north)) = level.bounds()
    {
        egui::ScrollArea::horizontal()
            .id_salt("regions")
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                // North at the top, as on a map.
                for y in (south..=north).rev() {
                    ui.horizontal(|ui| {
                        for x in west..=east {
                            let files = level.regions.get(&(x, y));
                            let has_ground = files.is_some_and(|files| files.heightmap.is_some());
                            let button =
                                egui::Button::new(egui::RichText::new(format!("{x},{y}")).small())
                                    .selected(current == Some((x, y)))
                                    .min_size(egui::vec2(30.0, 22.0));
                            let response = ui.add_enabled(has_ground, button);
                            let response = match files {
                                Some(files) => response.on_hover_text(format!(
                                    "{}: {} capital files",
                                    region_name((x, y)),
                                    files.capitals.len()
                                )),
                                None => response,
                            };
                            if response.clicked() {
                                editor.actions.push(Action::LoadRegion {
                                    level: editor.level.clone(),
                                    key: (x, y),
                                    move_camera: true,
                                });
                            }
                        }
                    });
                }
            });
    }

    ui.separator();
    ui.strong("Show");
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut editor.layers.terrain, "Ground");
        ui.checkbox(&mut editor.layers.water, "Water");
        ui.checkbox(&mut editor.layers.meshes, "Meshes")
            .on_hover_text("The buildings and objects of the capitals near the camera");
        ui.checkbox(&mut editor.layers.props, "Props")
            .on_hover_text("The region's baked prop chunks: rocks, fences, clutter");
        ui.checkbox(&mut editor.layers.nature, "Nature")
            .on_hover_text("The region's scattered trees, bushes, plants and stones");
        ui.checkbox(&mut editor.layers.slices, "Slices")
            .on_hover_text("Capitals placed by hand: buildings, camps, prop groups");
        ui.checkbox(&mut editor.layers.spawners, "Spawners")
            .on_hover_text("Generated point spawners of creatures, loot and gatherables");
        ui.checkbox(&mut editor.layers.plots, "Plots")
            .on_hover_text("Claimed ground with no slice of its own");
        ui.checkbox(&mut editor.layers.labels, "Names");
    });
    ui.horizontal(|ui| {
        ui.label("Ground detail");
        let before = editor.detail_step;
        egui::ComboBox::from_id_salt("detail")
            .selected_text(format!("{} m", editor.detail_step))
            .width(70.0)
            .show_ui(ui, |ui| {
                for step in DETAIL_STEPS {
                    ui.selectable_value(&mut editor.detail_step, step, format!("{step} m"));
                }
            });
        if editor.detail_step != before
            && let Some(data) = &editor.region
        {
            editor.actions.push(Action::LoadRegion {
                level: data.level.clone(),
                key: data.key,
                move_camera: false,
            });
        }
    });

    ui.horizontal(|ui| {
        ui.label("Mesh range");
        ui.add(
            egui::Slider::new(
                &mut editor.mesh_range,
                MESH_RANGE_LIMITS_M.0..=MESH_RANGE_LIMITS_M.1,
            )
            .suffix(" m")
            .step_by(50.0),
        );
    });
    mesh_counts(ui, models);

    ui.separator();
    let Some(data) = editor.region.clone() else {
        return;
    };
    ui.horizontal(|ui| {
        ui.selectable_value(&mut editor.add_list, false, "Capitals");
        ui.selectable_value(&mut editor.add_list, true, "Add")
            .on_hover_text("Place a slice that capitals of this level place");
    });
    if editor.add_list {
        return add_list(ui, editor, palette_busy);
    }
    cache.refresh(editor, &data);
    ui.horizontal(|ui| {
        ui.weak(format!(
            "{} of {}",
            cache.matches.len(),
            editor.scene.count()
        ));
    });
    ui.add(
        egui::TextEdit::singleline(&mut editor.filter)
            .hint_text("Search name, file or id")
            .desired_width(f32::INFINITY),
    );
    let row_height = ui.text_style_height(&egui::TextStyle::Body);
    egui::ScrollArea::vertical()
        .id_salt("capitals")
        .auto_shrink([false, false])
        .show_rows(ui, row_height, cache.matches.len(), |ui, rows| {
            for &index in &cache.matches[rows] {
                let capital = editor.scene.capitals[index].clone();
                let file = editor.scene.file_name_of(&capital).to_owned();
                let name = if capital.is_plot() {
                    format!("plot  ({file})")
                } else {
                    capital.short_name().to_owned()
                };
                let text = egui::RichText::new(name).color(name_color(&capital));
                let response = ui
                    .add(egui::Button::selectable(editor.selected == Some(index), text).truncate())
                    .on_hover_text(format!("{}\n{file}", capital.slice_name));
                if response.clicked() {
                    editor.selected = Some(index);
                    editor.actions.push(Action::FlyTo {
                        target: capital.position,
                        distance: fly_distance(&capital),
                    });
                }
            }
        });
}

/// How many meshes the region places and how many are drawn, and what could not be read.
fn mesh_counts(ui: &mut egui::Ui, models: &Models) {
    let counts = models.counts;
    let placed = models.placed;
    if counts.placed == 0 && !models.busy() && models.problems.is_empty() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.weak(format!(
            "{} of {} meshes drawn",
            counts.drawn, counts.placed
        ))
        .on_hover_text(format!(
            "In this region:\n{} meshes of {} capitals\n{} meshes of {} prop chunks\n{} meshes of {} scattered rows",
            placed.capital_meshes,
            placed.capitals,
            placed.chunk_meshes,
            placed.chunks,
            placed.scatter_meshes,
            placed.scatter_rows
        ));
        if counts.loading > 0 || counts.waiting_cells > 0 {
            ui.weak(format!("- reading {} files", counts.loading));
        }
        if !models.problems.is_empty() {
            ui.colored_label(ERROR_TEXT, format!("- {} not read", models.problems.len()))
                .on_hover_text(
                    models
                        .problems
                        .iter()
                        .take(30)
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
        }
    });
}

/// One number of the selected capital, to drag or to type. `drag` notes whether a drag of the
/// field began or ended this frame.
fn number_field(
    ui: &mut egui::Ui,
    value: &mut f32,
    speed: f64,
    suffix: &str,
    drag: &mut (bool, bool),
) -> bool {
    let response = ui.add(
        egui::DragValue::new(value)
            .speed(speed)
            .max_decimals(2)
            .suffix(suffix),
    );
    drag.0 |= response.drag_started();
    drag.1 |= response.drag_stopped();
    response.changed()
}

/// The selected capital's values, and the fields and buttons that change it.
fn selection_panel(ui: &mut egui::Ui, editor: &mut Editor) {
    ui.add_space(4.0);
    let selected = editor
        .selected
        .and_then(|index| Some((index, editor.scene.get(index)?.clone())));
    let (Some((index, capital)), Some(data)) = (selected, editor.region.clone()) else {
        ui.strong("Selection");
        ui.weak(
            "Click a footprint in the view, or a row in the list, to select a capital. Drag the \
             selected capital to move it.",
        );
        ui.allocate_space(ui.available_size());
        return;
    };
    let added = editor.scene.is_added(index);
    let changed = editor.scene.is_changed(index);
    ui.horizontal(|ui| {
        ui.strong(match capital.kind() {
            CapitalKind::Slice => "Slice",
            CapitalKind::Spawner => "Spawner",
            CapitalKind::Plot => "Plot",
        });
        if added {
            ui.colored_label(EDITED_TEXT, "new");
        } else if changed {
            ui.colored_label(EDITED_TEXT, "changed");
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Clear").clicked() {
                editor.selected = None;
            }
        });
    });
    ui.colored_label(name_color(&capital), capital.short_name());
    ui.separator();
    let [mut x, mut y, mut z] = capital.position;
    let ground = data.ground_at(x, y);
    let mut lift = z - ground;
    let turn_before = capital.yaw().to_degrees();
    let mut turn = turn_before;
    let mut scale = capital.scale.unwrap_or(1.0);
    let pak = editor
        .game
        .as_ref()
        .and_then(|game| game.pak_of(editor.scene.files.get(capital.file)?));
    let file = editor.scene.file_name_of(&capital).to_owned();
    // Whether a field drag began or ended, and which values changed.
    let mut drag = (false, false);
    let (mut moved, mut lifted, mut turned_to, mut scaled_to) = (false, false, false, false);
    egui::Grid::new("capital")
        .num_columns(2)
        .spacing([10.0, 4.0])
        .show(ui, |ui| {
            let row = |ui: &mut egui::Ui, name: &str, value: String| {
                ui.weak(name);
                ui.add(egui::Label::new(egui::RichText::new(value).monospace()).wrap());
                ui.end_row();
            };
            row(ui, "Slice", capital.slice_name.clone());
            if let Some(variant) = &capital.variant_name {
                row(ui, "Variant", variant.clone());
            }
            ui.weak("Position");
            ui.horizontal(|ui| {
                moved |= number_field(ui, &mut x, 0.1, "", &mut drag);
                moved |= number_field(ui, &mut y, 0.1, "", &mut drag);
                moved |= number_field(ui, &mut z, 0.05, "", &mut drag);
            });
            ui.end_row();
            ui.weak("Above ground");
            lifted |= number_field(ui, &mut lift, 0.05, " m", &mut drag);
            ui.end_row();
            ui.weak("Turn");
            turned_to |= number_field(ui, &mut turn, 1.0, " deg", &mut drag);
            ui.end_row();
            ui.weak("Scale");
            scaled_to |= number_field(ui, &mut scale, 0.01, "", &mut drag);
            ui.end_row();
            row(
                ui,
                "Footprint",
                match capital.footprint {
                    Some(Footprint::Circle { radius }) => format!("circle, radius {radius} m"),
                    Some(Footprint::Rectangle { width, height }) => {
                        format!("rectangle, {width} x {height} m")
                    }
                    Some(Footprint::Unknown) => "unknown shape".to_owned(),
                    None => "none".to_owned(),
                },
            );
            row(ui, "File", file);
            if let Some(pak) = pak {
                row(ui, "From", pak);
            }
            row(ui, "Id", capital.id.clone());
            row(ui, "Slice asset", capital.slice_asset_id.clone());
        });
    if drag.0 {
        editor.scene.begin_drag();
        editor.field_drag = true;
    }
    if moved || lifted || turned_to || scaled_to {
        let mut edited = capital.clone();
        if moved {
            edited.position = [x, y, z];
        } else if lifted {
            edited.position[2] = ground + lift;
        }
        if turned_to {
            edited = turned(&edited, (turn - turn_before).to_radians());
        }
        if scaled_to {
            edited = scaled(&edited, scale);
        }
        editor.set_capital(index, edited);
    }
    if drag.1 {
        editor.scene.end_drag();
        editor.field_drag = false;
    }
    ui.separator();
    ui.horizontal(|ui| {
        if ui.button("Fly to").clicked() {
            editor.actions.push(Action::FlyTo {
                target: capital.position,
                distance: fly_distance(&capital),
            });
        }
        if ui
            .button("Copy !tp")
            .on_hover_text("Copies the game master chat command that takes you there")
            .clicked()
        {
            ui.ctx().copy_text(teleport_command([x, y, z.max(ground)]));
        }
    });
    ui.horizontal(|ui| {
        if ui
            .button("To ground")
            .on_hover_text("Puts the capital on the ground under it")
            .clicked()
        {
            editor.move_to(index, x, y, 0.0);
        }
        if ui.button("Copy").on_hover_text("Ctrl+D").clicked() {
            editor.duplicate_selected();
        }
        if ui.button("Delete").on_hover_text("Delete").clicked() {
            editor.delete_selected();
        }
        if ui
            .add_enabled(changed, egui::Button::new("Revert"))
            .on_hover_text("Puts the capital back as it was read")
            .clicked()
        {
            editor.scene.revert(index);
        }
    });
}

/// The window that asks for the area folder.
fn area_window(ctx: &egui::Context, editor: &mut Editor) {
    let mut open = true;
    egui::Window::new("Area")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.label(
                "An area is a folder that takes the changed and new world files, at the game's \
                 own paths. The editor shows it over the game, and Pack writes it as a pak into \
                 the game's assets folder.",
            );
            ui.add_space(4.0);
            ui.label("The area folder (it is made if it is not there):");
            let response =
                ui.add(egui::TextEdit::singleline(&mut editor.area_input).desired_width(460.0));
            let entered =
                response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let open = ui.button("Open").clicked();
            if (open || entered) && !editor.area_input.trim().is_empty() {
                let dir = PathBuf::from(editor.area_input.trim().trim_matches('"'));
                editor.actions.push(Action::OpenArea(dir));
            }
            if let Some(error) = &editor.error {
                ui.colored_label(ERROR_TEXT, error);
            }
        });
    if !open {
        editor.area_window = false;
    }
}

/// The window that asks what to do with unsaved changes before they are dropped.
fn pending_window(ctx: &egui::Context, editor: &mut Editor) {
    let mut answer = None;
    egui::Window::new("Unsaved changes")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.label("The capitals of this region have changes that are not saved.");
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("Save").clicked() {
                    answer = Some(Answer::Save);
                }
                if ui.button("Discard").clicked() {
                    answer = Some(Answer::Discard);
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(Answer::Cancel);
                }
            });
            if let Some(error) = &editor.error {
                ui.colored_label(ERROR_TEXT, error);
            }
        });
    if let Some(answer) = answer {
        editor.answer_pending(answer);
    }
}

/// The slices that can be placed: those that some capital of the level places.
fn add_list(ui: &mut egui::Ui, editor: &mut Editor, busy: bool) {
    let palette = editor
        .palette
        .as_ref()
        .filter(|(level, _)| *level == editor.level)
        .map(|(_, palette)| palette.clone());
    let Some(palette) = palette else {
        if !busy {
            editor.actions.push(Action::LoadPalette);
        }
        ui.horizontal(|ui| {
            ui.spinner();
            ui.weak("Reading the capitals of the level ...");
        });
        return;
    };
    ui.add(
        egui::TextEdit::singleline(&mut editor.palette_filter)
            .hint_text("Search slice name")
            .desired_width(f32::INFINITY),
    );
    let needle = editor.palette_filter.trim().to_lowercase();
    let matches: Vec<&PaletteEntry> = palette
        .iter()
        .filter(|entry| needle.is_empty() || entry.search_text.contains(&needle))
        .collect();
    ui.weak(format!(
        "{} of {} slices. Choose one, then click the ground.",
        matches.len(),
        palette.len()
    ));
    let row_height = ui.text_style_height(&egui::TextStyle::Body);
    egui::ScrollArea::vertical()
        .id_salt("add")
        .auto_shrink([false, false])
        .show_rows(ui, row_height, matches.len(), |ui, rows| {
            for entry in &matches[rows] {
                let chosen = editor
                    .placing
                    .as_ref()
                    .is_some_and(|placing| placing.search_text == entry.search_text);
                let text = egui::RichText::new(entry.label()).color(SLICE_TEXT);
                let response = ui
                    .add(egui::Button::selectable(chosen, text).truncate())
                    .on_hover_text(format!(
                        "{}\nplaced {} time{} in this level",
                        entry.sample.slice_name,
                        entry.uses,
                        if entry.uses == 1 { "" } else { "s" }
                    ));
                if response.clicked() {
                    editor.start_placing((*entry).clone());
                }
            }
        });
}

/// The window that asks for the game folder.
fn open_game_window(ctx: &egui::Context, editor: &mut Editor) {
    egui::Window::new("Open the game")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.label("The New World folder (the one that holds the assets folder):");
            let response =
                ui.add(egui::TextEdit::singleline(&mut editor.game_dir_input).desired_width(460.0));
            let entered =
                response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let open = ui.button("Open").clicked();
            if (open || entered) && !editor.game_dir_input.trim().is_empty() {
                let dir = PathBuf::from(editor.game_dir_input.trim().trim_matches('"'));
                editor.actions.push(Action::OpenGame(dir));
            }
            if let Some(error) = &editor.error {
                ui.colored_label(ERROR_TEXT, error);
            }
        });
}

/// Writes the names of the capitals near the camera over the 3D view.
fn draw_labels(painter: &egui::Painter, editor: &Editor, lens: &Lens, area: &ViewArea) {
    let eye = to_game(lens.transform.translation);
    let marked = |index: usize| editor.selected == Some(index) || editor.hovered == Some(index);
    let mut near: Vec<(f32, usize)> = editor
        .scene
        .capitals
        .iter()
        .enumerate()
        .filter(|(index, capital)| {
            // Only hand-placed slices are named: spawner names are many and alike, and plots
            // have none. The selected and the hovered capital are always named.
            !capital.deleted
                && ((capital.kind() == CapitalKind::Slice && editor.layers.slices)
                    || marked(*index))
        })
        .filter_map(|(index, capital)| {
            let [x, y, z] = capital.position;
            let distance =
                ((x - eye[0]).powi(2) + (y - eye[1]).powi(2) + (z - eye[2]).powi(2)).sqrt();
            (distance <= LABEL_RANGE_M || marked(index)).then_some((distance, index))
        })
        .collect();
    // The selected and the hovered capital first: they are named however many are nearer.
    near.sort_by(|a, b| marked(b.1).cmp(&marked(a.1)).then(a.0.total_cmp(&b.0)));
    near.truncate(MAX_LABELS);
    let font = egui::FontId::proportional(12.0);
    // Far names first, so near ones are drawn over them.
    for &(_, index) in near.iter().rev() {
        let capital = &editor.scene.capitals[index];
        let [x, y, z] = capital.position;
        let Some((screen, _)) = lens.project(area, to_engine([x, y, z + LABEL_LIFT_M])) else {
            continue;
        };
        if !area.holds(screen) {
            continue;
        }
        let at = egui::pos2(screen.x, screen.y);
        let color = if editor.selected == Some(index) {
            egui::Color32::from_rgb(255, 235, 60)
        } else {
            name_color(capital)
        };
        let name = if capital.is_plot() {
            "plot"
        } else {
            capital.short_name()
        };
        painter.text(
            at + egui::vec2(1.0, 1.0),
            egui::Align2::CENTER_BOTTOM,
            name,
            font.clone(),
            egui::Color32::from_black_alpha(220),
        );
        painter.text(at, egui::Align2::CENTER_BOTTOM, name, font.clone(), color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_teleport_command_lands_a_little_above_the_point() {
        assert_eq!(
            teleport_command([9293.44, 3154.2, 91.25]),
            "!tp 9293.4 3154.2 92.2"
        );
    }
}
