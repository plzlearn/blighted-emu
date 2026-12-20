// SPDX-License-Identifier: AGPL-3.0-or-later
//! Why the client counts a rollback of its own character.
//!
//! The client keeps what it predicted for every input. For each own state from the server,
//! [`host::OWN_STATE`] looks up the prediction of the same number and [`host::STATES_DIFFER`]
//! compares the two. The rollback count goes up when they differ, or when one of the character's
//! components reports a difference. The game skips all of it while the client's switch
//! ([`CLIENT_ALLOWS`]) is off or some bits of a state are set.
//!
//! This module only reads. It logs each counted rollback with both sides, each action mismatch
//! the game did not count, every change of the switch and of those bits, the updates around a
//! position gap, and a summary every ten seconds.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::{CStr, c_char};
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;

use crate::{log, lua};

/// The game's own functions.
pub static ORIGINAL_OWN_STATE: AtomicUsize = AtomicUsize::new(0);
pub static ORIGINAL_STATES_DIFFER: AtomicUsize = AtomicUsize::new(0);
pub static ORIGINAL_ALLOW: AtomicUsize = AtomicUsize::new(0);

// The client object.
const CLIENT_OWNER: usize = 0x8;
const CLIENT_ROLLBACKS: usize = 0x40C;
/// The byte that lets the client compare and roll back at all.
const CLIENT_ALLOWS: usize = 0x16D3;
// The character the client object belongs to: its components that take part in the comparison.
const OWNER_COMPONENTS: usize = 0xCF0;
/// Its present state, whose script flags the comparison also asks for.
const OWNER_STATE: usize = 0xCD0;
// A state.
const STATE_NUMBER: usize = 0x8;
const STATE_MIGRATION: usize = 0xC;
const STATE_SLOTS: usize = 0x50;
const STATE_ANIMATIONS: usize = 0x70;
const STATE_FLAGS: usize = 0x450;
const STATE_POSITION: usize = 0x460;
const STATE_ROTATION: usize = 0x470;
/// Inferred to be the velocity: the vector after position and rotation.
const STATE_VELOCITY: usize = 0x480;
const STATE_SCRIPT_FLAGS: usize = 0x612;
/// The bit of [`STATE_FLAGS`] that must be the same on both sides.
const COMPARED_FLAG: u16 = 1 << 13;
const SLOT_LEN: usize = 0x10;
const ANIMATION_LEN: usize = 0x38;
// The functions of a component: its type name, and whether it found a difference.
const COMPONENT_NAME: usize = 0x8;
const COMPONENT_DIFFERS: usize = 0x60;

/// More entries than any list here has; a longer one is not what we think it is.
const MAX_ENTRIES: usize = 64;
/// Rollbacks that get their own lines, so a bad session cannot fill the disk.
const MAX_LOGGED: u32 = 3000;
/// A position gap worth its own lines, meters, and how many such lines a session may have.
const GAP: f32 = 0.25;
const MAX_GAP_LINES: u32 = 12_000;
/// How many updates from before a gap are logged with it.
const LEAD: usize = 12;
/// How many callers of the switch are named.
const CALLERS: usize = 8;
const REPORT_EVERY: Duration = Duration::from_secs(10);

/// One action slot of a state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slot {
    first: u32,
    started: u16,
    second: u32,
    seconds: f32,
}

/// One animation layer of a state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Animation {
    started: u16,
    sequence: u32,
    layer: u32,
}

/// What is read of one side's state.
#[derive(Debug, Clone, PartialEq)]
pub struct Side {
    number: u16,
    migration: u8,
    flags: u16,
    script_flags: u8,
    position: [f32; 3],
    rotation: [f32; 4],
    velocity: [f32; 3],
    slots: Vec<Slot>,
    animations: Vec<Animation>,
}

struct Comparison {
    predicted: Side,
    server: Side,
    differ: bool,
    components: Vec<String>,
    /// The client's switch.
    allows: u8,
    /// The script flags of the character's present state, when it has one of the same type.
    present: Option<u8>,
}

