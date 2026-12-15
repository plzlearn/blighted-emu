// SPDX-License-Identifier: AGPL-3.0-or-later
//! ProjectNP: the buy of a free territory at its fort's claim totem, and `!claimterritory
//! [territory]`, the same buy as a chat line (for a game master or a test).
//!
//! **Retail** (the user's account, 2026-12-13; no capture holds a claim of a free territory,
//! because every retail territory had an owner): a player buys an unclaimed territory for
//! 100,000.00 coin at the capture point of that territory's fort. The player must be flagged for
//! PvP and be a governor or consul of a company, and the territory goes to that company.
//!
//! **The client** (Observed, build 25810808): the client still ships a claim screen,
//! `lyshineui/claimmarker/startclaimscreen.luac` (LyShine state 2025666924). It reads the cost
//! from the remote config `javelin.territory-claim-cost`, shows `@ui_claimmarker_join_faction`
//! or `@ui_claimmarker_join_guild` to a player without a faction or a company, else
//! `@ui_claimmarker_claim_button_coin` ("Claim this territory {cost}"), enabled when the wallet
//! holds the cost. Its button calls the native `LocalPlayerUIRequestsBus.PurchaseClaim()`
//! (proto10), and `PurchaseClaim` is interaction kind 56 (`InteractionUIActions`, registered at
//! `0x1435eb229` with `0x38`). The screen belongs to an older claim flow ("Build a protection
//! ward to claim this territory", `@ui_claimmarker_startclaiminstructions`), and no entity of
//! the level or the fort slice offers a kind-56 interaction.
//!
//! **The claim totem** (Observed, the claim plot slices, build 25810808): the slice's `Unclaimed`
//! child (the totem with `VFX_UnclaimedBeam`) has an interact component (index 8, the one whose
//! state retail sent, always off) with the options `OpenStartClaimScreen` (on) and
//! `PurchaseClaim` (off); `OpenStartClaimScreen` is interaction kind 36 (`0x24`, registered at
//! `0x1435eb085`). Inferred (2026-12-14): with that interaction on while no company owns the
//! claim ([`super::claim_entities`]), a player who uses the totem sends kind 36, and the client
//! opens the claim screen once the sim accepts it; the screen's button sends kind 56, which is
//! the buy ([`SimWorld::claim_interaction`]); tested live 2026-12-14. The chat line stays for a
//! player who types it (no id: the fort the player stands at).
//!
//! **The checks** (the user's rules): the territory is a claim without an owner; the player has a
//! faction, is PvP-flagged, stands within [`CLAIM_REACH_M`] of the claim position (the fort's
//! capture point, [`nw_messages::land_claim::CLAIM_POSITIONS`]) and holds [`CLAIM_COST`]. The sim
//! takes the coins at once (so they cannot be spent twice) and asks the world database
//! ([`nw_db::claim_free_territory`]), which checks the governor or consul rank and that the
//! claim is still free in one transaction. A refused buy gives the coins back. The owners are
//! read in the same job, so every sim shows the new owner at once.

use bevy_ecs::entity::Entity;
use nw_bus::ConnectionRef;
use nw_db::FreeClaim;
use nw_messages::{CLAIM_KEYS, InteractionRequest};
use nw_sim_core::Position;

use super::gathering::{GATHER_ACCEPTED, GATHER_BUSY};
use super::gm_chat::{GM_COMMAND_PREFIX, GmChat};
use super::land_claims::{AskedPurchase, NO_SUCH_CLAIM, PurchaseDone};
use super::wallet::CoinReason;
use super::{Body, Player, SimWorld, gather_answer, send_now};
use nw_messages::land_claim::claim_position;

/// The command word.
const WORD: &str = "claimterritory";
/// The usage, the answer to a line whose words do not read.
const USAGE: &str = "usage: !claimterritory [territory id] (no id: the fort you stand at)";
/// What a free territory costs, hundredths of a coin: 100,000.00 coin (the user's account of
/// retail). The remote config's `javelin.territory-claim-cost` holds the same value for the
/// client's screen.
pub(super) const CLAIM_COST: u64 = 10_000_000;
/// How far in the ground plane from the claim position the buyer may stand, meters: the fort's
/// capture shape (Observed: the `FactionControlDetectionVolume` sphere of the capture point
/// slice, [`super::control_points`]).
pub(super) const CLAIM_REACH_M: f32 = 55.0;

