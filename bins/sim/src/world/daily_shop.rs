// SPDX-License-Identifier: AGPL-3.0-or-later
//! The NPC shops' daily rotation (`[shop.daily]` of the edge config, [`DailyShopConfig`]). Each
//! pool is the offers of one `CategoricalProgressionId` that have a cooldown of their own; of each
//! pool, `count` offers are on sale from one daily reset to the next, picked by the CRC-32 of the
//! seed, the day and the offer. The others are refused ([`ShopRefusal::NotOnSaleToday`]) and go
//! in the cooldowns state's `gencds` as on cooldown until the next daily reset, so the shop shows
//! them greyed with a timer.
//!
//! Only offers with a cooldown of their own take part. Observed
//! (`lyshineui/shop/shopcommon.luac`, `GetCooldownInfoOfItemConversion`): the client reads
//! `GetGeneralCooldownRemainingDuration` only for a row whose `storeCooldownDuration` is not 0,
//! so a server cooldown on any other row would not show. Unknown until a live test: whether the
//! client shows a `gencds` entry of a row the player never bought.
//!
//! [`ShopRefusal::NotOnSaleToday`]: super::economy

use std::collections::{BTreeMap, BTreeSet};

use nw_content::resets::{ResetClock, ResetCycle};
use nw_content::shop::ShopCatalog;
use nw_formats::objectstream::lowercase_crc32;
use nw_login::config::DailyShopConfig;
use nw_messages::{GeneralCooldown, RETAIL_GENERAL_COUNT};

/// Nanoseconds per second.
const NS_PER_SECOND: u64 = 1_000_000_000;

/// The day of Unix ns `now_ns`: the Unix second of the next daily reset, which every moment of one
/// day shares.
fn day_of(clock: ResetClock, now_ns: u64) -> i64 {
    let now_s = i64::try_from(now_ns / NS_PER_SECOND).unwrap_or(i64::MAX);
    clock.next(ResetCycle::Daily, now_s)
}

/// The offers of the rotation's pools that are not on sale on the day of `now_ns`, by the CRC-32
/// of their lowercase `ConversionID`; empty while the rotation is off.
pub(super) fn off_sale(
    shops: &ShopCatalog,
    config: &DailyShopConfig,
    clock: ResetClock,
    now_ns: u64,
) -> BTreeSet<u32> {
    if !config.enabled {
        return BTreeSet::new();
    }
    let day = day_of(clock, now_ns);
    let mut pools: BTreeMap<&str, Vec<(u32, u32)>> = BTreeMap::new();
    for offer in shops.offers() {
        let Some(progression) = offer.progression.as_deref() else {
            continue;
        };
        if offer.cooldown_ms.is_none()
            || !config
                .progressions
                .iter()
                .any(|pool| pool.eq_ignore_ascii_case(progression))
        {
            continue;
        }
        let id = offer.conversion_id.to_ascii_lowercase();
        let score = lowercase_crc32(&format!("{}/{day}/{id}", config.seed));
        pools
            .entry(progression)
            .or_default()
            .push((score, lowercase_crc32(&id)));
    }
    pools
        .into_values()
        .flat_map(|mut pool| {
            pool.sort_unstable();
            pool.into_iter().skip(config.count).map(|(_, crc)| crc)
        })
        .collect()
}

/// Whether offer `crc` is on sale on the day of `now_ns`.
pub(super) fn on_sale(
    shops: &ShopCatalog,
    config: &DailyShopConfig,
    clock: Option<ResetClock>,
    crc: u32,
    now_ns: u64,
) -> bool {
    clock.is_none_or(|clock| !off_sale(shops, config, clock, now_ns).contains(&crc))
}

/// `general` with each offer of `off` on cooldown until the next daily reset after `now_ns`: an
/// offer that has an entry keeps the later end.
pub(super) fn with_off_sale(
    mut general: Vec<GeneralCooldown>,
    off: &BTreeSet<u32>,
    clock: ResetClock,
    now_ns: u64,
) -> Vec<GeneralCooldown> {
    if off.is_empty() {
        return general;
    }
    let end_ns = clock.end_ns(ResetCycle::Daily, now_ns);
    for entry in &mut general {
        if off.contains(&entry.offer) {
            entry.end_ns = entry.end_ns.max(end_ns);
        }
    }
    let listed: BTreeSet<u32> = general.iter().map(|entry| entry.offer).collect();
    general.extend(off.difference(&listed).map(|&offer| GeneralCooldown {
        offer,
        count: RETAIL_GENERAL_COUNT,
        end_ns,
    }));
    general
}

