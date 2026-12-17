// SPDX-License-Identifier: AGPL-3.0-or-later
//! Editing: what the pointer, the keys and the panels do to the capitals of the region, and
//! saving them into the area folder and its pak.

use std::path::{Path, PathBuf};

use bevy::prelude::*;
use bevy::window::{PrimaryWindow, WindowCloseRequested};

use crate::app::{Action, Editor, LayerPart, Lines, outline_assets};
use crate::area::Area;
use crate::camera::WorldCamera;
use crate::capitals::Capital;
use crate::region::capital_at;
use crate::scene::{FileWrite, PaletteEntry, palette_entry_json, turned};
use crate::view::{Lens, ViewArea, to_game};

/// How far from a capital's point the pointer still picks it, outside any footprint.
const PICK_NEAR_M: f32 = 6.0;
/// How far the pointer's ray is followed, in meters.
const PICK_REACH_M: f32 = 8000.0;
/// How far the pointer moves with the button down before the capital under it follows.
const DRAG_START_PX: f32 = 4.0;
/// The turn of one key press in degrees: plain, with Shift, and with Alt.
const TURN_STEPS_DEG: (f32, f32, f32) = (5.0, 45.0, 1.0);
/// The move of one key press in meters: plain, with Shift, and with Alt.
const NUDGE_STEPS_M: (f32, f32, f32) = (0.25, 2.0, 0.05);
/// The gap left between a capital and its copy, in meters, and the most the copy is put away.
const COPY_GAP_M: f32 = 2.0;
const COPY_REACH_M: f32 = 60.0;

/// A capital that follows the pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drag {
    /// The capital.
    pub index: usize,
    /// From the ground point under the pointer to the capital, in meters.
    grab: [f32; 2],
    /// How far above the ground the capital is; it keeps that.
    lift: f32,
    /// Where the button went down, in window points.
    from: Vec2,
    /// Whether the pointer has moved far enough for the capital to follow.
    pub moving: bool,
}

/// What waits for the answer to "save the changes?".
#[derive(Debug, Clone, PartialEq)]
pub enum Pending {
    /// Something that loads another region or game.
    Action(Action),
    /// Closing the editor.
    Quit,
}

/// A pointer that the command line drives in place of the mouse: the editor's self-check.
#[derive(Resource, Debug, Default)]
pub struct StandIn {
    /// Where it points, in window points.
    pub position: Option<Vec2>,
    /// Whether its button is down.
    pub pressed: bool,
}

impl Editor {
    /// Shows a success in the status line.
    pub fn note(&mut self, text: String) {
        self.status = text;
        self.error = None;
    }

    /// Shows a failure in the status line.
    pub fn fail(&mut self, text: String) {
        self.error = Some(text);
    }

    /// `capital` kept inside the loaded region.
    fn within_region(&self, mut capital: Capital) -> Capital {
        if let Some(data) = &self.region {
            let side = data.terrain.side_m();
            for axis in 0..2 {
                capital.position[axis] =
                    capital.position[axis].clamp(data.origin[axis], data.origin[axis] + side);
            }
        }
        capital
    }

    /// Sets a capital, kept inside the region.
    pub fn set_capital(&mut self, index: usize, capital: Capital) {
        let capital = self.within_region(capital);
        self.scene.change(index, capital);
    }

    /// How far above the ground a capital is.
    pub fn lift_of(&self, capital: &Capital) -> f32 {
        let [x, y, z] = capital.position;
        self.region
            .as_ref()
            .map_or(0.0, |data| z - data.ground_at(x, y))
    }

    /// Moves a capital over the ground to a world point; it stays `lift` meters above the ground.
    pub fn move_to(&mut self, index: usize, x: f32, y: f32, lift: f32) {
        let Some(capital) = self.scene.get(index).cloned() else {
            return;
        };
        let mut moved = self.within_region(Capital {
            position: [x, y, 0.0],
            ..capital
        });
        let [x, y, _] = moved.position;
        let ground = self
            .region
            .as_ref()
            .map_or(0.0, |data| data.ground_at(x, y));
        moved.position[2] = ground + lift;
        self.scene.change(index, moved);
    }

