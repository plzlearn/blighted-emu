// SPDX-License-Identifier: AGPL-3.0-or-later
//! The tutorial leave of the fleet bots (swarm, hunt, gather). ProjectNP's world director puts a
//! new character in the tutorial level, thousands of metres from every open-world start. A bot
//! that sees itself there leaves it as a play bot does (`ReturnToMainWorld`, after the first
//! time sync), waits for the level change, and only then gets its own place: a bot that picks
//! its start, home or nodes from its first place picks them in the open world.

use std::time::Duration;

use nw_carrier::MESSAGE_CHANNEL;
use nw_messages::{ClientFacetMsg, FacetHeader, WorldPosition};

use crate::bot_error::BotError;
use crate::play::{CALL_COMPONENT, FIRST_LINE_DELAY, LEAVE_FLAG, LEVEL_CHANGE_WAIT};
use crate::rep::RepClient;

/// Where a new character appears in the tutorial, east and north in metres: the own place of
/// the first own state of the retail new-character capture of 2026-09-18 (Observed), which the
/// client sees for itself. The bot keeps its own copy: it takes no game rules from the sim core
/// (`tests/no_server_code.rs`).
const TUTORIAL_START: [f32; 2] = [478.5, 849.7];

/// Radius around [`TUTORIAL_START`], in metres, of the tutorial level: the ship and the island
/// to its exit (`TUTORIAL_EXIT` is 640 m south of the start). Every open-world start is
/// thousands of metres from there.
const TUTORIAL_AREA_M: f32 = 1500.0;

/// Whether a bot that sees itself at `position` is in the tutorial.
pub fn in_tutorial(position: WorldPosition) -> bool {
    let (dx, dy) = (
        position.x - TUTORIAL_START[0],
        position.y - TUTORIAL_START[1],
    );
    dx.hypot(dy) <= TUTORIAL_AREA_M
}

/// Where a bot is with the tutorial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Leave {
    /// It never saw itself in the tutorial.
    #[default]
    NotThere,
    /// It first saw itself in the tutorial at this time.
    Seen(Duration),
    /// It asked to leave; the open world is loaded by this time.
    Leaving(Duration),
}

impl Leave {
    /// Whether a bot that sees itself outside the tutorial at `since` may act there: not while
    /// the level change it asked for is under way.
    fn acts(self, since: Duration) -> bool {
        match self {
            Self::NotThere | Self::Seen(_) => true,
            Self::Leaving(until) => since >= until,
        }
    }

    /// The state of a bot that sees itself in the tutorial at `since`: seen from then on the
    /// first time, and again when a leave brought it nowhere.
    fn in_tutorial_at(self, since: Duration) -> Self {
        match self {
            Self::NotThere => Self::Seen(since),
            Self::Leaving(until) if since >= until => Self::Seen(since),
            other => other,
        }
    }

    /// Whether a bot that first saw itself in the tutorial asks to leave at `since`: once the
    /// sim takes the leave, after the first time sync (play's first-line wait).
    fn leaves_at(self, since: Duration) -> bool {
        matches!(self, Self::Seen(at) if since.saturating_sub(at) >= FIRST_LINE_DELAY)
    }
}

/// A fleet bot's way out of the tutorial: give it every own place ([`Self::saw`]) and ask it
/// each tick for the place the bot may act from ([`Self::step`]).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TutorialExit {
    leave: Leave,
    /// Where the bot last saw itself. A bot standing still gets no new own place, so the place
    /// after the level change is the last one.
    last_own: Option<WorldPosition>,
}

impl TutorialExit {
    /// The bot saw itself at `position`.
    pub fn saw(&mut self, position: WorldPosition) {
        self.last_own = Some(position);
    }

