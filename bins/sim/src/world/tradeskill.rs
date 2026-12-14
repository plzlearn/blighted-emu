// SPDX-License-Identifier: AGPL-3.0-or-later
//! The tradeskill side of gathers, crafts and salvages (craft and craft2 reports, run 15): a
//! gather's or a craft's game event raises the categorical progression it names
//! (`Gather_MiningT1`: Mining 64; `Craft_CookingT1`: Cooking 4.6) times the remote config's
//! multiplier for it (`javelin.xp-multipliers.progression`, retail Mining 2 and territory
//! standing 3), the territory the player is in gains the event's `TerritoryStanding`, and the
//! event pays its coins. The progression is any categorical progression
//! ([`nw_content::progression::Progression::categorical`]): a tradeskill, a territory's
//! standing or a currency, kept in the type-911 list with the masteries, so it is saved and
//! handed off with them. A tradeskill's rank gives the gathering efficiency and the recipe level
//! that gathers and crafts read.
//!
//! How a firing scales ([`EventScale`], [`nw_content::tradeskill_xp`]): a craft counts the
//! recipe's ingredient quantities (progression and standing alike), a skin the creature
//! level's `GatherableLevelModifier`, rounded down before the multiplier. The sum of a batch is
//! rounded down (Observed: Arcana 18 x 5 x 2 x 1.05 = 188.99 gave 188; 2898 x 2 x 1.05 = 6085.8
//! gave 6085).
//!
//! The held status effects raise each gain by their share for it ([`GainKind`],
//! [`super::status_effects::StatusEffects::gain_scale`]): the firing's points times the remote
//! multiplier times one plus the shares (Observed, `Playthrough_Part_02` with the `Token_*`
//! boosts held: Skinning 70 x 2 x 2 = 280, territory standing 5 x 3 x 2 = 30).
//!
//! Observed and not explained (retail newchar 2026-09-18, `Mount-quest`): a Light Ration craft
//! gave Cooking 16 where 4.6 x 1 x 2 = 9.2, a Mount Vittles craft 216 where 6.9 x 6 x 2 = 82.8;
//! the smelting, arcana and research crafts of the other ledgers match the formula exactly. No
//! `StatusEffectData` row has a Cooking experience column (`EXP_*` has no Cooking, and no
//! `EXPCategoricalProgression` cell names it), and the two ratios differ (1.74 and 2.61), so no
//! held effect explains it. The cooking factor is Unknown and not applied.

use std::collections::BTreeMap;
use std::sync::Arc;

use bevy_ecs::entity::Entity;
use nw_content::character_points::TerritoryBonusKind;
use nw_content::factions::faction_name;
use nw_content::progression::{Mastery, MasteryKind, RankPerks};
use nw_content::rewards::{EventGrant, Reward};
use nw_content::tradeskill_xp::{NEUTRAL_MODIFIER, gather_reward};

use super::game_event_log::{GrantedEvent, PVP_XP};
use super::gear::ItemReason;
use super::quest_objects::{gain_experience, grant};
use super::seasons::SeasonEvent;
use super::status_effects::GainKind;
use super::territory_bonuses::bonus_total;
use super::wallet::CoinReason;
use super::{Player, SimWorld};
use crate::charting::{NEUTRAL_STANDING_MODIFIER, RANK_UP_EVENT};
use crate::player_content::{PlayerContent, ProgressionReward};

/// How the reward of one firing scales.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct EventScale {
    /// The units one firing counts: a craft's ingredient quantities, 1 otherwise.
    units: f64,
    /// The gathered creature level's `GatherableLevelModifier` ([`NEUTRAL_MODIFIER`] for none).
    level_modifier: f64,
}

/// The units of a firing that counts once.
const ONE_UNIT: f64 = 1.0;
/// The `CategoricalProgressionId` of azoth (`AzothMod` raises its gains).
pub(super) const AZOTH_CURRENCY: &str = "Azoth_Currency";
/// The `CategoricalProgressionId` of azoth salt (retail `fort_capping_pvp_flagged`: list
/// entry 57 of the 911 at login).
pub(super) const AZOTH_SALT_CURRENCY: &str = "AzothSalt_Currency";

/// The kind of a gain of categorical progression `id` that is no standing and no faction's.
fn kind_of(id: &str) -> GainKind {
    if id.eq_ignore_ascii_case(AZOTH_CURRENCY) {
        GainKind::Azoth
    } else {
        GainKind::Progression
    }
}

impl EventScale {
    /// A firing that gives its reward as it is (a salvage, a node gather, a fishing event).
    pub(super) const PLAIN: Self = Self {
        units: ONE_UNIT,
        level_modifier: NEUTRAL_MODIFIER,
    };

    /// A craft of a recipe whose ingredient quantities sum to `ingredients`.
    pub(super) fn craft(ingredients: u32) -> Self {
        Self {
            units: f64::from(ingredients),
            ..Self::PLAIN
        }
    }

    /// A gather of a creature whose level has modifier `level_modifier`.
    pub(super) fn gather(level_modifier: f64) -> Self {
        Self {
            level_modifier,
            ..Self::PLAIN
        }
    }

    /// The progression one firing of reward `reward` gives, before the multiplier.
    fn progression(self, reward: f64) -> f64 {
        gather_reward(reward, self.level_modifier) * self.units
    }

    /// The standing one firing of standing `standing` gives, before the multiplier.
    fn standing(self, standing: f64) -> f64 {
        standing * self.units
    }
}

/// A whole number of points of `value`: negative is 0, above `u32::MAX` is `u32::MAX`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "in range: checked first; the fraction goes"
)]
fn whole_points(value: f64) -> u32 {
    if value >= f64::from(u32::MAX) {
        u32::MAX
    } else if value > 0.0 {
        value as u32
    } else {
        0
    }
}

/// The experience `times` firings of a reward `reward` give under multiplier `multiplier`,
/// rounded to the nearest point (kills, catches and songs).
pub(super) fn progression_gain(reward: f64, times: u32, multiplier: f64) -> u32 {
    whole_points((reward * f64::from(times) * multiplier).round())
}

/// The points `times` firings of `per_firing` points give under multiplier `multiplier`,
/// rounded down (gathers, crafts and salvages; see the module note). The product is
/// single precision: `180 * 1.05` is 188.99998 there and floors to 188, which is what
/// retail Arcana gave.
#[allow(
    clippy::cast_possible_truncation,
    reason = "the retail product is single precision; the fraction goes"
)]
pub(super) fn event_gain(per_firing: f64, times: u32, multiplier: f64) -> u32 {
    let product = (per_firing as f32) * (times as f32) * (multiplier as f32);
    whole_points(f64::from(product.floor()))
}

impl SimWorld {
    /// Player `number` fires game event `event` `times` times by salvaging or fishing: as
    /// [`Self::grant_scaled_event`] with each firing counted once.
    pub(super) fn grant_event(&mut self, number: u64, event: &str, times: u32, now_ms: u64) {
        self.grant_scaled_event(number, event, times, EventScale::PLAIN, now_ms);
    }

