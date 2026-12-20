// SPDX-License-Identifier: AGPL-3.0-or-later
//! The library's log: `%LOCALAPPDATA%\ProjectNP\native.log`, new at each start of the game.

use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static LOG: Mutex<Option<File>> = Mutex::new(None);
static START: OnceLock<Instant> = OnceLock::new();

/// Where the log is.
pub fn path() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join("ProjectNP")
            .join("native.log"),
    )
}

/// Starts a new log. Without one the library still works.
pub fn start() {
    START.get_or_init(Instant::now);
    let Some(path) = path() else { return };
    if let Some(folder) = path.parent() {
        let _ = fs::create_dir_all(folder);
    }
    if let Ok(mut log) = LOG.lock() {
        *log = File::create(path).ok();
    }
}

/// Writes one line. It never waits: when another thread is writing, or was stopped while it
/// wrote (the game is closing), the line is lost.
pub fn line(text: &str) {
    let seconds = START
        .get()
        .map_or(0.0, |start| start.elapsed().as_secs_f64());
    if let Ok(mut log) = LOG.try_lock()
        && let Some(file) = log.as_mut()
    {
        let _ = writeln!(file, "{seconds:10.3} {text}");
    }
}
