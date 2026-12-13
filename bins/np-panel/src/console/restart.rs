// SPDX-License-Identifier: AGPL-3.0-or-later
//! A planned world restart: the panel counts down, warns the players in the game at set marks
//! (a server announcement on every sim, `Players::announce`), and at the end sends
//! `restart-world` to the stack's control, as the console's button does. The plan lives in the
//! panel's memory: a panel restart drops it.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;

/// The marks, in minutes before the restart, at which the players are warned.
pub const WARNING_MARKS: [u64; 7] = [60, 30, 15, 10, 5, 2, 1];
/// The shortest and longest countdown, in minutes.
pub const MIN_MINUTES: u64 = 1;
/// The longest countdown, in minutes.
pub const MAX_MINUTES: u64 = 240;
/// Longest extra text of the warnings.
pub const MAX_MESSAGE: usize = 200;
/// How often the countdown looks at the clock.
pub const TICK: Duration = Duration::from_secs(1);
const MS_PER_MINUTE: u64 = 60_000;

/// A planned restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RestartPlan {
    /// Which plan this is (a cancel or a new plan ends the countdown of an older one).
    pub id: u64,
    /// When the world restarts, Unix ms.
    pub at_ms: u64,
    /// The panel user who planned it.
    pub by: String,
    /// Extra text for the warnings.
    pub message: Option<String>,
    /// The warning marks (minutes) already sent; the first warning goes at once.
    pub warned: Vec<u64>,
}

/// The plan slot shared by the routes and the countdown.
#[derive(Debug, Clone, Default)]
pub struct Restarts {
    slot: Arc<Mutex<(u64, Option<RestartPlan>)>>,
}

impl Restarts {
    /// The plan, if any.
    pub fn plan(&self) -> Option<RestartPlan> {
        self.lock().1.clone()
    }

    /// Plans a restart `minutes` from `now_ms` by `by`; `None` when one is planned already.
    pub fn start(
        &self,
        minutes: u64,
        message: Option<String>,
        by: &str,
        now_ms: u64,
    ) -> Option<RestartPlan> {
        let mut slot = self.lock();
        if slot.1.is_some() {
            return None;
        }
        slot.0 += 1;
        let plan = RestartPlan {
            id: slot.0,
            at_ms: now_ms + minutes * MS_PER_MINUTE,
            by: by.to_owned(),
            message,
            warned: Vec::new(),
        };
        slot.1 = Some(plan.clone());
        Some(plan)
    }

    /// Drops the plan; the plan dropped, if any.
    pub fn cancel(&self) -> Option<RestartPlan> {
        self.lock().1.take()
    }

