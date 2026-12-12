// SPDX-License-Identifier: AGPL-3.0-or-later
//! ProjectNP: named markers players place on their world map (the map markers client mod,
//! `client-patches/map-markers`). The map sends hidden chat lines that every player may send:
//!
//! - `!marker list <page>` asks for one page of the markers ([`PAGE_SIZE`] a page, from 1);
//! - `!marker add <x> <y> <color> <icon> <name>` places one (x and y in whole metres);
//! - `!marker edit <id> <color> <icon> <name>` changes one's look and name;
//! - `!marker move <id> <x> <y>` moves one;
//! - `!marker del <id>` removes one.
//!
//! Every line is answered with one line on the [`ChatChannel::GroupAlert`] channel, which the
//! chat window never shows (as the mastery presets do, [`super::presets`]):
//! `[Marker] <serial> <kind> <ok> <a> <b>|<marker>|...|<text>`. For `list`, `a` and `b` are the
//! page and the page count and the markers are the page's; for the others `a` is the marker's id
//! (0 when none) and `b` the marker count, and the marker is the one added or changed (none for
//! `del` or a refusal). A marker is `<id>,<x>,<y>,<color>,<icon>,<name>`; `<text>` is for the
//! player (empty when there is nothing to say). Markers are saved with the progression.

use bevy_ecs::entity::Entity;
use nw_bus::{ConnectionRef, PlayerMapMarker};

use super::gm_chat::{GM_COMMAND_PREFIX, GmChat};
use super::{Player, SimWorld};

/// The command word.
const MARKER_WORDS: [&str; 2] = ["marker", "markers"];
/// The usage line.
const MARKER_USAGE: &str = "Usage: !marker list <page> | add <x> <y> <color> <icon> <name> | \
                            edit <id> <color> <icon> <name> | move <id> <x> <y> | del <id>";
/// The first word of every answer line.
pub(super) const MARKER_ANSWER: &str = "[Marker]";
/// The most markers a player keeps.
pub(super) const MAX_MARKERS: usize = 50;
/// Markers in one `list` answer.
pub(super) const PAGE_SIZE: usize = 10;
/// Colours the client mod offers.
pub(super) const MARKER_COLORS: u8 = 8;
/// Icons the client mod offers.
pub(super) const MARKER_ICONS: u8 = 10;
/// The longest name, in characters.
pub(super) const MARKER_NAME_MAX: usize = 24;
/// The map's extent, in metres: positions outside are refused.
const MAP_EXTENT: i32 = 100_000;

/// What a `!marker` line asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MarkerAsk {
    /// Page `page` (from 1).
    List { page: usize },
    /// A new marker.
    Add {
        x: i32,
        y: i32,
        color: u8,
        icon: u8,
        name: String,
    },
    /// New look and name for marker `id`.
    Edit {
        id: u16,
        color: u8,
        icon: u8,
        name: String,
    },
    /// A new position for marker `id`.
    Move { id: u16, x: i32, y: i32 },
    /// Marker `id` away.
    Delete { id: u16 },
}

impl MarkerAsk {
    fn kind(&self) -> &'static str {
        match self {
            Self::List { .. } => "list",
            Self::Add { .. } => "add",
            Self::Edit { .. } => "edit",
            Self::Move { .. } => "move",
            Self::Delete { .. } => "del",
        }
    }
}

/// The [`MarkerAsk`] of chat line `line`; `None` when it is no `!marker` line, the usage when its
/// words do not read.
pub(super) fn read_marker(line: &str) -> Option<Result<MarkerAsk, String>> {
    let rest = line.trim().strip_prefix(GM_COMMAND_PREFIX)?;
    let (word, rest) = rest.split_once(' ').unwrap_or((rest, ""));
    if !MARKER_WORDS.iter().any(|w| w.eq_ignore_ascii_case(word)) {
        return None;
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    let name = |from: usize| words.get(from..).map(|w| w.join(" ")).unwrap_or_default();
    let int = |at: usize| words.get(at).and_then(|w| w.parse::<i32>().ok());
    let small = |at: usize| words.get(at).and_then(|w| w.parse::<u8>().ok());
    let id = |at: usize| words.get(at).and_then(|w| w.parse::<u16>().ok());
    let verb = words.first().map(|w| w.to_ascii_lowercase());
    let ask = match verb.as_deref() {
        None => Some(MarkerAsk::List { page: 1 }),
        Some("list") => match words.get(1) {
            None => Some(MarkerAsk::List { page: 1 }),
            Some(page) => page.parse().ok().map(|page| MarkerAsk::List { page }),
        },
        Some("add") => match (int(1), int(2), small(3), small(4)) {
            (Some(x), Some(y), Some(color), Some(icon)) => Some(MarkerAsk::Add {
                x,
                y,
                color,
                icon,
                name: name(5),
            }),
            _ => None,
        },
        Some("edit") => match (id(1), small(2), small(3)) {
            (Some(id), Some(color), Some(icon)) => Some(MarkerAsk::Edit {
                id,
                color,
                icon,
                name: name(4),
            }),
            _ => None,
        },
        Some("move") => match (id(1), int(2), int(3), words.len()) {
            (Some(id), Some(x), Some(y), 4) => Some(MarkerAsk::Move { id, x, y }),
            _ => None,
        },
        Some("del" | "delete" | "remove") => match (id(1), words.len()) {
            (Some(id), 2) => Some(MarkerAsk::Delete { id }),
            _ => None,
        },
        Some(_) => None,
    };
    Some(ask.ok_or_else(|| MARKER_USAGE.to_owned()))
}

/// `name` as a marker keeps it: spaces trimmed and runs of them made one; 1 to
/// [`MARKER_NAME_MAX`] characters of ASCII letters, digits, spaces and `-_'.!?#&()+:`. `None`
/// when it is not one.
pub(super) fn marker_name(name: &str) -> Option<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let fits = (1..=MARKER_NAME_MAX).contains(&name.chars().count())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " -_'.!?#&()+:".contains(c));
    fits.then_some(name)
}

