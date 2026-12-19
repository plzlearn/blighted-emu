// SPDX-License-Identifier: AGPL-3.0-or-later
//! Start, stop and restart of the servers of `scripts/live-stack.sh`, and their state. The stack
//! reads one command per line from its control FIFO and writes its state file after each one
//! (the top of the script lists both); this side writes the commands and reads the state, with
//! the uptime, CPU and memory of each server from `/proc`. Without the FIFO (the servers do not
//! run under `live-stack.sh`) nothing can be started or stopped from here.

pub mod api;

use std::collections::{BTreeMap, HashMap};
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::live::cpu::{CLOCK_TICKS_PER_SECOND, PROC_DIR, STAT_FILE};

/// The control FIFO in the log folder.
pub const CONTROL_FIFO: &str = "control";
/// The state file in the log folder.
pub const STATE_FILE: &str = "state.json";
/// The control log in the log folder.
pub const CONTROL_LOG: &str = "control.log";
/// The line that restarts the world-director, the social service and the sims (Studio Apply).
pub const RESTART_WORLD: &str = "restart-world";
/// Linux `O_NONBLOCK`: opening the FIFO fails at once when nothing reads it.
#[cfg(unix)]
const OPEN_NONBLOCK: i32 = 0o4000;
/// Linux `ENXIO`: a FIFO opened for writing with nothing reading it.
const NO_READER: i32 = 6;
/// Lines of the control log the state shows, newest last.
pub const CONTROL_LOG_LINES: usize = 20;
/// The server names of the stack that take a number (`sim-1` to `sim-8`).
const SIM_PREFIX: &str = "sim-";
/// The other server names of the stack (`sim-tutorial` runs the tutorial level).
const NAMED_PROGRAMS: [&str; 5] = ["edge", "director", "social", "gateway", "sim-tutorial"];
/// Most sims of a stack.
pub const MAX_SIMS: u32 = 8;
const PERCENT: f64 = 100.0;
const MS_PER_SECOND: f64 = 1_000.0;
const BYTES_PER_KIB: u64 = 1024;
/// Fields after the name in `/proc/<pid>/stat`, from 0 (the state).
const STATE_FIELD: usize = 0;
const UTIME_FIELD: usize = 11;
const STIME_FIELD: usize = 12;
const START_FIELD: usize = 19;
/// The resident memory line of `/proc/<pid>/status`, in KiB.
const RSS_LINE: &str = "VmRSS:";
/// The state letter of a process that ended and was not reaped.
const ZOMBIE: char = 'Z';
/// The status file and the uptime file of `/proc`.
const STATUS_FILE: &str = "status";
const UPTIME_FILE: &str = "uptime";

/// Writes `command` as one line to the control FIFO `fifo`; fails at once when nothing reads it,
/// and for a command that holds a line break.
///
/// # Errors
///
/// When the FIFO cannot be opened or written, or `command` holds a line break.
pub fn write_command(fifo: &Path, command: &str) -> std::io::Result<()> {
    if command.contains(['\n', '\r']) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "a control command is one line",
        ));
    }
    write_line(fifo, command)
}

/// Writes `command` as one line; fails at once when nothing reads the FIFO.
#[cfg(unix)]
fn write_line(fifo: &Path, command: &str) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(OPEN_NONBLOCK)
        .open(fifo)?
        .write_all(format!("{command}\n").as_bytes())
}

/// The control FIFO belongs to `scripts/live-stack.sh`, which runs on Linux only.
#[cfg(not(unix))]
fn write_line(_fifo: &Path, _command: &str) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "the live stack control FIFO is not supported on this platform",
    ))
}

/// Whether `name` is a server name of the stack: edge, director, social, gateway, sim-tutorial,
/// or `sim-1` to `sim-8`.
pub fn program_name(name: &str) -> bool {
    if NAMED_PROGRAMS.contains(&name) {
        return true;
    }
    name.strip_prefix(SIM_PREFIX)
        .filter(|number| !number.starts_with('0'))
        .and_then(|number| number.parse::<u32>().ok())
        .is_some_and(|number| (1..=MAX_SIMS).contains(&number))
}

/// A command for the whole stack or one server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StackCommand {
    /// Start every server, or the ones that do not run.
    Start,
    /// Stop every server.
    Stop,
    /// Stop and start every server, or the one named.
    Restart(Option<String>),
}

