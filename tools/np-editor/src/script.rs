// SPDX-License-Identifier: AGPL-3.0-or-later
//! Edit steps given on the command line (`--do`), run once the first region is shown. They are
//! the editor's self-check for editing, and a way to repeat an edit without the mouse.

use std::collections::VecDeque;
use std::path::PathBuf;

use bevy::prelude::*;

use crate::app::{Action, Editor, Loading};
use crate::camera::WorldCamera;
use crate::capitals::Capital;
use crate::edit::{Answer, StandIn};
use crate::scene::{scaled, turned};
use crate::view::{Lens, ViewArea, to_engine};

/// Frames a region is shown before the first step runs, so the view has its place in the window.
const START_FRAMES: u32 = 12;
/// Frames a stand-in drag takes to cross from its start to its end.
const DRAG_FRAMES: u32 = 10;

/// One step.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Select the first capital whose id is the text, or whose slice name holds it.
    Select(String),
    /// Move the selected capital by meters east, north and up.
    Move([f32; 3]),
    /// Move the selected capital over the ground to a world point.
    MoveTo([f32; 2]),
    /// Turn the selected capital by degrees, counterclockwise seen from above.
    Turn(f32),
    /// Set the selected capital's scale.
    Scale(f32),
    /// Delete the selected capital.
    Delete,
    /// Copy the selected capital.
    Duplicate,
    /// Place the slice of the Add list whose name holds the text, at a world point.
    Add(String, [f32; 2]),
    /// Undo and redo one step.
    Undo,
    Redo,
    /// Save into the area folder.
    Save,
    /// Save, and pack the area into a pak at this path.
    Pak(PathBuf),
    /// Click at a window point with the stand-in pointer.
    Click([f32; 2]),
    /// Drag with the stand-in pointer from one window point to another.
    Drag([f32; 2], [f32; 2]),
    /// Drag the selected capital with the stand-in pointer to a world point.
    DragTo([f32; 2]),
    /// Show another region of the level.
    Region((i32, i32)),
    /// Answer the question about unsaved changes: save, discard or cancel.
    Answer(Answer),
    /// Show a part of the panels: the Add list (`add`), the capital list (`capitals`), or the
    /// area window (`area`).
    Show(String),
    /// Close the editor, dropping unsaved changes.
    Quit,
}

fn numbers<const N: usize>(text: &str) -> Option<[f32; N]> {
    let mut parsed = [0.0; N];
    let mut parts = text.split(',');
    for slot in &mut parsed {
        *slot = parts.next()?.trim().parse().ok()?;
    }
    parts.next().is_none().then_some(parsed)
}

/// Reads steps separated by semicolons, such as `select Temple; move 10,0,0; turn 45; save`.
pub fn parse_steps(text: &str) -> Result<Vec<Step>, String> {
    let mut steps = Vec::new();
    for part in text
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let mut words = part.split_whitespace();
        let name = words.next().unwrap_or_default();
        let rest: Vec<&str> = words.collect();
        let bad = || format!("cannot read the step {part:?}");
        let one = || {
            rest.first()
                .copied()
                .filter(|_| rest.len() == 1)
                .ok_or_else(bad)
        };
        let step = match name {
            "select" if !rest.is_empty() => Step::Select(rest.join(" ").to_lowercase()),
            "move" => Step::Move(numbers(one()?).ok_or_else(bad)?),
            "moveto" => Step::MoveTo(numbers(one()?).ok_or_else(bad)?),
            "turn" => Step::Turn(one()?.parse().map_err(|_| bad())?),
            "scale" => Step::Scale(one()?.parse().map_err(|_| bad())?),
            "pak" => Step::Pak(PathBuf::from(one()?)),
            "click" => Step::Click(numbers(one()?).ok_or_else(bad)?),
            "show" if matches!(one()?, "add" | "capitals" | "area") => {
                Step::Show(one()?.to_owned())
            }
            "dragto" => Step::DragTo(numbers(one()?).ok_or_else(bad)?),
            "region" => {
                let [x, y] = numbers::<2>(one()?).ok_or_else(bad)?;
                Step::Region((x as i32, y as i32))
            }
            "answer" => Step::Answer(match one()? {
                "save" => Answer::Save,
                "discard" => Answer::Discard,
                "cancel" => Answer::Cancel,
                _ => return Err(bad()),
            }),
            "add" | "drag" if rest.len() == 2 => {
                let second = numbers(rest[1]).ok_or_else(bad)?;
                if name == "add" {
                    Step::Add(rest[0].to_lowercase(), second)
                } else {
                    Step::Drag(numbers(rest[0]).ok_or_else(bad)?, second)
                }
            }
            "delete" | "duplicate" | "undo" | "redo" | "save" | "quit" if rest.is_empty() => {
                match name {
                    "delete" => Step::Delete,
                    "duplicate" => Step::Duplicate,
                    "undo" => Step::Undo,
                    "redo" => Step::Redo,
                    "save" => Step::Save,
                    _ => Step::Quit,
                }
            }
            _ => return Err(bad()),
        };
        steps.push(step);
    }
    Ok(steps)
}