/// Why a marker change is refused; the text is for the player.
fn refusal_text(refusal: MarkerRefusal) -> String {
    match refusal {
        MarkerRefusal::Full => format!("You can keep at most {MAX_MARKERS} map markers."),
        MarkerRefusal::Name => format!(
            "A marker name has 1 to {MARKER_NAME_MAX} letters, digits, spaces and -_'.!?#&()+:"
        ),
        MarkerRefusal::Look => "That colour or icon is not offered.".to_owned(),
        MarkerRefusal::Place => "That place is off the map.".to_owned(),
        MarkerRefusal::Unknown => "That marker is gone.".to_owned(),
    }
}

/// Why a change to the markers is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MarkerRefusal {
    /// [`MAX_MARKERS`] already.
    Full,
    /// Not a [`marker_name`].
    Name,
    /// A colour or icon past the client's lists.
    Look,
    /// Off the map.
    Place,
    /// No marker with that id.
    Unknown,
}

fn check_look(color: u8, icon: u8) -> Result<(), MarkerRefusal> {
    if color < MARKER_COLORS && icon < MARKER_ICONS {
        Ok(())
    } else {
        Err(MarkerRefusal::Look)
    }
}

fn check_place(x: i32, y: i32) -> Result<(), MarkerRefusal> {
    let range = 0..=MAP_EXTENT;
    if range.contains(&x) && range.contains(&y) {
        Ok(())
    } else {
        Err(MarkerRefusal::Place)
    }
}

/// Applies `ask` (not a `List`) to `markers`; returns the id of the marker it touched.
pub(super) fn change_markers(
    markers: &mut Vec<PlayerMapMarker>,
    ask: &MarkerAsk,
) -> Result<u16, MarkerRefusal> {
    let find = |markers: &mut Vec<PlayerMapMarker>, id: u16| {
        markers
            .iter()
            .position(|m| m.id == id)
            .ok_or(MarkerRefusal::Unknown)
    };
    match ask {
        MarkerAsk::List { .. } => Err(MarkerRefusal::Unknown),
        MarkerAsk::Add {
            x,
            y,
            color,
            icon,
            name,
        } => {
            if markers.len() >= MAX_MARKERS {
                return Err(MarkerRefusal::Full);
            }
            check_place(*x, *y)?;
            check_look(*color, *icon)?;
            let name = marker_name(name).ok_or(MarkerRefusal::Name)?;
            // The lowest free id, so ids stay small.
            let id = (1..=u16::MAX)
                .find(|id| markers.iter().all(|m| m.id != *id))
                .ok_or(MarkerRefusal::Full)?;
            markers.push(PlayerMapMarker {
                id,
                x: *x,
                y: *y,
                color: *color,
                icon: *icon,
                name,
            });
            markers.sort_by_key(|m| m.id);
            Ok(id)
        }
        MarkerAsk::Edit {
            id,
            color,
            icon,
            name,
        } => {
            let at = find(markers, *id)?;
            check_look(*color, *icon)?;
            let name = marker_name(name).ok_or(MarkerRefusal::Name)?;
            let marker = &mut markers[at];
            marker.color = *color;
            marker.icon = *icon;
            marker.name = name;
            Ok(*id)
        }
        MarkerAsk::Move { id, x, y } => {
            let at = find(markers, *id)?;
            check_place(*x, *y)?;
            markers[at].x = *x;
            markers[at].y = *y;
            Ok(*id)
        }
        MarkerAsk::Delete { id } => {
            let at = find(markers, *id)?;
            markers.remove(at);
            Ok(*id)
        }
    }
}