impl StackCommand {
    /// The control line.
    pub fn line(&self) -> String {
        match self {
            Self::Start => "start".to_owned(),
            Self::Stop => "stop".to_owned(),
            Self::Restart(None) => "restart".to_owned(),
            Self::Restart(Some(program)) => format!("restart {program}"),
        }
    }
}

/// The state file of the stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackState {
    /// `false` after a stop: the stack is meant to be down.
    pub running: bool,
    /// The command that runs, if any.
    #[serde(default)]
    pub busy: Option<String>,
    /// The pid of each server; `None` for one that does not run.
    pub programs: BTreeMap<String, Option<u32>>,
    /// Unix milliseconds of the write.
    pub changed_ms: u64,
}

/// What `/proc` shows of one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessStat {
    /// The state letter (`R`, `S`, `Z`, ...).
    pub state: char,
    /// `utime + stime`, in clock ticks.
    pub ticks: u64,
    /// The start, in clock ticks after the boot.
    pub start_ticks: u64,
}

/// The state, CPU ticks and start of a `/proc/<pid>/stat` text. The name is between the first
/// `(` and the last `)`, so it may hold spaces and brackets.
pub fn parse_process_stat(text: &str) -> Option<ProcessStat> {
    let close = text.rfind(')')?;
    let fields: Vec<&str> = text.get(close + 1..)?.split_whitespace().collect();
    let number = |index: usize| fields.get(index)?.parse::<u64>().ok();
    Some(ProcessStat {
        state: fields.get(STATE_FIELD)?.chars().next()?,
        ticks: number(UTIME_FIELD)?.checked_add(number(STIME_FIELD)?)?,
        start_ticks: number(START_FIELD)?,
    })
}

/// The resident memory of a `/proc/<pid>/status` text, in bytes.
pub fn parse_rss_bytes(text: &str) -> Option<u64> {
    let line = text.lines().find(|line| line.starts_with(RSS_LINE))?;
    let kib: u64 = line
        .get(RSS_LINE.len()..)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    kib.checked_mul(BYTES_PER_KIB)
}

/// One server as the Server page shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProgramView {
    /// The name (edge, director, social, sim-N, gateway).
    pub name: String,
    /// The pid the stack started it with.
    pub pid: Option<u32>,
    /// The process is there and has not ended.
    pub running: bool,
    /// Seconds since it started.
    pub uptime_s: Option<u64>,
    /// CPU since the last look, in % of one core; `None` at the first look.
    pub cpu_percent: Option<f64>,
    /// Resident memory, in bytes.
    pub memory_bytes: Option<u64>,
}

/// The state of the stack as the Server page shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ControlView {
    /// The control FIFO is there: the servers run under `live-stack.sh`.
    pub control: bool,
    /// `false` after a stop, and without a state file.
    pub running: bool,
    /// The command that runs, if any.
    pub busy: Option<String>,
    /// Unix milliseconds of the last state file write.
    pub changed_ms: Option<u64>,
    /// The servers, in start order.
    pub programs: Vec<ProgramView>,
    /// The newest lines of the control log, newest last.
    pub log: Vec<String>,
}

/// Why a command was not sent.
#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    /// No FIFO, or nothing reads it: the servers do not run under `live-stack.sh`.
    #[error("no live stack control")]
    NoControl,
    /// The FIFO cannot be written.
    #[error("cannot write the live stack control: {0}")]
    Write(#[source] std::io::Error),
}

/// The CPU ticks of each pid at the last look.
type LastTicks = HashMap<u32, (u64, u64)>;

/// The stack control of one log folder.
#[derive(Debug, Clone)]
pub struct Control {
    dir: Arc<PathBuf>,
    proc_dir: Arc<PathBuf>,
    last: Arc<Mutex<LastTicks>>,
}

impl Control {
    /// The control of the stack that writes into `dir`.
    pub fn new(dir: PathBuf) -> Self {
        Self::with_proc_dir(dir, PathBuf::from(PROC_DIR))
    }

    /// The same with the processes of `proc_dir` (tests).
    pub fn with_proc_dir(dir: PathBuf, proc_dir: PathBuf) -> Self {
        Self {
            dir: Arc::new(dir),
            proc_dir: Arc::new(proc_dir),
            last: Arc::default(),
        }
    }

