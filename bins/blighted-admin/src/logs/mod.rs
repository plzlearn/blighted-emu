// SPDX-License-Identifier: AGPL-3.0-or-later
//! The console logs of the Server page: the `*.log` files of the live stack's log folder
//! (`[logs] dir`). A log is named by its file name only, and only a name of the folder's list is
//! read, so no path reaches the file system. Colour codes are taken out; each line keeps its
//! level (`ERROR`, `WARN`, ...) for the page. A log that shrinks or is made anew (a fresh stack
//! start) is read again from its start.

pub mod api;

use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use serde::Serialize;
use tokio::sync::watch;

/// The file name ending of a log.
pub const LOG_SUFFIX: &str = ".log";
/// Most bytes read from the end of a log for its last lines.
pub const TAIL_MAX_BYTES: u64 = 4 * 1024 * 1024;
/// Most bytes one look of a follow reads.
pub const FOLLOW_MAX_BYTES: u64 = 1024 * 1024;
/// The escape byte that starts a colour code.
const ESCAPE: char = '\u{1b}';
/// The levels of a `tracing` line, as the line writes them.
const LEVELS: [&str; 5] = ["ERROR", "WARN", "INFO", "DEBUG", "TRACE"];
/// Words of a line looked at for its level: the time, then the level.
const LEVEL_WORDS: usize = 3;

/// One log of the folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogFile {
    /// The file name (`sim-1.log`).
    pub name: String,
    /// Its size in bytes.
    pub size: u64,
    /// Unix milliseconds of its last change.
    pub modified_ms: u64,
}

/// One line of a log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogLine {
    /// The line without colour codes.
    pub text: String,
    /// `error`, `warn`, `info`, `debug` or `trace`; `None` for a line without a level.
    pub level: Option<&'static str>,
}

impl LogLine {
    /// The line of raw text `raw`.
    pub fn of(raw: &str) -> Self {
        let text = strip_ansi(raw.trim_end_matches('\r'));
        let level = line_level(&text);
        Self { text, level }
    }
}

/// The last lines of a log, and where a follow goes on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogTail {
    /// The file name.
    pub name: String,
    /// The size read up to: the offset a follow starts at.
    pub size: u64,
    /// The lines, oldest first.
    pub lines: Vec<LogLine>,
}

/// `raw` without its terminal escape codes (colours: `ESC [ ... m`, and the other `ESC [`
/// codes and two-byte escapes).
pub fn strip_ansi(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(next) = chars.next() {
        if next != ESCAPE {
            out.push(next);
            continue;
        }
        // A control sequence ends with a byte from `@` to `~`; another escape is two bytes.
        if chars.next() == Some('[') {
            for code in chars.by_ref() {
                if ('@'..='~').contains(&code) {
                    break;
                }
            }
        }
    }
    out
}

/// The level of a line without colour codes: one of the first words.
pub fn line_level(text: &str) -> Option<&'static str> {
    text.split_whitespace().take(LEVEL_WORDS).find_map(|word| {
        LEVELS
            .iter()
            .position(|level| *level == word)
            .map(|index| ["error", "warn", "info", "debug", "trace"][index])
    })
}

/// The log folder.
#[derive(Debug, Clone)]
pub struct Logs {
    dir: Arc<PathBuf>,
    closing: watch::Receiver<bool>,
}