    /// Player `number` fires game event `event` `times` times, each scaled by `scale`: the
    /// categorical progression it names gains its experience, the territory the player is in
    /// its standing, the player's faction its reputation and tokens, the player its PvP
    /// experience and azoth salt, its coins (each firing rolled) go to the wallet, its item reward (each
    /// firing) goes into the bag, its whisper plays once, the player earns its
    /// achievement, and the grant goes into the player's game event log as one entry
    /// ([`super::game_event_log`]; Observed: one entry for each gather and salvage; Inferred: one
    /// entry with the totals for several firings at once). An event with a loot limit counts each firing on it; a firing at the limit
    /// grants nothing and fires the event's limit-reached event instead. An event without a
    /// grant, or a progression the content does not know, gives nothing of it (logged).
    pub(super) fn grant_scaled_event(
        &mut self,
        number: u64,
        event: &str,
        times: u32,
        scale: EventScale,
        now_ms: u64,
    ) {
        let content = Arc::clone(&self.content);
        let Some(event_grant) = content.event_grants.get(event) else {
            return;
        };
        let times = match &event_grant.loot_limit {
            Some(limit) => {
                let passed = self.limited_firings(number, limit, times);
                let held_back = times.saturating_sub(passed);
                if held_back > 0 {
                    tracing::debug!(player = number, event, limit = %limit, held_back, "event at its loot limit");
                    if let Some(reached) = &event_grant.limit_reached {
                        self.grant_scaled_event(number, reached, held_back, scale, now_ms);
                    }
                }
                passed
            }
            None => times,
        };
        if times == 0 {
            return;
        }
        let dice = &mut self.dice;
        let coins = (0..times).fold(0_u64, |total, _| {
            total.saturating_add(event_grant.coins_rolled(&mut |below| dice.below(below)))
        });
        if let Some((id, reward)) = &event_grant.progression {
            let points = scale.progression(*reward);
            self.gain_categorical(number, event, id, kind_of(id), points, times);
        }
        self.gain_faction(number, event, event_grant, times);
        self.gain_pvp_rewards(number, event, event_grant, times);
        let mut granted = GrantedEvent::of(event);
        if event_grant.territory_standing > 0.0 {
            let standing = scale.standing(event_grant.territory_standing);
            match self.current_territory(number) {
                Some(territory) => {
                    let kind = GainKind::Standing;
                    self.gain_categorical(number, event, &territory, kind, standing, times);
                    granted.standing = standing * f64::from(times);
                }
                None => {
                    tracing::debug!(player = number, event, "standing outside a territory");
                }
            }
        }
        if coins > 0
            && let Some(mut player) = self
                .player_by_number(number)
                .and_then(|entity| self.world.get_mut::<Player>(entity))
        {
            let reward = Reward {
                coins,
                ..Reward::default()
            };
            grant(
                &mut player,
                (&reward, CoinReason::Tradeskill),
                &content.gameplay,
            );
            granted.coins = coins;
        }
        self.give_event_reward(number, event, times, &mut granted, now_ms);
        if let Some(achievement) = &event_grant.achievement {
            self.earn_achievement(number, achievement, now_ms);
        }
        self.log_game_event(number, &granted);
    }

    /// Player `number` gets the `ItemReward` of game event `event` `times` times into the bag,
    /// listed in `granted`, and hears its whisper once. Retail: the gather of
    /// `ExploreVista_NorthReekwater01` put its painting
    /// (`House_HousingItem_ExploreVista_Painting_NorthReekwater01`) into the bag and named it as
    /// the reward item of the event's log entry in the same bundle (c61 + c68, 32 ms after the
    /// 3746); the gather of `Dunwood_LostMemory_34` gave `17_CQ_SoulFragment` the same way; the
    /// gather of the Edengrove crystal cave A played its whisper (5070
    /// `99E_CrystalCave_Whisper_01`) in the tick of the 3746.
    fn give_event_reward(
        &mut self,
        number: u64,
        event: &str,
        times: u32,
        granted: &mut GrantedEvent,
        now_ms: u64,
    ) {
        let content = Arc::clone(&self.content);
        let Some(reward) = content.rewards.reward_of(event) else {
            return;
        };
        if let Some(whisper) = &reward.whisper {
            self.start_whisper(number, whisper);
        }
        if let Some((item, quantity)) = &reward.item {
            let loot = vec![(item.clone(), quantity.saturating_mul(times))];
            granted.items = self.give_loot_listed(number, loot, ItemReason::GameEvent, now_ms);
        }
    }

    /// Player `number` gets the territory standing of game event `event` once (a quest's turn-in
    /// or a quest task's event; its coins and experience come with the quest's reward).
    pub(super) fn grant_event_standing(&mut self, number: u64, event: &str) {
        let content = Arc::clone(&self.content);
        let Some(standing) = content
            .event_grants
            .get(event)
            .map(|grant| grant.territory_standing)
            .filter(|standing| *standing > 0.0)
        else {
            return;
        };
        if let Some(territory) = self.current_territory(number) {
            let kind = GainKind::Standing;
            self.gain_categorical(number, event, &territory, kind, standing, ONE_FIRING);
        }
    }

    /// Player `number` gets the categorical progression, the azoth, the faction's reputation and
    /// tokens, the PvP experience, the azoth salt and the achievement of game event `event` once:
    /// the part of a quest's success event that its reward does not hold
    /// (Observed, content bundle 25810808: `9401_BefriendHorse_Success`, the mount quest's
    /// success event, gives `Riding` 500; `99B_MSQ_01_searchwalsham_success` gives azoth 50, up
    /// to the wallet's cap). A kill pays its azoth from its own event, never through this.
    pub(super) fn grant_event_progression(&mut self, number: u64, event: &str, now_ms: u64) {
        let content = Arc::clone(&self.content);
        let Some(event_grant) = content.event_grants.get(event) else {
            return;
        };
        if let Some((id, reward)) = &event_grant.progression {
            self.gain_categorical(number, event, id, kind_of(id), *reward, ONE_FIRING);
        }
        if event_grant.azoth > 0.0 {
            let (kind, points) = (GainKind::Azoth, event_grant.azoth);
            self.gain_categorical(number, event, AZOTH_CURRENCY, kind, points, ONE_FIRING);
        }
        self.gain_faction(number, event, event_grant, ONE_FIRING);
        self.gain_pvp_rewards(number, event, event_grant, ONE_FIRING);
        if let Some(achievement) = &event_grant.achievement {
            self.earn_achievement(number, achievement, now_ms);
        }
    }

    /// Player `number` gains `times` firings of the PvP experience and the azoth salt of
    /// `grant` (game event `event`), each under its remote multiplier and the player's held
    /// effects ([`EventGrant::pvp_xp`], [`EventGrant::azoth_salt`]).
    fn gain_pvp_rewards(&mut self, number: u64, event: &str, grant: &EventGrant, times: u32) {
        let gains = [
            (PVP_XP, grant.pvp_xp),
            (AZOTH_SALT_CURRENCY, grant.azoth_salt),
        ];
        for (id, points) in gains.into_iter().filter(|(_, points)| *points > 0.0) {
            self.gain_categorical(number, event, id, GainKind::Progression, points, times);
        }
    }