    /// The control FIFO.
    pub fn fifo(&self) -> PathBuf {
        self.dir.join(CONTROL_FIFO)
    }

    /// Sends `command` to the stack.
    ///
    /// # Errors
    ///
    /// [`ControlError::NoControl`] without a FIFO or a reader, [`ControlError::Write`] when the
    /// write fails.
    pub fn send(&self, command: &StackCommand) -> Result<(), ControlError> {
        let fifo = self.fifo();
        if !fifo.exists() {
            return Err(ControlError::NoControl);
        }
        write_command(&fifo, &command.line()).map_err(|error| {
            if error.raw_os_error() == Some(NO_READER) {
                ControlError::NoControl
            } else {
                ControlError::Write(error)
            }
        })
    }

    /// The state file, when there is one that reads.
    pub fn state(&self) -> Option<StackState> {
        let text = std::fs::read_to_string(self.dir.join(STATE_FILE)).ok()?;
        serde_json::from_str(&text)
            .inspect_err(|error| tracing::debug!(%error, "state file not read"))
            .ok()
    }

    /// The state of the stack and its servers at `now_ms`.
    pub fn view(&self, now_ms: u64) -> ControlView {
        let state = self.state();
        let uptime_s = std::fs::read_to_string(self.proc_dir.join(UPTIME_FILE))
            .ok()
            .and_then(|text| text.split_whitespace().next()?.parse::<f64>().ok());
        let mut programs: Vec<ProgramView> = state
            .iter()
            .flat_map(|state| state.programs.iter())
            .map(|(name, pid)| self.program(name, *pid, uptime_s, now_ms))
            .collect();
        programs.sort_by_key(|program| start_order(&program.name));
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        last.retain(|pid, _| programs.iter().any(|program| program.pid == Some(*pid)));
        ControlView {
            control: self.fifo().exists(),
            running: state.as_ref().is_some_and(|state| state.running),
            busy: state.as_ref().and_then(|state| state.busy.clone()),
            changed_ms: state.as_ref().map(|state| state.changed_ms),
            programs,
            log: self.log_tail(),
        }
    }

    fn program(
        &self,
        name: &str,
        pid: Option<u32>,
        boot_uptime_s: Option<f64>,
        now_ms: u64,
    ) -> ProgramView {
        let mut view = ProgramView {
            name: name.to_owned(),
            pid,
            running: false,
            uptime_s: None,
            cpu_percent: None,
            memory_bytes: None,
        };
        let Some(pid) = pid else {
            return view;
        };
        let folder = self.proc_dir.join(pid.to_string());
        let Some(stat) = std::fs::read_to_string(folder.join(STAT_FILE))
            .ok()
            .as_deref()
            .and_then(parse_process_stat)
            .filter(|stat| stat.state != ZOMBIE)
        else {
            return view;
        };
        view.running = true;
        view.uptime_s = boot_uptime_s
            .map(|boot| (boot - stat.start_ticks as f64 / CLOCK_TICKS_PER_SECOND).max(0.0) as u64);
        view.memory_bytes = std::fs::read_to_string(folder.join(STATUS_FILE))
            .ok()
            .as_deref()
            .and_then(parse_rss_bytes);
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((ticks, at_ms)) = last.insert(pid, (stat.ticks, now_ms)) {
            let seconds = now_ms.saturating_sub(at_ms) as f64 / MS_PER_SECOND;
            view.cpu_percent = (seconds > 0.0).then(|| {
                stat.ticks.saturating_sub(ticks) as f64 / CLOCK_TICKS_PER_SECOND / seconds * PERCENT
            });
        }
        view
    }

    fn log_tail(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.dir.join(CONTROL_LOG)).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(CONTROL_LOG_LINES)..]
            .iter()
            .map(|line| (*line).to_owned())
            .collect()
    }
}

