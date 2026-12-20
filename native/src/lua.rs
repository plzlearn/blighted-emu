// SPDX-License-Identifier: AGPL-3.0-or-later
//! The global Lua table `ProjectNP`, added to each script context as the game adds `typeid`.
//!
//! A Lua error jumps over the frames between it and its handler. So arguments are checked before
//! a call that could fail, and no Rust value that needs cleanup is alive during one.

use std::ffi::{c_char, c_int, c_void};
use std::panic::catch_unwind;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use windows_sys::Win32::System::Threading::GetCurrentThreadId;

use crate::host::{self, Site};
use crate::{frame, log, net};

/// The game's own script context constructor.
pub static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The game module's base.
pub static BASE: AtomicUsize = AtomicUsize::new(0);
/// Lines the mods wrote, to stop one from filling the disk.
static LINES: AtomicU64 = AtomicU64::new(0);

/// The script contexts that exist now. The game makes one for each UI canvas and frees it with the
/// canvas, so a `lua_State` may be used only while its context is in this list.
static LIVE: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// The game's own destructor of a script context.
pub static ORIGINAL_END: AtomicUsize = AtomicUsize::new(0);
/// Calls of `ProjectNP.Version`.
static VERSION_CALLS: AtomicU64 = AtomicU64::new(0);

/// A Lua state.
pub type State = *mut c_void;
/// A function Lua can call.
pub type Function = unsafe extern "C-unwind" fn(State) -> c_int;

/// The index of the table of globals.
pub const GLOBALS: c_int = -10_002;
/// The name of our table.
const TABLE: &str = "ProjectNP";
/// The type number of a table.
const TYPE_TABLE: c_int = 5;
/// The type number of a string.
const TYPE_STRING: c_int = 4;
/// The type number of a number.
const TYPE_NUMBER: c_int = 3;
/// The longest line a mod may log, and how many.
const LINE_BYTES: usize = 500;
const MOST_LINES: u64 = 10_000;

const FUNCTIONS: [(&str, Function); 6] = [
    ("Version", version),
    ("Frames", frames),
    ("Log", log_line),
    ("Connected", connected),
    ("Send", send),
    ("Receive", receive),
];

/// The game's Lua functions.
#[derive(Debug, Clone, Copy)]
pub struct Api {
    base: usize,
}

macro_rules! call {
    ($self:ident, $site:ident, fn($($arg:ident: $ty:ty),*) $(-> $ret:ty)?) => {{
        let function: unsafe extern "C-unwind" fn($($ty),*) $(-> $ret)? =
            std::mem::transmute(host::address($self.base, host::$site as Site));
        function($($arg),*)
    }};
}

#[allow(clippy::missing_safety_doc, missing_docs)]
impl Api {
    /// The functions of the game module at `base`.
    ///
    /// # Safety
    ///
    /// [`host::check`] must have accepted the module.
    pub unsafe fn new(base: usize) -> Self {
        Self { base }
    }
    pub unsafe fn create_table(self, l: State, array: c_int, records: c_int) {
        unsafe {
            call!(
                self,
                LUA_CREATETABLE,
                fn(l: State, array: c_int, records: c_int)
            )
        }
    }
    pub unsafe fn get_field(self, l: State, index: c_int, name: *const c_char) {
        unsafe {
            call!(
                self,
                LUA_GETFIELD,
                fn(l: State, index: c_int, name: *const c_char)
            )
        }
    }
    pub unsafe fn pcall(self, l: State, args: c_int, results: c_int, handler: c_int) -> c_int {
        unsafe {
            call!(
                self,
                LUA_PCALL,
                fn(l: State, args: c_int, results: c_int, handler: c_int) -> c_int
            )
        }
    }
    pub unsafe fn push_function(self, l: State, function: Function) {
        let upvalues: c_int = 0;
        unsafe {
            call!(
                self,
                LUA_PUSHCCLOSURE,
                fn(l: State, function: Function, upvalues: c_int)
            )
        }
    }
    pub unsafe fn push_integer(self, l: State, value: isize) {
        unsafe { call!(self, LUA_PUSHINTEGER, fn(l: State, value: isize)) }
    }
    pub unsafe fn push_string(self, l: State, text: &str) {
        let (bytes, length) = (text.as_ptr(), text.len());
        unsafe {
            call!(
                self,
                LUA_PUSHLSTRING,
                fn(l: State, bytes: *const u8, length: usize)
            )
        }
    }
    pub unsafe fn raw_get(self, l: State, index: c_int) {
        unsafe { call!(self, LUA_RAWGET, fn(l: State, index: c_int)) }
    }
    pub unsafe fn raw_set(self, l: State, index: c_int) {
        unsafe { call!(self, LUA_RAWSET, fn(l: State, index: c_int)) }
    }
    pub unsafe fn to_string(self, l: State, index: c_int, length: *mut usize) -> *const u8 {
        unsafe {
            call!(
                self,
                LUA_TOLSTRING,
                fn(l: State, index: c_int, length: *mut usize) -> *const u8
            )
        }
    }
    pub unsafe fn to_integer(self, l: State, index: c_int) -> isize {
        unsafe { call!(self, LUA_TOINTEGER, fn(l: State, index: c_int) -> isize) }
    }
    pub unsafe fn push_bytes(self, l: State, bytes: *const u8, length: usize) {
        unsafe {
            call!(
                self,
                LUA_PUSHLSTRING,
                fn(l: State, bytes: *const u8, length: usize)
            )
        }
    }
    pub unsafe fn type_of(self, l: State, index: c_int) -> c_int {
        unsafe { call!(self, LUA_TYPE, fn(l: State, index: c_int) -> c_int) }
    }
}