    /// The faction of player `number` gains `times` firings of the reputation and the tokens of
    /// `grant` (game event `event`): its reputation progression and its token currency
    /// ([`nw_content::factions::faction_name`], [`nw_content::rewards::EventGrants::faction_currency`]). A player of
    /// no faction gains none (Inferred: the reputation is a faction's).
    pub(super) fn gain_faction(
        &mut self,
        number: u64,
        event: &str,
        grant: &EventGrant,
        times: u32,
    ) {
        if grant.faction_reputation <= 0.0 && grant.faction_tokens <= 0.0 {
            return;
        }
        let Some(reputation) = self
            .player_by_number(number)
            .and_then(|entity| self.world.get::<Player>(entity))
            .and_then(|player| faction_name(player.faction.faction))
        else {
            tracing::debug!(
                player = number,
                event,
                "faction reputation without a faction"
            );
            return;
        };
        if grant.faction_reputation > 0.0 {
            let (kind, points) = (GainKind::FactionReputation, grant.faction_reputation);
            self.gain_categorical(number, event, reputation, kind, points, times);
        }
        let content = Arc::clone(&self.content);
        if grant.faction_tokens > 0.0
            && let Some(tokens) = content.event_grants.faction_currency(reputation)
        {
            let (kind, points) = (GainKind::FactionTokens, grant.faction_tokens);
            self.gain_categorical(number, event, tokens, kind, points, times);
        }
    }

    /// Gives player `number` the `ProgressionReward` `reward` of its finished quest `objective`:
    /// the progression takes the reward's rank ([`Mastery::at_rank`]) and gains its points
    /// (a faction's reputation and tokens as such a gain, [`Self::gain_categorical`]).
    pub(super) fn give_progression_reward(
        &mut self,
        number: u64,
        objective: &str,
        reward: &ProgressionReward,
    ) {
        let content = Arc::clone(&self.content);
        let Some(mastery) = content.progression.categorical(&reward.id) else {
            tracing::debug!(player = number, objective, progression = %reward.id, "reward of no known progression");
            return;
        };
        let Some(entity) = self.player_by_number(number) else {
            return;
        };
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return;
        };
        let ranked = mastery.at_rank(player.masteries.experience(mastery), reward.rank);
        player.masteries.set(mastery, ranked);
        let tokens = faction_name(player.faction.faction)
            .and_then(|reputation| content.event_grants.faction_currency(reputation))
            .is_some_and(|tokens| tokens.eq_ignore_ascii_case(&reward.id));
        let kind = match mastery.kind {
            MasteryKind::Reputation => GainKind::FactionReputation,
            _ if tokens => GainKind::FactionTokens,
            _ => GainKind::Progression,
        };
        if reward.points > 0 {
            let points = f64::from(reward.points);
            self.gain_categorical(number, objective, &reward.id, kind, points, ONE_FIRING);
        }
    }

    /// Categorical progression `id` of player `number` gains `times` firings of `per_firing`
    /// points under its remote multiplier times the bonus of the player's held effects for a
    /// gain of `kind` of it, for game event `event`; the player's season stats count the gain.
    pub(super) fn gain_categorical(
        &mut self,
        number: u64,
        event: &str,
        id: &str,
        kind: GainKind,
        per_firing: f64,
        times: u32,
    ) {
        let content = Arc::clone(&self.content);
        let Some(mastery) = content.progression.categorical(id) else {
            tracing::debug!(player = number, event, progression = %id, "progression of no known table");
            return;
        };
        let Some(entity) = self.player_by_number(number) else {
            return;
        };
        // The territory standing bonus of the gain: standing gains in the standing's own
        // territory, reputation in the territory the player is in.
        let territory_share = match kind {
            GainKind::Standing => self.world.get::<Player>(entity).map_or(0.0, |player| {
                bonus_total(player, id, TerritoryBonusKind::Standing)
            }),
            GainKind::FactionReputation => {
                self.territory_bonus_here(entity, TerritoryBonusKind::FactionReputation)
            }
            _ => 0.0,
        };
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return;
        };
        let bonus = player
            .status_effects
            .gain_scale(&content.status_effects, id, kind)
            * (1.0 + territory_share);
        let gain = event_gain(
            per_firing,
            times,
            content.gameplay.xp.progression(id) * bonus,
        );
        tracing::debug!(player = number, event, progression = %id, gain, bonus, "progression gained");
        let rank_of = |player: &Player| mastery.rank_of(player.masteries.experience(mastery)).0;
        let rank_before = rank_of(&player);
        let rank_events = gain_progression(&mut player, &content, mastery, gain);
        let ranks = u32::from(rank_of(&player).saturating_sub(rank_before));
        let id = mastery.id.as_str();
        let progression = SeasonEvent::Progression {
            id,
            points: gain,
            ranks,
        };
        self.season_event(entity, progression);
        for rank_event in rank_events {
            self.fire_game_event(number, &rank_event, self.last_now_ms);
        }
    }

    /// The territory player `number` is in: the latest territory it entered whose id is a
    /// categorical progression (a territory's standing), or the territory of the latest area it
    /// entered (an area is not its territory: [`crate::charting`]); `None` outside
    /// every one.
    pub(super) fn current_territory(&mut self, number: u64) -> Option<String> {
        let entity = self.player_by_number(number)?;
        self.territory_of_entity(entity)
    }

    /// [`Self::current_territory`] of player `entity`.
    pub(super) fn territory_of_entity(&self, entity: Entity) -> Option<String> {
        self.world
            .get::<Player>(entity)?
            .territories
            .iter()
            .rev()
            .map(|id| {
                let id = u32::from(*id);
                self.content.charting.territory_of(id).unwrap_or(id)
            })
            .map(|id| id.to_string())
            .find(|id| self.content.progression.categorical(id).is_some())
    }

    /// The rank of tradeskill `id` of player `entity` and what it gives; rank 0's for a
    /// tradeskill the player has no experience in, the default for an id that is no
    /// tradeskill.
    pub(super) fn tradeskill_perks(&self, entity: Entity, id: &str) -> (u16, RankPerks) {
        let Some(mastery) = self.content.progression.tradeskill(id) else {
            return (0, RankPerks::default());
        };
        let experience = self
            .world
            .get::<Player>(entity)
            .map_or(0, |player| player.masteries.experience(mastery));
        (mastery.rank_of(experience).0, mastery.perks(experience))
    }
}

/// One firing.
pub(super) const ONE_FIRING: u32 = 1;

/// The masteries a player arrives with: `saved` (id to total experience), or for a character
/// that has none yet (a new one) the ranks its archetype pick `backstory` starts with
/// ([`nw_content::starting_ranks`]: retail `Archetype_Swordsman` logged in with Cooking,
/// Leatherworking and Fishing at rank 50), each at the start of its rank. A rank of a
/// progression the content does not know is left out.
pub(super) fn arrival_masteries(
    saved: &BTreeMap<String, u32>,
    backstory: Option<&str>,
    content: &PlayerContent,
) -> BTreeMap<String, u32> {
    if !saved.is_empty() {
        return saved.clone();
    }
    backstory
        .map(|backstory| content.starting_ranks.of(backstory))
        .unwrap_or_default()
        .iter()
        .filter_map(|(id, rank)| {
            let mastery = content.progression.categorical(id)?;
            Some((mastery.id.clone(), mastery.experience_for_rank(*rank)))
        })
        .collect()
}

