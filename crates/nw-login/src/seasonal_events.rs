// SPDX-License-Identifier: AGPL-3.0-or-later
//! `[seasonal_events]` of `config/edge.toml`: turns a seasonal event of the game data
//! (`EventWinter`, `TurkeyTerror`, ...) on or off for the whole server. The server writes each
//! event into the remote config's `javelin.schedule-overrides` that it gives the client
//! ([`crate::remote_config`]), and the sims read the same list, so what the client shows and what
//! the open world spawns follow one setting.
//!
//! An event that is on gets its window as one override `<ScheduleId>;<start>;<end>`; with no
//! dates it stays open ([`ALWAYS_START`] to [`ALWAYS_END`]). An event that is off gets a window
//! that ended long ago ([`CLOSED_START`] to [`CLOSED_END`]): an override takes the place of the
//! game data's own dates (`nw_content::schedules`), so the event stays closed whatever those
//! dates or the remote config files say. An event left out keeps the files' overrides and the
//! game data's dates.
//!
//! A change needs a restart of `edge-http` and the sims, like every other `edge.toml` value.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

/// The start of the window of an event that is on with no dates.
pub const ALWAYS_START: &str = "2000-01-01T00:00:00";
/// The end of the window of an event that is on with no dates.
pub const ALWAYS_END: &str = "2100-01-01T00:00:00";
/// The start of the window of an event that is off: a window that ended long ago.
pub const CLOSED_START: &str = "2000-01-01T00:00:00";
/// The end of the window of an event that is off.
pub const CLOSED_END: &str = "2000-01-01T00:00:01";
/// Separates the parts of a schedule override.
const OVERRIDE_SEPARATOR: char = ';';
/// The length of a date and time `YYYY-MM-DDTHH:MM:SS`.
const DATE_TIME_LENGTH: usize = 19;
/// The places of the separators in a date and time `YYYY-MM-DDTHH:MM:SS`.
const DATE_TIME_SEPARATORS: [(usize, u8); 5] =
    [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')];

/// One seasonal event: `[seasonal_events.<ScheduleId>]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeasonalEvent {
    /// Whether the event runs.
    pub enabled: bool,
    /// When it starts, UTC (`2026-12-13T00:00:00`); with `end`, or neither.
    #[serde(default)]
    pub start: Option<String>,
    /// When it ends, UTC; with `start`, or neither.
    #[serde(default)]
    pub end: Option<String>,
    /// A JSON object put into the world's `publicGameplay` layers while the event is on: each of
    /// its keys takes the place of the layer's own (objects merged key by key), as a world layer
    /// of the remote config folder would set it. For values that belong with the event, such as
    /// test values of the event's town projects. A path from the working folder.
    #[serde(default)]
    pub world_layer: Option<std::path::PathBuf>,
    /// The signed recipe of the event's client pak (`projectnp-client-patch seasonal recipe`),
    /// served to launchers, which build the pak from the player's own files while the event is
    /// open and put it aside while it is not. A path from the working folder.
    #[serde(default)]
    pub client_recipe: Option<std::path::PathBuf>,
    /// A folder with our copy of the older build's Steam manifest (`manifest`) and of the
    /// content chunks the recipe reads (`chunks/<id>`), as Steam's servers send them: encrypted
    /// with the depot's key, which only Steam gives to accounts that own the game. The launcher's
    /// Steam helper falls back to it once Steam no longer serves that build. Made with
    /// `np-steam-pieces` in archive mode (docs/launcher.md). A path from the working folder.
    #[serde(default)]
    pub steam_archive: Option<std::path::PathBuf>,
}

impl SeasonalEvent {
    /// Whether the event runs at `now` (Unix seconds): on, and inside its window when it has
    /// one.
    pub fn is_open(&self, now: i64) -> bool {
        let at = |text: &Option<String>| {
            text.as_deref()
                .and_then(nw_common::time::unix_seconds_of_date_time)
        };
        self.enabled
            && match (at(&self.start), at(&self.end)) {
                (Some(start), Some(end)) => start <= now && now < end,
                _ => true,
            }
    }
}

/// `[seasonal_events]`: the events by schedule id; none when left out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct SeasonalEventsConfig {
    /// The events, by the schedule id of the game data (`ScheduleData`).
    pub events: BTreeMap<String, SeasonalEvent>,
}

impl SeasonalEventsConfig {
    /// Whether any event is set.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// The world layer files of the events that are on ([`SeasonalEvent::world_layer`]), in id
    /// order: an event that is on outside its dates keeps its file.
    pub fn world_layers(&self) -> impl Iterator<Item = &std::path::Path> {
        self.events
            .values()
            .filter(|event| event.enabled)
            .filter_map(|event| event.world_layer.as_deref())
    }