fn api() -> Api {
    Api {
        base: BASE.load(Ordering::Acquire),
    }
}

/// Adds the table `ProjectNP` to the globals of `l`.
///
/// # Safety
///
/// `l` must be a live Lua state of the module at [`BASE`], with room for four values.
pub unsafe fn register(l: State) {
    let api = api();
    // SAFETY: as the caller promises. `raw_set` takes the key and the value off the stack, so it
    // ends as it began.
    unsafe {
        api.push_string(l, TABLE);
        api.create_table(l, 0, FUNCTIONS.len() as c_int);
        for (name, function) in FUNCTIONS {
            api.push_string(l, name);
            api.push_function(l, function);
            api.raw_set(l, -3);
        }
        api.raw_set(l, GLOBALS);
    }
}

/// Calls `ProjectNP.Version` through the globals of `l`, as a mod would. `Err` says what is wrong.
///
/// # Safety
///
/// As [`register`], on the thread that runs `l` while no script runs.
pub unsafe fn check_table(l: State) -> Result<(), &'static str> {
    let api = api();
    let calls = VERSION_CALLS.load(Ordering::Relaxed);
    // SAFETY: as the caller promises. The raw calls never run a script, so a missing table is no
    // Lua error. The last `raw_set` stores the table (or nil) where it was and empties the stack.
    unsafe {
        api.push_string(l, TABLE);
        api.push_string(l, TABLE);
        api.raw_get(l, GLOBALS);
        let there = api.type_of(l, -1) == TYPE_TABLE;
        let mut failed = false;
        if there {
            api.push_string(l, "Version");
            api.raw_get(l, -2);
            failed = api.pcall(l, 0, 0, 0) != 0;
        }
        if failed {
            return Err("the call failed");
        }
        api.raw_set(l, GLOBALS);
        if !there {
            return Err("the table is gone");
        }
    }
    if VERSION_CALLS.load(Ordering::Relaxed) == calls + 1 {
        Ok(())
    } else {
        Err("the call did not reach us")
    }
}

type Constructor =
    unsafe extern "system-unwind" fn(usize, usize, usize, usize, usize, usize) -> usize;

/// Runs in place of the script context's constructor: builds it, then adds our table.
///
/// # Safety
///
/// Only the game calls it, after [`ORIGINAL`] and [`BASE`] are set.
pub unsafe extern "system-unwind" fn on_script_context(
    a: usize,
    b: usize,
    c: usize,
    d: usize,
    e: usize,
    f: usize,
) -> usize {
    // SAFETY: ORIGINAL is the trampoline of the constructor this one replaces, and what it
    // returns is the context it built.
    unsafe {
        let original: Constructor = std::mem::transmute(ORIGINAL.load(Ordering::Acquire));
        let context = original(a, b, c, d, e, f);
        let state = ((context + host::SCRIPT_CONTEXT_STATE) as *const State).read();
        let result = if state.is_null() {
            Err("no Lua state")
        } else {
            register(state);
            check_table(state)
        };
        let _ = catch_unwind(|| began(context, result));
        context
    }
}

fn began(context: usize, result: Result<(), &'static str>) {
    let Ok(mut live) = LIVE.lock() else { return };
    let seen = live.contains(&context);
    if !seen {
        live.push(context);
    }
    log::line(&format!(
        "lua: context {context:#x} begins, {} now, thread {}, table {}{}",
        live.len(),
        // SAFETY: has no conditions.
        unsafe { GetCurrentThreadId() },
        result.err().unwrap_or("ok"),
        if seen { "; its end was missed" } else { "" }
    ));
}

type Destructor = unsafe extern "system-unwind" fn(usize, usize) -> usize;