#[derive(Default)]
struct Window {
    since: Option<Instant>,
    states: u32,
    rollbacks: u32,
    by_action: u32,
    by_component: u32,
    farthest: f32,
    migration: Option<u8>,
    logged: u32,
    uncounted: u32,
    uncounted_logged: u32,
    last_mismatch: Option<(Actions, Actions)>,
    switches: Option<(u8, u8, u8, Option<u8>)>,
    switch_lines: u32,
    gap_open: bool,
    gap_lines: u32,
    lead: VecDeque<String>,
}

/// The action of each slot of a state, without its start.
type Actions = Vec<(u32, u32)>;

thread_local! {
    static LAST: RefCell<Option<Comparison>> = const { RefCell::new(None) };
}
static LAST_ALLOW: Mutex<Option<(usize, bool)>> = Mutex::new(None);
static WINDOW: Mutex<Option<Window>> = Mutex::new(None);

type OwnState = unsafe extern "system-unwind" fn(usize, usize, usize, usize) -> usize;

unsafe fn read<T: Copy>(at: usize) -> T {
    // SAFETY: the caller names a field of a live game object.
    unsafe { (at as *const T).read_unaligned() }
}

/// The addresses of the entries of the list (begin and end pointer) at `at`.
unsafe fn entries(at: usize, len: usize) -> Vec<usize> {
    // SAFETY: as the caller promises.
    let (begin, end) = unsafe { (read::<usize>(at), read::<usize>(at + 8)) };
    if begin == 0 || end < begin || (end - begin) / len > MAX_ENTRIES {
        return Vec::new();
    }
    (begin..end).step_by(len).collect()
}

/// # Safety
///
/// `state` must be a live state of the game.
unsafe fn side(state: usize) -> Side {
    // SAFETY: as the caller promises.
    unsafe {
        Side {
            number: read(state + STATE_NUMBER),
            migration: read(state + STATE_MIGRATION),
            flags: read(state + STATE_FLAGS),
            script_flags: read(state + STATE_SCRIPT_FLAGS),
            position: read(state + STATE_POSITION),
            rotation: read(state + STATE_ROTATION),
            velocity: read(state + STATE_VELOCITY),
            slots: entries(state + STATE_SLOTS, SLOT_LEN)
                .into_iter()
                .map(|at| Slot {
                    first: read(at),
                    started: read(at + 4),
                    second: read(at + 8),
                    seconds: read(at + 12),
                })
                .collect(),
            animations: entries(state + STATE_ANIMATIONS, ANIMATION_LEN)
                .into_iter()
                .map(|at| Animation {
                    started: read(at + 8),
                    sequence: read(at + 0xC),
                    layer: read(at + 0x28),
                })
                .collect(),
        }
    }
}

/// The script flags of the character's present state. `None` when there is none, or when it is
/// not of the type of `like`.
unsafe fn present_flags(client: usize, like: usize) -> Option<u8> {
    // SAFETY: as the caller promises: the game's comparison follows the same pointers.
    unsafe {
        let owner: usize = read(client + CLIENT_OWNER);
        if owner == 0 {
            return None;
        }
        let state: usize = read(owner + OWNER_STATE);
        (state != 0 && read::<usize>(state) == read::<usize>(like))
            .then(|| read(state + STATE_SCRIPT_FLAGS))
    }
}