    /// Changes the selected capital through `change`, as one step.
    pub fn change_selected(&mut self, change: impl FnOnce(&Capital) -> Capital) {
        if let Some(index) = self.selected
            && let Some(capital) = self.scene.get(index)
        {
            let changed = change(capital);
            self.set_capital(index, changed);
        }
    }

    /// Deletes the selected capital.
    pub fn delete_selected(&mut self) {
        if let Some(index) = self.selected.take()
            && let Some(capital) = self.scene.get(index)
        {
            let name = capital.short_name().to_owned();
            self.scene.delete(index);
            self.hovered = None;
            self.note(format!("Deleted {name}."));
        }
    }

    /// The capital file that takes the area's new capitals of the loaded region.
    fn own_file(&self) -> Result<String, String> {
        let data = self.region.as_ref().ok_or("no region is loaded")?;
        self.game
            .as_ref()
            .and_then(|game| game.area(|area| area.own_capitals_file(&data.level, data.key)))
            .ok_or_else(|| "Open an area first: new capitals are saved in its folder.".to_owned())
    }

    /// Adds a copy of the selected capital beside it, and selects the copy.
    pub fn duplicate_selected(&mut self) {
        let (Some(index), Some(game)) = (self.selected, self.game.clone()) else {
            return;
        };
        let Some(source) = self.scene.get(index).cloned() else {
            return;
        };
        let path = match self.own_file() {
            Ok(path) => path,
            Err(error) => {
                self.area_window = true;
                return self.fail(error);
            }
        };
        let reach = source.footprint.as_ref().map_or(0.0, |shape| shape.reach());
        let step = (reach * 2.0 + COPY_GAP_M).min(COPY_REACH_M);
        let lift = self.lift_of(&source);
        let beside = self.within_region(Capital {
            position: [source.position[0] + step, source.position[1], 0.0],
            ..Capital::default()
        });
        let [x, y, _] = beside.position;
        let ground = self
            .region
            .as_ref()
            .map_or(0.0, |data| data.ground_at(x, y));
        let read = |path: &str| game.read(path).map_err(|error| error.to_string());
        match self
            .scene
            .duplicate(index, &path, [x, y, ground + lift], &read)
        {
            Ok(copy) => {
                self.selected = Some(copy);
                self.note(format!("Copied {}.", source.short_name()));
            }
            Err(error) => self.fail(format!("The capital could not be copied: {error}")),
        }
    }

    /// Starts placing a slice of the Add list: the next click in the view puts it there.
    pub fn start_placing(&mut self, entry: PaletteEntry) {
        if let Err(error) = self.own_file() {
            self.area_window = true;
            return self.fail(error);
        }
        self.note(format!(
            "Click the ground to place {}. Esc cancels.",
            entry.sample.short_name()
        ));
        self.placing = Some(entry);
    }

    /// Places the slice being placed on the ground at a world point, and selects it.
    pub fn place(&mut self, x: f32, y: f32) -> Option<usize> {
        let (entry, game) = (self.placing.take()?, self.game.clone()?);
        let placed = self.own_file().and_then(|path| {
            let read = |path: &str| game.read(path).map_err(|error| error.to_string());
            let json = palette_entry_json(&entry, &read)?;
            let at = self.within_region(Capital {
                position: [x, y, 0.0],
                ..Capital::default()
            });
            let [x, y, _] = at.position;
            let ground = self
                .region
                .as_ref()
                .map_or(0.0, |data| data.ground_at(x, y));
            self.scene.add(json, &path, [x, y, ground], Some(0.0))
        });
        match placed {
            Ok(index) => {
                self.selected = Some(index);
                self.note(format!("Placed {}.", entry.sample.short_name()));
                Some(index)
            }
            Err(error) => {
                self.fail(format!("The slice could not be placed: {error}"));
                None
            }
        }
    }

    /// Takes back the last step.
    pub fn undo(&mut self) {
        self.drag = None;
        if let Some(index) = self.scene.undo() {
            self.selected = self.scene.get(index).map(|_| index);
            self.note("Undone.".to_owned());
        }
    }

    /// Does the last undone step again.
    pub fn redo(&mut self) {
        self.drag = None;
        if let Some(index) = self.scene.redo() {
            self.selected = self.scene.get(index).map(|_| index);
            self.note("Redone.".to_owned());
        }
    }