/// The answers.
const OWNED: &str = "That territory already has an owner.";
const NO_FACTION: &str = "Join a faction to claim a territory.";
const NOT_FLAGGED: &str = "Flag for PvP to claim a territory.";
const NOT_AT_A_FORT: &str = "Stand at the capture point of a fort to claim its territory.";
const TOO_FAR: &str = "Stand at the capture point of that territory's fort to claim it.";
const TOO_FEW_COINS: &str = "You need 100,000.00 coin to claim a territory.";
const NO_COMPANY: &str = "Join a company to claim a territory.";
const LOW_RANK: &str = "Only a governor or consul can claim a territory for the company.";
const NOT_STORED: &str = "The claim did not go through; your coin was given back.";
const CLAIMED: &str = "Your company now governs this territory.";

/// The territory of chat line `line` (`None` inside: no id given, the fort the sender stands
/// at); `None` when it is no `!claimterritory` line, the usage when its words do not read.
pub(super) fn read_claim_territory(line: &str) -> Option<Result<Option<u16>, String>> {
    let rest = line.trim().strip_prefix(GM_COMMAND_PREFIX)?;
    let (word, rest) = rest.split_once(' ').unwrap_or((rest, ""));
    if !word.eq_ignore_ascii_case(WORD) {
        return None;
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    Some(match words.as_slice() {
        [] => Ok(None),
        [territory] => territory.parse().map(Some).map_err(|_| USAGE.to_owned()),
        _ => Err(USAGE.to_owned()),
    })
}

/// The territory whose claim position is nearest to `position` in the ground plane, within
/// [`CLAIM_REACH_M`]: the fort the player stands at.
pub(super) fn fort_at(position: Position) -> Option<u16> {
    CLAIM_KEYS
        .iter()
        .filter_map(|territory| {
            let [x, y, z] = claim_position(*territory)?;
            let distance = position.horizontal_distance(Position { x, y, z });
            (distance <= CLAIM_REACH_M).then_some((distance, *territory))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, territory)| territory)
}

/// What a buyer brings to a buy: its faction, its PvP flag, where it stands and its coins.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Buyer {
    pub(super) faction: u8,
    pub(super) pvp_flagged: bool,
    pub(super) position: Position,
    pub(super) coins: u64,
}

/// The refusal of a buy of `territory` by `buyer` that the sim can tell on its own, `owned`
/// telling whether the claim has an owner; `None` when the database is to be asked.
pub(super) fn sim_refusal(territory: u16, owned: bool, buyer: &Buyer) -> Option<&'static str> {
    if !CLAIM_KEYS.contains(&territory) {
        return Some(NO_SUCH_CLAIM);
    }
    if owned {
        return Some(OWNED);
    }
    if buyer.faction == 0 {
        return Some(NO_FACTION);
    }
    if !buyer.pvp_flagged {
        return Some(NOT_FLAGGED);
    }
    let [x, y, z] = claim_position(territory)?;
    if buyer.position.horizontal_distance(Position { x, y, z }) > CLAIM_REACH_M {
        return Some(TOO_FAR);
    }
    if buyer.coins < CLAIM_COST {
        return Some(TOO_FEW_COINS);
    }
    None
}

/// The answer to a buy the database answered `claim`, and whether the coins go back.
const fn database_answer(claim: &FreeClaim) -> (&'static str, bool) {
    match claim {
        FreeClaim::Claimed { .. } => (CLAIMED, false),
        FreeClaim::Owned => (OWNED, true),
        FreeClaim::NoCompany => (NO_COMPANY, true),
        FreeClaim::LowRank => (LOW_RANK, true),
    }
}

/// How long after a press of the claim screen's button the client's request to open the screen
/// again is refused, ms. Observed (2026-12-14, live): the client sent kind 36 again 60 to 70 ms
/// after each kind 56; accepted, it left the player stuck in the interaction.
const REOPEN_REFUSED_MS: u64 = 2_000;

/// Whether the claim screen opens (kind 36 accepted): the claim is free, the player is
/// PvP-flagged (else the sim refuses and says why: the screen checks only the faction and the
/// company), and the player did not press the screen's button in the last
/// [`REOPEN_REFUSED_MS`] (`pressed`: when it did, unix ms).
fn screen_opens(free: bool, flagged: bool, pressed: Option<u64>, now_ms: u64) -> bool {
    free && flagged
        && pressed.is_none_or(|pressed| now_ms.saturating_sub(pressed) >= REOPEN_REFUSED_MS)
}

/// Interaction kind `OpenStartClaimScreen` (module doc).
pub(super) const OPEN_START_CLAIM_SCREEN_KIND: u8 = 36;
/// Interaction kind `PurchaseClaim` (module doc).
pub(super) const PURCHASE_CLAIM_KIND: u8 = 56;

