// SPDX-License-Identifier: AGPL-3.0-or-later
//! The server console (server panel plan, feature 1): the state of the servers of
//! `scripts/live-stack.sh`, their logs, an event list, and start, stop and restart.
//!
//! It reuses blighted-admin's stack control (the control FIFO, the state file, `/proc`) and log
//! reader. One sampler reads the state every `sample_interval_ms`, so the CPU of each server is
//! measured over the same span whoever asks; it turns each change into an event (a server that
//! started, stopped or got a new pid, the stack going up or down, a command that began or
//! ended), and adds the new lines of the control log and the panel's own commands.

pub mod api;
pub mod planned;
pub mod restart;
pub mod seasonal;

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use blighted_admin::control::{CONTROL_LOG, Control, ControlView, write_command};
use blighted_admin::logs::{Follower, Logs};
use serde::Serialize;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

/// Events the console keeps.
pub const EVENT_CAPACITY: usize = 1_000;
/// Linux `ENXIO`: a FIFO opened for writing with nothing reading it.
const NO_READER: i32 = 6;

/// What an event is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// The whole stack.
    Stack,
    /// One server.
    Server,
    /// A line of the stack's control log.
    Control,
    /// A command sent from the panel.
    Panel,
}

/// How much an event matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventLevel {
    /// Normal.
    Info,
    /// Worth a look.
    Warn,
    /// Something is down that should run.
    Error,
}

/// One console event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConsoleEvent {
    /// Rising number, from 1.
    pub seq: u64,
    /// Unix ms.
    pub at_ms: u64,
    /// What it is about.
    pub kind: EventKind,
    /// How much it matters.
    pub level: EventLevel,
    /// The server, for a server event.
    pub server: Option<String>,
    /// What happened.
    pub text: String,
}

/// The newest events.
#[derive(Debug)]
pub struct EventLog {
    next: u64,
    events: VecDeque<ConsoleEvent>,
    capacity: usize,
}

impl Default for EventLog {
    fn default() -> Self {
        Self::with_capacity(EVENT_CAPACITY)
    }
}

impl EventLog {
    /// A log that keeps the newest `capacity` events.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            next: 1,
            events: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    /// Adds an event.
    pub fn push(
        &mut self,
        at_ms: u64,
        kind: EventKind,
        level: EventLevel,
        server: Option<&str>,
        text: impl Into<String>,
    ) {
        if self.events.len() >= self.capacity {
            self.events.pop_front();
        }
        self.events.push_back(ConsoleEvent {
            seq: self.next,
            at_ms,
            kind,
            level,
            server: server.map(str::to_owned),
            text: text.into(),
        });
        self.next += 1;
    }

    /// The events after `after`, oldest first, at most the newest `limit`.
    pub fn since(&self, after: u64, limit: usize) -> Vec<ConsoleEvent> {
        let newer: Vec<&ConsoleEvent> = self
            .events
            .iter()
            .filter(|event| event.seq > after)
            .collect();
        let skip = newer.len().saturating_sub(limit);
        newer.into_iter().skip(skip).cloned().collect()
    }

    /// The number the next event gets.
    pub fn next_seq(&self) -> u64 {
        self.next
    }

    /// Adds the events of the change from `before` to `now` at `at_ms`.
    pub fn observe(&mut self, before: &ControlView, now: &ControlView, at_ms: u64) {
        if before.control != now.control {
            let (level, text) = if now.control {
                (EventLevel::Info, "the live stack control is back")
            } else {
                (
                    EventLevel::Warn,
                    "the live stack control is gone: live-stack.sh does not run",
                )
            };
            self.push(at_ms, EventKind::Stack, level, None, text);
        }
        if before.running != now.running {
            let (level, text) = if now.running {
                (EventLevel::Info, "the stack is up")
            } else {
                (EventLevel::Warn, "the stack is stopped")
            };
            self.push(at_ms, EventKind::Stack, level, None, text);
        }
        if before.busy != now.busy {
            if let Some(done) = &before.busy {
                self.push(
                    at_ms,
                    EventKind::Stack,
                    EventLevel::Info,
                    None,
                    format!("finished: {done}"),
                );
            }
            if let Some(busy) = &now.busy {
                self.push(
                    at_ms,
                    EventKind::Stack,
                    EventLevel::Info,
                    None,
                    format!("running: {busy}"),
                );
            }
        }
        let old: BTreeMap<&str, (bool, Option<u32>)> = before
            .programs
            .iter()
            .map(|program| (program.name.as_str(), (program.running, program.pid)))
            .collect();
        for program in &now.programs {
            let name = program.name.as_str();
            let (was_running, old_pid) = old.get(name).copied().unwrap_or((false, None));
            if program.running && (!was_running || old_pid != program.pid) {
                let pid = program
                    .pid
                    .map_or_else(String::new, |pid| format!(" (pid {pid})"));
                self.push(
                    at_ms,
                    EventKind::Server,
                    EventLevel::Info,
                    Some(name),
                    format!("{name} started{pid}"),
                );
            } else if was_running && !program.running {
                // A server that falls while the stack should run and runs no command crashed.
                let expected = !now.running || now.busy.is_some();
                let (level, text) = if expected {
                    (EventLevel::Warn, format!("{name} stopped"))
                } else {
                    (EventLevel::Error, format!("{name} is down"))
                };
                self.push(at_ms, EventKind::Server, level, Some(name), text);
            }
        }
        for (name, (was_running, _)) in old {
            if was_running && !now.programs.iter().any(|program| program.name == name) {
                self.push(
                    at_ms,
                    EventKind::Server,
                    EventLevel::Warn,
                    Some(name),
                    format!("{name} left the stack"),
                );
            }
        }
    }
}