/// `player`'s progression `mastery` gains `gain` points. Each rank it reaches is a rank up event:
/// its `XPReward`, times the territory's standing modifier for a territory's standing
/// ([`crate::charting`]: 100 x 1.25 = 125 at Windsward's rank 1), is the event's amount of
/// character experience. Every progression gain goes through here (tradeskills, fishing, music,
/// standing). The game events of the ranks reached, lowest first, for the caller to fire
/// ([`Mastery::rank_event`]; Observed: retail `ef_tour_0` 373.198 s, `Riding` from rank 2 to 27,
/// put the item rewards of `Reward_Mounts_RidingTradeskill_10` and `_20` into the bag in the
/// bundle of the rank change; `MOUNT-cap3` 1,379.237 s, rank 143 to 151, gave none, as no rank
/// of that span names an event).
#[must_use]
pub(super) fn gain_progression(
    player: &mut Player,
    content: &PlayerContent,
    mastery: &Mastery,
    gain: u32,
) -> Vec<String> {
    let (rank_before, _) = mastery.rank_of(player.masteries.experience(mastery));
    player.masteries.gain(mastery, gain);
    let (rank_after, _) = mastery.rank_of(player.masteries.experience(mastery));
    let standing_modifier = mastery
        .id
        .parse()
        .ok()
        .and_then(|territory| content.charting.experience(territory))
        .map_or(NEUTRAL_STANDING_MODIFIER, |territory| {
            territory.standing_modifier
        });
    let per_amount = content.rewards.experience(RANK_UP_EVENT);
    let mut events = Vec::new();
    for rank in rank_before.saturating_add(1)..=rank_after {
        let amount = f64::from(mastery.rank_reward(rank)) * standing_modifier;
        let points = progression_gain(amount, ONE_FIRING, f64::from(per_amount));
        gain_experience(player, points, &content.gameplay.xp);
        tracing::debug!(progression = %mastery.id, rank, points, "rank up");
        events.extend(mastery.rank_event(rank).map(str::to_owned));
    }
    events
}

#[cfg(test)]
mod tests {
    use nw_content::progression::{Progression, ProgressionSource};
    use nw_content::rewards::{EventGrant, EventGrants, Rewards};
    use nw_messages::ServerMessage;

    use super::*;
    use crate::world::tests::{
        NOW, SERVER_TIME, admit_at, connection, messages_for, world_with_spawns,
    };
    use crate::world::turrets::tests::bag_count;

    const PLAYER: u64 = 3;
    /// The item class of a resource.
    const RESOURCE_CLASS: &str = "Resource";
    /// The azoth wallet's cap (`Azoth_Currency` rank 0 `MaximumInfluence`, content bundle
    /// 25810808).
    const AZOTH_CAP: u32 = 2_500;
    const RATION_EVENT: &str = "Craft_CookingT1";
    /// Retail Windsward: territory 6, standing multiplier 3.
    const WINDSWARD: u16 = 6;
    const STANDING_MULTIPLIER: f64 = 3.0;
    /// A point of interest inside it: no standing of its own.
    const POI: u16 = 30_129;

    #[test]
    fn a_gain_is_the_reward_times_the_firings_and_the_multiplier() {
        // Retail: two crafts of standing 1 under multiplier 3 gave 6.
        assert_eq!(progression_gain(1.0, 2, 3.0), 6);
        // `Gather_MiningT1` under Mining's 2.
        assert_eq!(progression_gain(64.0, 1, 2.0), 128);
        assert_eq!(progression_gain(0.2, 1, 1.0), 0);
        assert_eq!(progression_gain(-1.0, 1, 1.0), 0);
        assert_eq!(progression_gain(f64::MAX, 2, 2.0), u32::MAX);
    }

    #[test]
    fn a_held_token_doubles_the_gain_after_the_remote_multiplier() {
        // Retail `Playthrough_Part_02` 3492.2 s, `Token_Gather_1` held: `Gather_SkinningT1` 32 at
        // the level modifier 2.2030358 (70) under Skinning's 2, times 1 + 1: 280.
        const TOKEN_SCALE: f64 = 2.0;
        assert_eq!(
            event_gain(
                EventScale::gather(2.203_035_8).progression(32.0),
                ONE_FIRING,
                2.0 * TOKEN_SCALE
            ),
            280
        );
        // 1626.6 s, `Token_Territory_1` held: a chart's standing 50 under the standing's 3: 300.
        assert_eq!(event_gain(50.0, ONE_FIRING, 3.0 * TOKEN_SCALE), 300);
        assert_eq!(kind_of("azoth_currency"), GainKind::Azoth);
        assert_eq!(kind_of("Skinning"), GainKind::Progression);
    }

    #[test]
    fn an_event_gain_rounds_down() {
        // Retail Arcana: `Craft_ArcanaT2` 18 x 5 ingredients x 2 x 1.05 gave 188.
        assert_eq!(event_gain(18.0 * 5.0, 1, 2.0 * 1.05), 188);
        // `IngotT3`: 46 x 6 ingredients, 894 crafts under 2: 493,488.
        assert_eq!(
            event_gain(EventScale::craft(6).progression(46.0), 894, 2.0),
            493_488
        );
        // A level-3 boar: 95 x 1.1027 = 104 before Skinning's 2.
        assert_eq!(
            event_gain(EventScale::gather(1.102_657_5).progression(95.0), 1, 2.0),
            208
        );
        assert_eq!(event_gain(4.6, 2, 2.0), 18);
        assert_eq!(event_gain(-1.0, 1, 1.0), 0);
        assert_eq!(EventScale::PLAIN.standing(1.0), 1.0);
    }

    #[test]
    fn a_new_character_starts_with_its_archetypes_ranks() {
        use nw_content::progression::{TradeskillRankRow, TradeskillSource};
        use nw_content::starting_ranks::StartingRanks;
        const ARCHETYPE: &str = "Archetype_Swordsman";
        const STARTING_RANK: u16 = 2;
        let content = PlayerContent {
            progression: Progression::default().with_tradeskills([TradeskillSource {
                id: "Cooking".to_owned(),
                max_levels: vec![200],
                ranks: (0..4)
                    .map(|rank| TradeskillRankRow {
                        rank,
                        cap: 3.0,
                        perks: RankPerks::default(),
                    })
                    .collect(),
            }]),
            starting_ranks: StartingRanks::build([(
                ARCHETYPE.to_owned(),
                vec![
                    ("Cooking".to_owned(), STARTING_RANK),
                    ("Unknown".to_owned(), 5),
                ],
            )]),
            ..PlayerContent::default()
        };
        let fresh = arrival_masteries(&BTreeMap::new(), Some(ARCHETYPE), &content);
        assert_eq!(fresh, BTreeMap::from([("Cooking".to_owned(), 6)]));
        let saved = BTreeMap::from([("Cooking".to_owned(), 1)]);
        assert_eq!(arrival_masteries(&saved, Some(ARCHETYPE), &content), saved);
        assert!(arrival_masteries(&BTreeMap::new(), None, &content).is_empty());
    }

