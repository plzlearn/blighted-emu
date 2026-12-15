// SPDX-License-Identifier: AGPL-3.0-or-later
//! The territory standing bonuses in play: what the points a player spent in a territory's
//! standing bonus pool ([`super::progression`] `territory_point_level`) do there. Experience
//! has its own share ([`SimWorld::refresh_territory_experience`]); the other bonuses
//! ([`TerritoryBonusKind`]) are read here when their system needs them:
//!
//! - standing and faction reputation: [`SimWorld::gain_categorical`];
//! - gathering speed: [`SimWorld::gather_efficiency`];
//! - storage: the weight limit of a settlement storage, by the storage's own territory
//!   ([`storage_area`]; `item_calls`);
//! - house items: the most placed items of a house (`travel`);
//! - station fee: [`super::land_claims::station_fee`] callers in `crafting`;
//! - trading post fee: a new order's posting fee and tax (`economy`);
//! - property tax: a house's tax (`travel`).
//!
//! The value of each point is [`TerritoryBonusKind::total`] (Inferred, see there).

use bevy_ecs::entity::Entity;
use nw_content::character_points::{TerritoryBonusKind, territory_pool_crc};
use nw_messages::wire::RAW_ID_LEN;

use super::{Player, SimWorld};
use crate::retail_home_points::TOWN_POINTS;
use nw_world::settlements::{settlement_storage, settlement_wire_id};

/// The points player `player` spent on bonus `bonus` in the standing pool of territory
/// `territory` (its standing id, `2`).
pub(super) fn bonus_points(player: &Player, territory: &str, bonus: TerritoryBonusKind) -> u16 {
    player
        .masteries
        .territory_point_level(territory_pool_crc(territory), bonus.crc())
}

/// [`bonus_points`] for a territory named by its number (a house's territory).
pub(super) fn bonus_points_of(player: &Player, territory: u16, bonus: TerritoryBonusKind) -> u16 {
    bonus_points(player, &territory.to_string(), bonus)
}

/// What bonus `bonus` of player `player` adds in territory `territory` (a share or an amount,
/// [`TerritoryBonusKind::total`]).
pub(super) fn bonus_total(player: &Player, territory: &str, bonus: TerritoryBonusKind) -> f64 {
    bonus.total(bonus_points(player, territory, bonus))
}

/// `amount` cut by fee bonus share `cut`, rounded down; a fee of at least 1 stays at least 1.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "the cut amount is at least 0 and no more than the amount"
)]
pub(super) fn cut_fee(amount: u64, cut: f64) -> u64 {
    if amount == 0 || cut <= 0.0 {
        return amount;
    }
    let kept = ((amount as f64) * (1.0 - cut.min(1.0))).floor() as u64;
    kept.clamp(1, amount)
}

/// Rate `rate` (a tax share) cut by fee bonus share `cut`.
pub(super) fn cut_rate(rate: f64, cut: f64) -> f64 {
    rate * (1.0 - cut.clamp(0.0, 1.0))
}

/// The town area of the settlement or outpost whose storage is `storage` (the storage id of
/// its retail town point's capital, [`settlement_storage`]: the area its town point is visited
/// in, not the territory whose standing it counts in); `None` for any other chest.
pub(super) fn storage_area(storage: &[u8; RAW_ID_LEN]) -> Option<u16> {
    TOWN_POINTS
        .iter()
        .find(|town| settlement_storage(settlement_wire_id(town.entity)) == *storage)
        .map(|town| town.territory)
}

impl SimWorld {
    /// What bonus `bonus` of player `entity` adds in the territory it is in; 0
    /// outside every territory.
    pub(super) fn territory_bonus_here(&self, entity: Entity, bonus: TerritoryBonusKind) -> f64 {
        let Some(territory) = self.territory_of_entity(entity) else {
            return 0.0;
        };
        self.world
            .get::<Player>(entity)
            .map_or(0.0, |player| bonus_total(player, &territory, bonus))
    }

    /// The territory whose standing bonus counts for storage chest `storage` of player
    /// `entity`: the territory of the settlement or outpost the storage belongs to (its town
    /// area's, [`storage_area`], as [`Self::territory_of_entity`] finds it for the player),
    /// else the one the player is in.
    fn storage_bonus_territory(&self, entity: Entity, storage: &[u8; RAW_ID_LEN]) -> Option<u16> {
        storage_area(storage)
            .map(|area| {
                let area = u32::from(area);
                self.content.charting.territory_of(area).unwrap_or(area)
            })
            .and_then(|territory| u16::try_from(territory).ok())
            .or_else(|| self.territory_of_entity(entity)?.parse().ok())
    }

    /// The storage standing bonus of player `entity` for storage chest `storage`, as a whole
    /// amount in the units of `EncumbranceData` (the `Bonus Max Encumbrance` the client adds to
    /// the storage's limit); 0 without a territory.
    pub(super) fn storage_bonus(&self, entity: Entity, storage: &[u8; RAW_ID_LEN]) -> u32 {
        let bonus = TerritoryBonusKind::Storage;
        self.storage_bonus_territory(entity, storage)
            .and_then(|territory| {
                let player = self.world.get::<Player>(entity)?;
                Some(bonus.whole_total(bonus_points_of(player, territory, bonus)))
            })
            .unwrap_or(0)
    }