/// The steps still to run.
#[derive(Resource, Debug, Default)]
pub struct Script {
    steps: VecDeque<Step>,
    /// Frames since the region appeared, until the first step.
    waited: u32,
    /// Frames the step in front has run for.
    frame: u32,
    /// The window points of the drag that the step in front turned into.
    drag: Option<(Vec2, Vec2)>,
    /// The step that failed, with the reason.
    pub failed: Option<String>,
}

impl Script {
    /// A script of these steps.
    pub fn new(steps: Vec<Step>) -> Self {
        Self {
            steps: steps.into(),
            ..Self::default()
        }
    }

    /// Whether every step has run.
    pub fn done(&self) -> bool {
        self.steps.is_empty()
    }
}

/// What one frame of a step did.
enum Outcome {
    /// The step needs more frames.
    Again,
    /// The step is over.
    Over,
    /// The step cannot be done.
    Failed(String),
}

fn describe(editor: &Editor) -> String {
    match editor
        .selected
        .and_then(|index| Some((index, editor.scene.get(index)?)))
    {
        Some((index, capital)) => format!(
            "capital {index} {} at {:.2} {:.2} {:.2}, turned {:.1} deg, scale {}, file {}{}",
            capital.short_name(),
            capital.position[0],
            capital.position[1],
            capital.position[2],
            capital.yaw().to_degrees(),
            capital.scale.unwrap_or(1.0),
            editor.scene.file_name_of(capital),
            if editor.scene.is_added(index) {
                " (new)"
            } else if editor.scene.is_changed(index) {
                " (changed)"
            } else {
                ""
            }
        ),
        None => "nothing selected".to_owned(),
    }
}

