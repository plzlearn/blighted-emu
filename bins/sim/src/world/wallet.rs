// SPDX-License-Identifier: AGPL-3.0-or-later
//! The one place where a player's coins change ([`Player::set_coins`]), with the reason of each
//! change (anti-cheat notes 2026-11-28, reason codes): loot, quest turn-ins, game events (quest
//! steps and other events), fishing, expedition rewards, tradeskill rewards, player trades, the trading post,
//! shop purchases, crafting fees, repairs, attribute respecs, housing, the company treasury, the
//! buy of a free territory and the staff's moves. The wallet watch ([`super::anti_cheat`]) reads the changes of each player:
//! a wallet that rose past its flag shows what raised it.

use super::Player;

/// Why a player's coins changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum CoinReason {
    /// The coins of a kill ([`super::kill_rewards`]).
    Loot,
    /// A quest's turn-in reward.
    Quest,
    /// A game event's reward: quest steps and other events ([`super::quest_objects`],
    /// [`super::game_event_log`]).
    GameEvent,
    /// A fishing catch's reward.
    Fishing,
    /// An expedition's reward ([`super::mutations`]).
    Expedition,
    /// A tradeskill's reward ([`super::tradeskill`]).
    Tradeskill,
    /// A player trade.
    Trade,
    /// The trading post: a posted order's take, a completion's payment, a delivery.
    TradingPost,
    /// A shop purchase.
    Shop,
    /// A crafting fee.
    Craft,
    /// A repair.
    Repair,
    /// An attribute respec.
    Respec,
    /// A house purchase or its tax.
    Housing,
    /// The company treasury (social service).
    Treasury,
    /// A staff take (a rollback).
    StaffTake,
    /// A game master's set of the coins.
    GmSet,
    /// The buy of a free territory, or its coins given back ([`super::territory_purchase`]).
    TerritoryClaim,
}

impl CoinReason {
    /// The reason's name in a flag row.
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Loot => "loot",
            Self::Quest => "quest",
            Self::GameEvent => "game_event",
            Self::Fishing => "fishing",
            Self::Expedition => "expedition",
            Self::Tradeskill => "tradeskill",
            Self::Trade => "trade",
            Self::TradingPost => "trading_post",
            Self::Shop => "shop",
            Self::Craft => "craft",
            Self::Repair => "repair",
            Self::Respec => "respec",
            Self::Housing => "housing",
            Self::Treasury => "treasury",
            Self::StaffTake => "staff_take",
            Self::GmSet => "gm_set",
            Self::TerritoryClaim => "territory_claim",
        }
    }
}

/// One change of a player's coins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CoinChange {
    /// Why.
    pub(super) reason: CoinReason,
    /// The coins after it less the coins before, hundredths.
    pub(super) delta: i64,
}

impl Player {
    /// Sets the player's coins to `coins` for `reason`: they go to its client with the next
    /// state, and the change waits for the wallet watch ([`Player::take_coin_changes`]). A set
    /// to the coins it holds changes nothing.
    pub(super) fn set_coins(&mut self, coins: u64, reason: CoinReason) {
        if coins == self.coins {
            return;
        }
        let delta = if coins > self.coins {
            i64::try_from(coins - self.coins).unwrap_or(i64::MAX)
        } else {
            i64::try_from(self.coins - coins).map_or(i64::MIN, |taken| -taken)
        };
        self.coin_changes.push(CoinChange { reason, delta });
        self.coins = coins;
        self.coins_changed = true;
    }

    /// The coin changes since the last call, oldest first.
    pub(super) fn take_coin_changes(&mut self) -> Vec<CoinChange> {
        std::mem::take(&mut self.coin_changes)
    }
}