#[cfg(test)]
mod tests {
    use nw_content::generated::ItemCurrencyConversionData;
    use nw_content::resets::ServerRegion;

    use super::*;

    const CLOCK: ResetClock = ResetClock {
        region: ServerRegion::UsEast,
    };
    /// 2026-12-17 12:00 UTC.
    const NOON_NS: u64 = 1_797_508_800 * NS_PER_SECOND;
    const DAY_NS: u64 = 86_400 * NS_PER_SECOND;
    const POOL: &str = "CovenantTokens";
    const OTHER: &str = "MarauderTokens";

    fn row(id: &str, progression: &str, cooldown: Option<i64>) -> ItemCurrencyConversionData {
        serde_json::from_value(serde_json::json!({
            "conversion_id": id,
            "bought": 1,
            "sold": 0,
            "categorical_progression_id": progression,
            "buy_categorical_progression_cost": 10,
            "buy_cooldown_seconds": cooldown,
        }))
        .expect("row")
    }

    fn catalog() -> ShopCatalog {
        let mut rows: Vec<_> = (0..20)
            .map(|n| row(&format!("Cov{n}"), POOL, Some(86_400)))
            .collect();
        rows.extend((0..5).map(|n| row(&format!("Free{n}"), POOL, None)));
        rows.extend((0..6).map(|n| row(&format!("Mar{n}"), OTHER, Some(82_800))));
        ShopCatalog::of(&rows)
    }

    fn config(count: usize) -> DailyShopConfig {
        DailyShopConfig {
            enabled: true,
            progressions: vec![POOL.to_owned()],
            count,
            seed: 7,
        }
    }

    #[test]
    fn off_keeps_everything_on_sale() {
        let shops = catalog();
        let config = DailyShopConfig {
            enabled: false,
            ..config(3)
        };
        assert!(off_sale(&shops, &config, CLOCK, NOON_NS).is_empty());
    }

    #[test]
    fn each_pool_keeps_count_offers_with_a_cooldown_on_sale() {
        let shops = catalog();
        let off = off_sale(&shops, &config(3), CLOCK, NOON_NS);
        assert_eq!(off.len(), 17, "20 pool offers with a cooldown, 3 on sale");
        for n in 0..5 {
            assert!(
                !off.contains(&lowercase_crc32(&format!("Free{n}"))),
                "no cooldown"
            );
        }
        for n in 0..6 {
            assert!(
                !off.contains(&lowercase_crc32(&format!("Mar{n}"))),
                "not a pool"
            );
        }
        let all = off_sale(&shops, &config(50), CLOCK, NOON_NS);
        assert!(all.is_empty(), "a count above the pool sells it all");
    }

    #[test]
    fn the_pick_holds_for_a_day_and_changes_with_it() {
        let shops = catalog();
        let today = off_sale(&shops, &config(3), CLOCK, NOON_NS);
        let reset_s = CLOCK.next(
            ResetCycle::Daily,
            i64::try_from(NOON_NS / NS_PER_SECOND).unwrap(),
        );
        let before_reset = u64::try_from(reset_s).unwrap() * NS_PER_SECOND - 1;
        assert_eq!(off_sale(&shops, &config(3), CLOCK, before_reset), today);
        let days: BTreeSet<_> = (0..5)
            .map(|day| off_sale(&shops, &config(3), CLOCK, NOON_NS + day * DAY_NS))
            .collect();
        assert!(days.len() > 1, "the rotation changes from day to day");
    }

    #[test]
    fn out_of_rotation_offers_end_at_the_next_reset_and_keep_a_later_end() {
        let end = CLOCK.end_ns(ResetCycle::Daily, NOON_NS);
        let bought = GeneralCooldown {
            offer: 1,
            count: RETAIL_GENERAL_COUNT,
            end_ns: end + DAY_NS,
        };
        let early = GeneralCooldown {
            offer: 2,
            count: RETAIL_GENERAL_COUNT,
            end_ns: NOON_NS,
        };
        let merged = with_off_sale(
            vec![bought, early],
            &BTreeSet::from([1, 2, 3]),
            CLOCK,
            NOON_NS,
        );
        let ends: BTreeMap<u32, u64> = merged.iter().map(|e| (e.offer, e.end_ns)).collect();
        assert_eq!(
            ends,
            BTreeMap::from([(1, end + DAY_NS), (2, end), (3, end)])
        );
    }
}