    #[test]
    fn a_craft_raises_the_standing_of_the_territory_the_player_is_in() {
        let mut world = world_with_spawns(Vec::new());
        let mut content = PlayerContent {
            progression: Progression::default().with_progressions([ProgressionSource {
                id: WINDSWARD.to_string(),
                max_level: 300,
                auto_rank_up: true,
                ranks: vec![(0, 150), (1, 375)],
            }]),
            event_grants: EventGrants::build([(
                RATION_EVENT.to_owned(),
                EventGrant {
                    progression: None,
                    coins: (0, 0),
                    territory_standing: 1.0,
                    achievement: None,
                    ..EventGrant::default()
                },
            )]),
            ..PlayerContent::default()
        };
        content.gameplay.xp.progression = [(WINDSWARD.to_string(), STANDING_MULTIPLIER)].into();
        world.content = Arc::new(content);
        world
            .admit(&admit_at(PLAYER, 0.0, true), NOW, SERVER_TIME)
            .expect("admit");
        let entity = world.player_by_number(PLAYER).expect("player");
        let standing = |world: &SimWorld| {
            let mastery = world
                .content
                .progression
                .categorical(&WINDSWARD.to_string())
                .expect("standing")
                .clone();
            world
                .world
                .get::<Player>(entity)
                .map(|player| player.masteries.experience(&mastery))
        };
        world.grant_scaled_event(PLAYER, RATION_EVENT, 2, EventScale::craft(1), NOW);
        assert_eq!(standing(&world), Some(0), "outside every territory");
        world.territory_changed(entity, WINDSWARD, true);
        world.territory_changed(entity, POI, true);
        // Retail newchar: two Light Rations (one pork each) gave territory 6 standing 6.
        world.grant_scaled_event(PLAYER, RATION_EVENT, 2, EventScale::craft(1), NOW);
        assert_eq!(standing(&world), Some(6));
        world.grant_event_standing(PLAYER, RATION_EVENT);
        assert_eq!(standing(&world), Some(9));
        // Each grant is one entry of the game event log: the first without standing, the second
        // with the standing of both firings in the player's territory.
        let mut log = world
            .world
            .get::<Player>(entity)
            .expect("player")
            .game_events
            .clone();
        let member = log.take_member(1).expect("two entries");
        let nw_messages::MemberState::GameEvents(state) = member.state else {
            panic!("a game event member");
        };
        let Some(nw_messages::ReplicatedList::Full(list)) = state.game_events else {
            panic!("the first entries go in full");
        };
        let standings: Vec<(u32, u16)> = list
            .elements
            .iter()
            .map(|entry| (entry.standing, entry.territory))
            .collect();
        assert_eq!(standings, [(0, 0), (2, WINDSWARD)]);
    }

    #[test]
    fn an_event_with_a_loot_limit_grants_up_to_the_limit_then_its_reached_event() {
        use nw_content::loot_limits::{LimitRow, LootLimitRules, LootLimits};
        use nw_content::resets::{ResetClock, ServerRegion};
        // Content bundle 25810808: `Mount_GrantRidingXP_Small` gives `Riding` 2,500 and counts on
        // `Mount_FoodDailyXP_Limit` (3 a day); its limit-reached event gives `Riding` 0, here a
        // test progression to see it fire.
        const FOOD_EVENT: &str = "Mount_GrantRidingXP_Small";
        const REACHED_EVENT: &str = "Mount_FoodDailyXP_LimitReached";
        const LIMIT: &str = "Mount_FoodDailyXP_Limit";
        const RIDING: &str = "Riding";
        const REACHED_MARK: &str = "Test_Limit_Reached";
        const RIDING_REWARD: f64 = 2_500.0;
        const DAILY_USES: u32 = 3;
        let mut world = world_with_spawns(Vec::new());
        let progression = |id: &str| ProgressionSource {
            id: id.to_owned(),
            max_level: 200,
            auto_rank_up: true,
            ranks: vec![(0, 1_000_000)],
        };
        world.content = Arc::new(PlayerContent {
            progression: Progression::default()
                .with_progressions([progression(RIDING), progression(REACHED_MARK)]),
            event_grants: EventGrants::build([
                (
                    FOOD_EVENT.to_owned(),
                    EventGrant {
                        progression: Some((RIDING.to_owned(), RIDING_REWARD)),
                        loot_limit: Some(LIMIT.to_owned()),
                        limit_reached: Some(REACHED_EVENT.to_owned()),
                        ..EventGrant::default()
                    },
                ),
                (
                    REACHED_EVENT.to_owned(),
                    EventGrant {
                        progression: Some((REACHED_MARK.to_owned(), 1.0)),
                        ..EventGrant::default()
                    },
                ),
            ]),
            loot_limits: Some(LootLimitRules {
                limits: LootLimits::build([LimitRow {
                    id: LIMIT,
                    count_limit: i64::from(DAILY_USES),
                    expire_seconds: 86_400,
                    max_limit_mult: 64_800,
                    replicated: true,
                }]),
                clock: ResetClock {
                    region: ServerRegion::EuCentral,
                },
            }),
            ..PlayerContent::default()
        });
        world
            .admit(&admit_at(PLAYER, 0.0, true), NOW, SERVER_TIME)
            .expect("admit");
        let entity = world.player_by_number(PLAYER).expect("player");
        let experience = |world: &SimWorld, id: &str| {
            let mastery = world
                .content
                .progression
                .categorical(id)
                .expect("progression");
            world
                .world
                .get::<Player>(entity)
                .expect("player")
                .masteries
                .experience(mastery)
        };
        for _ in 0..DAILY_USES {
            world.grant_event(PLAYER, FOOD_EVENT, ONE_FIRING, NOW);
        }
        assert_eq!(
            experience(&world, RIDING),
            RIDING_REWARD as u32 * DAILY_USES
        );
        assert_eq!(experience(&world, REACHED_MARK), 0);
        world.grant_event(PLAYER, FOOD_EVENT, ONE_FIRING, NOW);
        assert_eq!(
            experience(&world, RIDING),
            RIDING_REWARD as u32 * DAILY_USES,
            "the fourth firing is at the limit"
        );
        assert_eq!(
            experience(&world, REACHED_MARK),
            1,
            "it fired the reached event"
        );
    }

    #[test]
    fn a_quest_s_success_event_gives_its_progression_and_achievement() {
        // Content bundle 25810808: `9401_BefriendHorse_Success`, the mount quest's success
        // event, gives `Riding` 500; its reward holds no progression.
        const SUCCESS_EVENT: &str = "9401_BefriendHorse_Success";
        const RIDING: &str = "Riding";
        const RIDING_REWARD: f64 = 500.0;
        const MARK: &str = "Test_Event_Achievement";
        const MARK_BIT: u32 = 77;
        let mut world = world_with_spawns(Vec::new());
        let indexes =
            nw_content::achievements::AchievementIndexes::build([(MARK.to_owned(), MARK_BIT)]);
        world.achievement_rules = crate::world::level_flow::AchievementRules::of(&indexes, &[]);
        world.content = Arc::new(PlayerContent {
            progression: Progression::default().with_progressions([ProgressionSource {
                id: RIDING.to_owned(),
                max_level: 200,
                auto_rank_up: true,
                ranks: vec![(0, 1_000), (1, 2_000)],
            }]),
            event_grants: EventGrants::build([(
                SUCCESS_EVENT.to_owned(),
                EventGrant {
                    progression: Some((RIDING.to_owned(), RIDING_REWARD)),
                    achievement: Some(MARK.to_owned()),
                    ..EventGrant::default()
                },
            )]),
            achievements: indexes,
            ..PlayerContent::default()
        });
        world
            .admit(&admit_at(PLAYER, 0.0, true), NOW, SERVER_TIME)
            .expect("admit");
        let entity = world.player_by_number(PLAYER).expect("player");
        world.grant_event_progression(PLAYER, SUCCESS_EVENT, NOW);
        let riding = world
            .content
            .progression
            .categorical(RIDING)
            .expect("riding")
            .clone();
        let player = world.world.get::<Player>(entity).expect("player");
        assert_eq!(player.masteries.experience(&riding), 500);
        assert!(player.flow.has_achievement(&world.achievement_rules, MARK));
    }