/// The components of the character that report a difference, by type name.
///
/// The game asked each of them just before, on this thread.
unsafe fn differing_components(client: usize) -> Vec<String> {
    // SAFETY: as the caller promises: the game walks the same list right before.
    unsafe {
        let owner: usize = read(client + CLIENT_OWNER);
        if owner == 0 {
            return Vec::new();
        }
        entries(owner + OWNER_COMPONENTS, size_of::<usize>())
            .into_iter()
            .filter_map(|at| {
                let component: usize = read(at);
                if component == 0 {
                    return None;
                }
                let table: usize = read(component);
                let differs: unsafe extern "system-unwind" fn(usize) -> u8 =
                    std::mem::transmute(read::<usize>(table + COMPONENT_DIFFERS));
                if differs(component) == 0 {
                    return None;
                }
                let name: unsafe extern "system-unwind" fn(usize) -> *const c_char =
                    std::mem::transmute(read::<usize>(table + COMPONENT_NAME));
                let name = name(component);
                Some(if name.is_null() {
                    "no name".to_owned()
                } else {
                    CStr::from_ptr(name).to_string_lossy().into_owned()
                })
            })
            .collect()
    }
}

/// Runs in place of the game's comparison of the predicted and the server's state.
///
/// # Safety
///
/// Only the game calls it, after [`ORIGINAL_STATES_DIFFER`] is set.
pub unsafe extern "system-unwind" fn on_states_differ(
    client: usize,
    predicted: usize,
    server: usize,
    d: usize,
) -> usize {
    // SAFETY: the trampoline of the function this one replaces.
    let result = unsafe {
        let original: OwnState =
            std::mem::transmute(ORIGINAL_STATES_DIFFER.load(Ordering::Acquire));
        original(client, predicted, server, d)
    };
    let _ = catch_unwind(|| {
        // SAFETY: the game just read both states.
        let comparison = unsafe {
            Comparison {
                predicted: side(predicted),
                server: side(server),
                differ: result & 0xFF != 0,
                components: differing_components(client),
                allows: read(client + CLIENT_ALLOWS),
                present: present_flags(client, predicted),
            }
        };
        LAST.with_borrow_mut(|last| *last = Some(comparison));
    });
    result
}

/// Runs in place of the game's function that takes one own state from the server.
///
/// # Safety
///
/// Only the game calls it, after [`ORIGINAL_OWN_STATE`] is set.
pub unsafe extern "system-unwind" fn on_own_state(
    client: usize,
    server: usize,
    c: usize,
    d: usize,
) -> usize {
    let _ = catch_unwind(|| LAST.with_borrow_mut(|last| *last = None));
    // SAFETY: the client object lives through the call, which uses it to its end; the function
    // is the trampoline of the one this replaces.
    let (before, result, after) = unsafe {
        let original: OwnState = std::mem::transmute(ORIGINAL_OWN_STATE.load(Ordering::Acquire));
        let before: u32 = read(client + CLIENT_ROLLBACKS);
        let result = original(client, server, c, d);
        (before, result, read::<u32>(client + CLIENT_ROLLBACKS))
    };
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let last = LAST.with_borrow_mut(Option::take);
        if let Some(last) = last {
            record(&last, after, after != before);
        } else if after != before {
            log::line(&format!("rollback {after}: without a comparison"));
        }
    }));
    result
}

