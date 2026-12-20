// SPDX-License-Identifier: AGPL-3.0-or-later
//! ProjectNP: weapon mastery presets. Each weapon tree has [`PRESET_TABS`] tabs, run from the
//! mastery window (an ProjectNP client patch); the player never types anything. The window sends
//! hidden chat lines that every player may send:
//!
//! - `!preset <table>` asks for the tree's tabs;
//! - `!preset <table> <tab>` switches the tree to a tab: the live tree is kept in the tab it
//!   leaves, at the cost of the weapon's respec ([`Masteries::switch_preset`]);
//! - `!preset <table> <tab> name <name>` names a tab (no name: its default name back).
//!
//! The table is the tree's position in the ability state (as the window's respec call sends
//! it) and the tab counts from 1. Every line is answered with one [`PresetView`] line on the
//! [`ChatChannel::GroupAlert`] channel, which the chat window never shows; the window reads it
//! from the data layer (`Chat.GroupAlertMessage`) and puts the value back as it was.
//!
//! The answer: `[Preset] <table> <active tab> <serial> <ok> <cost>` and then, joined by `|`, the
//! three names (empty: the default), the three point lists and the three slot lists (point and
//! ability crcs in decimal, joined by `,`) and a text for the player (empty when there is
//! nothing to say). `<ok>` is 1 when the asked change was made, `<serial>` makes each answer
//! differ from the last (the data layer tells only of a change).

use bevy_ecs::entity::Entity;
use nw_bus::ConnectionRef;
use nw_messages::social::chat::{ChatChannel, ChatMessage, ChatPush};

use super::gm_chat::{GM_COMMAND_PREFIX, GmChat};
use super::progression::{
    PRESET_NAME_MAX, PRESET_TABS, PresetRefusal, PresetView, RespecRefusal, preset_name,
};
use super::{Player, SimWorld};

/// The command words.
const PRESET_WORDS: [&str; 2] = ["preset", "presets"];
/// The word before a tab's new name.
const NAME_WORD: &str = "name";
/// The usage line.
const PRESET_USAGE: &str = "Usage: !preset <weapon table> [tab 1-3 [name <name>]]";
/// The first word of every answer line.
pub(super) const PRESET_ANSWER: &str = "[Preset]";
/// The separator of an answer's lists; never in a name ([`preset_name`]).
const FIELD: char = '|';

/// What a `!preset` line asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PresetAsk {
    /// The tree's tabs.
    View { table: u16 },
    /// Switch the tree to tab `to` (zero-based).
    Switch { table: u16, to: u8 },
    /// Name tab `tab` (zero-based) `name`, as the player typed it.
    Rename { table: u16, tab: u8, name: String },
}

impl PresetAsk {
    fn table(&self) -> u16 {
        match self {
            Self::View { table } | Self::Switch { table, .. } | Self::Rename { table, .. } => {
                *table
            }
        }
    }
}

/// The [`PresetAsk`] of chat line `line`; `None` when it is no `!preset` line, the usage when
/// its words do not read.
pub(super) fn read_preset(line: &str) -> Option<Result<PresetAsk, String>> {
    let rest = line.trim().strip_prefix(GM_COMMAND_PREFIX)?;
    let (word, rest) = rest.split_once(' ').unwrap_or((rest, ""));
    if !PRESET_WORDS
        .iter()
        .any(|preset| preset.eq_ignore_ascii_case(word))
    {
        return None;
    }
    let mut words = rest.split_whitespace();
    let table = words.next().and_then(|word| word.parse::<u16>().ok());
    let tab = words.next().map(|word| {
        word.parse::<u8>()
            .ok()
            .filter(|tab| (1..=PRESET_TABS).contains(tab))
            .map(|tab| tab - 1)
    });
    let ask = match (table, tab, words.next()) {
        (Some(table), None, None) => Some(PresetAsk::View { table }),
        (Some(table), Some(Some(to)), None) => Some(PresetAsk::Switch { table, to }),
        (Some(table), Some(Some(tab)), Some(word)) if word.eq_ignore_ascii_case(NAME_WORD) => {
            let name = words.collect::<Vec<_>>().join(" ");
            Some(PresetAsk::Rename { table, tab, name })
        }
        _ => None,
    };
    Some(ask.ok_or_else(|| PRESET_USAGE.to_owned()))
}

/// The weapon of mastery id `mastery`, for a person: `GreatSwordAbilityTable` is `GreatSword`.
fn weapon_name(mastery: &str) -> &str {
    mastery.strip_suffix("AbilityTable").unwrap_or(mastery)
}

/// The answer line of `view` (the tree at position `table`).
fn answer_line(table: u16, view: &PresetView, serial: u32, ok: bool, text: &str) -> String {
    let numbers = |values: &[u32]| {
        values
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",")
    };
    let mut fields: Vec<String> = view.names.to_vec();
    fields.extend(view.points.iter().map(|points| numbers(points)));
    fields.extend(view.slots.iter().map(|slots| numbers(slots)));
    fields.push(text.replace(FIELD, "/"));
    format!(
        "{PRESET_ANSWER} {table} {} {serial} {} {} {}",
        view.active + 1,
        u8::from(ok),
        view.cost,
        fields.join(&FIELD.to_string())
    )
}

impl SimWorld {
    /// A `!preset` line of player `sender`.
    pub(super) fn preset_line(
        &mut self,
        sender: Entity,
        connection: &ConnectionRef,
        ask: Result<PresetAsk, String>,
    ) -> GmChat {
        let line = match ask {
            // Only a hand-typed line reads wrong: the usage, as a GM answer.
            Err(usage) => {
                self.answer_gm_chat(connection, vec![usage]);
                return GmChat::Answered;
            }
            Ok(ask) => self.preset_answer(sender, &ask),
        };
        if let Some(line) = line {
            self.answer_hidden(connection, line);
        }
        GmChat::Answered
    }

