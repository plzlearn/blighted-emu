// SPDX-License-Identifier: AGPL-3.0-or-later
//! A test of the message channel in the running game: many echoes of different sizes, each
//! checked whole and in order. It runs only when the file `net-test` is beside the log.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Echoes of one test, and the time between two: below the sim's limit of 40 a second.
const ECHOES: u32 = 10_000;
const EVERY: Duration = Duration::from_millis(33);
/// Echoes between two report lines.
const REPORT_EVERY: u32 = 1_000;
/// The first bytes of every payload of the test.
const MARK: &[u8; 8] = b"NP-soak\0";
/// The longest payload is this less one, and the number and the mark.
const SIZES: usize = 1_500;

/// Whether the file is looked for. Tests turn it off, so a file on the PC does not change them.
pub static LOOK_FOR_FILE: AtomicBool = AtomicBool::new(true);

/// One run.
#[derive(Debug, Default)]
pub struct Soak {
    sent: u32,
    last: Option<Instant>,
    right: u32,
    wrong: u32,
    /// The number the next echo should have.
    next: u32,
}

fn payload(number: u32) -> Vec<u8> {
    let length = number as usize * 37 % SIZES;
    let mut out = MARK.to_vec();
    out.extend_from_slice(&number.to_le_bytes());
    out.extend((0..length).map(|at| (at as u32 ^ number) as u8));
    out
}

impl Soak {
    /// Whether the file that asks for the test is there.
    pub fn wanted() -> bool {
        LOOK_FOR_FILE.load(Ordering::Relaxed)
            && crate::log::path().is_some_and(|log| log.with_file_name("net-test").exists())
    }

    /// The payload to send now, if any.
    pub fn due(&mut self, now: Instant) -> Option<Vec<u8>> {
        if self.sent >= ECHOES || self.last.is_some_and(|at| now.duration_since(at) < EVERY) {
            return None;
        }
        self.last = Some(now);
        self.sent += 1;
        Some(payload(self.sent - 1))
    }

    /// Checks an echo: `None` when it is not one of the test, else the report line, if it is due.
    pub fn take(&mut self, echo: &[u8]) -> Option<Option<String>> {
        let rest = echo.strip_prefix(MARK)?;
        let number = rest.first_chunk().map(|bytes| u32::from_le_bytes(*bytes));
        if number == Some(self.next) && echo == payload(self.next) {
            self.right += 1;
        } else {
            self.wrong += 1;
        }
        // After a lost one, go on from the one that came.
        self.next = number.unwrap_or(self.next).wrapping_add(1);
        let seen = self.right + self.wrong;
        Some(
            (seen.is_multiple_of(REPORT_EVERY) || self.next == ECHOES).then(|| {
                format!(
                    "net test: {} sent, {} echoed right, {} wrong or out of order",
                    self.sent, self.right, self.wrong
                )
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_counts_right_lost_and_changed_echoes() {
        let (mut soak, mut now) = (Soak::default(), Instant::now());
        let mut lines = Vec::new();
        for _ in 0..3 * ECHOES {
            now += Duration::from_millis(20);
            let Some(mut echo) = soak.due(now) else {
                continue;
            };
            match soak.sent - 1 {
                5 => continue,
                500 => *echo.last_mut().expect("bytes") ^= 1,
                _ => {}
            }
            lines.extend(soak.take(&echo).expect("of the test"));
        }
        assert_eq!((soak.sent, soak.right, soak.wrong), (ECHOES, 9_997, 2));
        assert_eq!(soak.take(b"a mod's own"), None);
        assert_eq!(
            lines.last().map(String::as_str),
            Some("net test: 10000 sent, 9997 echoed right, 2 wrong or out of order")
        );
    }
}
