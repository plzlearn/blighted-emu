// SPDX-License-Identifier: AGPL-3.0-or-later
//! Undying: weapon mastery presets. Each weapon tree has [`PRESET_TABS`] tabs; the mastery
//! window's tab buttons (an Undying client patch) send the chat line `!preset <table> <tab>`,
//! which every player may use: the table is the tree's position in the ability state (as the
//! window's respec call sends it) and the tab counts from 1. A switch keeps the live tree in the
//! tab it leaves and costs the weapon's respec ([`Masteries::switch_preset`]). `!preset <table>`
//! answers the tab the tree is on. The answer is a system chat line that starts with
//! [`PRESET_ANSWER`] and the table and tab numbers, so the window can read it.

use bevy_ecs::entity::Entity;
use nw_bus::ConnectionRef;

use super::gm_chat::{GM_COMMAND_PREFIX, GmChat};
use super::progression::{PRESET_TABS, PresetRefusal, RespecRefusal};
use super::{Player, SimWorld};

/// The command words.
const PRESET_WORDS: [&str; 2] = ["preset", "presets"];
/// The usage line.
const PRESET_USAGE: &str = "Usage: !preset <weapon table> [tab 1-3]";
/// The first word of every answer line: `[Preset] <table> <tab> <text>`.
pub(super) const PRESET_ANSWER: &str = "[Preset]";

/// What a `!preset` line asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PresetAsk {
    /// The tree's position in the ability state.
    table: u16,
    /// The tab to switch to (zero-based); `None` asks which tab the tree is on.
    to: Option<u8>,
}

/// The [`PresetAsk`] of chat line `line`; `None` when it is no `!preset` line, the usage when
/// its words do not read.
pub(super) fn read_preset(line: &str) -> Option<Result<PresetAsk, String>> {
    let rest = line.trim().strip_prefix(GM_COMMAND_PREFIX)?;
    let mut words = rest.split_whitespace();
    let word = words.next()?;
    if !PRESET_WORDS.iter().any(|preset| preset.eq_ignore_ascii_case(word)) {
        return None;
    }
    let words: Vec<&str> = words.collect();
    let table = |word: &str| word.parse::<u16>().ok();
    let tab = |word: &str| {
        word.parse::<u8>()
            .ok()
            .filter(|tab| (1..=PRESET_TABS).contains(tab))
            .map(|tab| tab - 1)
    };
    let ask = match words.as_slice() {
        [one] => table(one).map(|table| PresetAsk { table, to: None }),
        [one, two] => table(one)
            .zip(tab(two))
            .map(|(table, to)| PresetAsk { table, to: Some(to) }),
        _ => None,
    };
    Some(ask.ok_or_else(|| PRESET_USAGE.to_owned()))
}

/// The weapon of mastery id `mastery`, for a person: `GreatSwordAbilityTable` is `GreatSword`.
fn weapon_name(mastery: &str) -> &str {
    mastery.strip_suffix("AbilityTable").unwrap_or(mastery)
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
            Err(usage) => usage,
            Ok(ask) => self.preset_answer(sender, ask),
        };
        self.answer_gm_chat(connection, vec![line]);
        GmChat::Answered
    }

    fn preset_answer(&mut self, sender: Entity, ask: PresetAsk) -> String {
        let progression = &self.content.progression;
        let Some(mut player) = self.world.get_mut::<Player>(sender) else {
            return format!("{PRESET_ANSWER} {} 0 You cannot change presets now.", ask.table);
        };
        let player = &mut *player;
        let table = ask.table;
        let Some((mastery, tab)) = player.masteries.preset_tab(progression, table) else {
            return format!("{PRESET_ANSWER} {table} 0 That is no weapon tree.");
        };
        let weapon = weapon_name(&mastery).to_owned();
        let Some(to) = ask.to else {
            return format!(
                "{PRESET_ANSWER} {table} {} {weapon} is on preset {} of {PRESET_TABS}.",
                tab + 1,
                tab + 1
            );
        };
        if player.combat.in_combat() {
            return format!(
                "{PRESET_ANSWER} {table} {} You cannot change presets in combat.",
                tab + 1
            );
        }
        match player.masteries.switch_preset(progression, table, to) {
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
                let cost = if switch.cost > 0 {
                    format!(" for {} azoth", switch.cost)
                } else {
                    String::new()
                };
                let skipped = if switch.skipped > 0 {
                    format!(" ({} saved points no longer fit)", switch.skipped)
                } else {
                    String::new()
                };
                let state = if switch.points == 0 {
                    "a fresh tree".to_owned()
                } else {
                    format!("{} points", switch.points)
                };
                format!(
                    "{PRESET_ANSWER} {table} {} {weapon} preset {}: {state}{cost}{skipped}.",
                    to + 1,
                    to + 1
                )
            }
            Err(refusal) => {
                let why = match refusal {
                    PresetRefusal::SameTab => format!("{weapon} is on preset {} already.", to + 1),
                    PresetRefusal::Respec(RespecRefusal::NotEnoughAzoth) => {
                        "You do not have enough azoth for the respec.".to_owned()
                    }
                    PresetRefusal::UnknownTab => PRESET_USAGE.to_owned(),
                    PresetRefusal::UnknownTable | PresetRefusal::Respec(_) => {
                        format!("You have no rank in {weapon}.")
                    }
                };
                format!("{PRESET_ANSWER} {table} {} {why}", tab + 1)
            }
        }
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
            Some(Ok(PresetAsk { table: 4, to: None }))
        );
        assert_eq!(
            read_preset("!Preset 4 3"),
            Some(Ok(PresetAsk {
                table: 4,
                to: Some(2)
            }))
        );
        assert_eq!(read_preset("!preset 4 0"), Some(Err(PRESET_USAGE.to_owned())));
        assert_eq!(read_preset("!preset 4 4"), Some(Err(PRESET_USAGE.to_owned())));
        assert_eq!(read_preset("!preset"), Some(Err(PRESET_USAGE.to_owned())));
    }

    #[test]
    fn weapon_names_drop_the_table_suffix() {
        assert_eq!(weapon_name("GreatSwordAbilityTable"), "GreatSword");
        assert_eq!(weapon_name("Odd"), "Odd");
    }
}