    /// The weight limit of storage chest `storage` of player `entity`: a settlement storage's
    /// ([`crate::travel_rules::TravelRules::storage_max`]) and the player's storage standing
    /// bonus for it ([`Self::storage_bonus`]); `None` without a limit (no `EncumbranceData`
    /// row).
    pub(super) fn storage_limit(&self, entity: Entity, storage: &[u8; RAW_ID_LEN]) -> Option<f64> {
        let base = self.content.travel.storage_max?;
        Some(base + f64::from(self.storage_bonus(entity, storage)))
    }

    /// Whether `quantity` (0 or more than the stack: all of it) of the bag stack of instance
    /// `instance` of player `entity` fits the weight limit of the storage chest it has open
    /// ([`Self::storage_limit`]): the chest's items and the moved ones weigh no more than it.
    /// Weights are the item tables' (the units of `EncumbranceData`). True without a limit or
    /// an open chest: the deposit itself refuses what it must.
    pub(super) fn storage_fits(
        &self,
        entity: Entity,
        instance: [u8; RAW_ID_LEN],
        quantity: u32,
    ) -> bool {
        let Some(gear) = self
            .world
            .get::<Player>(entity)
            .and_then(|player| player.gear.as_ref())
        else {
            return true;
        };
        let (Some(storage), Some((item_id, held))) =
            (gear.open_storage_id(), gear.bag_stack_of(instance))
        else {
            return true;
        };
        let Some(limit) = self.storage_limit(entity, &storage) else {
            return true;
        };
        let weights = &self.content.equip_loads;
        let moved = if quantity == 0 || quantity > held {
            held
        } else {
            quantity
        };
        let stored: f64 = gear
            .stored_stacks()
            .into_iter()
            .filter(|(_, chest, _, _)| *chest == storage)
            .map(|(item, _, _, count)| weights.weight(&item) * f64::from(count))
            .sum();
        stored + weights.weight(item_id) * f64::from(moved) <= limit
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use nw_content::progression::Progression;

    use super::*;
    use crate::charting::{ChartRules, TerritoryExperience};
    use crate::player_content::PlayerContent;
    use crate::world::status_effects::GainKind;
    use crate::world::tests::{admit_at, world_with_spawns};

    const PLAYER: u64 = 7;
    /// A territory (its standing progression and bonus pool) and another one.
    const TERRITORY: u16 = 12;
    const TERRITORY_ID: &str = "12";
    const OTHER_TERRITORY_ID: &str = "13";
    /// A faction reputation progression.
    const REPUTATION: &str = "Marauder";
    /// Rank thresholds no test gain reaches: no rank-up runs.
    const FAR_RANKS: [(i64, i64); 2] = [(0, 1_000_000), (1, 2_000_000)];

    /// A world whose player has spent `points` in territory [`TERRITORY`] and stands in it.
    fn world_in_territory(points: &[(TerritoryBonusKind, u16)]) -> (SimWorld, Entity) {
        let mut world = world_with_spawns(Vec::new());
        world.content = Arc::new(PlayerContent {
            progression: Progression::build(
                [(0, 0), (1, 1_000_000)],
                FAR_RANKS,
                [(TERRITORY_ID, 2), (OTHER_TERRITORY_ID, 2), (REPUTATION, 2)],
            ),
            ..PlayerContent::default()
        });
        world
            .admit(&admit_at(PLAYER, 0.0, true), 0, 0)
            .expect("admit");
        let entity = world.player_by_number(PLAYER).expect("player");
        let saved: Vec<(u32, u32, u16)> = points
            .iter()
            .map(|(bonus, level)| (territory_pool_crc(TERRITORY_ID), bonus.crc(), *level))
            .collect();
        {
            let mut player = world.world.get_mut::<Player>(entity).expect("player");
            player.masteries = std::mem::take(&mut player.masteries).with_territory_points(&saved);
        }
        world.territory_changed(entity, TERRITORY, true);
        (world, entity)
    }

    /// What a gain of `gain` points with bonus share `share` gives (the single precision
    /// product of `event_gain`, rounded down).
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a test gain of a few thousand points"
    )]
    fn with_share(gain: f64, share: f64) -> u32 {
        ((gain as f32) * ((1.0 + share) as f32)).floor() as u32
    }

    fn experience(world: &SimWorld, entity: Entity, id: &str) -> u32 {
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
    }

    #[test]
    fn a_bonus_counts_in_its_own_territory_only() {
        use TerritoryBonusKind::Storage;
        let (mut world, entity) = world_in_territory(&[(Storage, 2)]);
        let more = world.territory_bonus_here(entity, Storage);
        assert!((more - 500.0).abs() < f64::EPSILON);
        assert!(
            world
                .territory_bonus_here(entity, TerritoryBonusKind::HouseItems)
                .abs()
                < f64::EPSILON,
            "no point in that bonus"
        );
        world.territory_changed(entity, TERRITORY, false);
        assert!(
            world.territory_bonus_here(entity, Storage).abs() < f64::EPSILON,
            "outside every territory"
        );
    }

    #[test]
    fn a_standing_bonus_raises_the_standing_gain_of_its_territory() {
        const GAIN: f64 = 1_000.0;
        let (mut world, entity) = world_in_territory(&[]);
        world.gain_categorical(PLAYER, "test", TERRITORY_ID, GainKind::Standing, GAIN, 1);
        assert_eq!(experience(&world, entity, TERRITORY_ID), 1_000);
        let (mut world, entity) = world_in_territory(&[(TerritoryBonusKind::Standing, 1)]);
        world.gain_categorical(PLAYER, "test", TERRITORY_ID, GainKind::Standing, GAIN, 1);
        assert_eq!(
            experience(&world, entity, TERRITORY_ID),
            with_share(GAIN, TerritoryBonusKind::Standing.total(1))
        );
        // The points of territory 12 do nothing for the standing of territory 13.
        world.gain_categorical(
            PLAYER,
            "test",
            OTHER_TERRITORY_ID,
            GainKind::Standing,
            GAIN,
            1,
        );
        assert_eq!(experience(&world, entity, OTHER_TERRITORY_ID), 1_000);
    }

    #[test]
    fn a_reputation_bonus_raises_the_reputation_gained_in_its_territory() {
        const GAIN: f64 = 1_000.0;
        let (mut world, entity) = world_in_territory(&[(TerritoryBonusKind::FactionReputation, 2)]);
        world.gain_categorical(
            PLAYER,
            "test",
            REPUTATION,
            GainKind::FactionReputation,
            GAIN,
            1,
        );
        let first = with_share(GAIN, TerritoryBonusKind::FactionReputation.total(2));
        assert_eq!(experience(&world, entity, REPUTATION), first);
        world.territory_changed(entity, TERRITORY, false);
        world.gain_categorical(
            PLAYER,
            "test",
            REPUTATION,
            GainKind::FactionReputation,
            GAIN,
            1,
        );
        assert_eq!(
            experience(&world, entity, REPUTATION),
            first + 1_000,
            "no bonus outside the territory"
        );
    }

    #[test]
    fn a_storage_bonus_raises_the_storage_weight_limit() {
        const BASE: f64 = 10_000.0;
        let (mut world, entity) = world_in_territory(&[(TerritoryBonusKind::Storage, 1)]);
        let chest = [1; RAW_ID_LEN];
        assert_eq!(
            world.storage_limit(entity, &chest),
            None,
            "no limit without its table row"
        );
        let mut content = (*world.content).clone();
        content.travel.storage_max = Some(BASE);
        world.content = Arc::new(content);
        assert_eq!(world.storage_limit(entity, &chest), Some(10_250.0));
        world.territory_changed(entity, TERRITORY, false);
        assert_eq!(world.storage_limit(entity, &chest), Some(BASE));
    }

    #[test]
    fn a_town_storage_counts_the_bonus_of_the_territory_its_area_lies_in_from_anywhere() {
        const EBONSCALE_REACH: u64 = 0x4f43_c63c_9b90_25b3;
        const EBONSCALE_AREA: u16 = 30_253;
        let ebonscale = settlement_storage(settlement_wire_id(EBONSCALE_REACH));
        assert_eq!(storage_area(&ebonscale), Some(EBONSCALE_AREA));
        assert_eq!(storage_area(&[1; RAW_ID_LEN]), None);
        let (mut world, entity) = world_in_territory(&[(TerritoryBonusKind::Storage, 4)]);
        assert_eq!(
            world.storage_bonus(entity, &[1; RAW_ID_LEN]),
            1_000,
            "another chest: where the player stands"
        );
        assert_eq!(
            world.storage_bonus(entity, &ebonscale),
            0,
            "an area of no known territory"
        );
        // The town's area lies in the territory of the points; the player is elsewhere (retail:
        // Windsward's storage looked at from Monarch's Bluffs).
        let mut content = (*world.content).clone();
        content.charting = ChartRules::build(
            [],
            [(
                u32::from(TERRITORY),
                TerritoryExperience {
                    chart_amount: 0,
                    standing_modifier: 1.0,
                },
            )],
            &[vec![TERRITORY, EBONSCALE_AREA]],
        );
        world.content = Arc::new(content);
        world.territory_changed(entity, TERRITORY, false);
        assert_eq!(
            world.storage_bonus(entity, &ebonscale),
            1_000,
            "seen from afar"
        );
    }

    #[test]
    fn a_fee_cut_rounds_down_and_keeps_a_paid_fee_paid() {
        assert_eq!(cut_fee(1_000, 0.05), 950);
        assert_eq!(cut_fee(1_000, 0.0), 1_000);
        assert_eq!(cut_fee(0, 0.5), 0);
        assert_eq!(cut_fee(1, 0.5), 1, "a fee of 1 stays paid");
        assert_eq!(cut_fee(3, 0.5), 1);
        assert_eq!(cut_fee(10, 2.0), 1, "a cut above all of it keeps 1");
    }
}