impl Logs {
    /// The logs of `dir`, whose streams never end by themselves.
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir: Arc::new(dir),
            closing: watch::channel(false).1,
        }
    }

    /// The same logs whose streams end when `closing` turns `true`.
    #[must_use]
    pub fn with_closing(self, closing: watch::Receiver<bool>) -> Self {
        Self { closing, ..self }
    }

    /// The stop signal of the streams.
    pub fn closing(&self) -> watch::Receiver<bool> {
        self.closing.clone()
    }

    /// The `*.log` files of the folder, by name; empty when the folder cannot be read.
    pub fn list(&self) -> Vec<LogFile> {
        let Ok(entries) = std::fs::read_dir(self.dir.as_path()) else {
            return Vec::new();
        };
        let mut files: Vec<LogFile> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let metadata = entry.metadata().ok()?;
                (name.ends_with(LOG_SUFFIX) && metadata.is_file()).then(|| LogFile {
                    modified_ms: metadata
                        .modified()
                        .ok()
                        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |since| since.as_millis() as u64),
                    size: metadata.len(),
                    name,
                })
            })
            .collect();
        files.sort_by(|left, right| left.name.cmp(&right.name));
        files
    }

    /// The path of the log `name` when the folder lists it; `None` for any other name (a path,
    /// `..`, a file that is not a log).
    pub fn path_of(&self, name: &str) -> Option<PathBuf> {
        self.list()
            .iter()
            .any(|file| file.name == name)
            .then(|| self.dir.join(name))
    }

    /// The last `count` lines of the log `name`; `None` when the folder does not list it.
    ///
    /// # Errors
    ///
    /// When the log cannot be read.
    pub fn tail(&self, name: &str, count: usize) -> Option<std::io::Result<LogTail>> {
        let path = self.path_of(name)?;
        Some(read_tail(&path, count).map(|(size, lines)| LogTail {
            name: name.to_owned(),
            size,
            lines,
        }))
    }
}

/// The size of the file at `path` and its last `count` lines (from at most [`TAIL_MAX_BYTES`]
/// at its end).
fn read_tail(path: &Path, count: usize) -> std::io::Result<(u64, Vec<LogLine>)> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let start = size.saturating_sub(TAIL_MAX_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(size - start).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut raw: Vec<&str> = text.lines().collect();
    if start > 0 && !raw.is_empty() {
        // The first line was cut by the start.
        raw.remove(0);
    }
    let first = raw.len().saturating_sub(count);
    Ok((
        start + bytes.len() as u64,
        raw[first..].iter().map(|line| LogLine::of(line)).collect(),
    ))
}

/// What one look of a follow found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FollowStep {
    /// The log shrank or was made anew: it is read again from its start, and the page clears
    /// its lines.
    pub reset: bool,
    /// The new whole lines.
    pub lines: Vec<LogLine>,
}

/// Follows one log by its size: each look reads what was added since the last one.
#[derive(Debug)]
pub struct Follower {
    path: PathBuf,
    offset: u64,
    inode: Option<u64>,
    /// The start of a line whose end was not written yet.
    partial: Vec<u8>,
}

impl Follower {
    /// Follows the file at `path` from byte `offset`.
    pub fn new(path: PathBuf, offset: u64) -> Self {
        let inode = std::fs::metadata(&path).ok().map(|metadata| metadata.ino());
        Self {
            path,
            offset,
            inode,
            partial: Vec::new(),
        }
    }

    /// Reads what the file got since the last look (at most [`FOLLOW_MAX_BYTES`]; the rest
    /// comes at the next look). A missing file gives nothing.
    ///
    /// # Errors
    ///
    /// When the file is there but cannot be read.
    pub fn step(&mut self) -> std::io::Result<FollowStep> {
        let mut step = FollowStep::default();
        let metadata = match std::fs::metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(step),
            Err(error) => return Err(error),
        };
        let inode = Some(metadata.ino());
        if metadata.len() < self.offset || inode != self.inode {
            step.reset = true;
            self.offset = 0;
            self.inode = inode;
            self.partial.clear();
        }
        if metadata.len() == self.offset {
            return Ok(step);
        }
        let mut file = std::fs::File::open(&self.path)?;
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        file.take(FOLLOW_MAX_BYTES).read_to_end(&mut bytes)?;
        self.offset += bytes.len() as u64;
        self.partial.extend_from_slice(&bytes);
        if let Some(end) = self.partial.iter().rposition(|byte| *byte == b'\n') {
            let whole: Vec<u8> = self.partial.drain(..=end).collect();
            step.lines = String::from_utf8_lossy(&whole)
                .lines()
                .map(LogLine::of)
                .collect();
        }
        Ok(step)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    const COLOURED: &str = "\u{1b}[2m2026-12-12T14:56:50.255148Z\u{1b}[0m \u{1b}[33m WARN\u{1b}[0m \u{1b}[2mnw_login::game\u{1b}[0m\u{1b}[2m:\u{1b}[0m unknown route \u{1b}[3mmethod\u{1b}[0m\u{1b}[2m=\u{1b}[0mPOST";