impl SimWorld {
    /// A claim interaction of player `number` (`entity`): kind 36 on the totem of a claim
    /// without an owner is accepted (the client opens its claim screen), kind 56 is the buy of
    /// the totem's claim, else of the fort the player stands at. `false` for another kind.
    pub(super) fn claim_interaction(
        &mut self,
        entity: Entity,
        number: u64,
        request: InteractionRequest,
        name: &[u8],
    ) -> bool {
        if request.kind != OPEN_START_CLAIM_SCREEN_KIND && request.kind != PURCHASE_CLAIM_KIND {
            return false;
        }
        let territory = self.claim_entities.territory_of(&request.target);
        let Some(connection) = self
            .world
            .get::<Player>(entity)
            .map(|player| player.connection.clone())
        else {
            return true;
        };
        tracing::info!(
            player = number,
            kind = request.kind,
            ?territory,
            target = ?request.target,
            "claim interaction"
        );
        let now_ms = self.unix_ms();
        if request.kind == OPEN_START_CLAIM_SCREEN_KIND {
            let free =
                territory.is_some_and(|territory| self.territories.owner(territory).is_none());
            let flagged = self
                .world
                .get::<Player>(entity)
                .is_some_and(|player| player.pvp_flagged);
            let pressed = self.territories.claim_pressed.get(&number).copied();
            let opens = screen_opens(free, flagged, pressed, now_ms);
            let status = if opens { GATHER_ACCEPTED } else { GATHER_BUSY };
            let answer = gather_answer(number, request, status, name);
            send_now(&mut self.combat_messages, &connection, &[answer]);
            if free && !flagged {
                self.answer_gm_chat(&connection, vec![NOT_FLAGGED.to_owned()]);
            }
            return true;
        }
        self.territories.claim_pressed.insert(number, now_ms);
        let answer = gather_answer(number, request, GATHER_ACCEPTED, name);
        send_now(&mut self.combat_messages, &connection, &[answer]);
        self.claim_territory_line(entity, &connection, Ok(territory));
        true
    }

    /// Buys the territory of the line for the company of the player `sender`, when the sim's
    /// checks pass: the coins go at once and the database is asked ([`Self::purchase_done`]).
    pub(super) fn claim_territory_line(
        &mut self,
        sender: Entity,
        connection: &ConnectionRef,
        ask: Result<Option<u16>, String>,
    ) -> GmChat {
        let asked = match ask {
            Err(usage) => {
                self.answer_gm_chat(connection, vec![usage]);
                return GmChat::Answered;
            }
            Ok(asked) => asked,
        };
        let Some(position) = self
            .world
            .get::<Body>(sender)
            .map(|body| body.motion.position())
        else {
            return GmChat::Answered;
        };
        let Some(territory) = asked.or_else(|| fort_at(position)) else {
            self.answer_gm_chat(connection, vec![NOT_AT_A_FORT.to_owned()]);
            return GmChat::Answered;
        };
        let owned = self.territories.owner(territory).is_some();
        let Some(mut player) = self.world.get_mut::<Player>(sender) else {
            return GmChat::Answered;
        };
        let buyer = Buyer {
            faction: player.faction.faction,
            pvp_flagged: player.pvp_flagged,
            position,
            coins: player.coins,
        };
        if let Some(refusal) = sim_refusal(territory, owned, &buyer) {
            self.answer_gm_chat(connection, vec![refusal.to_owned()]);
            return GmChat::Answered;
        }
        let left = player.coins - CLAIM_COST;
        player.set_coins(left, CoinReason::TerritoryClaim);
        let character = player.character;
        tracing::info!(
            entity = player.number,
            territory,
            "free territory claim asked"
        );
        self.territories.buy(AskedPurchase {
            territory,
            character,
            paid: CLAIM_COST,
            buyer: connection.clone(),
        });
        GmChat::Answered
    }