    /// What is wrong with the events: an id that cannot stand in an override, a start without
    /// an end (or the other way), a date that is not `YYYY-MM-DDTHH:MM:SS`, or an end that is not
    /// after the start.
    pub fn problem(&self) -> Option<String> {
        self.events.iter().find_map(|(id, event)| {
            if id.is_empty() || id.contains(OVERRIDE_SEPARATOR) || id.contains(char::is_whitespace)
            {
                return Some(format!("{id:?} is not a schedule id"));
            }
            match (&event.start, &event.end) {
                (None, None) => None,
                (Some(start), Some(end)) => [start, end]
                    .into_iter()
                    .find(|text| !is_date_time(text))
                    .map(|text| format!("{id}: {text:?} is not YYYY-MM-DDTHH:MM:SS"))
                    .or_else(|| {
                        (end <= start).then(|| format!("{id}: the end is not after the start"))
                    }),
                _ => Some(format!("{id}: give both start and end, or neither")),
            }
        })
    }

    /// The override of each event (module text), in id order.
    pub fn overrides(&self) -> Vec<String> {
        self.events
            .iter()
            .map(|(id, event)| {
                let (start, end) = match (event.enabled, &event.start, &event.end) {
                    (false, _, _) => (CLOSED_START, CLOSED_END),
                    (true, Some(start), Some(end)) => (start.as_str(), end.as_str()),
                    (true, _, _) => (ALWAYS_START, ALWAYS_END),
                };
                format!("{id}{OVERRIDE_SEPARATOR}{start}{OVERRIDE_SEPARATOR}{end}")
            })
            .collect()
    }

    /// `entries` (a `javelin.schedule-overrides` list) without the entries of the events set
    /// here, any case, then the events' own overrides.
    pub fn merged_into(&self, entries: &[Value]) -> Vec<Value> {
        let set_here = |entry: &Value| {
            entry.as_str().is_some_and(|text| {
                let id = text.split(OVERRIDE_SEPARATOR).next().unwrap_or_default();
                self.events
                    .keys()
                    .any(|event| event.eq_ignore_ascii_case(id.trim()))
            })
        };
        entries
            .iter()
            .filter(|entry| !set_here(entry))
            .cloned()
            .chain(self.overrides().into_iter().map(Value::String))
            .collect()
    }
}

/// Whether `text` is a date and time `YYYY-MM-DDTHH:MM:SS` (digits and separators; the schedule
/// reader checks the calendar).
fn is_date_time(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == DATE_TIME_LENGTH
        && bytes.iter().enumerate().all(|(place, byte)| {
            DATE_TIME_SEPARATORS
                .iter()
                .find(|(at, _)| *at == place)
                .map_or(byte.is_ascii_digit(), |(_, separator)| byte == separator)
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn events(value: Value) -> SeasonalEventsConfig {
        serde_json::from_value(value).expect("events")
    }

    /// An event that is on gets its window, one with no dates stays open, and one that is off
    /// gets a window that ended long ago.
    #[test]
    fn each_event_becomes_one_override() {
        let config = events(json!({
            "EventWinter": {"enabled": true, "start": "2026-12-13T00:00:00", "end": "2027-01-06T17:00:00"},
            "TurkeyTerror": {"enabled": false},
            "SummerMedley": {"enabled": true},
        }));
        assert_eq!(config.problem(), None);
        assert_eq!(
            config.overrides(),
            [
                "EventWinter;2026-12-13T00:00:00;2027-01-06T17:00:00",
                "SummerMedley;2000-01-01T00:00:00;2100-01-01T00:00:00",
                "TurkeyTerror;2000-01-01T00:00:00;2000-01-01T00:00:01",
            ]
        );
    }

    /// The events set here take the place of the files' entries for them, any case; other
    /// entries stay.
    #[test]
    fn an_event_takes_the_place_of_the_files_entry() {
        let config = events(json!({"EventWinter": {"enabled": false}}));
        let merged = config.merged_into(&[
            json!("Mammoth;2026-02-17T17:00:00;2026-02-24T17:00:00"),
            json!("eventwinter;2026-12-13T00:00:00;2027-01-06T17:00:00"),
        ]);
        assert_eq!(
            merged,
            [
                json!("Mammoth;2026-02-17T17:00:00;2026-02-24T17:00:00"),
                json!("EventWinter;2000-01-01T00:00:00;2000-01-01T00:00:01"),
            ]
        );
    }

    #[test]
    fn bad_events_are_refused() {
        for (value, problem) in [
            (
                json!({"EventWinter": {"enabled": true, "start": "2026-12-13", "end": "2027-01-06T17:00:00"}}),
                "EventWinter: \"2026-12-13\" is not YYYY-MM-DDTHH:MM:SS",
            ),
            (
                json!({"EventWinter": {"enabled": true, "start": "2026-12-13T00:00:00"}}),
                "EventWinter: give both start and end, or neither",
            ),
            (
                json!({"EventWinter": {"enabled": true, "start": "2027-01-06T17:00:00", "end": "2026-12-13T00:00:00"}}),
                "EventWinter: the end is not after the start",
            ),
            (
                json!({"Event Winter": {"enabled": true}}),
                "\"Event Winter\" is not a schedule id",
            ),
        ] {
            assert_eq!(
                events(value.clone()).problem().as_deref(),
                Some(problem),
                "{value}"
            );
        }
    }
}
