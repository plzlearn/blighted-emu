// SPDX-License-Identifier: AGPL-3.0-or-later
//! ProjectNP: `!territorypoint <territory> <bonus>`, a territory standing point spent on any
//! bonus, sent by the territory standing choices client mod
//! (client-patches/territory-standing-choices).
//!
//! The client sends a standing point (4040) only for a bonus its rank table offers at the rank:
//! `RequestSpendTerritoryStandingPoint` drops any other bonus without a word (live 2026-12-13:
//! Storage picked at a rank that did not list it spent nothing and reached no sim). The mod
//! sends those picks as this hidden line instead. The sim spends the point as it spends a 4040
//! ([`super::progression`] `spend_territory_point`, caps included), and the state update tells
//! the client. No answer goes back: the popup refreshes from that state.

use bevy_ecs::entity::Entity;
use nw_bus::ConnectionRef;
use nw_formats::objectstream::lowercase_crc32;
use nw_messages::{FacetHeader, PointsClientMsg};

use super::SimWorld;
use super::gm_chat::{GM_COMMAND_PREFIX, GmChat};

/// The command word.
const WORD: &str = "territorypoint";
/// The usage, the answer to a line whose words do not read.
const USAGE: &str = "usage: !territorypoint <territory id> <bonus id>";

/// One `!territorypoint` line: the territory (its `CategoricalProgressionId`, `2` of
/// `TerritoryRankBonus_2`) and the bonus (`ProgressionPointId`), as CRC-32 wire ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TerritoryPointAsk {
    /// The CRC-32 of the territory id: the `standing` of a 4040.
    pub standing: u32,
    /// The CRC-32 of the lowercase bonus id: the `point` of a 4040.
    pub point: u32,
}

/// The ask of chat line `line`; `None` when it is no `!territorypoint` line, the usage when its
/// words do not read.
pub(super) fn read_territory_point(line: &str) -> Option<Result<TerritoryPointAsk, String>> {
    let rest = line.trim().strip_prefix(GM_COMMAND_PREFIX)?;
    let (word, rest) = rest.split_once(' ').unwrap_or((rest, ""));
    if !word.eq_ignore_ascii_case(WORD) {
        return None;
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    Some(match words.as_slice() {
        [territory, bonus] => Ok(TerritoryPointAsk {
            standing: lowercase_crc32(territory),
            point: lowercase_crc32(bonus),
        }),
        _ => Err(USAGE.to_owned()),
    })
}

impl SimWorld {
    /// Spends a territory standing point of the player `sender` for the line's bonus, as a 4040.
    pub(super) fn territory_point_line(
        &mut self,
        sender: Entity,
        connection: &ConnectionRef,
        ask: Result<TerritoryPointAsk, String>,
    ) -> GmChat {
        let ask = match ask {
            // Only a hand-typed line reads wrong: the usage, as a GM answer.
            Err(usage) => {
                self.answer_gm_chat(connection, vec![usage]);
                return GmChat::Answered;
            }
            Ok(ask) => ask,
        };
        if let Some(player) = self.world.get::<super::Player>(sender) {
            tracing::info!(
                entity = player.number,
                standing = ask.standing,
                point = ask.point,
                "territory point by the choices mod"
            );
        }
        // The 4040 handler reads no header field.
        let header = FacetHeader {
            target: 0,
            entity: 0,
        };
        self.points_call(
            connection,
            PointsClientMsg::SpendTerritoryStandingPoint {
                header,
                standing: ask.standing,
                point: ask.point,
            },
        );
        GmChat::Answered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn territory_point_lines_read() {
        assert_eq!(read_territory_point("hello"), None);
        assert_eq!(read_territory_point("!marker list"), None);
        assert_eq!(
            read_territory_point("!territorypoints 2 TB_GainStorage"),
            None
        );
        assert_eq!(
            read_territory_point(" !TerritoryPoint 2  TB_GainStorage "),
            Some(Ok(TerritoryPointAsk {
                standing: lowercase_crc32("2"),
                point: lowercase_crc32("tb_gainstorage"),
            }))
        );
        for wrong in [
            "!territorypoint",
            "!territorypoint 2",
            "!territorypoint 2 TB_GainStorage 3",
        ] {
            assert_eq!(read_territory_point(wrong), Some(Err(USAGE.to_owned())));
        }
    }
}