    /// The tick at `since` of a bot whose own entity is `own` (once known): it asks to leave
    /// when it is due. Returns the bot's last own place once it may act there (out of the
    /// tutorial, and not while a level change runs), else `None`.
    ///
    /// # Errors
    ///
    /// [`BotError`] when the leave cannot be encoded or sent.
    pub fn step(
        &mut self,
        client: &mut RepClient,
        own: Option<u64>,
        since: Duration,
    ) -> Result<Option<WorldPosition>, BotError> {
        let Some(position) = self.last_own else {
            return Ok(None);
        };
        if in_tutorial(position) {
            self.leave = self.leave.in_tutorial_at(since);
        }
        if self.leave.leaves_at(since)
            && let Some(own) = own
        {
            let leave = ClientFacetMsg::ReturnToMainWorld {
                header: FacetHeader::of(CALL_COMPONENT, own),
                flag: LEAVE_FLAG,
            };
            client.send_message(MESSAGE_CHANNEL, true, leave.type_index(), leave.encode()?)?;
            self.leave = Leave::Leaving(since + LEVEL_CHANGE_WAIT);
        }
        Ok(self.ready(since))
    }

    /// The last own place if the bot may act there at `since`.
    fn ready(&self, since: Duration) -> Option<WorldPosition> {
        self.last_own
            .filter(|position| !in_tutorial(*position) && self.leave.acts(since))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEIGHT: f32 = 40.0;

    fn at(x: f32, y: f32) -> WorldPosition {
        WorldPosition::from_metres(x, y, HEIGHT).expect("finite")
    }

    #[test]
    fn the_tutorial_is_where_new_characters_start() {
        assert!(in_tutorial(at(TUTORIAL_START[0], TUTORIAL_START[1])));
        assert!(in_tutorial(at(491.63, 210.79)), "the tutorial's exit");
        assert!(!in_tutorial(at(7280.5, 3141.5)), "Monarch's Bluffs beach");
        assert!(!in_tutorial(at(11132.5, 7305.9)), "the swarm start");
    }

    #[test]
    fn a_bot_leaves_the_tutorial_before_it_acts() {
        let seen = Duration::from_secs(10);
        let state = Leave::NotThere.in_tutorial_at(seen);
        assert_eq!(state, Leave::Seen(seen));
        // Later sights in the tutorial keep the first time, so the wait ends.
        assert_eq!(state.in_tutorial_at(seen + Duration::from_secs(1)), state);
        assert!(!state.leaves_at(seen + Duration::from_secs(1)));
        assert!(state.leaves_at(seen + FIRST_LINE_DELAY));
        // No act from the tutorial's last own places while the open world loads.
        let until = seen + LEVEL_CHANGE_WAIT;
        let leaving = Leave::Leaving(until);
        assert!(!leaving.acts(until - Duration::from_secs(1)));
        assert!(leaving.acts(until));
        assert_eq!(
            leaving.in_tutorial_at(until - Duration::from_secs(1)),
            leaving
        );
        // Still in the tutorial after the wait: it asks again.
        assert_eq!(leaving.in_tutorial_at(until), Leave::Seen(until));
        assert!(Leave::NotThere.acts(Duration::ZERO));
    }

    #[test]
    fn a_bot_acts_only_from_an_open_world_place() {
        let beach = at(7280.5, 3141.5);
        let mut exit = TutorialExit::default();
        assert_eq!(exit.ready(Duration::ZERO), None, "no place yet");
        exit.saw(at(TUTORIAL_START[0], TUTORIAL_START[1]));
        assert_eq!(exit.ready(Duration::ZERO), None, "in the tutorial");
        exit.saw(beach);
        assert_eq!(
            exit.ready(Duration::ZERO),
            Some(beach),
            "never in the tutorial"
        );
        exit.leave = Leave::Leaving(Duration::from_secs(30));
        assert_eq!(
            exit.ready(Duration::from_secs(29)),
            None,
            "the level still changes"
        );
        assert_eq!(exit.ready(Duration::from_secs(30)), Some(beach));
    }
}