    /// Opens the area folder at `dir` over the game. With unsaved changes, only an area that has
    /// no capital file of the loaded region can be opened: the changes stay as they are.
    pub fn open_area(&mut self, dir: &Path) -> bool {
        let Some(game) = self.game.clone() else {
            self.fail("Open the game first.".to_owned());
            return false;
        };
        let area = match Area::open(dir) {
            Ok(area) => area,
            Err(error) => {
                self.fail(format!("The area could not be opened: {error}"));
                return false;
            }
        };
        let region = self
            .region
            .as_ref()
            .map(|data| (data.level.clone(), data.key));
        let overlaps = region.as_ref().is_some_and(|(level, key)| {
            let folder = crate::game_data::region_folder(level, *key);
            !area.paths(|path| path.starts_with(&folder)).is_empty()
        });
        if self.scene.unsaved() && overlaps {
            self.fail(
                "That area already has files of this region. Undo the changes first, or choose \
                 an empty folder."
                    .to_owned(),
            );
            return false;
        }
        let text = format!(
            "Area {}: {} files in {}.",
            area.name(),
            area.len(),
            dir.display()
        );
        game.set_area(Some(area));
        self.settings.area_dir = Some(dir.to_path_buf());
        self.area_window = false;
        if let Err(error) = self.settings.save() {
            warn!("settings not saved: {error}");
        }
        self.palette = None;
        self.note(text);
        if let (Some((level, key)), false) = (region, self.scene.unsaved()) {
            self.actions.push(Action::LoadRegion {
                level,
                key,
                move_camera: false,
            });
        }
        true
    }

    /// Writes the changed capital files into the area folder.
    pub fn save(&mut self) -> bool {
        let Some(game) = self.game.clone() else {
            return false;
        };
        if game.area(|_| ()).is_none() {
            self.area_window = true;
            self.fail("Open an area first: the changes are saved in its folder.".to_owned());
            return false;
        }
        if !self.scene.unsaved() {
            self.note("Nothing to save.".to_owned());
            return true;
        }
        let read = |path: &str| game.read(path).map_err(|error| error.to_string());
        let written = self.scene.files_to_write(&read).and_then(|writes| {
            let count = writes.len();
            game.area_mut(|area| {
                for (path, write) in &writes {
                    match write {
                        FileWrite::Write(bytes) => area.write(path, bytes)?,
                        // A file that only the area has goes when it is empty; one that
                        // replaces a file of the paks stays, as the empty list.
                        FileWrite::Empty(_) if !game.in_paks(path) => area.remove(path)?,
                        FileWrite::Empty(bytes) => area.write(path, bytes)?,
                    }
                }
                Ok::<_, String>((count, area.dir.clone()))
            })
            .unwrap_or_else(|| Err("the area was closed".to_owned()))
        });
        match written {
            Ok((count, dir)) => {
                self.scene.saved();
                self.note(format!(
                    "Saved {count} capital file{} to {}.",
                    if count == 1 { "" } else { "s" },
                    dir.display()
                ));
                true
            }
            Err(error) => {
                self.fail(format!("Not saved: {error}"));
                false
            }
        }
    }

    /// Saves, then packs the area folder into its pak: in the game's `assets` folder, or at `to`.
    pub fn build_pak(&mut self, to: Option<PathBuf>) -> bool {
        let Some(game) = self.game.clone() else {
            return false;
        };
        if !self.save() {
            return false;
        }
        let Some((packed, name, files)) =
            game.area(|area| (area.pak(), area.pak_name(), area.len()))
        else {
            return false;
        };
        let path = to.unwrap_or_else(|| game.game_dir.join("assets").join(name));
        let written = packed.and_then(|bytes| {
            std::fs::write(&path, &bytes)
                .map(|()| bytes.len())
                .map_err(|error| format!("{}: {error}", path.display()))
        });
        match written {
            Ok(size) => {
                self.note(format!(
                    "Packed {files} file{} ({size} bytes) into {}. The game reads it at its next start.",
                    if files == 1 { "" } else { "s" },
                    path.display()
                ));
                true
            }
            Err(error) => {
                self.fail(format!("The pak was not written: {error}"));
                false
            }
        }
    }
}

