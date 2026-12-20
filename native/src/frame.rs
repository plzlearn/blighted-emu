// SPDX-License-Identifier: AGPL-3.0-or-later
//! The main loop hook: for now it only counts and times the calls.

use std::panic::catch_unwind;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Threading::GetCurrentThreadId;

use crate::log;

/// The game's own main loop function.
pub static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// Calls so far.
pub static FRAMES: AtomicU64 = AtomicU64::new(0);

/// Time between two report lines.
const REPORT_EVERY: Duration = Duration::from_secs(10);

struct Window {
    thread: u32,
    since: Instant,
    last: Instant,
    frames: u32,
    longest: Duration,
}

static WINDOW: Mutex<Option<Window>> = Mutex::new(None);

type MainLoop = unsafe extern "system-unwind" fn(usize, usize, usize, usize) -> usize;

/// Runs in place of the game's main loop function, then runs it.
///
/// # Safety
///
/// Only the game calls it, after [`ORIGINAL`] is set.
pub unsafe extern "system-unwind" fn on_main_loop(a: usize, b: usize, c: usize, d: usize) -> usize {
    let _ = catch_unwind(tick);
    // SAFETY: ORIGINAL is the trampoline of the function this one replaces.
    unsafe {
        let original: MainLoop = std::mem::transmute(ORIGINAL.load(Ordering::Acquire));
        original(a, b, c, d)
    }
}

fn tick() {
    FRAMES.fetch_add(1, Ordering::Relaxed);
    let now = Instant::now();
    // SAFETY: has no conditions.
    let thread = unsafe { GetCurrentThreadId() };
    let Ok(mut window) = WINDOW.try_lock() else {
        log::line("main loop: two calls at once");
        return;
    };
    let Some(window) = window.as_mut() else {
        log::line(&format!("main loop: first call, thread {thread}"));
        *window = Some(Window {
            thread,
            since: now,
            last: now,
            frames: 0,
            longest: Duration::ZERO,
        });
        return;
    };
    if window.thread != thread {
        log::line(&format!(
            "main loop: now on thread {thread}, was {}",
            window.thread
        ));
        window.thread = thread;
    }
    window.frames += 1;
    window.longest = window.longest.max(now - window.last);
    window.last = now;
    let elapsed = now - window.since;
    if elapsed >= REPORT_EVERY {
        log::line(&format!(
            "main loop: {:.1} calls a second, longest gap {} ms",
            f64::from(window.frames) / elapsed.as_secs_f64(),
            window.longest.as_millis()
        ));
        window.since = now;
        window.frames = 0;
        window.longest = Duration::ZERO;
    }
}