/// Runs in place of the game's function that turns the client's switch on or off.
///
/// # Safety
///
/// Only the game calls it, after [`ORIGINAL_ALLOW`] is set.
pub unsafe extern "system-unwind" fn on_allow(this: usize, on: usize, c: usize, d: usize) -> usize {
    let _ = catch_unwind(|| {
        let now = (this, on & 0xFF != 0);
        let Ok(mut last) = LAST_ALLOW.try_lock() else {
            return;
        };
        if last.replace(now) == Some(now) {
            return;
        }
        let mut callers = [std::ptr::null_mut(); CALLERS];
        // SAFETY: the list has room for as many addresses as asked for.
        let found = unsafe {
            RtlCaptureStackBackTrace(
                0,
                CALLERS as u32,
                callers.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        };
        let base = lua::BASE.load(Ordering::Acquire);
        let callers: Vec<String> = callers[..usize::from(found)]
            .iter()
            .map(|&at| format!("{:x}", (at as usize).wrapping_sub(base)))
            .collect();
        log::line(&format!(
            "rollback switch set to {} for {this:x}, called from {}",
            u8::from(now.1),
            callers.join(" ")
        ));
    });
    // SAFETY: the trampoline of the function this one replaces.
    unsafe {
        let original: OwnState = std::mem::transmute(ORIGINAL_ALLOW.load(Ordering::Acquire));
        original(this, on, c, d)
    }
}

fn record(last: &Comparison, count: u32, rolled_back: bool) {
    let Ok(mut window) = WINDOW.try_lock() else {
        return;
    };
    let window = window.get_or_insert_with(Window::default);
    for line in window.take(last, count, rolled_back, Instant::now()) {
        log::line(&line);
    }
}

impl Window {
    /// Takes one comparison in and gives the lines to log for it.
    fn take(
        &mut self,
        last: &Comparison,
        count: u32,
        rolled_back: bool,
        now: Instant,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        let (ours, server) = (&last.predicted, &last.server);
        let since = *self.since.get_or_insert(now);
        if self.migration != Some(server.migration) {
            self.migration = Some(server.migration);
            lines.push(format!(
                "own state {}: migration number {}, rollback count {count}",
                server.number, server.migration
            ));
        }
        let switches = (
            last.allows,
            ours.script_flags,
            server.script_flags,
            last.present,
        );
        if self.switches != Some(switches) && self.switch_lines < MAX_LOGGED {
            self.switches = Some(switches);
            self.switch_lines += 1;
            lines.push(format!(
                "switches at state {}: allowed {}, script flags ours {:02x} server {:02x} present {}",
                server.number,
                last.allows,
                ours.script_flags,
                server.script_flags,
                last.present.map_or("none".to_owned(), |x| format!("{x:02x}"))
            ));
        }
        self.states += 1;
        if rolled_back {
            self.rollbacks += 1;
            if last.differ {
                self.by_action += 1;
            } else {
                self.by_component += 1;
            }
            if self.logged < MAX_LOGGED {
                self.logged += 1;
                lines.push(format!(
                    "rollback {count}: {}",
                    describe(ours, server, last.differ, &last.components)
                ));
            }
        }
        self.uncounted_mismatch(last, rolled_back, &mut lines);
        self.gap(ours, server, &mut lines);
        if now - since >= REPORT_EVERY {
            lines.push(format!(
                "own states: {} compared, {} rollbacks ({} by state, {} by component), {} action mismatches not counted, farthest {:.3} m, allowed {}, count {count}",
                self.states,
                self.rollbacks,
                self.by_action,
                self.by_component,
                self.uncounted,
                self.farthest,
                last.allows
            ));
            self.since = Some(now);
            self.states = 0;
            self.rollbacks = 0;
            self.by_action = 0;
            self.by_component = 0;
            self.uncounted = 0;
            self.farthest = 0.0;
        }
        lines
    }

    /// An action that is not the same on both sides although the game counted no rollback: one
    /// line for each new pair of actions.
    fn uncounted_mismatch(
        &mut self,
        last: &Comparison,
        rolled_back: bool,
        lines: &mut Vec<String>,
    ) {
        let pair = (actions(&last.predicted), actions(&last.server));
        if rolled_back || pair.0 == pair.1 {
            self.last_mismatch = None;
            return;
        }
        self.uncounted += 1;
        if self.last_mismatch.as_ref() != Some(&pair) && self.uncounted_logged < MAX_LOGGED {
            self.uncounted_logged += 1;
            lines.push(format!(
                "not counted: {}",
                describe(&last.predicted, &last.server, last.differ, &last.components)
            ));
        }
        self.last_mismatch = Some(pair);
    }

    /// While the positions are more than [`GAP`] apart: a line for each update, after the
    /// [`LEAD`] updates before it.
    fn gap(&mut self, ours: &Side, server: &Side, lines: &mut Vec<String>) {
        let apart = distance(ours, server);
        self.farthest = self.farthest.max(apart);
        let line = movement(ours, server);
        let wide = apart > GAP;
        if (wide || self.gap_open) && self.gap_lines < MAX_GAP_LINES {
            if !self.gap_open {
                self.gap_lines += self.lead.len() as u32;
                lines.extend(self.lead.drain(..).map(|x| format!("gap lead {x}")));
            }
            self.gap_lines += 1;
            lines.push(format!(
                "gap {} {line}",
                if wide { "open" } else { "closed" }
            ));
        } else {
            if self.lead.len() == LEAD {
                self.lead.pop_front();
            }
            self.lead.push_back(line);
        }
        self.gap_open = wide;
    }
}

fn actions(side: &Side) -> Actions {
    side.slots.iter().map(|s| (s.first, s.second)).collect()
}

/// Where both sides are and what they do: position, facing in degrees, velocity, action.
fn movement(ours: &Side, server: &Side) -> String {
    let one = |side: &Side| {
        let [x, y, z] = side.position;
        let [qx, qy, qz, qw] = side.rotation;
        let facing = (2.0 * (qw * qz + qx * qy))
            .atan2(1.0 - 2.0 * (qy * qy + qz * qz))
            .to_degrees();
        let [vx, vy, vz] = side.velocity;
        format!(
            "{x:.3} {y:.3} {z:.3} facing {facing:.1} velocity {vx:.2} {vy:.2} {vz:.2} {}",
            slot(side.slots.first())
        )
    };
    format!(
        "{}: {:.3} m; ours {}; server {}",
        server.number,
        distance(ours, server),
        one(ours),
        one(server)
    )
}

fn distance(a: &Side, b: &Side) -> f32 {
    a.position
        .iter()
        .zip(b.position)
        .map(|(a, b)| (a - b).powi(2))
        .sum::<f32>()
        .sqrt()
}

/// One line on why the two sides did not match. "ours" is the client's prediction.
pub fn describe(ours: &Side, server: &Side, differ: bool, components: &[String]) -> String {
    let mut text = format!(
        "state {} (ours {}), {}",
        server.number,
        ours.number,
        if differ {
            "states differ"
        } else {
            "states match"
        }
    );
    if (ours.flags ^ server.flags) & COMPARED_FLAG != 0 {
        text.push_str(", FLAG differs");
    }
    if !components.is_empty() {
        let _ = write!(text, ", components {}", components.join("+"));
    }
    for index in 0..ours.slots.len().max(server.slots.len()) {
        let (a, b) = (ours.slots.get(index), server.slots.get(index));
        let key = |slot: Option<&Slot>| slot.map(|s| (s.first, s.started, s.second));
        if key(a) != key(b) {
            let _ = write!(text, "; slot {index} ours {} server {}", slot(a), slot(b));
        }
    }
    for index in 0..ours.animations.len().max(server.animations.len()) {
        let (a, b) = (ours.animations.get(index), server.animations.get(index));
        if a != b {
            let one = |x: Option<&Animation>| {
                x.map_or("none".to_owned(), |x| {
                    format!("{:08x}@{}/{:08x}", x.sequence, x.started, x.layer)
                })
            };
            let _ = write!(
                text,
                "; animation {index} ours {} server {}",
                one(a),
                one(b)
            );
        }
    }
    let _ = write!(
        text,
        "; flags ours {:04x}/{:02x} server {:04x}/{:02x}; {:.3} m apart, server at {:.2} {:.2} {:.2}",
        ours.flags,
        ours.script_flags,
        server.flags,
        server.script_flags,
        distance(ours, server),
        server.position[0],
        server.position[1],
        server.position[2]
    );
    text
}

fn slot(slot: Option<&Slot>) -> String {
    slot.map_or("none".to_owned(), |s| {
        format!(
            "{:08x}/{:08x}@{} {:.2}s",
            s.first, s.second, s.started, s.seconds
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state in our own memory, laid out as the game's.
    fn state(number: u16, slots: &[u8], z: f32) -> Vec<u8> {
        let mut bytes = vec![0_u8; 0x6B0];
        let mut put = |at: usize, value: &[u8]| bytes[at..at + value.len()].copy_from_slice(value);
        put(STATE_NUMBER, &number.to_le_bytes());
        put(STATE_MIGRATION, &[3]);
        put(STATE_FLAGS, &0x53D3_u16.to_le_bytes());
        put(STATE_POSITION + 8, &z.to_le_bytes());
        let begin = slots.as_ptr() as usize;
        put(STATE_SLOTS, &begin.to_le_bytes());
        put(STATE_SLOTS + 8, &(begin + slots.len()).to_le_bytes());
        bytes
    }

    fn slot_bytes(first: u32, started: u16, second: u32) -> Vec<u8> {
        let mut bytes = first.to_le_bytes().to_vec();
        bytes.extend(u32::from(started).to_le_bytes());
        bytes.extend(second.to_le_bytes());
        bytes.extend(0.5_f32.to_le_bytes());
        bytes
    }

    #[test]
    fn a_line_names_what_differs() {
        let (a, b) = (slot_bytes(0x1A, 40, 0xAA), slot_bytes(0x1A, 41, 0xAA));
        let (ours, server) = (state(42, &a, 1.0), state(42, &b, 1.5));
        // SAFETY: both are whole states whose slot lists live on.
        let (ours, server) =
            unsafe { (side(ours.as_ptr() as usize), side(server.as_ptr() as usize)) };
        assert_eq!(ours.slots.len(), 1);
        let text = describe(&ours, &server, true, &[]);
        assert!(
            text.contains("slot 0 ours 0000001a/000000aa@40 0.50s server 0000001a/000000aa@41")
        );
        assert!(text.contains("0.500 m apart"), "{text}");
        assert!(!text.contains("FLAG") && !text.contains("animation"));
        let same = describe(&ours, &ours, false, &["Movement".to_owned()]);
        assert!(same.contains("states match, components Movement"));
        assert!(!same.contains("slot"));
    }
    #[test]
    fn what_the_game_does_not_count_is_logged() {
        let (a, b) = (slot_bytes(0x19, 40, 0xAA), slot_bytes(0x1A, 40, 0xBB));
        // SAFETY: each is a whole state whose slot list lives on.
        let one = |slots: &[u8], z: f32| unsafe { side(state(42, slots, z).as_ptr() as usize) };
        let comparison = |ours: Side, server: Side, allows: u8| Comparison {
            predicted: ours,
            server,
            differ: false,
            components: Vec::new(),
            allows,
            present: None,
        };
        let now = Instant::now();
        let mut window = Window::default();
        let mut take = |c: &Comparison| window.take(c, 7, false, now).join("\n");

        let first = take(&comparison(one(&a, 1.0), one(&a, 1.1), 1));
        assert!(first.contains("allowed 1"), "{first}");
        assert!(!first.contains("gap") && !first.contains("not counted"));
        // Nothing new: nothing to say.
        assert_eq!(take(&comparison(one(&a, 1.0), one(&a, 1.1), 1)), "");

        let apart = take(&comparison(one(&a, 1.0), one(&b, 2.0), 0));
        assert!(apart.contains("allowed 0"), "{apart}");
        assert_eq!(apart.matches("not counted").count(), 1);
        assert_eq!(apart.matches("gap lead").count(), 2);
        assert!(apart.contains("gap open 42: 1.000 m"), "{apart}");

        // The same pair of actions is not named again; the gap goes on, then closes.
        let again = take(&comparison(one(&a, 1.0), one(&b, 2.0), 0));
        assert!(!again.contains("not counted") && again.contains("gap open"));
        let closed = take(&comparison(one(&a, 1.0), one(&a, 1.0), 0));
        assert!(closed.contains("gap closed"), "{closed}");
    }
}