fn marker_field(marker: &PlayerMapMarker) -> String {
    format!(
        "{},{},{},{},{},{}",
        marker.id, marker.x, marker.y, marker.color, marker.icon, marker.name
    )
}

/// The answer line to `ask` for a player with `markers` (already changed by `ask` when `result`
/// is `Ok`).
pub(super) fn answer_line(
    markers: &[PlayerMapMarker],
    ask: &MarkerAsk,
    result: Result<u16, MarkerRefusal>,
    serial: u32,
) -> String {
    let kind = ask.kind();
    if let MarkerAsk::List { page } = ask {
        let pages = markers.len().div_ceil(PAGE_SIZE).max(1);
        let page = (*page).clamp(1, pages);
        let mut fields: Vec<String> = markers
            .iter()
            .skip((page - 1) * PAGE_SIZE)
            .take(PAGE_SIZE)
            .map(marker_field)
            .collect();
        fields.push(String::new());
        return format!(
            "{MARKER_ANSWER} {serial} {kind} 1 {page} {pages}|{}",
            fields.join("|")
        );
    }
    let count = markers.len();
    match result {
        Ok(id) => {
            let mut fields: Vec<String> = markers
                .iter()
                .filter(|m| m.id == id)
                .map(marker_field)
                .collect();
            fields.push(String::new());
            format!(
                "{MARKER_ANSWER} {serial} {kind} 1 {id} {count}|{}",
                fields.join("|")
            )
        }
        Err(refusal) => format!(
            "{MARKER_ANSWER} {serial} {kind} 0 0 {count}|{}",
            refusal_text(refusal)
        ),
    }
}