    #[test]
    fn a_tradeskill_rank_reached_fires_its_game_event() {
        // Retail `ef_tour_0` 373.198 s: `Riding` from rank 2 to 27 put the items of
        // `Reward_Mounts_RidingTradeskill_10` and `_20` into the bag in the bundle of the rank
        // change; `MOUNT-cap3` 1,379.237 s, rank 143 to 151 (no rank event between), gave none.
        use nw_content::progression::{TradeskillRankRow, TradeskillSource};
        const RIDING: &str = "Riding";
        const RIDE_EVENT: &str = "MountRace_Finish";
        const RANK_EVENT: &str = "Reward_Mounts_RidingTradeskill_10";
        const SHIELD: &str = "MountAttachmentItem_Shield5";
        const RANK_CAP: f64 = 10.0;
        const RANKS: i64 = 4;
        const EVENT_RANK: i64 = 2;
        const TOP_RANK: i64 = 250;
        let mut world = world_with_spawns(Vec::new());
        world.content = Arc::new(PlayerContent {
            kits: crate::world::gear::tests::kits_with_resources(&[(SHIELD, RESOURCE_CLASS)]),
            progression: Progression::default()
                .with_tradeskills([TradeskillSource {
                    id: RIDING.to_owned(),
                    max_levels: vec![TOP_RANK],
                    ranks: (0..RANKS)
                        .map(|rank| TradeskillRankRow {
                            rank,
                            cap: RANK_CAP,
                            perks: RankPerks::default(),
                        })
                        .collect(),
                }])
                .with_rank_events([(RIDING.to_owned(), EVENT_RANK, RANK_EVENT.to_owned())]),
            event_grants: EventGrants::build([(
                RIDE_EVENT.to_owned(),
                EventGrant {
                    progression: Some((RIDING.to_owned(), RANK_CAP)),
                    ..EventGrant::default()
                },
            )]),
            rewards: Rewards::build([(
                RANK_EVENT.to_owned(),
                Reward {
                    item: Some((SHIELD.to_owned(), ONE_FIRING)),
                    ..Reward::default()
                },
            )]),
            ..PlayerContent::default()
        });
        let mut admit = admit_at(PLAYER, 0.0, true);
        admit.backstory = Some(crate::world::gear::tests::BACKSTORY.to_owned());
        world.admit(&admit, NOW, SERVER_TIME).expect("admit");
        let entity = world.player_by_number(PLAYER).expect("player");
        let ride = |world: &mut SimWorld| {
            world.grant_scaled_event(PLAYER, RIDE_EVENT, ONE_FIRING, EventScale::PLAIN, NOW);
            bag_count(world, entity, SHIELD)
        };
        assert_eq!(ride(&mut world), 0, "rank 1 names no event");
        assert_eq!(ride(&mut world), ONE_FIRING, "rank 2 fires its event");
        assert_eq!(ride(&mut world), ONE_FIRING, "rank 3 names no event");
    }

    /// A world whose content holds the `Azoth_Currency` wallet (rank 0 `MaximumInfluence`
    /// 2,500, content bundle 25810808) and story success event `event` of azoth `azoth`, with
    /// the player admitted at azoth `start`.
    /// A world whose content gives `reward` for game event `event` (an event grant without
    /// gains of its own) and knows the resource `item`, with the player (and its bag) in it and
    /// no message sent yet.
    fn world_with_event_reward(event: &str, reward: Reward, item: &str) -> SimWorld {
        let mut world = world_with_spawns(Vec::new());
        world.content = Arc::new(PlayerContent {
            kits: crate::world::gear::tests::kits_with_resources(&[(item, RESOURCE_CLASS)]),
            event_grants: EventGrants::build([(event.to_owned(), EventGrant::default())]),
            rewards: Rewards::build([(event.to_owned(), reward)]),
            ..PlayerContent::default()
        });
        let mut admit = admit_at(PLAYER, 0.0, true);
        admit.backstory = Some(crate::world::gear::tests::BACKSTORY.to_owned());
        world.admit(&admit, NOW, SERVER_TIME).expect("admit");
        world.take_messages();
        world
    }

    #[test]
    fn a_gather_event_gives_its_item_into_the_bag_and_the_log_and_plays_its_whisper() {
        // Retail MOUNT capture 3, 863.794 s: the gather of `ExploreVista_NorthReekwater01`
        // ended (3746); 32 ms later one bundle put the painting into the bag (c61) and named it
        // as the reward item of the event's log entry (c68 `RewardItem` 3969195757, quantity
        // 1). Retail `99e_msq_02_myrddinclues`, 719.019 s: the crystal cave gather played
        // whisper 0x7852a6c9 (`99E_CrystalCave_Whisper_01`) in the tick of its 3746.
        const VISTA_EVENT: &str = "ExploreVista_NorthReekwater01";
        const PAINTING: &str = "House_HousingItem_ExploreVista_Painting_NorthReekwater01";
        const PAINTING_CRC: u32 = 3_969_195_757;
        const WHISPER: &str = "99E_CrystalCave_Whisper_01";
        const WHISPER_CRC: u32 = 0x7852_a6c9;
        let reward = Reward {
            item: Some((PAINTING.to_owned(), ONE_FIRING)),
            whisper: Some(WHISPER.to_owned()),
            ..Reward::default()
        };
        let mut world = world_with_event_reward(VISTA_EVENT, reward, PAINTING);
        world.grant_scaled_event(PLAYER, VISTA_EVENT, ONE_FIRING, EventScale::PLAIN, NOW);
        let entity = world.player_by_number(PLAYER).expect("player");
        assert_eq!(bag_count(&world, entity, PAINTING), ONE_FIRING);
        let whispers: Vec<u32> = messages_for(&world.take_messages(), &connection(PLAYER))
            .into_iter()
            .filter_map(|message| match message {
                ServerMessage::StartWhisper(start) => Some(start.whisper),
                _ => None,
            })
            .collect();
        assert_eq!(whispers, [WHISPER_CRC]);
        let mut log = world
            .world
            .get::<Player>(entity)
            .expect("player")
            .game_events
            .clone();
        let member = log.take_member(1).expect("an entry");
        let nw_messages::MemberState::GameEvents(state) = member.state else {
            panic!("a game event member");
        };
        let Some(nw_messages::ReplicatedList::Full(list)) = state.game_events else {
            panic!("the first entry goes in full");
        };
        let rewards: Vec<(u32, u32)> = list
            .elements
            .iter()
            .flat_map(|entry| &entry.rewards)
            .map(|reward| (reward.item, reward.quantity))
            .collect();
        assert_eq!(rewards, [(PAINTING_CRC, ONE_FIRING)]);
    }

    #[test]
    fn an_event_fired_several_times_gives_its_item_each_time() {
        // Datasheet row `EVENT_MushroomFlaskT1_Consumed`: `ItemReward` `MushroomFlaskT1`,
        // `ItemRewardQty` 1, without a whisper.
        const FLASK_EVENT: &str = "EVENT_MushroomFlaskT1_Consumed";
        const FLASK: &str = "MushroomFlaskT1";
        const FIRINGS: u32 = 2;
        let reward = Reward {
            item: Some((FLASK.to_owned(), ONE_FIRING)),
            ..Reward::default()
        };
        let mut world = world_with_event_reward(FLASK_EVENT, reward, FLASK);
        world.grant_event(PLAYER, FLASK_EVENT, FIRINGS, NOW);
        let entity = world.player_by_number(PLAYER).expect("player");
        assert_eq!(bag_count(&world, entity, FLASK), FIRINGS);
        let whispers = messages_for(&world.take_messages(), &connection(PLAYER))
            .into_iter()
            .filter(|message| matches!(message, ServerMessage::StartWhisper(_)))
            .count();
        assert_eq!(whispers, 0, "an event without a whisper plays none");
    }