/// Why a command was not sent.
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    /// No FIFO, or nothing reads it.
    #[error("no live stack control: live-stack.sh does not run")]
    NoControl,
    /// The FIFO cannot be written.
    #[error("cannot write the live stack control: {0}")]
    Write(#[source] std::io::Error),
}

/// The console: shared by the routes and the sampler.
#[derive(Debug, Clone)]
pub struct Console {
    control: Control,
    logs: Logs,
    restarts: restart::Restarts,
    latest: Arc<Mutex<Option<ControlView>>>,
    events: Arc<Mutex<EventLog>>,
    /// The edge config whose seasonal events the console switches ([`seasonal`]).
    edge_config: Option<PathBuf>,
}

impl Console {
    /// A console over `control` and `logs` that has sampled nothing yet.
    pub fn new(control: Control, logs: Logs) -> Self {
        Self {
            control,
            logs,
            restarts: restart::Restarts::default(),
            latest: Arc::default(),
            events: Arc::default(),
            edge_config: None,
        }
    }

    /// The console with the edge config `path`, whose seasonal events it switches
    /// ([`seasonal`]).
    #[must_use]
    pub fn with_edge_config(mut self, path: Option<PathBuf>) -> Self {
        self.edge_config = path;
        self
    }

    /// The edge config whose seasonal events the console switches, if set.
    pub fn edge_config(&self) -> Option<&std::path::Path> {
        self.edge_config.as_deref()
    }

    /// The console of the stack that writes into `logs_dir`, with its sampler running every
    /// `interval` until `closing` turns true.
    pub fn start(logs_dir: PathBuf, interval: Duration, closing: watch::Receiver<bool>) -> Self {
        let console = Self::new(
            Control::new(logs_dir.clone()),
            Logs::new(logs_dir.clone()).with_closing(closing.clone()),
        );
        tokio::spawn(
            console
                .clone()
                .sample(logs_dir.join(CONTROL_LOG), interval, closing),
        );
        console
    }

    /// The planned restart.
    pub fn restarts(&self) -> &restart::Restarts {
        &self.restarts
    }

    /// The logs.
    pub fn logs(&self) -> &Logs {
        &self.logs
    }

    /// The events.
    pub fn events(&self) -> MutexGuard<'_, EventLog> {
        self.events.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The last sampled state; samples one now when there is none yet.
    pub fn view(&self, now_ms: u64) -> ControlView {
        let latest = self
            .latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        latest.unwrap_or_else(|| self.refresh(now_ms))
    }

    /// Samples the state at `now_ms`, adds the events of its change, and keeps it.
    pub fn refresh(&self, now_ms: u64) -> ControlView {
        let view = self.control.view(now_ms);
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(before) = latest.as_ref() {
            self.events().observe(before, &view, now_ms);
        }
        *latest = Some(view.clone());
        view
    }

    /// Writes `line` to the control FIFO.
    ///
    /// # Errors
    ///
    /// [`CommandError::NoControl`] without a FIFO or a reader.
    pub fn send(&self, line: &str) -> Result<(), CommandError> {
        let fifo = self.control.fifo();
        if !fifo.exists() {
            return Err(CommandError::NoControl);
        }
        write_command(&fifo, line).map_err(|error| {
            if error.raw_os_error() == Some(NO_READER) {
                CommandError::NoControl
            } else {
                CommandError::Write(error)
            }
        })
    }