/// The place of server `name` in the stack's start order: edge, director, social, the tutorial
/// sim, the sims by number, gateway, then any other name.
fn start_order(name: &str) -> (u32, u32, String) {
    match name {
        "edge" => (0, 0, String::new()),
        "director" => (1, 0, String::new()),
        "social" => (2, 0, String::new()),
        "sim-tutorial" => (3, 0, String::new()),
        "gateway" => (4, 0, String::new()),
        _ => match name
            .strip_prefix(SIM_PREFIX)
            .and_then(|number| number.parse().ok())
        {
            Some(number) => (3, number, String::new()),
            None => (5, 0, name.to_owned()),
        },
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Read;

    use super::*;

    const PID: u32 = 4242;
    const OTHER_PID: u32 = 4343;
    const BOOT_UPTIME_S: f64 = 1000.0;
    /// A start 900 s after the boot, in clock ticks.
    const START_TICKS: u64 = 90_000;
    const RSS_KIB: u64 = 2048;

    /// Makes a FIFO at `path`.
    pub(crate) fn make_fifo(path: &Path) {
        let status = std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .expect("mkfifo");
        assert!(status.success());
    }

    /// Opens the FIFO at `path` as `live-stack.sh` does (read-write, so it never blocks).
    pub(crate) fn open_reader(path: &Path) -> std::fs::File {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(OPEN_NONBLOCK)
            .open(path)
            .expect("open fifo")
    }

    /// What the FIFO reader `reader` holds now.
    pub(crate) fn read_all(reader: &mut std::fs::File) -> String {
        let mut bytes = [0_u8; 256];
        let count = reader.read(&mut bytes).expect("read");
        String::from_utf8_lossy(&bytes[..count]).into_owned()
    }

    fn stat_text(state: char, ticks: u64) -> String {
        // pid (name) state ppid pgrp session tty tpgid flags minflt cminflt majflt cmajflt
        // utime stime cutime cstime priority nice threads itrealvalue starttime ...
        format!(
            "{PID} (sim (1)) {state} 1 1 1 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 9 0 {START_TICKS} 0"
        )
    }

    /// A `/proc` with the boot uptime and the process `pid`.
    fn proc_dir(root: &Path, pid: u32, state: char, ticks: u64) -> PathBuf {
        let proc_dir = root.join("proc");
        std::fs::create_dir_all(proc_dir.join(pid.to_string())).expect("dir");
        std::fs::write(
            proc_dir.join(UPTIME_FILE),
            format!("{BOOT_UPTIME_S} 4000.0\n"),
        )
        .expect("uptime");
        std::fs::write(
            proc_dir.join(pid.to_string()).join(STAT_FILE),
            stat_text(state, ticks),
        )
        .expect("stat");
        std::fs::write(
            proc_dir.join(pid.to_string()).join(STATUS_FILE),
            format!("Name:\tsim\nVmRSS:\t   {RSS_KIB} kB\n"),
        )
        .expect("status");
        proc_dir
    }

    fn write_state(dir: &Path, running: bool, programs: &[(&str, Option<u32>)]) {
        let state = StackState {
            running,
            busy: None,
            programs: programs
                .iter()
                .map(|(name, pid)| ((*name).to_owned(), *pid))
                .collect(),
            changed_ms: 7,
        };
        std::fs::write(
            dir.join(STATE_FILE),
            serde_json::to_string(&state).expect("json"),
        )
        .expect("state");
    }

    #[test]
    fn a_command_goes_to_the_fifo_as_one_line() {
        let dir = tempfile::tempdir().expect("dir");
        let fifo = dir.path().join(CONTROL_FIFO);
        make_fifo(&fifo);
        let mut reader = open_reader(&fifo);
        write_command(&fifo, RESTART_WORLD).expect("write");
        assert_eq!(read_all(&mut reader), "restart-world\n");
        let control = Control::new(dir.path().to_path_buf());
        control
            .send(&StackCommand::Restart(Some("sim-2".to_owned())))
            .expect("send");
        control.send(&StackCommand::Stop).expect("send");
        assert_eq!(read_all(&mut reader), "restart sim-2\nstop\n");
        assert!(write_command(&fifo, "stop\nstart").is_err(), "two lines");
    }

    #[test]
    fn without_a_fifo_or_a_reader_there_is_no_control() {
        let dir = tempfile::tempdir().expect("dir");
        let control = Control::new(dir.path().to_path_buf());
        assert!(matches!(
            control.send(&StackCommand::Start),
            Err(ControlError::NoControl)
        ));
        make_fifo(&control.fifo());
        assert!(matches!(
            control.send(&StackCommand::Start),
            Err(ControlError::NoControl)
        ));
    }

    #[test]
    fn server_names_are_the_stacks_only() {
        for name in [
            "edge",
            "director",
            "social",
            "gateway",
            "sim-tutorial",
            "sim-1",
            "sim-8",
        ] {
            assert!(program_name(name), "{name}");
        }
        for name in [
            "",
            "sim-0",
            "sim-9",
            "sim-01",
            "sim-",
            "../x",
            "/bin/sh",
            "edge ",
            "sim-2\nstop",
        ] {
            assert!(!program_name(name), "{name:?}");
        }
    }

    #[test]
    fn the_command_lines_are_those_of_the_script() {
        assert_eq!(StackCommand::Start.line(), "start");
        assert_eq!(StackCommand::Stop.line(), "stop");
        assert_eq!(StackCommand::Restart(None).line(), "restart");
        assert_eq!(
            StackCommand::Restart(Some("gateway".to_owned())).line(),
            "restart gateway"
        );
    }

    #[test]
    fn the_stat_and_status_texts_are_read() {
        let stat = parse_process_stat(&stat_text('S', 250)).expect("stat");
        assert_eq!(
            stat,
            ProcessStat {
                state: 'S',
                ticks: 250,
                start_ticks: START_TICKS
            }
        );
        assert_eq!(parse_process_stat("4242 (sim) S 1"), None);
        assert_eq!(
            parse_rss_bytes("VmPeak:\t 9 kB\nVmRSS:\t 12 kB\n"),
            Some(12 * 1024)
        );
        assert_eq!(parse_rss_bytes("Name:\tkthreadd\n"), None);
    }

    #[test]
    fn the_view_shows_each_server_in_start_order_with_its_process() {
        let dir = tempfile::tempdir().expect("dir");
        let proc_dir = proc_dir(dir.path(), PID, 'S', 100);
        write_state(
            dir.path(),
            true,
            &[
                ("gateway", None),
                ("sim-10", Some(OTHER_PID)),
                ("sim-2", Some(PID)),
                ("edge", None),
            ],
        );
        std::fs::write(dir.path().join(CONTROL_LOG), "a\nb\n").expect("log");
        let control = Control::with_proc_dir(dir.path().to_path_buf(), proc_dir.clone());
        let view = control.view(1_000);
        assert!(view.running);
        assert!(!view.control, "no FIFO");
        assert_eq!(view.changed_ms, Some(7));
        assert_eq!(view.log, ["a", "b"]);
        let names: Vec<&str> = view.programs.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["edge", "sim-2", "sim-10", "gateway"]);
        let sim = &view.programs[1];
        assert!(sim.running);
        assert_eq!(sim.uptime_s, Some(100));
        assert_eq!(sim.memory_bytes, Some(RSS_KIB * 1024));
        assert_eq!(sim.cpu_percent, None, "no figure at the first look");
        assert!(!view.programs[2].running, "no such process");
        assert!(!view.programs[0].running, "no pid");
        // 50 ticks (0.5 s of CPU) in 2 s: 25 %.
        std::fs::write(
            proc_dir.join(PID.to_string()).join(STAT_FILE),
            stat_text('S', 150),
        )
        .expect("stat");
        let later = control.view(3_000);
        assert_eq!(later.programs[1].cpu_percent, Some(25.0));
        std::fs::write(
            proc_dir.join(PID.to_string()).join(STAT_FILE),
            stat_text(ZOMBIE, 150),
        )
        .expect("stat");
        assert!(!control.view(4_000).programs[1].running, "an ended process");
    }

    #[test]
    fn the_tutorial_sim_comes_before_the_numbered_sims() {
        let mut names = ["gateway", "sim-1", "sim-tutorial", "social"];
        names.sort_by_key(|name| start_order(name));
        assert_eq!(names, ["social", "sim-tutorial", "sim-1", "gateway"]);
    }

    #[test]
    fn without_a_state_file_the_stack_is_down_and_has_no_servers() {
        let dir = tempfile::tempdir().expect("dir");
        let control = Control::new(dir.path().to_path_buf());
        let view = control.view(1);
        assert!(!view.running);
        assert!(view.programs.is_empty());
        std::fs::write(dir.path().join(STATE_FILE), "{ not json").expect("state");
        assert!(control.state().is_none());
    }
}