    /// What the countdown of plan `id` does at `now_ms`, marking a warning as sent.
    pub fn step(&self, id: u64, now_ms: u64) -> Step {
        let mut slot = self.lock();
        let Some(plan) = slot.1.as_mut().filter(|plan| plan.id == id) else {
            return Step::Stop;
        };
        if now_ms >= plan.at_ms {
            let done = plan.clone();
            slot.1 = None;
            return Step::Restart(done);
        }
        match due_warning(plan.at_ms - now_ms, &plan.warned) {
            Some(mark) => {
                plan.warned
                    .extend(WARNING_MARKS.iter().filter(|other| **other >= mark));
                Step::Warn(warning_text(plan.at_ms - now_ms, plan.message.as_deref()))
            }
            None => Step::Wait,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (u64, Option<RestartPlan>)> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What a countdown does now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Nothing yet.
    Wait,
    /// Warn the players with this text.
    Warn(String),
    /// Restart the world now (the plan is done).
    Restart(RestartPlan),
    /// The plan was cancelled or replaced.
    Stop,
}

/// The warning mark due with `left_ms` to go: the smallest mark not sent yet that is at least
/// the time left. The first call sends one at once (the countdown's start); later marks the
/// countdown reaches.
pub fn due_warning(left_ms: u64, warned: &[u64]) -> Option<u64> {
    let left_minutes = left_ms.div_ceil(MS_PER_MINUTE);
    if warned.is_empty() {
        return Some(left_minutes);
    }
    WARNING_MARKS
        .iter()
        .copied()
        .filter(|mark| !warned.contains(mark))
        .filter(|mark| *mark * MS_PER_MINUTE >= left_ms)
        .min()
}

/// The warning text with `left_ms` to go: "The world restarts in 5 minutes. <message>".
pub fn warning_text(left_ms: u64, message: Option<&str>) -> String {
    let minutes = left_ms.div_ceil(MS_PER_MINUTE).max(1);
    let unit = if minutes == 1 { "minute" } else { "minutes" };
    let mut text = format!("The world restarts in {minutes} {unit}.");
    if let Some(message) = message.filter(|message| !message.is_empty()) {
        text.push(' ');
        text.push_str(message);
    }
    text
}

/// Checks a countdown request: `minutes` in range, `message` trimmed and short.
///
/// # Errors
///
/// The reason.
pub fn check_request(minutes: u64, message: Option<String>) -> Result<Option<String>, String> {
    if !(MIN_MINUTES..=MAX_MINUTES).contains(&minutes) {
        return Err(format!(
            "a countdown is {MIN_MINUTES} to {MAX_MINUTES} minutes"
        ));
    }
    let message = message
        .map(|message| message.trim().to_owned())
        .filter(|message| !message.is_empty());
    if message
        .as_ref()
        .is_some_and(|message| message.chars().count() > MAX_MESSAGE)
    {
        return Err(format!("the message is at most {MAX_MESSAGE} characters"));
    }
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: u64 = MS_PER_MINUTE;

    #[test]
    fn a_countdown_warns_at_once_then_at_each_mark_and_restarts() {
        let restarts = Restarts::default();
        let plan = restarts
            .start(12, Some("Back soon.".to_owned()), "jeb", 0)
            .expect("plan");
        assert!(
            restarts.start(5, None, "jeb", 0).is_none(),
            "one plan at a time"
        );
        assert_eq!(
            restarts.step(plan.id, 0),
            Step::Warn("The world restarts in 12 minutes. Back soon.".to_owned())
        );
        assert_eq!(
            restarts.step(plan.id, MINUTE),
            Step::Wait,
            "11 minutes is no mark"
        );
        assert_eq!(
            restarts.step(plan.id, 2 * MINUTE),
            Step::Warn("The world restarts in 10 minutes. Back soon.".to_owned())
        );
        assert_eq!(restarts.step(plan.id, 2 * MINUTE + 1), Step::Wait);
        let mut warnings = 2;
        let mut now = 2 * MINUTE;
        while now + 1_000 < 12 * MINUTE {
            now += 1_000;
            match restarts.step(plan.id, now) {
                Step::Warn(_) => warnings += 1,
                Step::Wait => {}
                other => panic!("{other:?} at {now}"),
            }
        }
        assert_eq!(warnings, 2 + 3, "then 5, 2 and 1 minutes");
        assert!(matches!(
            restarts.step(plan.id, 12 * MINUTE),
            Step::Restart(_)
        ));
        assert_eq!(restarts.step(plan.id, 12 * MINUTE), Step::Stop);
    }

    #[test]
    fn the_end_restarts_and_a_cancel_stops() {
        let restarts = Restarts::default();
        let plan = restarts.start(1, None, "jeb", 0).expect("plan");
        assert!(matches!(restarts.step(plan.id, MINUTE), Step::Restart(_)));
        assert!(restarts.plan().is_none());
        let plan = restarts.start(5, None, "jeb", 0).expect("plan");
        assert_eq!(restarts.cancel().map(|plan| plan.id), Some(plan.id));
        assert_eq!(restarts.step(plan.id, 0), Step::Stop);
        let next = restarts.start(5, None, "jeb", 0).expect("plan");
        assert_ne!(next.id, plan.id);
    }

    #[test]
    fn requests_and_texts() {
        assert!(check_request(0, None).is_err());
        assert!(check_request(MAX_MINUTES + 1, None).is_err());
        assert_eq!(check_request(5, Some("  ".to_owned())), Ok(None));
        assert!(check_request(5, Some("x".repeat(MAX_MESSAGE + 1))).is_err());
        assert_eq!(
            warning_text(30_000, None),
            "The world restarts in 1 minute."
        );
        assert_eq!(due_warning(90 * MINUTE, &[90]), None);
        assert_eq!(due_warning(60 * MINUTE, &[90]), Some(60));
    }
}