/// Finds the ground point and the capital under the pointer; selects on a click, places the
/// slice being placed, and moves the selected capital when it is dragged.
pub fn pointer_work(
    mut editor: ResMut<Editor>,
    area: Res<ViewArea>,
    window: Single<&Window, With<PrimaryWindow>>,
    camera: Single<(&Transform, &Projection), With<WorldCamera>>,
    buttons: Res<ButtonInput<MouseButton>>,
    time: Res<Time>,
    stand_in: Res<StandIn>,
    mut was_down: Local<bool>,
) {
    const SMOOTHING: f32 = 0.05;
    let editor = &mut *editor;
    let frame_ms = time.delta_secs() * 1000.0;
    editor.frame_ms += (frame_ms - editor.frame_ms) * SMOOTHING;

    let (pointer, down) = match stand_in.position {
        Some(position) => (Some(position), stand_in.pressed),
        None => (
            window
                .cursor_position()
                .filter(|_| area.pointer_free && !buttons.pressed(MouseButton::Right)),
            buttons.pressed(MouseButton::Left),
        ),
    };
    let began = down && !*was_down;
    *was_down = down;

    let (transform, projection) = *camera;
    let (Some(data), Projection::Perspective(perspective)) = (editor.region.clone(), projection)
    else {
        editor.cursor_ground = None;
        editor.hovered = None;
        editor.drag = None;
        return;
    };
    let lens = Lens {
        transform: *transform,
        fov: perspective.fov,
    };
    let hit = pointer.and_then(|pointer| {
        let (origin, direction) = lens.ray(&area, pointer);
        let (origin, direction) = (to_game(origin), to_game(direction));
        let [local_x, local_y] = data.to_local(origin[0], origin[1]);
        data.terrain
            .ray_hit([local_x, local_y, origin[2]], direction, PICK_REACH_M)
            .map(|[x, y, z]| [x + data.origin[0], y + data.origin[1], z])
    });
    editor.cursor_ground = hit;
    if editor.drag.is_none() {
        let layers = editor.layers;
        editor.hovered = hit.and_then(|[x, y, _]| {
            capital_at(&editor.scene.capitals, x, y, PICK_NEAR_M, |capital| {
                layers.shows(capital)
            })
        });
    }

    if began && let Some(pointer) = pointer {
        if editor.placing.is_some() {
            if let Some([x, y, _]) = hit {
                editor.place(x, y);
            }
        } else if let (Some(index), Some([x, y, _])) = (editor.selected, hit)
            && editor.hovered == Some(index)
            && let Some(capital) = editor.scene.get(index)
        {
            // A press on the selected capital may become a drag.
            editor.drag = Some(Drag {
                index,
                grab: [capital.position[0] - x, capital.position[1] - y],
                lift: editor.lift_of(capital),
                from: pointer,
                moving: false,
            });
        } else {
            editor.selected = editor.hovered;
        }
    }
    if !down {
        if let Some(drag) = editor.drag.take()
            && drag.moving
        {
            editor.scene.end_drag();
        }
        return;
    }
    if let (Some(mut drag), Some(pointer)) = (editor.drag, pointer) {
        if !drag.moving && pointer.distance(drag.from) > DRAG_START_PX {
            drag.moving = true;
            editor.scene.begin_drag();
            editor.drag = Some(drag);
        }
        if drag.moving
            && let Some([x, y, _]) = hit
        {
            editor.move_to(drag.index, x + drag.grab[0], y + drag.grab[1], drag.lift);
        }
    }
}