fn run_step(
    step: &Step,
    frame: u32,
    editor: &mut Editor,
    loading: &Loading,
    stand_in: &mut StandIn,
    script_drag: &mut Option<(Vec2, Vec2)>,
    to_window: &dyn Fn([f32; 3]) -> Option<Vec2>,
) -> Outcome {
    let needs_selection = matches!(
        step,
        Step::Move(_)
            | Step::MoveTo(_)
            | Step::Turn(_)
            | Step::Scale(_)
            | Step::Delete
            | Step::Duplicate
    );
    if needs_selection && editor.selected.is_none() {
        return Outcome::Failed("no capital is selected".to_owned());
    }
    match step {
        Step::Select(text) => {
            let found = editor
                .scene
                .capitals
                .iter()
                .enumerate()
                .position(|(index, capital)| {
                    !capital.deleted
                        && (capital.id.eq_ignore_ascii_case(text)
                            || editor.scene.search_text[index].contains(text.as_str()))
                });
            if found.is_none() {
                return Outcome::Failed(format!("no capital matches {text:?}"));
            }
            editor.selected = found;
        }
        Step::Move([east, north, up]) => editor.change_selected(|capital| Capital {
            position: [
                capital.position[0] + east,
                capital.position[1] + north,
                capital.position[2] + up,
            ],
            ..capital.clone()
        }),
        Step::MoveTo([x, y]) => {
            if let Some(index) = editor.selected
                && let Some(capital) = editor.scene.get(index)
            {
                let lift = editor.lift_of(capital);
                editor.move_to(index, *x, *y, lift);
            }
        }
        Step::Turn(degrees) => {
            editor.change_selected(|capital| turned(capital, degrees.to_radians()));
        }
        Step::Scale(scale) => editor.change_selected(|capital| scaled(capital, *scale)),
        Step::Delete => editor.delete_selected(),
        Step::Duplicate => editor.duplicate_selected(),
        Step::Add(text, [x, y]) => {
            let Some(palette) = editor
                .palette
                .as_ref()
                .filter(|(level, _)| *level == editor.level)
                .map(|(_, palette)| palette.clone())
            else {
                if frame == 0 && !loading.palette_busy() {
                    editor.actions.push(Action::LoadPalette);
                }
                return Outcome::Again;
            };
            let Some(entry) = palette
                .iter()
                .find(|entry| entry.sample.short_name().eq_ignore_ascii_case(text))
                .or_else(|| {
                    palette
                        .iter()
                        .find(|entry| entry.search_text.contains(text.as_str()))
                })
            else {
                return Outcome::Failed(format!("no placed slice matches {text:?}"));
            };
            editor.start_placing(entry.clone());
            if editor.placing.is_some() {
                editor.place(*x, *y);
            }
        }
        Step::Undo => editor.undo(),
        Step::Redo => editor.redo(),
        Step::Save => {
            editor.save();
        }
        Step::Pak(path) => {
            editor.build_pak(Some(path.clone()));
        }
        Step::Click(at) => {
            stand_in.position = Some(Vec2::from(*at));
            stand_in.pressed = frame == 1;
            if frame < 2 {
                return Outcome::Again;
            }
        }
        Step::DragTo([x, y]) => {
            // The drag starts on the capital's ground point and ends on the target's.
            if frame == 0 {
                let ground = |x: f32, y: f32| {
                    let z = editor
                        .region
                        .as_ref()
                        .map_or(0.0, |data| data.ground_at(x, y));
                    to_window([x, y, z])
                };
                let from = editor
                    .selected
                    .and_then(|index| editor.scene.get(index))
                    .and_then(|capital| ground(capital.position[0], capital.position[1]));
                let (Some(from), Some(to)) = (from, ground(*x, *y)) else {
                    return Outcome::Failed("the drag is not in the view".to_owned());
                };
                *script_drag = Some((from, to));
            }
            let Some((from, to)) = *script_drag else {
                return Outcome::Failed("no drag".to_owned());
            };
            return run_step(
                &Step::Drag(from.into(), to.into()),
                frame,
                editor,
                loading,
                stand_in,
                script_drag,
                to_window,
            );
        }
        Step::Region(key) => editor.actions.push(Action::LoadRegion {
            level: editor.level.clone(),
            key: *key,
            move_camera: false,
        }),
        Step::Answer(answer) => {
            if editor.pending.is_none() {
                return Outcome::Failed("nothing was asked".to_owned());
            }
            editor.answer_pending(*answer);
        }
        Step::Drag(from, to) => {
            let (from, to) = (Vec2::from(*from), Vec2::from(*to));
            // One frame to point, one to press, then the way across, then the release.
            let along = (frame.saturating_sub(1) as f32 / DRAG_FRAMES as f32).min(1.0);
            stand_in.position = Some(from.lerp(to, along));
            stand_in.pressed = (1..=DRAG_FRAMES + 2).contains(&frame);
            if frame < DRAG_FRAMES + 4 {
                return Outcome::Again;
            }
        }
        Step::Show(what) => match what.as_str() {
            "add" => editor.add_list = true,
            "capitals" => editor.add_list = false,
            _ => editor.area_window = true,
        },
        Step::Quit => editor.quit = true,
    }
    Outcome::Over
}