    /// Takes the database's answer to a buy: a refused or failed buy gives the coins back to the
    /// buyer, and the buyer gets the answer.
    pub(super) fn purchase_done(&mut self, (asked, claim): PurchaseDone) {
        let (answer, give_back) = match &claim {
            Ok(claim) => database_answer(claim),
            Err(error) => {
                tracing::error!(%error, territory = asked.territory, "free territory claim not stored");
                (NOT_STORED, true)
            }
        };
        tracing::info!(
            territory = asked.territory,
            ?claim,
            "free territory claim answered"
        );
        let buyer = self.by_connection.get(&asked.buyer).copied();
        if give_back {
            let player = buyer.and_then(|entity| self.world.get_mut::<Player>(entity));
            match player {
                Some(mut player) if player.character == asked.character => {
                    let coins = player.coins.saturating_add(asked.paid);
                    player.set_coins(coins, CoinReason::TerritoryClaim);
                }
                _ => tracing::error!(
                    character = %asked.character,
                    paid = asked.paid,
                    "free territory claim refused after the buyer left this sim; coin not given back"
                ),
            }
        }
        self.answer_gm_chat(&asked.buyer, vec![answer.to_owned()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nw_messages::land_claim::CLAIM_POSITIONS;

    /// Claim 0 (territory key [`CLAIM_KEYS`] 0) and a buyer at its capture point.
    fn at_fort() -> (u16, Buyer) {
        let [x, y, z] = CLAIM_POSITIONS[0];
        (
            CLAIM_KEYS[0],
            Buyer {
                faction: 2,
                pvp_flagged: true,
                position: Position { x: x + 10.0, y, z },
                coins: CLAIM_COST,
            },
        )
    }

    #[test]
    fn claim_lines_read() {
        assert_eq!(read_claim_territory("hello"), None);
        assert_eq!(read_claim_territory("!claimterritorys 2"), None);
        assert_eq!(
            read_claim_territory(" !ClaimTerritory 10 "),
            Some(Ok(Some(10)))
        );
        assert_eq!(read_claim_territory("!claimterritory"), Some(Ok(None)));
        assert_eq!(read_claim_territory("!claimterritory  "), Some(Ok(None)));
        for wrong in ["!claimterritory x", "!claimterritory 2 3"] {
            assert_eq!(read_claim_territory(wrong), Some(Err(USAGE.to_owned())));
        }
    }

    #[test]
    fn the_screen_opens_for_a_flagged_player_at_a_free_claim_not_right_after_a_press() {
        const NOW: u64 = 1_000_000;
        assert!(screen_opens(true, true, None, NOW));
        assert!(!screen_opens(false, true, None, NOW), "owned");
        assert!(!screen_opens(true, false, None, NOW), "not flagged");
        assert!(
            !screen_opens(true, true, Some(NOW - 70), NOW),
            "the reopen after a press"
        );
        assert!(screen_opens(true, true, Some(NOW - REOPEN_REFUSED_MS), NOW));
    }

    #[test]
    fn the_fort_at_a_place_is_the_nearest_claim_within_reach() {
        let [x, y, z] = claim_position(CLAIM_KEYS[0]).expect("a claim");
        let at = Position { x: x + 10.0, y, z };
        assert_eq!(fort_at(at), Some(CLAIM_KEYS[0]));
        let away = Position {
            x: x + CLAIM_REACH_M + 1.0,
            y,
            z,
        };
        assert_eq!(fort_at(away), None);
    }

    #[test]
    fn a_flagged_buyer_at_the_fort_with_the_coin_goes_to_the_database() {
        let (territory, buyer) = at_fort();
        assert_eq!(sim_refusal(territory, false, &buyer), None);
    }

    #[test]
    fn each_rule_refuses_on_its_own() {
        let (territory, buyer) = at_fort();
        assert_eq!(sim_refusal(1, false, &buyer), Some(NO_SUCH_CLAIM));
        assert_eq!(sim_refusal(territory, true, &buyer), Some(OWNED));
        let cases = [
            (
                Buyer {
                    faction: 0,
                    ..buyer
                },
                NO_FACTION,
            ),
            (
                Buyer {
                    pvp_flagged: false,
                    ..buyer
                },
                NOT_FLAGGED,
            ),
            (
                Buyer {
                    position: Position {
                        x: buyer.position.x + CLAIM_REACH_M,
                        ..buyer.position
                    },
                    ..buyer
                },
                TOO_FAR,
            ),
            (
                Buyer {
                    coins: CLAIM_COST - 1,
                    ..buyer
                },
                TOO_FEW_COINS,
            ),
        ];
        for (buyer, refusal) in cases {
            assert_eq!(sim_refusal(territory, false, &buyer), Some(refusal));
        }
    }

    #[test]
    fn only_a_claimed_territory_keeps_the_coin() {
        let company = uuid::Uuid::from_u128(1);
        assert_eq!(
            database_answer(&FreeClaim::Claimed { company }),
            (CLAIMED, false)
        );
        for refused in [FreeClaim::Owned, FreeClaim::NoCompany, FreeClaim::LowRank] {
            assert!(
                database_answer(&refused).1,
                "{refused:?} gives the coin back"
            );
        }
    }
}