    #[test]
    #[ignore = "needs the build 25810808 content bundle in NW_CONTENT_DIR"]
    fn every_gather_event_item_is_an_item_or_a_loot_table_the_server_knows() {
        const VISTA_PREFIX: &str = "ExploreVista_";
        /// The vista easels of the bundle: 30 `ExploreVista_*` gatherables, each with its own
        /// painting.
        const VISTAS: usize = 30;
        let bundle =
            nw_content::ContentBundle::load(&nw_content::layout::repo_layout()).expect("bundle");
        let tables = &bundle.tables;
        let rewards = Rewards::from_tables(tables);
        let kits = nw_content::starter::StarterKits::from_tables(tables);
        let loot = nw_content::loot::LootTables::from_tables(tables);
        let gatherables = nw_content::gathering::Gatherables::from_tables(tables);
        let mut vistas = 0;
        for gatherable in gatherables.iter() {
            let Some(event) = gatherable.game_event.as_deref() else {
                continue;
            };
            let Some((item, _)) = rewards
                .reward_of(event)
                .and_then(|reward| reward.item.as_ref())
            else {
                continue;
            };
            let known = match item.strip_prefix(nw_content::loot::TABLE_PREFIX) {
                Some(table) => loot.contains(table),
                None => kits.item(item).is_some(),
            };
            assert!(
                known,
                "{} fires {event}, whose {item} is unknown",
                gatherable.id
            );
            vistas += usize::from(gatherable.id.starts_with(VISTA_PREFIX));
        }
        assert_eq!(vistas, VISTAS);
    }

    fn world_with_azoth_event(event: &str, azoth: u32, start: u32) -> SimWorld {
        let mut world = world_with_spawns(Vec::new());
        world.content = Arc::new(PlayerContent {
            progression: Progression::default().with_progressions([ProgressionSource {
                id: AZOTH_CURRENCY.to_owned(),
                max_level: 0,
                auto_rank_up: false,
                ranks: vec![(0, i64::from(AZOTH_CAP))],
            }]),
            event_grants: EventGrants::build([(
                event.to_owned(),
                EventGrant {
                    azoth: f64::from(azoth),
                    ..EventGrant::default()
                },
            )]),
            ..PlayerContent::default()
        });
        world
            .admit(&admit_at(PLAYER, 0.0, true), NOW, SERVER_TIME)
            .expect("admit");
        set_azoth_of(&mut world, start);
        world
    }

    fn azoth_wallet(world: &SimWorld) -> Mastery {
        world
            .content
            .progression
            .categorical(AZOTH_CURRENCY)
            .cloned()
            .expect("azoth")
    }

    fn set_azoth_of(world: &mut SimWorld, azoth: u32) {
        let wallet = azoth_wallet(world);
        let entity = world.player_by_number(PLAYER).expect("player");
        world
            .world
            .get_mut::<Player>(entity)
            .expect("player")
            .masteries
            .set(&wallet, azoth);
    }

    fn azoth_of(world: &mut SimWorld) -> u32 {
        let wallet = azoth_wallet(world);
        let entity = world.player_by_number(PLAYER).expect("player");
        world
            .world
            .get::<Player>(entity)
            .expect("player")
            .masteries
            .experience(&wallet)
    }

    #[test]
    fn a_story_turn_in_pays_its_azoth() {
        // Datasheet row `99B_MSQ_01_searchwalsham_success`: `AzothReward` 50, chance 1.
        const EVENT: &str = "99B_MSQ_01_searchwalsham_success";
        const AZOTH_REWARD: u32 = 50;
        const START: u32 = 100;
        let mut world = world_with_azoth_event(EVENT, AZOTH_REWARD, START);
        world.grant_event_progression(PLAYER, EVENT, NOW);
        assert_eq!(azoth_of(&mut world), START + AZOTH_REWARD);
    }

    #[test]
    fn a_turn_in_s_azoth_stops_at_the_wallet_cap() {
        // Run 15 quest captures: side quest turn-ins at the cap gained nothing above 2,500.
        const EVENT: &str = "99B_MSQ_09_killumberto_success";
        const AZOTH_REWARD: u32 = 50;
        const NEAR_CAP: u32 = 2_480;
        let mut world = world_with_azoth_event(EVENT, AZOTH_REWARD, NEAR_CAP);
        world.grant_event_progression(PLAYER, EVENT, NOW);
        assert_eq!(azoth_of(&mut world), AZOTH_CAP);
    }

    #[test]
    fn a_rank_quest_s_event_gives_the_player_s_faction_its_reputation_and_tokens() {
        // Content bundle 25810808: `98_M_0001_RankUp_success` gives 100 tokens; the
        // reputation `Marauder` pays in `MarauderTokens`.
        const EVENT: &str = "98_M_0001_RankUp_success";
        const REPUTATION: &str = "Marauder";
        const TOKENS: &str = "MarauderTokens";
        const TOKEN_REWARD: f64 = 100.0;
        const REPUTATION_REWARD: f64 = 250.0;
        let mut world = world_with_spawns(Vec::new());
        let source = |id: &str, auto_rank_up| ProgressionSource {
            id: id.to_owned(),
            max_level: 4,
            auto_rank_up,
            ranks: vec![(0, 10_000), (1, 20_000)],
        };
        world.content = Arc::new(PlayerContent {
            progression: Progression::default()
                .with_progressions([source(REPUTATION, true), source(TOKENS, false)]),
            event_grants: EventGrants::build([(
                EVENT.to_owned(),
                EventGrant {
                    faction_reputation: REPUTATION_REWARD,
                    faction_tokens: TOKEN_REWARD,
                    ..EventGrant::default()
                },
            )])
            .with_faction_currencies([(REPUTATION.to_owned(), TOKENS.to_owned())]),
            ..PlayerContent::default()
        });
        world
            .admit(&admit_at(PLAYER, 0.0, true), NOW, SERVER_TIME)
            .expect("admit");
        let entity = world.player_by_number(PLAYER).expect("player");
        let experience = |world: &SimWorld, id: &str| {
            let mastery = world
                .content
                .progression
                .categorical(id)
                .expect("progression");
            world
                .world
                .get::<Player>(entity)
                .expect("player")
                .masteries
                .experience(mastery)
        };
        world.grant_event_progression(PLAYER, EVENT, NOW);
        assert_eq!(experience(&world, TOKENS), 0, "no faction, no reputation");
        world
            .world
            .get_mut::<Player>(entity)
            .expect("player")
            .faction
            .faction = nw_content::factions::MARAUDERS;
        world.grant_event_progression(PLAYER, EVENT, NOW);
        assert_eq!(experience(&world, REPUTATION), 250);
        assert_eq!(experience(&world, TOKENS), 100);
    }