impl SimWorld {
    /// A `!marker` line of player `sender`.
    pub(super) fn marker_line(
        &mut self,
        sender: Entity,
        connection: &ConnectionRef,
        ask: Result<MarkerAsk, String>,
    ) -> GmChat {
        let ask = match ask {
            // Only a hand-typed line reads wrong: the usage, as a GM answer.
            Err(usage) => {
                self.answer_gm_chat(connection, vec![usage]);
                return GmChat::Answered;
            }
            Ok(ask) => ask,
        };
        self.preset_serial = self.preset_serial.wrapping_add(1);
        let serial = self.preset_serial;
        let Some(mut player) = self.world.get_mut::<Player>(sender) else {
            return GmChat::Answered;
        };
        let result = match ask {
            MarkerAsk::List { .. } => Ok(0),
            _ => change_markers(&mut player.map_markers, &ask),
        };
        if result.is_ok() && !matches!(ask, MarkerAsk::List { .. }) {
            tracing::info!(
                entity = player.number,
                kind = ask.kind(),
                markers = player.map_markers.len(),
                "map marker changed"
            );
        }
        let line = answer_line(&player.map_markers, &ask, result, serial);
        self.answer_hidden(connection, line);
        GmChat::Answered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(name: &str) -> MarkerAsk {
        MarkerAsk::Add {
            x: 8_912,
            y: 5_430,
            color: 3,
            icon: 1,
            name: name.to_owned(),
        }
    }

    #[test]
    fn marker_lines_read() {
        assert_eq!(read_marker("hello"), None);
        assert_eq!(read_marker("!preset 4"), None);
        assert_eq!(
            read_marker("!marker"),
            Some(Ok(MarkerAsk::List { page: 1 }))
        );
        assert_eq!(
            read_marker(" !Marker list 3 "),
            Some(Ok(MarkerAsk::List { page: 3 }))
        );
        assert_eq!(
            read_marker("!marker add 8912 5430 3 1  Iron   vein "),
            Some(Ok(add("Iron vein")))
        );
        assert_eq!(
            read_marker("!marker edit 2 0 4 Camp"),
            Some(Ok(MarkerAsk::Edit {
                id: 2,
                color: 0,
                icon: 4,
                name: "Camp".to_owned()
            }))
        );
        assert_eq!(
            read_marker("!marker move 2 10 -4"),
            Some(Ok(MarkerAsk::Move {
                id: 2,
                x: 10,
                y: -4
            }))
        );
        assert_eq!(
            read_marker("!marker del 2"),
            Some(Ok(MarkerAsk::Delete { id: 2 }))
        );
        for wrong in [
            "!marker add 1 2 3",
            "!marker add x 2 3 4 Name",
            "!marker del",
            "!marker del 1 2",
            "!marker fly",
            "!marker list two",
        ] {
            assert_eq!(
                read_marker(wrong),
                Some(Err(MARKER_USAGE.to_owned())),
                "{wrong}"
            );
        }
    }

    #[test]
    fn names_are_checked_and_tidied() {
        assert_eq!(marker_name("  Iron   vein "), Some("Iron vein".to_owned()));
        assert_eq!(
            marker_name("Camp #2 (east)"),
            Some("Camp #2 (east)".to_owned())
        );
        assert_eq!(marker_name(""), None);
        assert_eq!(marker_name("a|b"), None);
        assert_eq!(marker_name("a,b"), None);
        assert_eq!(
            marker_name(&"x".repeat(MARKER_NAME_MAX)).map(|n| n.len()),
            Some(24)
        );
        assert_eq!(marker_name(&"x".repeat(MARKER_NAME_MAX + 1)), None);
    }

    #[test]
    fn markers_are_added_changed_and_removed() {
        let mut markers = Vec::new();
        assert_eq!(change_markers(&mut markers, &add("One")), Ok(1));
        assert_eq!(change_markers(&mut markers, &add("Two")), Ok(2));
        assert_eq!(
            change_markers(&mut markers, &MarkerAsk::Delete { id: 1 }),
            Ok(1)
        );
        // The lowest free id comes back.
        assert_eq!(change_markers(&mut markers, &add("Three")), Ok(1));
        assert_eq!(
            markers.iter().map(|m| m.id).collect::<Vec<_>>(),
            [1, 2],
            "kept by id"
        );
        let edit = MarkerAsk::Edit {
            id: 2,
            color: 7,
            icon: 9,
            name: "Home".to_owned(),
        };
        assert_eq!(change_markers(&mut markers, &edit), Ok(2));
        assert_eq!((markers[1].color, markers[1].icon), (7, 9));
        assert_eq!(markers[1].name, "Home");
        let moved = MarkerAsk::Move { id: 2, x: 1, y: 2 };
        assert_eq!(change_markers(&mut markers, &moved), Ok(2));
        assert_eq!((markers[1].x, markers[1].y), (1, 2));

        let refused = |markers: &mut Vec<PlayerMapMarker>, ask: MarkerAsk| {
            change_markers(markers, &ask).expect_err("refused")
        };
        assert_eq!(
            refused(&mut markers, MarkerAsk::Delete { id: 9 }),
            MarkerRefusal::Unknown
        );
        assert_eq!(refused(&mut markers, add("a|b")), MarkerRefusal::Name);
        let mut wrong_color = add("x");
        if let MarkerAsk::Add { color, .. } = &mut wrong_color {
            *color = MARKER_COLORS;
        }
        assert_eq!(refused(&mut markers, wrong_color), MarkerRefusal::Look);
        assert_eq!(
            refused(&mut markers, MarkerAsk::Move { id: 2, x: -1, y: 0 }),
            MarkerRefusal::Place
        );
        while markers.len() < MAX_MARKERS {
            change_markers(&mut markers, &add("More")).expect("room");
        }
        assert_eq!(refused(&mut markers, add("Full")), MarkerRefusal::Full);
    }

    #[test]
    fn answers_list_pages_and_changes() {
        let mut markers = Vec::new();
        for n in 0..12 {
            change_markers(&mut markers, &add(&format!("M{n}"))).expect("added");
        }
        let page2 = answer_line(&markers, &MarkerAsk::List { page: 2 }, Ok(0), 7);
        assert_eq!(
            page2,
            "[Marker] 7 list 1 2 2|11,8912,5430,3,1,M10|12,8912,5430,3,1,M11|"
        );
        // A page past the end is the last one; no markers is one empty page.
        assert!(
            answer_line(&markers, &MarkerAsk::List { page: 9 }, Ok(0), 8)
                .starts_with("[Marker] 8 list 1 2 2|11,")
        );
        assert_eq!(
            answer_line(&[], &MarkerAsk::List { page: 1 }, Ok(0), 9),
            "[Marker] 9 list 1 1 1|"
        );
        let ask = add("New");
        let id = change_markers(&mut markers, &ask).expect("added");
        assert_eq!(
            answer_line(&markers, &ask, Ok(id), 10),
            "[Marker] 10 add 1 13 13|13,8912,5430,3,1,New|"
        );
        let del = MarkerAsk::Delete { id: 13 };
        let result = change_markers(&mut markers, &del);
        assert_eq!(
            answer_line(&markers, &del, result, 11),
            "[Marker] 11 del 1 13 12|"
        );
        let result = change_markers(&mut markers, &del);
        assert_eq!(
            answer_line(&markers, &del, result, 12),
            "[Marker] 12 del 0 0 12|That marker is gone."
        );
    }
}