    #[test]
    fn colour_codes_are_taken_out_and_the_level_kept() {
        let line = LogLine::of(COLOURED);
        assert_eq!(
            line.text,
            "2026-12-12T14:56:50.255148Z  WARN nw_login::game: unknown route method=POST"
        );
        assert_eq!(line.level, Some("warn"));
        assert_eq!(LogLine::of("a plain line with ERROR later").level, None);
        assert_eq!(LogLine::of("t ERROR x").level, Some("error"));
        assert_eq!(strip_ansi("a\u{1b}[1;31mb\u{1b}"), "ab");
        assert_eq!(strip_ansi("\u{1b}(Bc"), "Bc", "a two-byte escape");
    }

    fn folder() -> (tempfile::TempDir, Logs) {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("sim-1.log"), "one\ntwo\nthree\n").expect("log");
        std::fs::write(dir.path().join("edge.log"), "").expect("log");
        std::fs::write(dir.path().join("state.json"), "{}").expect("state");
        std::fs::create_dir(dir.path().join("old.log")).expect("dir");
        let logs = Logs::new(dir.path().to_path_buf());
        (dir, logs)
    }

    #[test]
    fn only_the_logs_of_the_folder_are_listed_and_read() {
        let (dir, logs) = folder();
        let names: Vec<String> = logs.list().into_iter().map(|file| file.name).collect();
        assert_eq!(names, ["edge.log", "sim-1.log"]);
        assert!(logs.path_of("sim-1.log").is_some());
        let outside = dir.path().join("../secret.log");
        for name in [
            "../x",
            "../secret.log",
            outside.to_str().expect("path"),
            "/etc/passwd",
            "state.json",
            "old.log",
            "sim-1.log/..",
            "",
        ] {
            assert!(logs.path_of(name).is_none(), "{name}");
            assert!(logs.tail(name, 10).is_none(), "{name}");
        }
    }

    #[test]
    fn the_tail_gives_the_last_lines_and_the_size() {
        let (_dir, logs) = folder();
        let tail = logs.tail("sim-1.log", 2).expect("listed").expect("read");
        let texts: Vec<&str> = tail.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, ["two", "three"]);
        assert_eq!(tail.size, 14);
        let missing = Logs::new(PathBuf::from("/no/such/folder"));
        assert!(missing.list().is_empty());
    }

    #[test]
    fn a_follow_reads_new_whole_lines_and_starts_again_after_a_truncation() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("sim-1.log");
        std::fs::write(&path, "old line\n").expect("log");
        let mut follower = Follower::new(path.clone(), 9);
        assert_eq!(follower.step().expect("step"), FollowStep::default());
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open");
        write!(file, "new \u{1b}[31mERROR\u{1b}[0m one\nhalf").expect("write");
        let step = follower.step().expect("step");
        assert!(!step.reset);
        assert_eq!(step.lines, [LogLine::of("new ERROR one")]);
        assert_eq!(step.lines[0].level, Some("error"));
        writeln!(file, " line").expect("write");
        assert_eq!(
            follower.step().expect("step").lines,
            [LogLine::of("half line")]
        );
        // A restart of the stack empties the log and writes it again.
        std::fs::write(&path, "fresh\n").expect("truncate");
        let step = follower.step().expect("step");
        assert!(step.reset);
        assert_eq!(step.lines, [LogLine::of("fresh")]);
        // A new file of the same name and a larger size is a new log too.
        let new = dir.path().join("new.log");
        std::fs::write(&new, "made anew, and longer than before\n").expect("new");
        std::fs::rename(&new, &path).expect("rename");
        assert!(follower.step().expect("step").reset);
        std::fs::remove_file(&path).expect("remove");
        assert_eq!(follower.step().expect("step"), FollowStep::default());
    }
}