/// Runs the steps, one a frame or one over several frames.
pub fn run_script(
    script: Option<ResMut<Script>>,
    mut editor: ResMut<Editor>,
    loading: Res<Loading>,
    mut stand_in: ResMut<StandIn>,
    area: Res<ViewArea>,
    camera: Single<(&Transform, &Projection), With<WorldCamera>>,
) {
    let Some(mut script) = script else {
        return;
    };
    if script.done() || script.failed.is_some() || editor.region.is_none() || loading.busy() {
        return;
    }
    if script.waited < START_FRAMES {
        script.waited += 1;
        return;
    }
    let Some(step) = script.steps.front().cloned() else {
        return;
    };
    let editor = &mut *editor;
    let error_before = editor.error.clone();
    let (transform, projection) = *camera;
    let to_window = |point: [f32; 3]| {
        let Projection::Perspective(perspective) = projection else {
            return None;
        };
        let lens = Lens {
            transform: *transform,
            fov: perspective.fov,
        };
        let (at, _) = lens.project(&area, to_engine(point))?;
        area.holds(at).then_some(at)
    };
    let script = &mut *script;
    let outcome = run_step(
        &step,
        script.frame,
        editor,
        &loading,
        &mut stand_in,
        &mut script.drag,
        &to_window,
    );
    let failure = match outcome {
        Outcome::Again => {
            script.frame += 1;
            return;
        }
        Outcome::Failed(reason) => Some(reason),
        // A step that put an error in the status line failed.
        Outcome::Over => editor
            .error
            .clone()
            .filter(|_| editor.error != error_before),
    };
    script.frame = 0;
    script.steps.pop_front();
    match failure {
        Some(reason) => {
            error!("script: {step:?} failed: {reason}");
            script.failed = Some(format!("{step:?}: {reason}"));
        }
        None => info!("script: {step:?}: {}; {}", describe(editor), editor.status),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_read_from_text() {
        let steps = parse_steps(
            "select Temple_D; move 10,0,-1.5 ;moveto 9300,2600; turn -45; scale 2; duplicate; \
             add Master_Tree 9310.5,2611; undo; redo; delete; save; pak out/a.pak; \
             click 800,450; drag 800,450 900,500; dragto 9300,2600; \
             region 4,2; show add; answer discard; quit;",
        )
        .expect("parse");
        assert_eq!(
            steps,
            [
                Step::Select("temple_d".to_owned()),
                Step::Move([10.0, 0.0, -1.5]),
                Step::MoveTo([9300.0, 2600.0]),
                Step::Turn(-45.0),
                Step::Scale(2.0),
                Step::Duplicate,
                Step::Add("master_tree".to_owned(), [9310.5, 2611.0]),
                Step::Undo,
                Step::Redo,
                Step::Delete,
                Step::Save,
                Step::Pak(PathBuf::from("out/a.pak")),
                Step::Click([800.0, 450.0]),
                Step::Drag([800.0, 450.0], [900.0, 500.0]),
                Step::DragTo([9300.0, 2600.0]),
                Step::Region((4, 2)),
                Step::Show("add".to_owned()),
                Step::Answer(Answer::Discard),
                Step::Quit,
            ]
        );
        assert_eq!(parse_steps(" ; ").unwrap(), []);
        for bad in [
            "fly",
            "move 1,2",
            "turn",
            "delete now",
            "drag 1,2",
            "add x",
            "answer maybe",
        ] {
            assert!(parse_steps(bad).is_err(), "{bad}");
        }
    }
}