    /// Retail `98_c_01_theapostate` (932.816 s) and `98_c_01b_fenredemption`: the rank quest's
    /// end gave `Covenant` rank 1 with its 3,000 points kept, the reputation then rose to the
    /// 11,000 of rank 1 and no further, and the next rank quest ran without an accept.
    #[test]
    fn a_rank_quest_s_end_raises_the_faction_rank_and_starts_its_next_objective() {
        use crate::objectives::{TaskBook, TaskRow};
        use crate::player_content::{ObjectiveRow, QuestBook};
        const COVENANT: &str = "Covenant";
        const RANK_QUEST: &str = "9804_C_0001_RankUp";
        const NEXT_QUEST: &str = "98_C_0102_RankUp";
        const MISSION_EVENT: &str = "Test_Covenant_Mission";
        const MISSION_POINTS: f64 = 2_000.0;
        const FIRST_CAP: u64 = 3_000;
        const SECOND_CAP: u64 = 11_000;
        const TOP_RANK: i64 = 5;
        let task = |id: &str, kind: &str, children: &[&str]| TaskRow {
            task_id: id.to_owned(),
            kind: kind.to_owned(),
            sub_tasks: children.iter().map(|child| (*child).to_owned()).collect(),
            ..TaskRow::default()
        };
        let reach = |id: &str, points: u64| TaskRow {
            item_name: Some(COVENANT.to_owned()),
            target_qty: i64::try_from(points).ok(),
            should_check_points: true,
            ..task(id, "TaskHaveLevel", &[])
        };
        let mut world = world_with_spawns(Vec::new());
        world.content = Arc::new(PlayerContent {
            progression: Progression::default()
                .with_progressions([ProgressionSource {
                    id: COVENANT.to_owned(),
                    max_level: 4,
                    auto_rank_up: false,
                    ranks: vec![
                        (0, 3_000),
                        (1, 11_000),
                        (2, 26_000),
                        (3, 49_000),
                        (4, 85_000),
                        (5, 85_000),
                    ],
                }])
                .with_reputations([(COVENANT.to_owned(), TOP_RANK)]),
            event_grants: EventGrants::build([(
                MISSION_EVENT.to_owned(),
                EventGrant {
                    progression: Some((COVENANT.to_owned(), MISSION_POINTS)),
                    ..EventGrant::default()
                },
            )]),
            quests: QuestBook::build(
                [
                    ObjectiveRow {
                        id: RANK_QUEST.to_owned(),
                        root: "t_first".to_owned(),
                        progression_reward: Some(format!("{COVENANT} 1")),
                        next_objective: Some(NEXT_QUEST.to_owned()),
                        ..ObjectiveRow::default()
                    },
                    ObjectiveRow {
                        id: NEXT_QUEST.to_owned(),
                        root: "t_second".to_owned(),
                        progression_reward: Some(format!("{COVENANT} 2")),
                        ..ObjectiveRow::default()
                    },
                ],
                TaskBook::new(vec![
                    task("t_first", "ConsecutiveTaskContainer", &["t_first_rank"]),
                    reach("t_first_rank", FIRST_CAP),
                    task("t_second", "ConsecutiveTaskContainer", &["t_second_rank"]),
                    reach("t_second_rank", SECOND_CAP),
                ]),
            ),
            ..PlayerContent::default()
        });
        world
            .admit(&admit_at(PLAYER, 0.0, true), NOW, SERVER_TIME)
            .expect("admit");
        let entity = world.player_by_number(PLAYER).expect("player");
        let standing = |world: &SimWorld| {
            let covenant = world
                .content
                .progression
                .categorical(COVENANT)
                .expect("reputation");
            let player = world.world.get::<Player>(entity).expect("player");
            covenant.rank_of(player.masteries.experience(covenant))
        };
        let running = |world: &SimWorld| -> Vec<String> {
            world
                .quests_of_player(PLAYER)
                .iter()
                .map(|quest| quest.def.id.clone())
                .collect()
        };
        world.start_quest(PLAYER, RANK_QUEST, NOW).expect("start");
        let mut now = NOW;
        let mut play = |world: &mut SimWorld, missions: u32| {
            for _ in 0..missions {
                world.grant_event_progression(PLAYER, MISSION_EVENT, now);
            }
            now += 50;
            world.tick(now, SERVER_TIME + now).expect("tick");
        };
        play(&mut world, 1);
        assert_eq!(standing(&world), (0, 2_000));
        assert_eq!(running(&world), [RANK_QUEST]);
        play(&mut world, 1);
        assert_eq!(
            standing(&world),
            (1, FIRST_CAP),
            "the gain stopped at the cap of rank 0, and the quest's end gave rank 1"
        );
        assert_eq!(running(&world), [NEXT_QUEST], "the next rank quest runs");
        play(&mut world, 5);
        assert_eq!(
            standing(&world),
            (2, SECOND_CAP),
            "the gain stopped at the cap of rank 1, and the second quest's end gave rank 2"
        );
        assert!(running(&world).is_empty());
    }

    #[test]
    fn a_faction_rank_task_reads_the_faction_s_progression() {
        use crate::objectives::{TaskBook, TaskRow};
        use crate::player_content::{ObjectiveRow, QuestBook};
        // Content bundle 25810808: `9804_M_0001_d_02_Reach_MarauderRank_1` checks 3,000 points
        // of the categorical progression `Marauder`.
        const MARAUDER: &str = "Marauder";
        const RANK_POINTS: i64 = 3_000;
        const MISSION_EVENT: &str = "Test_Marauder_Mission";
        let task = |id: &str, kind: &str, children: &[&str]| TaskRow {
            task_id: id.to_owned(),
            kind: kind.to_owned(),
            sub_tasks: children.iter().map(|child| (*child).to_owned()).collect(),
            ..TaskRow::default()
        };
        let mut world = world_with_spawns(Vec::new());
        world.content = Arc::new(PlayerContent {
            progression: Progression::default().with_progressions([ProgressionSource {
                id: MARAUDER.to_owned(),
                max_level: 10,
                auto_rank_up: true,
                ranks: vec![(0, 3_000), (1, 6_000)],
            }]),
            event_grants: EventGrants::build([(
                MISSION_EVENT.to_owned(),
                EventGrant {
                    progression: Some((MARAUDER.to_owned(), 3_000.0)),
                    ..EventGrant::default()
                },
            )]),
            quests: QuestBook::build(
                [ObjectiveRow {
                    id: "q_rank".to_owned(),
                    root: "t_root".to_owned(),
                    ..ObjectiveRow::default()
                }],
                TaskBook::new(vec![
                    task("t_root", "ConsecutiveTaskContainer", &["t_rank", "t_after"]),
                    TaskRow {
                        kill_enemy_type: Some("Test_Never".to_owned()),
                        target_qty: Some(1),
                        ..task("t_after", "TaskGameEvent", &[])
                    },
                    TaskRow {
                        item_name: Some(MARAUDER.to_owned()),
                        target_qty: Some(RANK_POINTS),
                        should_check_points: true,
                        ..task("t_rank", "TaskHaveLevel", &[])
                    },
                ]),
            ),
            ..PlayerContent::default()
        });
        world
            .admit(&admit_at(PLAYER, 0.0, true), NOW, SERVER_TIME)
            .expect("admit");
        world.start_quest(PLAYER, "q_rank", NOW).expect("start");
        let rank_done = |world: &SimWorld| world.quests_of_player(PLAYER)[0].run.is_done("t_rank");
        world.tick(NOW, SERVER_TIME).expect("tick");
        assert!(!rank_done(&world), "no points yet");
        world.grant_event_progression(PLAYER, MISSION_EVENT, NOW);
        world.tick(NOW + 50, SERVER_TIME + 50).expect("tick");
        assert!(rank_done(&world), "3,000 Marauder points");
    }
}