/// Runs in place of the script context's destructor: forgets the context, then ends it.
///
/// # Safety
///
/// Only the game calls it, after [`ORIGINAL_END`] is set.
pub unsafe extern "system-unwind" fn on_script_context_end(context: usize, flags: usize) -> usize {
    let _ = catch_unwind(|| ended(context));
    // SAFETY: ORIGINAL_END is the trampoline of the destructor this one replaces.
    unsafe {
        let original: Destructor = std::mem::transmute(ORIGINAL_END.load(Ordering::Acquire));
        original(context, flags)
    }
}

fn ended(context: usize) {
    let Ok(mut live) = LIVE.lock() else { return };
    let before = live.len();
    live.retain(|other| *other != context);
    log::line(&format!(
        "lua: context {context:#x} ends, {} now{}",
        live.len(),
        if live.len() == before {
            "; it was not known"
        } else {
            ""
        }
    ));
}

/// `ProjectNP.Version()`: the library's version.
unsafe extern "C-unwind" fn version(l: State) -> c_int {
    VERSION_CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: Lua calls this with a live state and room for results.
    unsafe { api().push_string(l, env!("CARGO_PKG_VERSION")) };
    1
}

/// `ProjectNP.Frames()`: main loop calls so far.
unsafe extern "C-unwind" fn frames(l: State) -> c_int {
    // SAFETY: as in `version`.
    unsafe { api().push_integer(l, frame::FRAMES.load(Ordering::Relaxed) as isize) };
    1
}

/// `ProjectNP.Log(text)`: writes a line to the library's log. Anything but a string is ignored.
unsafe extern "C-unwind" fn log_line(l: State) -> c_int {
    // SAFETY: as in `version`. A string argument is returned as it is, without a conversion that
    // could fail, and lives until the call ends.
    unsafe {
        if api().type_of(l, 1) == TYPE_STRING {
            let mut length = 0;
            let bytes = api().to_string(l, 1, &mut length);
            let text = std::slice::from_raw_parts(bytes, length.min(LINE_BYTES));
            let _ = catch_unwind(|| {
                if LINES.fetch_add(1, Ordering::Relaxed) < MOST_LINES {
                    log::line(&format!(
                        "mod: {}",
                        String::from_utf8_lossy(text).escape_debug()
                    ));
                }
            });
        }
    }
    0
}

/// Channel numbers a mod may use: 0 is the extension's own.
fn channel_of(number: isize) -> Option<u8> {
    u8::try_from(number).ok().filter(|channel| *channel != 0)
}

/// `ProjectNP.Connected()`: 1 while the server answers the extension, else 0.
unsafe extern "C-unwind" fn connected(l: State) -> c_int {
    let up = catch_unwind(net::connected).unwrap_or(false);
    // SAFETY: as in `version`.
    unsafe { api().push_integer(l, isize::from(up)) };
    1
}

/// `ProjectNP.Send(channel, text)`: 1 when the text goes to the server, else 0.
unsafe extern "C-unwind" fn send(l: State) -> c_int {
    // SAFETY: as in `log_line`.
    unsafe {
        let mut queued = false;
        if api().type_of(l, 1) == TYPE_NUMBER && api().type_of(l, 2) == TYPE_STRING {
            let channel = channel_of(api().to_integer(l, 1));
            let mut length = 0;
            let bytes = api().to_string(l, 2, &mut length);
            let text = std::slice::from_raw_parts(bytes, length);
            queued = catch_unwind(|| channel.is_some_and(|channel| net::send(channel, text)))
                .unwrap_or(false);
        }
        api().push_integer(l, isize::from(queued));
    }
    1
}

/// `ProjectNP.Receive(channel, after)`: the number and the text of the first message of the
/// channel after message `after` (0 at first), or nothing. The caller passes the number back for
/// the next one.
unsafe extern "C-unwind" fn receive(l: State) -> c_int {
    thread_local! {
        /// Holds the text while Lua copies it, so a Lua error leaves nothing to clean up.
        static TEXT: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    // SAFETY: as in `version`. The text stays in its thread's slot until the next call there.
    unsafe {
        if api().type_of(l, 1) != TYPE_NUMBER {
            return 0;
        }
        let (channel, after) = (api().to_integer(l, 1), api().to_integer(l, 2));
        let found = catch_unwind(|| {
            let after = u64::try_from(after).unwrap_or(0);
            let (number, text) = net::receive(channel_of(channel)?, after)?;
            TEXT.with(|slot| {
                let mut slot = slot.try_borrow_mut().ok()?;
                *slot = text;
                Some((number, slot.as_ptr(), slot.len()))
            })
        });
        let Ok(Some((number, bytes, length))) = found else {
            return 0;
        };
        api().push_integer(l, number as isize);
        api().push_bytes(l, bytes, length);
    }
    2
}