/// The keys that edit: undo and redo, save, copy, delete, turn and nudge.
pub fn edit_keys(mut editor: ResMut<Editor>, area: Res<ViewArea>, keys: Res<ButtonInput<KeyCode>>) {
    if !area.keyboard_free || editor.pending.is_some() {
        return;
    }
    let editor = &mut *editor;
    let held = |a: KeyCode, b: KeyCode| keys.pressed(a) || keys.pressed(b);
    let ctrl = held(KeyCode::ControlLeft, KeyCode::ControlRight);
    let shift = held(KeyCode::ShiftLeft, KeyCode::ShiftRight);
    let alt = held(KeyCode::AltLeft, KeyCode::AltRight);
    let pick = |steps: (f32, f32, f32)| {
        if shift {
            steps.1
        } else if alt {
            steps.2
        } else {
            steps.0
        }
    };

    if keys.just_pressed(KeyCode::Escape) {
        if let Some(drag) = editor.drag.take() {
            if drag.moving {
                editor.scene.cancel_drag();
            }
        } else if editor.placing.take().is_some() {
            editor.note("Placing canceled.".to_owned());
        } else {
            editor.selected = None;
        }
    }
    if ctrl {
        if keys.just_pressed(KeyCode::KeyZ) {
            if shift {
                editor.redo();
            } else {
                editor.undo();
            }
        } else if keys.just_pressed(KeyCode::KeyY) {
            editor.redo();
        } else if keys.just_pressed(KeyCode::KeyS) {
            editor.save();
        } else if keys.just_pressed(KeyCode::KeyD) {
            editor.duplicate_selected();
        }
        return;
    }
    if editor.drag.is_some() {
        return;
    }
    if keys.just_pressed(KeyCode::Delete) {
        editor.delete_selected();
    }
    let turn = pick(TURN_STEPS_DEG).to_radians();
    if keys.just_pressed(KeyCode::BracketLeft) {
        editor.change_selected(|capital| turned(capital, turn));
    }
    if keys.just_pressed(KeyCode::BracketRight) {
        editor.change_selected(|capital| turned(capital, -turn));
    }
    let step = pick(NUDGE_STEPS_M);
    for (key, by) in [
        (KeyCode::ArrowRight, [step, 0.0, 0.0]),
        (KeyCode::ArrowLeft, [-step, 0.0, 0.0]),
        (KeyCode::ArrowUp, [0.0, step, 0.0]),
        (KeyCode::ArrowDown, [0.0, -step, 0.0]),
        (KeyCode::PageUp, [0.0, 0.0, step]),
        (KeyCode::PageDown, [0.0, 0.0, -step]),
    ] {
        if keys.just_pressed(key) {
            editor.change_selected(|capital| Capital {
                position: [
                    capital.position[0] + by[0],
                    capital.position[1] + by[1],
                    capital.position[2] + by[2],
                ],
                ..capital.clone()
            });
        }
    }
}

/// Draws the footprints again after the capitals changed. A drag is followed by the selection's
/// own marks; the footprints catch up when it ends.
pub fn refresh_outlines(
    editor: Res<Editor>,
    mut drawn: Local<u64>,
    mut commands: Commands,
    mut gizmo_assets: ResMut<Assets<GizmoAsset>>,
    mut parts: Query<(Entity, &LayerPart, &mut Lines)>,
) {
    let scene = &editor.scene;
    let dragging = editor.drag.is_some_and(|drag| drag.moving) || editor.field_drag;
    let Some(data) = editor.region.as_ref().filter(|_| !dragging) else {
        return;
    };
    if scene.revision == *drawn {
        return;
    }
    *drawn = scene.revision;
    for (part, asset) in outline_assets(data, &scene.capitals) {
        for (entity, of, mut lines) in &mut parts {
            if *of != part {
                continue;
            }
            gizmo_assets.remove(lines.handle().id());
            *lines = Lines::new(gizmo_assets.add(asset.clone()));
            if editor.layers.part_on(part) {
                commands.entity(entity).insert(lines.gizmo());
            }
        }
    }
}

/// Closes the editor when its window is closed, after asking about unsaved changes.
pub fn close_guard(
    mut editor: ResMut<Editor>,
    mut closed: MessageReader<WindowCloseRequested>,
    mut exit: MessageWriter<AppExit>,
) {
    if closed.read().count() > 0 {
        if editor.scene.unsaved() {
            editor.pending = Some(Pending::Quit);
        } else {
            editor.quit = true;
        }
    }
    if editor.quit {
        exit.write(AppExit::Success);
    }
}

/// An answer to the question about unsaved changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Save, then go on if that worked.
    Save,
    /// Go on and drop the changes.
    Discard,
    /// Stay.
    Cancel,
}

impl Editor {
    /// Acts on the answer to the question about unsaved changes.
    pub fn answer_pending(&mut self, answer: Answer) {
        let go_on = match answer {
            Answer::Save => self.save(),
            Answer::Discard => true,
            Answer::Cancel => {
                self.pending = None;
                false
            }
        };
        if !go_on {
            return;
        }
        match self.pending.take() {
            Some(Pending::Action(action)) => {
                self.discard = true;
                self.actions.push(action);
            }
            Some(Pending::Quit) => self.quit = true,
            None => {}
        }
    }
}