    async fn sample(
        self,
        control_log: PathBuf,
        interval: Duration,
        mut closing: watch::Receiver<bool>,
    ) {
        let start = std::fs::metadata(&control_log).map_or(0, |metadata| metadata.len());
        let mut follower = Some(Follower::new(control_log, start));
        let mut timer = tokio::time::interval(interval);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = timer.tick() => {}
                _ = closing.wait_for(|closing| *closing) => return,
            }
            let console = self.clone();
            let Some(mut taken) = follower.take() else {
                return;
            };
            let joined = tokio::task::spawn_blocking(move || {
                let now = nw_common::time::unix_ms();
                console.refresh(now);
                let step = taken.step();
                (taken, step, now)
            })
            .await;
            let Ok((taken, step, now)) = joined else {
                tracing::warn!("console sampler stopped");
                return;
            };
            follower = Some(taken);
            match step {
                Ok(step) => {
                    let mut events = self.events();
                    for line in step
                        .lines
                        .into_iter()
                        .filter(|line| !line.text.trim().is_empty())
                    {
                        events.push(now, EventKind::Control, EventLevel::Info, None, line.text);
                    }
                }
                Err(error) => tracing::debug!(%error, "control log not read"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use blighted_admin::control::ProgramView;

    use super::*;

    fn program(name: &str, pid: Option<u32>, running: bool) -> ProgramView {
        ProgramView {
            name: name.to_owned(),
            pid,
            running,
            uptime_s: None,
            cpu_percent: None,
            memory_bytes: None,
        }
    }

    fn view(running: bool, busy: Option<&str>, programs: Vec<ProgramView>) -> ControlView {
        ControlView {
            control: true,
            running,
            busy: busy.map(str::to_owned),
            changed_ms: None,
            programs,
            log: Vec::new(),
        }
    }

    fn texts(log: &EventLog) -> Vec<(EventLevel, String)> {
        log.since(0, usize::MAX)
            .into_iter()
            .map(|event| (event.level, event.text))
            .collect()
    }

    #[test]
    fn a_crash_is_an_error_and_a_restart_shows_its_command_and_new_pid() {
        let mut log = EventLog::default();
        let up = view(
            true,
            None,
            vec![
                program("edge", Some(1), true),
                program("sim-1", Some(2), true),
            ],
        );
        let crashed = view(
            true,
            None,
            vec![
                program("edge", Some(1), true),
                program("sim-1", Some(2), false),
            ],
        );
        log.observe(&up, &crashed, 10);
        let restarting = view(true, Some("restart sim-1"), crashed.programs.clone());
        log.observe(&crashed, &restarting, 20);
        let back = view(
            true,
            None,
            vec![
                program("edge", Some(1), true),
                program("sim-1", Some(9), true),
            ],
        );
        log.observe(&restarting, &back, 30);
        assert_eq!(
            texts(&log),
            [
                (EventLevel::Error, "sim-1 is down".to_owned()),
                (EventLevel::Info, "running: restart sim-1".to_owned()),
                (EventLevel::Info, "finished: restart sim-1".to_owned()),
                (EventLevel::Info, "sim-1 started (pid 9)".to_owned()),
            ]
        );
    }

    #[test]
    fn a_stop_is_a_warning_not_an_error() {
        let mut log = EventLog::default();
        let up = view(true, None, vec![program("sim-1", Some(2), true)]);
        let down = view(false, None, vec![program("sim-1", None, false)]);
        log.observe(&up, &down, 10);
        assert_eq!(
            texts(&log),
            [
                (EventLevel::Warn, "the stack is stopped".to_owned()),
                (EventLevel::Warn, "sim-1 stopped".to_owned()),
            ]
        );
    }

    #[test]
    fn the_log_keeps_the_newest_events_and_gives_those_after_a_number() {
        let mut log = EventLog::with_capacity(3);
        for index in 0..5 {
            log.push(
                index,
                EventKind::Panel,
                EventLevel::Info,
                None,
                format!("e{index}"),
            );
        }
        let seqs: Vec<u64> = log.since(0, 10).iter().map(|event| event.seq).collect();
        assert_eq!(seqs, [3, 4, 5]);
        let after: Vec<u64> = log.since(3, 10).iter().map(|event| event.seq).collect();
        assert_eq!(after, [4, 5]);
        let limited: Vec<u64> = log.since(0, 1).iter().map(|event| event.seq).collect();
        assert_eq!(limited, [5]);
        assert_eq!(log.next_seq(), 6);
    }

    #[test]
    fn a_console_samples_once_and_finds_no_control_without_the_fifo() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(
            dir.path().join("state.json"),
            r#"{"running": true, "busy": null, "programs": {"edge": null}, "changed_ms": 5}"#,
        )
        .expect("state");
        let console = Console::new(
            Control::with_proc_dir(dir.path().to_path_buf(), dir.path().join("proc")),
            Logs::new(dir.path().to_path_buf()),
        );
        let view = console.view(1_000);
        assert!(view.running && !view.control);
        assert_eq!(view.programs.len(), 1);
        assert!(matches!(
            console.send("start"),
            Err(CommandError::NoControl)
        ));
    }
}