    /// The answer line to `ask`; `None` when the sender has no player or the table no tree
    /// (only a hand-typed line asks that).
    fn preset_answer(&mut self, sender: Entity, ask: &PresetAsk) -> Option<String> {
        self.preset_serial = self.preset_serial.wrapping_add(1);
        let serial = self.preset_serial;
        let progression = &self.content.progression;
        let mut player = self.world.get_mut::<Player>(sender)?;
        let player = &mut *player;
        let table = ask.table();
        let weapon =
            weapon_name(&player.masteries.preset_view(progression, table)?.mastery).to_owned();
        let (ok, text) = match ask {
            PresetAsk::View { .. } => (true, String::new()),
            PresetAsk::Rename { tab, name, .. } => match preset_name(name) {
                None => (
                    false,
                    format!(
                        "A preset name has at most {PRESET_NAME_MAX} letters, digits and spaces."
                    ),
                ),
                Some(name) => {
                    let done = player
                        .masteries
                        .rename_preset(progression, table, *tab, name)
                        .is_ok();
                    (done, String::new())
                }
            },
            PresetAsk::Switch { to, .. } if player.combat.in_combat() => {
                let _ = to;
                (false, "You cannot change presets in combat.".to_owned())
            }
            PresetAsk::Switch { to, .. } => {
                match player.masteries.switch_preset(progression, table, *to) {
                    Ok(switch) => {
                        tracing::info!(
                            entity = player.number,
                            mastery = %switch.mastery,
                            from = switch.from,
                            to = switch.to,
                            cost = switch.cost,
                            points = switch.points,
                            skipped = switch.skipped,
                            "mastery preset switched"
                        );
                        let text = if switch.skipped > 0 {
                            format!(
                                "{} saved points no longer fit the {weapon} tree.",
                                switch.skipped
                            )
                        } else {
                            String::new()
                        };
                        (true, text)
                    }
                    Err(refusal) => {
                        let why = match refusal {
                            PresetRefusal::SameTab => String::new(),
                            PresetRefusal::Respec(RespecRefusal::NotEnoughAzoth) => {
                                "You do not have enough azoth to switch presets.".to_owned()
                            }
                            PresetRefusal::UnknownTab => PRESET_USAGE.to_owned(),
                            PresetRefusal::UnknownTable | PresetRefusal::Respec(_) => {
                                format!("You have no rank in {weapon}.")
                            }
                        };
                        (false, why)
                    }
                }
            }
        };
        let view = player.masteries.preset_view(progression, table)?;
        Some(answer_line(table, &view, serial, ok, &text))
    }

    /// Sends `line` to `connection` on the group alert channel: the chat window never shows it.
    /// It goes on the extension's channel instead when that mod's last line came there
    /// ([`super::extension`]).
    pub(super) fn answer_hidden(&mut self, connection: &ConnectionRef, line: String) {
        if self.answer_direct(connection, &line) {
            super::extension::count_mod_answer(&line, super::extension::PATH_CHANNEL);
            return;
        }
        super::extension::count_mod_answer(&line, super::extension::PATH_CHAT);
        self.send_chat_lines(
            connection,
            ChatPush::Batch(vec![ChatMessage::system(ChatChannel::GroupAlert, line)]),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_lines_read() {
        assert_eq!(read_preset("hello"), None);
        assert_eq!(read_preset("!layer 2"), None);
        assert_eq!(
            read_preset(" !preset 4 "),
            Some(Ok(PresetAsk::View { table: 4 }))
        );
        assert_eq!(
            read_preset("!Preset 4 3"),
            Some(Ok(PresetAsk::Switch { table: 4, to: 2 }))
        );
        assert_eq!(
            read_preset("!preset 4 2 name  Big   Tank "),
            Some(Ok(PresetAsk::Rename {
                table: 4,
                tab: 1,
                name: "Big Tank".to_owned()
            }))
        );
        assert_eq!(
            read_preset("!preset 4 2 name"),
            Some(Ok(PresetAsk::Rename {
                table: 4,
                tab: 1,
                name: String::new()
            }))
        );
        assert_eq!(
            read_preset("!preset 4 0"),
            Some(Err(PRESET_USAGE.to_owned()))
        );
        assert_eq!(
            read_preset("!preset 4 4"),
            Some(Err(PRESET_USAGE.to_owned()))
        );
        assert_eq!(
            read_preset("!preset 4 2 x"),
            Some(Err(PRESET_USAGE.to_owned()))
        );
        assert_eq!(read_preset("!preset"), Some(Err(PRESET_USAGE.to_owned())));
    }

    #[test]
    fn weapon_names_drop_the_table_suffix() {
        assert_eq!(weapon_name("GreatSwordAbilityTable"), "GreatSword");
        assert_eq!(weapon_name("Odd"), "Odd");
    }

    #[test]
    fn answers_carry_every_tab() {
        let view = PresetView {
            mastery: "SwordAbilityTable".to_owned(),
            active: 1,
            cost: 120,
            names: [String::new(), "Tank".to_owned(), String::new()],
            points: [vec![7, 8], vec![9], Vec::new()],
            slots: [[7, 0, 0], [9, 0, 0], [0, 0, 0]],
        };
        assert_eq!(
            answer_line(4, &view, 12, true, "a|b"),
            "[Preset] 4 2 12 1 120 |Tank||7,8|9||7,0,0|9,0,0|0,0,0|a/b"
        );
    }
}
