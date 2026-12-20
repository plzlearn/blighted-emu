// SPDX-License-Identifier: AGPL-3.0-or-later
//! ProjectNP: the live shop (`[shop.live]` of the edge config, [`LiveShopConfig`]): one shop whose
//! stock the sims choose, shown by the live shop client mod (`client-patches/live-shop`) in place
//! of that shop's own list. Each week (from one weekly reset to the next) `count` items of the
//! pool are on sale, picked by the CRC-32 of the seed, the week and the item. The mod sends hidden
//! chat lines that every player may send:
//!
//! - `!liveshop list <shop id>` asks for the stock of the shop the player opened;
//! - `!liveshop buy <week> <slot> <count>` buys `count` purchases of slot `slot` of week `week`'s
//!   stock.
//!
//! Each is answered with one line on the group alert channel, which the chat window never shows
//! (as the map markers are, [`super::map_markers`]):
//!
//! - `[LiveShop] <serial> list <live> <shop id> <week>|<slot>,<item>,<quantity>,<coins>,<limit>,<wait>,<cooldown>|...`:
//!   `live` is 0 (the shop shows its own list; no slots follow) or 1; `coins` are hundredths, as
//!   the wallet keeps them; `limit` is `r` (repeatable), `t` (timed), `d` (daily), `w` (weekly)
//!   or `o` (once); `wait` is the seconds until the asking player may buy it, 0 for now, -1 for
//!   never (a once item it bought); `cooldown` is a timed item's seconds between purchases, a
//!   daily or weekly item's seconds until its next reset, else 0. A rolled item (a design
//!   file's `roll`, [`listing_of`]) adds `,<gear score>,<bound>,<perk>;<perk>...`: the period's
//!   item, which every player sees alike and a purchase gives;
//! - `[LiveShop] <serial> buy <ok> <week> <slot> <count>|<text>`: `ok` is 1 when it was bought;
//!   `text` says why not.
//!
//! A purchase is priced and paid as a shop purchase is ([`SimWorld::price_purchase`]): coins out,
//! items into the bag, refused when the bag cannot take them. An item's `limit` counts per player:
//! a timed or once item is bought one at a time and first claimed in the world database's shop
//! records (`shop_purchase`, as a retail offer with a cooldown, [`super::economy`]), so the limit
//! holds on every sim; a once item's claim lasts a century. Its answer line follows the claim.
//!
//! **Vendors** (spike): NPCs of the live shop at places of ProjectNP's own. The level places every
//! retail NPC, and the client shows it from its own level data; a vendor is instead a card of the
//! game's generic NPC slice (`slices/characters/mission/npc_variantmaster.dynamicslice`) with a
//! variation state and a position state (`[[shop.live.vendors]]`, a level entity of every sim, as
//! the settlement props are, [`super::town_props`]). The variation state names a row of the NPC
//! variation table (`javelindata_variations_npcs`, id `NPC`): the variant's NPC id, name, model
//! and animations. Retail spawns its plain NPCs this way: the Catacombs vendor's level spawner
//! (`masternpc_spawner_3414384051`) spawns that slice as variant `28010_CatacombStore`.
//! **Inferred**: the slice's other replicated components (animation, interact, marker) keep their
//! own start. A game master tries places with `!liveshop vendor here [variant]` (a vendor on
//! this sim until `!liveshop vendor clear` or the sim's restart), which answers the config line
//! that keeps it.
//!
//! **Design files** (`content/README.md`, "Shops and NPCs"): every `shop_stock` of the design
//! data is a stock of its own shop, and every `npc_spawn` of the sim's level a vendor, beside the
//! `[shop.live]` stock and vendors. A shop's stock changes at each daily or weekly reset, or
//! never (`fixed`; its period is then 0); `week` in the lines above is that period. The mod names
//! the shop in its purchase lines (`!liveshop buy <shop id> <week> <slot> <count>`); a purchase
//! line without one buys from the `[shop.live]` stock. A design shop's limited items are kept as
//! `ProjectNPShop_<shop>_<item>` in the shop records, the `[shop.live]` ones as
//! `ProjectNPLive_<item>`.

use std::collections::{BTreeMap, BTreeSet};

use bevy_ecs::entity::Entity;
use nw_bus::{ConnectionRef, ItemState, PlayerShopPurchase};
use nw_common::time::unix_ms;
use nw_content::item_rolls::ItemRolls;
use nw_content::resets::{ResetClock, ResetCycle};
use nw_content::shop::ShopOffer;
use nw_content::variation_rows::VariationRows;
use nw_db::DbError;
use nw_formats::objectstream::lowercase_crc32;
use nw_login::config::{LiveShopConfig, LiveShopItem, LiveShopLimit};
use nw_messages::{AssetId, BundleMember, GdeMetadataReplicatedState, MemberState};
use nw_sim_core::Position;
use nw_world::own_content::{
    NpcSpawn, ShopStock, StockItem, StockLimit, StockRotation, StockVisibility, TestClock,
};

use super::crafting::{CARD_COMPONENT, Station, dynamic_ref};
use super::economy::{EconomyJob, ShopClaim, ShopRefusal, record_shop_purchase};
use super::encounter_roots::{VARIATION_CLASS, place_member, recorded, variation_body};
use super::gm_chat::{GM_COMMAND_PREFIX, GmChat};
use super::{Body, Player, SimWorld};

/// The command word.
const LIVE_SHOP_WORD: &str = "liveshop";
/// The usage line.
const LIVE_SHOP_USAGE: &str = "Usage: !liveshop list <shop id> | buy <week> <slot> <count> | vendor here [variant] | vendor clear | push";
/// Names the ids this server makes for live shop vendors.
const VENDOR_NAMESPACE: u64 = 0x6c69_7665_7368_6f70;
/// The generic NPC slice, `slices/characters/mission/npc_variantmaster.dynamicslice` (asset
/// `9a776f62-0247-58a5-9deb-7157e0f6f296`, sub id 2, in the 25810808 catalog).
const VARIANT_MASTER: AssetId = AssetId {
    id: [
        0x9a, 0x77, 0x6f, 0x62, 0x02, 0x47, 0x58, 0xa5, 0x9d, 0xeb, 0x71, 0x57, 0xe0, 0xf6, 0xf2,
        0x96,
    ],
    sub_id: 2,
};
/// The variation table the generic NPC slice reads its variant from.
const NPC_VARIATION_TABLE: &str = "NPC";
/// The component of a vendor's variation state: the replica index of the slice root's variation
/// component (`{4A2D9C0A-B147-4186-A9E0-5805B610D3CC}`, table `NPC`), from the slice.
const VENDOR_VARIATION_COMPONENT: u64 = 1;
/// The component of a vendor's position state: the replica index of the slice root's network
/// position component (`{6C2FC842-F451-4B45-9D7D-A6EE954DF025}`,
/// [`nw_world::level_script::NETWORK_POSITION_TYPE`]), from the slice.
const VENDOR_POSITION_COMPONENT: u64 = 2;
/// What a vendor's turn adds to the yaw it is given. Observed: with none, a vendor placed with
/// the game master's own facing stood facing the other way.
const VENDOR_YAW_OFFSET_DEG: f32 = 180.0;
/// The id index of the first vendor a game master places: past every configured vendor's.
const PLACED_VENDOR_INDEX: usize = 1 << 16;
/// The variant a game master's vendor shows when neither the command nor the config names one:
/// the Catacombs vendor, whose conversation opens only its shop.
const DEFAULT_VENDOR_VARIANT: &str = "28010_CatacombStore";
/// The first word of every answer line.
pub(super) const LIVE_SHOP_ANSWER: &str = "[LiveShop]";
/// Hundredths of a coin per coin.
const HUNDREDTHS_PER_COIN: u64 = 100;
/// The most purchases of one line.
const MAX_COUNT: u32 = 1_000;
/// Milliseconds per minute.
const MS_PER_MINUTE: u64 = 60_000;
/// Milliseconds per hour.
const MS_PER_HOUR: u64 = 3_600_000;
/// The claim length of an item a player buys once: a century, so the claim never ends.
const ONCE_COOLDOWN_MS: u64 = 100 * 365 * 24 * MS_PER_HOUR;
/// Seconds per day.
const DAY_S: i64 = 86_400;
/// Seconds per week.
const WEEK_S: i64 = 7 * DAY_S;
/// Seconds per minute.
const MINUTE_S: i64 = 60;
/// More than a reset can move between two periods (a daylight saving change): finding the reset
/// before the next one looks back one period and this much more.
const RESET_SLACK_S: i64 = 3 * 3_600;

/// The clock of a stock's periods and of its daily and weekly limits: the game's resets, or for
/// tests a short week and day ([`TestClock`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StockClock {
    /// The server's resets.
    Game(ResetClock),
    /// A week and a day of these lengths, in seconds, from the Unix epoch.
    Test {
        /// Seconds per week.
        week_s: i64,
        /// Seconds per day.
        day_s: i64,
    },
}

impl StockClock {
    /// The first reset of `cycle` after Unix second `now_s`.
    pub(super) fn next(self, cycle: ResetCycle, now_s: i64) -> i64 {
        match self {
            Self::Game(clock) => clock.next(cycle, now_s),
            Self::Test { week_s, day_s } => {
                let length = match cycle {
                    ResetCycle::Daily => day_s,
                    ResetCycle::Weekly => week_s,
                }
                .max(1);
                now_s.div_euclid(length) * length + length
            }
        }
    }

    /// The last reset of `cycle` at or before Unix second `now_s`: the start of its period.
    pub(super) fn start(self, cycle: ResetCycle, now_s: i64) -> i64 {
        let next = self.next(cycle, now_s);
        match self {
            Self::Game(clock) => {
                let length = match cycle {
                    ResetCycle::Daily => DAY_S,
                    ResetCycle::Weekly => WEEK_S,
                };
                clock.next(cycle, next - length - RESET_SLACK_S)
            }
            Self::Test { week_s, day_s } => {
                next - match cycle {
                    ResetCycle::Daily => day_s,
                    ResetCycle::Weekly => week_s,
                }
                .max(1)
            }
        }
    }
}

/// What a purchase line did.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LiveBuy {
    /// Bought at once: the item's id.
    Bought(String),
    /// A limited item: its claim runs in the world database, and its answer follows it
    /// ([`SimWorld::live_shop_claimed`]).
    Claiming,
}

/// The record name start of the `[shop.live]` stock's limited items.
const CONFIG_RECORD_PREFIX: &str = "ProjectNPLive_";
/// The vendor id index of the first design file vendor (`npc_spawn`).
const DESIGN_VENDOR_INDEX: usize = 1 << 15;

/// One stock the sims sell through the live shop mod: a design file's `shop_stock`, or the
/// `[shop.live]` stock of the edge config.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveStock {
    /// The shops whose screens show it, as the client mod names them.
    pub(crate) shops: Vec<String>,
    /// Whether only game masters see and buy it.
    pub(crate) game_masters_only: bool,
    /// When its items on sale change.
    pub(crate) rotation: StockRotation,
    /// The items on sale in each period; 0 for every item.
    pub(crate) count: usize,
    /// Mixed into each period's pick and rolls.
    pub(crate) seed: u32,
    /// For tests, a short week and day in place of the game's resets.
    pub(crate) test_clock: Option<TestClock>,
    /// The pool.
    pub(crate) items: Vec<StockItem>,
    /// The start of its limited items' names in the players' shop records.
    record_prefix: String,
}

impl LiveStock {
    /// Its clock: its test clock, else the game's resets `game`.
    pub(super) fn clock(&self, game: ResetClock) -> StockClock {
        match self.test_clock {
            Some(test) => StockClock::Test {
                week_s: i64::from(test.week_minutes) * MINUTE_S,
                day_s: i64::from(test.day_minutes) * MINUTE_S,
            },
            None => StockClock::Game(game),
        }
    }

    /// The name of limited item `item`'s purchases in the world database's per-player shop
    /// records (`shop_purchase`, as a retail offer's `ConversionID` with a cooldown): one record
    /// per player, stock and item, whatever the period or slot.
    fn record_id(&self, item: &str) -> String {
        format!("{}{}", self.record_prefix, item.to_ascii_lowercase())
    }

    /// Whether it is the `[shop.live]` stock.
    fn is_config(&self) -> bool {
        self.record_prefix == CONFIG_RECORD_PREFIX
    }
}

/// The item of `[shop.live]` item `item` (a timed item without minutes is repeatable).
fn config_item(item: &LiveShopItem) -> StockItem {
    let limit = match item.limit {
        LiveShopLimit::Timed if item.cooldown_minutes > 0 => StockLimit::Timed {
            cooldown_minutes: item.cooldown_minutes,
        },
        LiveShopLimit::Timed | LiveShopLimit::Repeatable => StockLimit::Repeatable,
        LiveShopLimit::Once => StockLimit::Once,
    };
    StockItem {
        item: item.item.clone(),
        quantity: item.quantity,
        price: item.price,
        limit,
        roll: None,
        one_of: Vec::new(),
        chance_percent: None,
    }
}

/// The stocks the sims sell: those of the design files (`shops`, by shop id), then the
/// `[shop.live]` stock of `config` when it is on, for its shops that no design file stocks.
pub fn live_stocks(shops: &BTreeMap<String, ShopStock>, config: &LiveShopConfig) -> Vec<LiveStock> {
    let mut stocks: Vec<LiveStock> = shops
        .iter()
        .map(|(id, stock)| LiveStock {
            shops: vec![id.clone()],
            game_masters_only: stock.visible_to == StockVisibility::GameMasters,
            rotation: stock.rotation,
            count: stock.count,
            seed: stock.seed,
            test_clock: stock.test_clock,
            items: stock.items.clone(),
            record_prefix: format!("ProjectNPShop_{}_", id.to_ascii_lowercase()),
        })
        .collect();
    if config.enabled {
        let config_shops = config
            .shops
            .iter()
            .filter(|shop| !shops.keys().any(|id| id.eq_ignore_ascii_case(shop)))
            .cloned()
            .collect();
        stocks.push(LiveStock {
            shops: config_shops,
            game_masters_only: config.game_masters_only,
            rotation: StockRotation::Weekly,
            count: config.count,
            seed: config.seed,
            test_clock: None,
            items: config.items.iter().map(config_item).collect(),
            record_prefix: CONFIG_RECORD_PREFIX.to_owned(),
        });
    }
    stocks
}

/// The reset cycle of a daily or weekly limit.
const fn reset_cycle(limit: StockLimit) -> Option<ResetCycle> {
    match limit {
        StockLimit::Daily => Some(ResetCycle::Daily),
        StockLimit::Weekly => Some(ResetCycle::Weekly),
        _ => None,
    }
}

/// Unix ms of Unix second `s` (0 before the epoch).
fn ms_of(s: i64) -> u64 {
    u64::try_from(s).unwrap_or_default().saturating_mul(1000)
}

/// The cooldown of a claim of `item` at Unix ms `now_ms` (the world database stores the claim
/// when the last purchase is at least this old); `None` for an item bought as often as one
/// likes. A daily or weekly item's cooldown reaches back to its period's start on `clock`, so the
/// claim holds while the player bought it since.
fn claim_ms(item: &StockItem, clock: StockClock, now_ms: u64) -> Option<u64> {
    match item.limit {
        StockLimit::Repeatable => None,
        StockLimit::Timed { cooldown_minutes } => {
            (cooldown_minutes > 0).then(|| u64::from(cooldown_minutes) * MS_PER_MINUTE)
        }
        StockLimit::Daily | StockLimit::Weekly => {
            let cycle = reset_cycle(item.limit)?;
            let now_s = i64::try_from(now_ms / 1000).unwrap_or(i64::MAX);
            Some(
                now_ms
                    .saturating_sub(ms_of(clock.start(cycle, now_s)))
                    .max(1),
            )
        }
        StockLimit::Once => Some(ONCE_COOLDOWN_MS),
    }
}

/// Seconds until the player whose shop records are `purchases` may buy `item` of `stock` (on
/// `clock`) at Unix ms `now_ms`: 0 for now; `None` for never (a once item it bought).
fn wait_s(
    stock: &LiveStock,
    clock: StockClock,
    item: &StockItem,
    purchases: &[PlayerShopPurchase],
    now_ms: u64,
) -> Option<u64> {
    if claim_ms(item, clock, now_ms).is_none() {
        return Some(0);
    }
    let id = stock.record_id(&item.item);
    let Some(bought) = purchases.iter().find(|bought| bought.conversion_id == id) else {
        return Some(0);
    };
    let now_s = i64::try_from(now_ms / 1000).unwrap_or(i64::MAX);
    match item.limit {
        StockLimit::Once => None,
        StockLimit::Daily | StockLimit::Weekly => {
            let cycle = reset_cycle(item.limit)?;
            if bought.bought_ms < ms_of(clock.start(cycle, now_s)) {
                Some(0)
            } else {
                Some(
                    ms_of(clock.next(cycle, now_s))
                        .saturating_sub(now_ms)
                        .div_ceil(1000),
                )
            }
        }
        _ => Some(
            bought
                .bought_ms
                .saturating_add(claim_ms(item, clock, now_ms).unwrap_or_default())
                .saturating_sub(now_ms)
                .div_ceil(1000),
        ),
    }
}

/// The `cooldown` of `item` in a list line at Unix second `now_s`: a timed item's seconds
/// between purchases, a daily or weekly item's seconds until its next reset on `clock`, else 0.
fn cooldown_s(item: &StockItem, clock: StockClock, now_s: i64) -> i64 {
    match item.limit {
        StockLimit::Timed { cooldown_minutes } => i64::from(cooldown_minutes) * MINUTE_S,
        StockLimit::Daily | StockLimit::Weekly => reset_cycle(item.limit)
            .map_or(0, |cycle| clock.next(cycle, now_s).saturating_sub(now_s)),
        _ => 0,
    }
}

/// The letter of `limit` in a list line.
fn limit_letter(limit: StockLimit) -> char {
    match limit {
        StockLimit::Repeatable => 'r',
        StockLimit::Timed { .. } => 't',
        StockLimit::Daily => 'd',
        StockLimit::Weekly => 'w',
        StockLimit::Once => 'o',
    }
}

/// The refusal of a limited item the player cannot buy yet: `wait` as [`wait_s`] gives it.
fn wait_text(wait: Option<u64>) -> String {
    match wait {
        None => "You already bought this.".to_owned(),
        Some(seconds) => {
            let minutes = seconds.div_ceil(60);
            let (hours, minutes) = (minutes / 60, minutes % 60);
            let (days, hours) = (hours / 24, hours % 24);
            if days > 0 {
                format!("You can buy this again in {days}d {hours}h.")
            } else if hours > 0 {
                format!("You can buy this again in {hours}h {minutes}m.")
            } else {
                format!("You can buy this again in {minutes}m.")
            }
        }
    }
}

/// What a `!liveshop` line asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LiveShopAsk {
    /// The stock of shop `shop`.
    List { shop: String },
    /// `count` purchases of slot `slot` of period `week`'s stock of shop `shop` (the
    /// `[shop.live]` stock when `None`).
    Buy {
        shop: Option<String>,
        week: i64,
        slot: usize,
        count: u32,
    },
    /// A vendor at the asking game master's place, of NPC variant `variant` (the configured or
    /// default one when `None`).
    VendorHere { variant: Option<String> },
    /// Takes the vendors game masters placed on this sim away.
    VendorClear,
    /// Sends the asking game master's extension the live shop's state topic again
    /// ([`super::extension`]), as a restock would.
    Push,
}

/// The [`LiveShopAsk`] of chat line `line`; `None` when it is no `!liveshop` line, the usage when
/// its words do not read.
pub(super) fn read_live_shop(line: &str) -> Option<Result<LiveShopAsk, String>> {
    let rest = line.trim().strip_prefix(GM_COMMAND_PREFIX)?;
    let (word, rest) = rest.split_once(' ').unwrap_or((rest, ""));
    if !word.eq_ignore_ascii_case(LIVE_SHOP_WORD) {
        return None;
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    let ask = match words.as_slice() {
        [verb, shop] if verb.eq_ignore_ascii_case("list") => Some(LiveShopAsk::List {
            shop: (*shop).to_owned(),
        }),
        [verb, rest @ ..] if verb.eq_ignore_ascii_case("buy") => {
            let (shop, numbers) = match rest {
                [shop, numbers @ ..] if numbers.len() == 3 => (Some((*shop).to_owned()), numbers),
                numbers => (None, numbers),
            };
            match numbers {
                [week, slot, count] => match (week.parse(), slot.parse(), count.parse()) {
                    (Ok(week), Ok(slot), Ok(count)) => Some(LiveShopAsk::Buy {
                        shop,
                        week,
                        slot,
                        count,
                    }),
                    _ => None,
                },
                _ => None,
            }
        }
        [verb, place, rest @ ..]
            if verb.eq_ignore_ascii_case("vendor") && place.eq_ignore_ascii_case("here") =>
        {
            match rest {
                [] => Some(LiveShopAsk::VendorHere { variant: None }),
                [variant] => Some(LiveShopAsk::VendorHere {
                    variant: Some((*variant).to_owned()),
                }),
                _ => None,
            }
        }
        [verb, clear]
            if verb.eq_ignore_ascii_case("vendor") && clear.eq_ignore_ascii_case("clear") =>
        {
            Some(LiveShopAsk::VendorClear)
        }
        [verb] if verb.eq_ignore_ascii_case("push") => Some(LiveShopAsk::Push),
        _ => None,
    };
    Some(ask.ok_or_else(|| LIVE_SHOP_USAGE.to_owned()))
}

/// The period of Unix second `now_s` for `stock`: the Unix second of its next daily or weekly
/// reset, which every moment of one period shares; 0 for a fixed stock.
pub(super) fn period_of(stock: &LiveStock, clock: ResetClock, now_s: i64) -> i64 {
    let clock = stock.clock(clock);
    match stock.rotation {
        StockRotation::Fixed => 0,
        StockRotation::Daily => clock.next(ResetCycle::Daily, now_s),
        StockRotation::Weekly => clock.next(ResetCycle::Weekly, now_s),
    }
}

/// The items of `stock` on sale in period `week`, in the pool's order: every item of a fixed
/// stock or of one without a `count`, else `count` items picked by the CRC-32 of the seed, the
/// period and the item.
pub(super) fn stock(config: &LiveStock, week: i64) -> Vec<&StockItem> {
    if config.rotation == StockRotation::Fixed
        || config.count == 0
        || config.count >= config.items.len()
    {
        return config.items.iter().collect();
    }
    let mut scored: Vec<(u32, usize)> = config
        .items
        .iter()
        .enumerate()
        .map(|(at, item)| {
            let id = item.item.to_ascii_lowercase();
            (
                lowercase_crc32(&format!("{}/{week}/{id}/{at}", config.seed)),
                at,
            )
        })
        .collect();
    scored.sort_unstable();
    let picked: BTreeSet<usize> = scored
        .into_iter()
        .map(|(_, at)| at)
        .take(config.count)
        .collect();
    picked.into_iter().map(|at| &config.items[at]).collect()
}

/// One listing of a period's stock: a stock item and the item it sells then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Listing<'a> {
    /// The stock item: name (its purchases' record), price, quantity and limit.
    pub(super) entry: &'a StockItem,
    /// The item given (`ItemID`): the stock item's, or the base a roll picked.
    pub(super) item_id: String,
    /// A rolled item's own values: gear score, perks and bind state.
    pub(super) values: Option<ItemState>,
}

/// Random numbers below `n` from the text `key`: the same key gives the same draws on every sim.
/// The CRC-32 of the key only seeds a SplitMix64: CRC-32 is linear, so the CRCs of keys that
/// differ in a draw count alone differ by a constant, and draws made of them follow each other.
fn keyed_dice(key: &str) -> impl FnMut(u32) -> u32 + use<> {
    let mut state = u64::from(lowercase_crc32(key));
    move |n: u32| {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = state;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^= mixed >> 31;
        // Below `n`, so it fits.
        u32::try_from(mixed % u64::from(n.max(1))).unwrap_or_default()
    }
}

/// The listing of stock item `entry` of `config` in period `week`: a rolled item is made from
/// one of its bases at its gear score, with its perks drawn from that base's buckets, all by dice
/// keyed by the seed, the period and its name ([`keyed_dice`]), so every
/// player and sim sees the same item; a picked item is one of its items, by the same dice. `None`
/// in a period the item's chance leaves out, and for a roll whose base `rolls` does not know.
pub(super) fn listing_of<'a>(
    config: &LiveStock,
    week: i64,
    entry: &'a StockItem,
    rolls: &ItemRolls,
) -> Option<Listing<'a>> {
    let key = format!("{}/{week}/{}", config.seed, entry.item.to_ascii_lowercase());
    // Dice of its own, so a chance never changes what the item is.
    if let Some(chance) = entry.chance_percent
        && keyed_dice(&format!("{key}/chance"))(100) >= chance
    {
        return None;
    }
    let mut dice = keyed_dice(&key);
    let Some(roll) = &entry.roll else {
        let item_id = if entry.one_of.is_empty() {
            &entry.item
        } else {
            // By weight: the draw falls in one item's share of the total.
            let total = entry.one_of.iter().map(|pick| pick.weight).sum();
            let mut left = dice(total);
            let picked = entry.one_of.iter().find(|pick| {
                let here = left < pick.weight;
                left = left.saturating_sub(pick.weight);
                here
            });
            &picked?.item
        };
        return Some(Listing {
            entry,
            item_id: item_id.clone(),
            values: None,
        });
    };
    let count = u32::try_from(roll.bases.len()).unwrap_or(u32::MAX);
    let base = roll.bases.get(usize::try_from(dice(count)).ok()?)?;
    let made = rolls.roll_to_order(
        base,
        roll.gear_score,
        usize::try_from(roll.perks).unwrap_or_default(),
        &mut dice,
    )?;
    Some(Listing {
        entry,
        item_id: base.clone(),
        values: Some(ItemState {
            gear_score: Some(made.gear_score),
            perks: Some(made.perks),
            bound: Some(roll.bind_on_pickup),
            ..ItemState::default()
        }),
    })
}

/// The listings of `config` in period `week` ([`stock`], [`listing_of`]), by slot.
pub(super) fn listings<'a>(
    config: &'a LiveStock,
    week: i64,
    rolls: &ItemRolls,
) -> Vec<Listing<'a>> {
    stock(config, week)
        .into_iter()
        .filter_map(|entry| listing_of(config, week, entry, rolls))
        .collect()
}

/// The fields a rolled listing adds to its list entry: `,<gear score>,<bound>,<perk>;<perk>...`
/// (`bound` 1 or 0); nothing for a plain item.
fn rolled_fields(values: Option<&ItemState>) -> String {
    values.map_or_else(String::new, |values| {
        format!(
            ",{},{},{}",
            values.gear_score.unwrap_or_default(),
            u8::from(values.bound == Some(true)),
            values.perks.as_deref().unwrap_or_default().join(";")
        )
    })
}

/// The shop offer of `listing`, priced in coins.
fn offer_of(listing: &Listing<'_>) -> ShopOffer {
    let item = listing.entry;
    ShopOffer {
        conversion_id: format!("LiveShop_{}", item.item),
        coins: item.price.saturating_mul(HUNDREDTHS_PER_COIN),
        item_cost: None,
        progression_costs: Vec::new(),
        required_rank: None,
        cooldown_ms: None,
        item: Some((listing.item_id.clone(), item.quantity)),
        achievement: None,
        needs_entitlement: false,
        progression: None,
    }
}

/// The vendor of id index `index`: a card of the generic NPC slice showing row `row` of the NPC
/// variation table, at `at`, turned by `yaw_deg` (plus [`VENDOR_YAW_OFFSET_DEG`]).
fn vendor_station(index: usize, row: u16, at: [f32; 3], yaw_deg: f32) -> Station {
    let gde_ref = dynamic_ref(VENDOR_NAMESPACE, index);
    let [x, y, z] = at;
    let turn = (yaw_deg + VENDOR_YAW_OFFSET_DEG).to_radians() / 2.0;
    Station {
        gde_ref,
        position: Position { x, y, z },
        station_type: String::new(),
        name: Vec::new(),
        members: vec![
            BundleMember {
                component: CARD_COMPONENT,
                state: MemberState::GdeMetadata(GdeMetadataReplicatedState {
                    asset: Some(VARIANT_MASTER),
                    gde_ref: Some(gde_ref),
                }),
            },
            recorded(
                VENDOR_VARIATION_COMPONENT,
                VARIATION_CLASS,
                variation_body(row),
            ),
            place_member(VENDOR_POSITION_COMPONENT, at, turn),
        ],
    }
}

/// The vendors as level entities, with the variant rows of `rows`: the `[shop.live]` vendors of
/// `config` while it is on, then the design file NPCs of the level, `spawns` (in id order). A
/// vendor whose look the NPC variation table lacks is left out.
pub(super) fn vendor_stations(
    config: &LiveShopConfig,
    spawns: &[(String, NpcSpawn)],
    rows: &VariationRows,
) -> Vec<Station> {
    let configured = config
        .vendors
        .iter()
        .filter(|_| config.enabled)
        .enumerate()
        .map(|(index, vendor)| (index, vendor.variant.as_str(), vendor.position, vendor.yaw));
    let designed = spawns.iter().enumerate().map(|(at, (_, spawn))| {
        (
            DESIGN_VENDOR_INDEX + at,
            spawn.look.as_str(),
            spawn.position,
            spawn.yaw,
        )
    });
    configured
        .chain(designed)
        .filter_map(|(index, look, position, yaw)| {
            let Some(row) = rows.row(NPC_VARIATION_TABLE, look) else {
                tracing::warn!(variant = %look, "live shop vendor variant is no NPC variant");
                return None;
            };
            Some(vendor_station(index, row, position, yaw))
        })
        .collect()
}

/// The answer line of purchase line `serial` (`count` of slot `slot` of week `week`): the item's
/// id, or the refusal's text. Logs it.
fn buy_line(
    serial: u32,
    week: i64,
    slot: usize,
    count: u32,
    result: Result<String, String>,
) -> String {
    let (ok, text) = match result {
        Ok(item) => {
            tracing::info!(week, slot, count, %item, "live shop purchase");
            (1, String::new())
        }
        Err(text) => {
            tracing::info!(week, slot, count, text, "live shop purchase refused");
            (0, text)
        }
    };
    format!("{LIVE_SHOP_ANSWER} {serial} buy {ok} {week} {slot} {count}|{text}")
}

/// The text of a refusal, for the player.
fn refusal_text(refusal: ShopRefusal) -> &'static str {
    match refusal {
        ShopRefusal::NotEnoughCoins => "Not enough coin.",
        ShopRefusal::BagFull => "Your inventory cannot take it.",
        ShopRefusal::InvalidCount => "That count cannot be bought.",
        ShopRefusal::UnknownContent | ShopRefusal::UnknownOffer => "That item is not for sale.",
        _ => "That cannot be bought now.",
    }
}

/// Whether `sent`, the shop id the client mod sent, names shop `shop_id`: the id itself (any
/// case) or, should the client hold shop ids as numbers, the CRC-32 of the id or of its lower
/// case, in decimal.
fn names_shop(sent: &str, shop_id: &str) -> bool {
    sent.eq_ignore_ascii_case(shop_id)
        || sent.parse::<u32>().is_ok_and(|crc| {
            crc == crc32fast::hash(shop_id.as_bytes()) || crc == lowercase_crc32(shop_id)
        })
}

impl SimWorld {
    /// The index in the stocks of the stock of shop `shop` (as the mod names it) that player
    /// `entity` sees; `None` for the `[shop.live]` stock. `None` when there is none, or only
    /// game masters see it and the player is none.
    fn live_stock_for(&self, entity: Entity, shop: Option<&str>) -> Option<usize> {
        let stocks = &self.content.live_stocks;
        let index = match shop {
            Some(shop) => stocks
                .iter()
                .position(|stock| stock.shops.iter().any(|id| names_shop(shop, id))),
            None => stocks.iter().position(LiveStock::is_config),
        }?;
        let open = !stocks[index].game_masters_only
            || self
                .world
                .get::<Player>(entity)
                .is_some_and(|player| player.game_master);
        open.then_some(index)
    }

    /// A `!liveshop` line of player `sender`.
    pub(super) fn live_shop_line(
        &mut self,
        sender: Entity,
        connection: &ConnectionRef,
        ask: Result<LiveShopAsk, String>,
    ) -> GmChat {
        let ask = match ask {
            // Only a hand-typed line reads wrong: the usage, as a GM answer.
            Err(usage) => {
                self.answer_gm_chat(connection, vec![usage]);
                return GmChat::Answered;
            }
            Ok(LiveShopAsk::VendorHere { variant }) => {
                let lines = self.place_live_vendor(sender, variant);
                self.answer_gm_chat(connection, lines);
                return GmChat::Answered;
            }
            Ok(LiveShopAsk::VendorClear) => {
                let lines = self.clear_live_vendors(sender);
                self.answer_gm_chat(connection, lines);
                return GmChat::Answered;
            }
            Ok(LiveShopAsk::Push) => {
                let lines = self.push_live_shop(sender);
                self.answer_gm_chat(connection, lines);
                return GmChat::Answered;
            }
            Ok(ask) => ask,
        };
        self.preset_serial = self.preset_serial.wrapping_add(1);
        let serial = self.preset_serial;
        let clock = self.content.loot_limits.as_ref().map(|rules| rules.clock);
        let now_s = i64::try_from(self.unix_s()).unwrap_or(i64::MAX);
        let line = match ask {
            LiveShopAsk::List { shop } => {
                let live = clock.zip(self.live_stock_for(sender, Some(&shop)));
                tracing::info!(%shop, live = live.is_some(), "live shop list asked");
                let mut line = format!(
                    "{LIVE_SHOP_ANSWER} {serial} list {} {shop} ",
                    u8::from(live.is_some())
                );
                match live {
                    None => line.push('0'),
                    Some((clock, index)) => {
                        let config = &self.content.live_stocks[index];
                        let stock_clock = config.clock(clock);
                        let week = period_of(config, clock, now_s);
                        line.push_str(&week.to_string());
                        let no_purchases = Vec::new();
                        let purchases = self
                            .world
                            .get::<Player>(sender)
                            .map_or(&no_purchases, |player| &player.shop_purchases);
                        let now_ms = unix_ms();
                        let listings = listings(config, week, &self.content.item_rolls);
                        for (slot, listing) in listings.iter().enumerate() {
                            if self.content.kits.item(&listing.item_id).is_none() {
                                continue;
                            }
                            let item = listing.entry;
                            // The wait: seconds until this player may buy it, -1 for never.
                            let wait = wait_s(config, stock_clock, item, purchases, now_ms)
                                .map_or(-1, |seconds| i64::try_from(seconds).unwrap_or(i64::MAX));
                            line.push_str(&format!(
                                "|{slot},{},{},{},{},{wait},{}{}",
                                listing.item_id,
                                item.quantity,
                                item.price.saturating_mul(HUNDREDTHS_PER_COIN),
                                limit_letter(item.limit),
                                cooldown_s(item, stock_clock, now_s),
                                rolled_fields(listing.values.as_ref()),
                            ));
                        }
                    }
                }
                line
            }
            LiveShopAsk::Buy {
                shop,
                week,
                slot,
                count,
            } => {
                let index = self.live_stock_for(sender, shop.as_deref());
                match self.live_shop_buy(sender, clock, now_s, (index, week, slot), count) {
                    Ok(LiveBuy::Claiming) => return GmChat::Answered,
                    Ok(LiveBuy::Bought(item)) => buy_line(serial, week, slot, count, Ok(item)),
                    Err(text) => buy_line(serial, week, slot, count, Err(text)),
                }
            }
            // Answered above.
            LiveShopAsk::VendorHere { .. } | LiveShopAsk::VendorClear | LiveShopAsk::Push => {
                return GmChat::Answered;
            }
        };
        self.answer_hidden(connection, line);
        GmChat::Answered
    }

    /// `!liveshop vendor here [variant]` of player `entity`: a vendor of NPC variant `variant`
    /// (else the first configured vendor's, else [`DEFAULT_VENDOR_VARIANT`]) at its place, turned
    /// by its facing; the answer lines, with the config line that keeps it.
    fn place_live_vendor(&mut self, entity: Entity, variant: Option<String>) -> Vec<String> {
        let Some(player) = self.world.get::<Player>(entity) else {
            return Vec::new();
        };
        if !player.game_master {
            return vec!["Only a game master places live shop vendors.".to_owned()];
        }
        let yaw_deg = player.facing.yaw.unwrap_or(0.0).to_degrees();
        let Some(at) = self
            .world
            .get::<Body>(entity)
            .map(|body| body.motion.position())
        else {
            return Vec::new();
        };
        let text = variant
            .or_else(|| {
                self.content
                    .shop
                    .live
                    .vendors
                    .first()
                    .map(|vendor| vendor.variant.clone())
            })
            .or_else(|| {
                self.content
                    .npc_spawns
                    .first()
                    .map(|(_, spawn)| spawn.look.clone())
            })
            .unwrap_or_else(|| DEFAULT_VENDOR_VARIANT.to_owned());
        // Spike: `#<row>` names a row by its number, for a row that only a patched client's
        // table has (the content framework spike, docs/content-framework-plan.md).
        let raw_row = text
            .strip_prefix('#')
            .and_then(|row| row.parse::<u16>().ok());
        let Some(row) =
            raw_row.or_else(|| self.content.variation_rows.row(NPC_VARIATION_TABLE, &text))
        else {
            return vec![format!(
                "{text} is no NPC variant (javelindata_variations_npcs)."
            )];
        };
        let index = PLACED_VENDOR_INDEX + self.live_vendors.len();
        let station = vendor_station(index, row, [at.x, at.y, at.z], yaw_deg);
        let number = self.stations.place_keyed_camp(index as u64, station);
        self.live_vendors.push(Some(number));
        tracing::info!(
            variant = %text,
            row,
            x = at.x,
            y = at.y,
            z = at.z,
            yaw_deg,
            "live shop vendor placed"
        );
        vec![
            format!(
                "Vendor placed at {:.2} {:.2} {:.2}, yaw {yaw_deg:.0}.",
                at.x, at.y, at.z
            ),
            format!(
                "Config: {{ variant = \"{text}\", position = [{:.2}, {:.2}, {:.2}], yaw = {yaw_deg:.0} }}",
                at.x, at.y, at.z
            ),
        ]
    }

    /// The live shop's state topic ([`super::extension::TOPIC_LIVE_SHOP`]): the period of each
    /// stock, in the stocks' order, joined by commas. It changes when a stock's items do, at a
    /// daily or weekly reset (or its test clock's). `None` with no stock or no reset clock.
    pub(super) fn live_shop_periods(&self) -> Option<String> {
        let clock = self.content.loot_limits.as_ref()?.clock;
        if self.content.live_stocks.is_empty() {
            return None;
        }
        let now_s = i64::try_from(self.unix_s()).unwrap_or(i64::MAX);
        let periods: Vec<String> = self
            .content
            .live_stocks
            .iter()
            .map(|stock| period_of(stock, clock, now_s).to_string())
            .collect();
        Some(periods.join(","))
    }

    /// `!liveshop push` of player `entity`: its extension gets the live shop's state topic again.
    fn push_live_shop(&mut self, entity: Entity) -> Vec<String> {
        if !self
            .world
            .get::<Player>(entity)
            .is_some_and(|player| player.game_master)
        {
            return vec!["Only a game master pushes the live shop's state.".to_owned()];
        }
        if let Some(value) = self.live_shop_periods() {
            self.publish(super::extension::TOPIC_LIVE_SHOP, value);
        }
        let line = if self.resend_topic(entity, super::extension::TOPIC_LIVE_SHOP) {
            "Live shop state sent to your client extension."
        } else {
            "Not sent: your client has no linked extension, or there is no live shop stock."
        };
        vec![line.to_owned()]
    }

    /// `!liveshop vendor clear` of player `entity`: takes the placed vendors of this sim away.
    fn clear_live_vendors(&mut self, entity: Entity) -> Vec<String> {
        if !self
            .world
            .get::<Player>(entity)
            .is_some_and(|player| player.game_master)
        {
            return vec!["Only a game master takes live shop vendors away.".to_owned()];
        }
        let count = self.live_vendors.iter().flatten().count();
        for number in self.live_vendors.iter_mut().filter_map(Option::take) {
            self.stations.remove_camp(number);
        }
        vec![format!("{count} placed vendor(s) taken away.")]
    }

    /// Buys `count` purchases of slot `slot` of period `week`'s stock (the stock of index `index`,
    /// as [`SimWorld::live_stock_for`] gives it) for player `entity`: bought, or (a limited
    /// item) claimed in the world database first, or the refusal's text.
    fn live_shop_buy(
        &mut self,
        entity: Entity,
        clock: Option<ResetClock>,
        now_s: i64,
        (index, week, slot): (Option<usize>, i64, usize),
        count: u32,
    ) -> Result<LiveBuy, String> {
        const CLOSED: &str = "The shop is closed.";
        let clock = clock.ok_or(CLOSED)?;
        let index = index.ok_or(CLOSED)?;
        // The content outlives this call; its own handle keeps it apart from the world's borrows.
        let content = std::sync::Arc::clone(&self.content);
        let config = &content.live_stocks[index];
        if week != period_of(config, clock, now_s) {
            return Err("The stock changed. Open the shop again.".to_owned());
        }
        if count == 0 || count > MAX_COUNT {
            return Err(refusal_text(ShopRefusal::InvalidCount).to_owned());
        }
        let all = listings(config, week, &content.item_rolls);
        let listing = all.get(slot).ok_or("That item is not for sale.")?;
        let item = listing.entry;
        let id = config.record_id(&item.item);
        let offer = offer_of(listing);
        let priced = self
            .price_valued_purchase(entity, &offer, count, listing.values.as_ref())
            .map_err(refusal_text)?;
        let stock_clock = config.clock(clock);
        let now_ms = unix_ms();
        let Some(cooldown_ms) = claim_ms(item, stock_clock, now_ms) else {
            self.pay_purchase(entity, priced);
            return Ok(LiveBuy::Bought(listing.item_id.clone()));
        };
        // A limited item: one at a time, refused at once from the player's own records, else
        // claimed in the world database (which every sim shares) before it is paid.
        if count != 1 {
            return Err("Only one of this can be bought at a time.".to_owned());
        }
        let player = self.world.get::<Player>(entity).ok_or(CLOSED)?;
        match wait_s(config, stock_clock, item, &player.shop_purchases, now_ms) {
            Some(0) => {}
            wait => return Err(wait_text(wait)),
        }
        let claim = ShopClaim {
            connection: player.connection.clone(),
            character: player.character,
            conversion: lowercase_crc32(&id),
            conversion_id: id,
            count,
            now_ms,
            cooldown_ms,
            live: Some((index, week, slot)),
        };
        self.economy.jobs.push(EconomyJob::ClaimShop { claim });
        Ok(LiveBuy::Claiming)
    }

    /// The answer of the claim of a limited purchase, slot `slot` of period `week` of the stock
    /// of index `index` ([`SimWorld::live_shop_buy`]): paid when the claim was stored and the
    /// buyer still can pay; a stored claim whose purchase fails is given back. Answers the buyer.
    pub(super) fn live_shop_claimed(
        &mut self,
        claim: ShopClaim,
        (index, week, slot): (usize, i64, usize),
        claimed: Result<Option<Option<u64>>, DbError>,
    ) {
        let content = std::sync::Arc::clone(&self.content);
        let listing = content.live_stocks.get(index).and_then(|config| {
            listings(config, week, &content.item_rolls)
                .into_iter()
                .nth(slot)
        });
        let item = listing.as_ref().map(|listing| listing.entry);
        let entity = self
            .by_connection
            .get(&claim.connection)
            .copied()
            .filter(|entity| {
                self.world
                    .get::<Player>(*entity)
                    .is_some_and(|player| player.character == claim.character)
            });
        let result = match claimed {
            Err(error) => {
                tracing::warn!(%error, record = %claim.conversion_id, "live shop claim failed");
                Err("The purchase failed. Try again.".to_owned())
            }
            // Another sim recorded a purchase this sim's records did not have yet.
            Ok(None) => Err(match item.map(|item| item.limit) {
                Some(StockLimit::Once) => wait_text(None),
                _ => "You cannot buy this again yet.".to_owned(),
            }),
            Ok(Some(previous_ms)) => {
                let priced = match (entity, &listing) {
                    (Some(entity), Some(listing)) => self
                        .price_valued_purchase(
                            entity,
                            &offer_of(listing),
                            claim.count,
                            listing.values.as_ref(),
                        )
                        .map(|priced| (entity, priced))
                        .map_err(|refusal| refusal_text(refusal).to_owned()),
                    _ => Err("That cannot be bought now.".to_owned()),
                };
                match priced {
                    Ok((entity, priced)) => {
                        self.pay_purchase(entity, priced);
                        if let Some(mut player) = self.world.get_mut::<Player>(entity) {
                            record_shop_purchase(
                                &mut player.shop_purchases,
                                &claim.conversion_id,
                                claim.now_ms,
                            );
                            player.shop_purchases_changed = true;
                        }
                        Ok(listing
                            .as_ref()
                            .map(|listing| listing.item_id.clone())
                            .unwrap_or_default())
                    }
                    Err(text) => {
                        self.economy.jobs.push(EconomyJob::ReleaseShop {
                            claim: claim.clone(),
                            previous_ms,
                        });
                        Err(text)
                    }
                }
            }
        };
        self.preset_serial = self.preset_serial.wrapping_add(1);
        let line = buy_line(self.preset_serial, week, slot, claim.count, result);
        self.answer_hidden(&claim.connection, line);
    }
}

#[cfg(test)]
mod tests {
    use nw_content::resets::ServerRegion;

    use super::*;
    use nw_world::own_content::StockPick;

    const CLOCK: ResetClock = ResetClock {
        region: ServerRegion::UsEast,
    };
    /// 2026-12-17 12:00 UTC.
    const NOON_S: i64 = 1_797_508_800;
    const GAME: StockClock = StockClock::Game(CLOCK);

    fn config(count: usize) -> LiveShopConfig {
        LiveShopConfig {
            enabled: true,
            shops: vec!["SyndicateShop".to_owned()],
            count,
            items: (0..12)
                .map(|n| config_entry(&format!("Item{n}"), LiveShopLimit::Repeatable, 0))
                .collect(),
            ..LiveShopConfig::default()
        }
    }

    fn config_entry(id: &str, limit: LiveShopLimit, cooldown_minutes: u32) -> LiveShopItem {
        LiveShopItem {
            item: id.to_owned(),
            quantity: 1,
            price: 10,
            limit,
            cooldown_minutes,
        }
    }

    fn item(id: &str, limit: StockLimit) -> StockItem {
        StockItem {
            item: id.to_owned(),
            quantity: 1,
            price: 10,
            limit,
            roll: None,
            one_of: Vec::new(),
            chance_percent: None,
        }
    }

    /// The `[shop.live]` stock of `config(count)`.
    fn config_stock(count: usize) -> LiveStock {
        live_stocks(&BTreeMap::new(), &config(count)).remove(0)
    }

    fn design_stock(rotation: StockRotation, count: usize) -> ShopStock {
        ShopStock {
            visible_to: StockVisibility::Everyone,
            rotation,
            count,
            seed: 3,
            test_clock: None,
            items: (0..10)
                .map(|n| item(&format!("Item{n}"), StockLimit::Repeatable))
                .collect(),
        }
    }

    fn bought(stock: &LiveStock, id: &str, bought_ms: u64) -> PlayerShopPurchase {
        PlayerShopPurchase {
            conversion_id: stock.record_id(id),
            bought_ms,
        }
    }

    #[test]
    fn a_repeatable_item_never_waits() {
        let stock = config_stock(6);
        let repeatable = item("Ore", StockLimit::Repeatable);
        assert_eq!(claim_ms(&repeatable, GAME, 0), None);
        assert_eq!(
            wait_s(
                &stock,
                GAME,
                &repeatable,
                &[bought(&stock, "Ore", 1_000)],
                2_000
            ),
            Some(0)
        );
        // A `[shop.live]` timed item without minutes is repeatable.
        let timed = config_item(&config_entry("Ore", LiveShopLimit::Timed, 0));
        assert_eq!(timed.limit, StockLimit::Repeatable);
    }

    #[test]
    fn a_timed_item_waits_its_minutes_after_the_players_purchase() {
        let stock = config_stock(6);
        let timed = config_item(&config_entry("Ore", LiveShopLimit::Timed, 120));
        let at = 10_000_000;
        assert_eq!(claim_ms(&timed, GAME, 0), Some(2 * MS_PER_HOUR));
        assert_eq!(
            wait_s(&stock, GAME, &timed, &[], at),
            Some(0),
            "never bought"
        );
        let purchases = [bought(&stock, "ore", at)];
        assert_eq!(wait_s(&stock, GAME, &timed, &purchases, at), Some(7_200));
        assert_eq!(
            wait_s(&stock, GAME, &timed, &purchases, at + 3_600_000),
            Some(3_600)
        );
        assert_eq!(
            wait_s(&stock, GAME, &timed, &purchases, at + 2 * MS_PER_HOUR),
            Some(0)
        );
        // Another item's purchase does not count.
        assert_eq!(
            wait_s(&stock, GAME, &timed, &[bought(&stock, "Wood", at)], at),
            Some(0)
        );
        assert_eq!(wait_text(Some(7_200)), "You can buy this again in 2h 0m.");
        assert_eq!(wait_text(Some(90)), "You can buy this again in 2m.");
    }

    #[test]
    fn a_once_item_is_bought_for_good() {
        let stock = config_stock(6);
        let once = item("Trophy", StockLimit::Once);
        assert_eq!(wait_s(&stock, GAME, &once, &[], 5), Some(0));
        assert_eq!(
            wait_s(
                &stock,
                GAME,
                &once,
                &[bought(&stock, "Trophy", 5)],
                u64::MAX / 2
            ),
            None
        );
        assert_eq!(wait_text(None), "You already bought this.");
        assert!(claim_ms(&once, GAME, 0).is_some_and(|ms| ms > 50 * 365 * 24 * MS_PER_HOUR));
    }

    #[test]
    fn records_keep_the_config_names_and_give_design_shops_their_own() {
        let stocks = live_stocks(
            &BTreeMap::from([("NP_Shop".to_owned(), design_stock(StockRotation::Weekly, 2))]),
            &config(6),
        );
        assert_eq!(stocks[0].record_id("Ore"), "ProjectNPShop_np_shop_ore");
        assert_eq!(stocks[1].record_id("Ore"), "ProjectNPLive_ore");
        let once = item("Ore", StockLimit::Once);
        // A purchase in one shop does not count in the other.
        let purchases = [bought(&stocks[1], "Ore", 5)];
        assert_eq!(wait_s(&stocks[0], GAME, &once, &purchases, 10), Some(0));
        assert_eq!(wait_s(&stocks[1], GAME, &once, &purchases, 10), None);
    }

    #[test]
    fn design_stocks_come_first_and_take_their_shops_from_the_config() {
        let mut live = config(6);
        live.shops = vec!["SyndicateShop".to_owned(), "np_shop".to_owned()];
        let shops =
            BTreeMap::from([("NP_Shop".to_owned(), design_stock(StockRotation::Fixed, 10))]);
        let stocks = live_stocks(&shops, &live);
        assert_eq!(stocks.len(), 2);
        assert_eq!(stocks[0].shops, ["NP_Shop"]);
        assert!(!stocks[0].game_masters_only);
        assert!(!stocks[0].is_config());
        assert_eq!(stocks[1].shops, ["SyndicateShop"], "the design shop wins");
        assert!(stocks[1].is_config());
        live.enabled = false;
        assert_eq!(
            live_stocks(&shops, &live).len(),
            1,
            "no config stock when off"
        );
    }

    #[test]
    fn periods_follow_the_rotation() {
        let shops = BTreeMap::from([
            ("Daily".to_owned(), design_stock(StockRotation::Daily, 3)),
            ("Fixed".to_owned(), design_stock(StockRotation::Fixed, 10)),
            ("Weekly".to_owned(), design_stock(StockRotation::Weekly, 3)),
        ]);
        let stocks = live_stocks(&shops, &LiveShopConfig::default());
        let [daily, fixed, weekly] = stocks.as_slice() else {
            panic!("three stocks: {stocks:?}");
        };
        assert_eq!(period_of(fixed, CLOCK, NOON_S), 0);
        assert_eq!(stock(fixed, 0).len(), 10, "a fixed stock sells every item");
        let today = period_of(daily, CLOCK, NOON_S);
        assert_eq!(period_of(daily, CLOCK, NOON_S + DAY_S), today + DAY_S);
        assert_eq!(stock(daily, today).len(), 3);
        let days: BTreeSet<Vec<String>> = (0..8)
            .map(|n| {
                stock(daily, period_of(daily, CLOCK, NOON_S + n * DAY_S))
                    .into_iter()
                    .map(|item| item.item.clone())
                    .collect()
            })
            .collect();
        assert!(days.len() > 1, "a daily stock changes from day to day");
        assert_eq!(
            period_of(weekly, CLOCK, NOON_S),
            GAME.next(ResetCycle::Weekly, NOON_S),
            "a weekly stock's period is its week"
        );
    }

    #[test]
    fn live_shop_lines_read() {
        assert_eq!(read_live_shop("!marker list"), None);
        assert_eq!(
            read_live_shop("!liveshop list SyndicateShop"),
            Some(Ok(LiveShopAsk::List {
                shop: "SyndicateShop".to_owned()
            }))
        );
        assert_eq!(
            read_live_shop("!LiveShop buy 1797588000 2 3"),
            Some(Ok(LiveShopAsk::Buy {
                shop: None,
                week: 1_797_588_000,
                slot: 2,
                count: 3
            }))
        );
        assert_eq!(
            read_live_shop("!liveshop buy 3051290123 0 4 1"),
            Some(Ok(LiveShopAsk::Buy {
                shop: Some("3051290123".to_owned()),
                week: 0,
                slot: 4,
                count: 1
            }))
        );
        assert!(matches!(
            read_live_shop("!liveshop buy x 1 1"),
            Some(Err(_))
        ));
        assert!(matches!(
            read_live_shop("!liveshop buy shop 1 1"),
            Some(Err(_))
        ));
        assert!(matches!(read_live_shop("!liveshop"), Some(Err(_))));
    }
    #[test]
    fn a_shop_is_named_by_its_id_or_its_crc() {
        assert!(names_shop("syndicateshop", "SyndicateShop"));
        assert!(names_shop(
            &crc32fast::hash(b"SyndicateShop").to_string(),
            "SyndicateShop"
        ));
        assert!(names_shop(
            &lowercase_crc32("SyndicateShop").to_string(),
            "SyndicateShop"
        ));
        assert!(!names_shop("CovenantShop", "SyndicateShop"));
        assert!(!names_shop("12345", "SyndicateShop"));
    }

    #[test]
    fn vendor_lines_read() {
        assert_eq!(
            read_live_shop("!liveshop vendor here"),
            Some(Ok(LiveShopAsk::VendorHere { variant: None }))
        );
        assert_eq!(
            read_live_shop("!liveshop Vendor Here ab:1"),
            Some(Ok(LiveShopAsk::VendorHere {
                variant: Some("ab:1".to_owned())
            }))
        );
        assert_eq!(
            read_live_shop("!liveshop vendor clear"),
            Some(Ok(LiveShopAsk::VendorClear))
        );
        assert!(matches!(
            read_live_shop("!liveshop vendor here a b"),
            Some(Err(_))
        ));
    }

    /// Variation rows with an NPC table whose row 300 is the default vendor variant.
    fn npc_rows() -> VariationRows {
        let variant = |id: &str| -> nw_content::generated::VariationData {
            serde_json::from_value(serde_json::json!({ "variant_id": id })).expect("variation row")
        };
        let mut rows: Vec<_> = (0..300).map(|n| variant(&format!("filler_{n}"))).collect();
        rows.push(variant(DEFAULT_VENDOR_VARIANT));
        let tables = nw_content::Tables {
            variation_data: vec![nw_content::table::Table {
                source_path: String::new(),
                unique_id: NPC_VARIATION_TABLE.to_owned(),
                rows,
            }],
            ..nw_content::Tables::default()
        };
        VariationRows::from_tables(&tables)
    }

    #[test]
    fn a_vendor_is_the_generic_npc_slice_as_its_variant_at_its_place() {
        let mut config = config(6);
        config.vendors = vec![
            nw_login::config::LiveShopVendor {
                variant: DEFAULT_VENDOR_VARIANT.to_lowercase(),
                position: [10.0, 20.0, 30.0],
                yaw: 90.0,
            },
            nw_login::config::LiveShopVendor {
                variant: "NoSuchVariant".to_owned(),
                position: [0.0; 3],
                yaw: 0.0,
            },
        ];
        let rows = npc_rows();
        let vendors = vendor_stations(&config, &[], &rows);
        assert_eq!(vendors.len(), 1, "the unknown variant is left out");
        let vendor = &vendors[0];
        assert_eq!(vendor.position.y, 20.0);
        assert_eq!(vendor.members.len(), 3);
        match &vendor.members[0].state {
            MemberState::GdeMetadata(card) => {
                assert_eq!(card.asset, Some(VARIANT_MASTER));
                assert_eq!(card.gde_ref, Some(vendor.gde_ref));
            }
            other => panic!("card expected, got {other:?}"),
        }
        assert_eq!(vendor.members[1].component, VENDOR_VARIATION_COMPONENT);
        match &vendor.members[1].state {
            MemberState::Recorded { class, body } => {
                assert_eq!(*class, VARIATION_CLASS);
                assert_eq!(body, &[0x01, 0x02, 0x01, 0x2c], "row 300, two bytes");
            }
            other => panic!("variation expected, got {other:?}"),
        }
        assert_eq!(vendor.members[2].component, VENDOR_POSITION_COMPONENT);
        config.enabled = false;
        assert!(
            vendor_stations(&config, &[], &rows).is_empty(),
            "none while the shop is off"
        );
    }

    #[test]
    fn design_npcs_are_vendors_whatever_the_config() {
        let rows = npc_rows();
        let spawns = vec![(
            "np_vendor".to_owned(),
            NpcSpawn {
                look: DEFAULT_VENDOR_VARIANT.to_owned(),
                position: [1.0, 2.0, 3.0],
                yaw: 0.0,
            },
        )];
        let vendors = vendor_stations(&LiveShopConfig::default(), &spawns, &rows);
        assert_eq!(vendors.len(), 1);
        assert_eq!(
            vendors[0].gde_ref,
            dynamic_ref(VENDOR_NAMESPACE, DESIGN_VENDOR_INDEX)
        );
        assert_eq!(vendors[0].position.z, 3.0);
    }

    #[test]
    fn a_week_has_count_items_and_weeks_differ() {
        let config = config_stock(4);
        let week = GAME.next(ResetCycle::Weekly, NOON_S);
        assert_eq!(
            GAME.next(ResetCycle::Weekly, week - 1),
            week,
            "the same week up to its reset"
        );
        assert_eq!(stock(&config, week).len(), 4);
        assert_eq!(stock(&config, week), stock(&config, week));
        let weeks: BTreeSet<Vec<String>> = (0..6)
            .map(|n| {
                stock(&config, GAME.next(ResetCycle::Weekly, NOON_S + n * WEEK_S))
                    .into_iter()
                    .map(|item| item.item.clone())
                    .collect()
            })
            .collect();
        assert!(weeks.len() > 1, "the stock changes from week to week");
        assert_eq!(stock(&config_stock(50), week).len(), 12);
    }

    /// A test week of 20 minutes and day of 5.
    const TEST: StockClock = StockClock::Test {
        week_s: 1_200,
        day_s: 300,
    };

    #[test]
    fn a_test_clock_runs_whole_periods_from_the_epoch() {
        assert_eq!(TEST.next(ResetCycle::Weekly, 1_250), 2_400);
        assert_eq!(TEST.start(ResetCycle::Weekly, 1_250), 1_200);
        assert_eq!(TEST.next(ResetCycle::Daily, 1_250), 1_500);
        assert_eq!(TEST.start(ResetCycle::Daily, 1_250), 1_200);
        assert_eq!(
            TEST.start(ResetCycle::Daily, 1_500),
            1_500,
            "a reset starts its period"
        );
        let mut stock = config_stock(6);
        stock.test_clock = Some(TestClock {
            week_minutes: 20,
            day_minutes: 5,
        });
        assert_eq!(stock.clock(CLOCK), TEST);
        assert_eq!(period_of(&stock, CLOCK, 1_250), 2_400);
    }

    #[test]
    fn the_game_clock_starts_a_period_at_the_reset_before_the_next() {
        for cycle in [ResetCycle::Daily, ResetCycle::Weekly] {
            let (start, next) = (GAME.start(cycle, NOON_S), GAME.next(cycle, NOON_S));
            assert!(start <= NOON_S && NOON_S < next, "{cycle:?}");
            let length = if cycle == ResetCycle::Daily {
                DAY_S
            } else {
                WEEK_S
            };
            assert_eq!(
                next - start,
                length,
                "{cycle:?}: no daylight saving change in December"
            );
            assert_eq!(
                GAME.start(cycle, start),
                start,
                "{cycle:?}: a reset starts its period"
            );
        }
    }

    #[test]
    fn a_daily_or_weekly_item_waits_for_the_next_reset_after_a_purchase() {
        let stock = config_stock(6);
        let daily = item("Orb", StockLimit::Daily);
        let weekly = item("Matrix", StockLimit::Weekly);
        // 1_250 s: the day began at 1_200 and ends at 1_500; the week ends at 2_400.
        let now_ms = 1_250_000;
        assert_eq!(wait_s(&stock, TEST, &daily, &[], now_ms), Some(0));
        let today = [bought(&stock, "Orb", 1_210_000)];
        assert_eq!(wait_s(&stock, TEST, &daily, &today, now_ms), Some(250));
        let yesterday = [bought(&stock, "Orb", 1_190_000)];
        assert_eq!(wait_s(&stock, TEST, &daily, &yesterday, now_ms), Some(0));
        let this_week = [bought(&stock, "Matrix", 1_210_000)];
        assert_eq!(
            wait_s(&stock, TEST, &weekly, &this_week, now_ms),
            Some(1_150)
        );
        // The claim holds while the last purchase is since the period's start.
        assert_eq!(claim_ms(&daily, TEST, now_ms), Some(50_000));
        assert_eq!(claim_ms(&weekly, TEST, now_ms), Some(50_000));
        assert_eq!(claim_ms(&daily, TEST, 1_200_000), Some(1), "never zero");
        assert_eq!(cooldown_s(&daily, TEST, 1_250), 250);
        assert_eq!(cooldown_s(&weekly, TEST, 1_250), 1_150);
        assert_eq!(
            (limit_letter(daily.limit), limit_letter(weekly.limit)),
            ('d', 'w')
        );
        assert_eq!(
            wait_text(Some(3 * 86_400 + 7_200)),
            "You can buy this again in 3d 2h."
        );
    }

    fn rolls() -> ItemRolls {
        ItemRolls::build(
            ["Base_A", "Base_B", "Base_C"].map(|id| nw_content::item_rolls::ItemRollRow {
                item_id: id.to_owned(),
                can_have_perks: true,
                ..Default::default()
            }),
            nw_content::perks::PerkTable::default(),
        )
    }

    fn rolled_stock(rotation: StockRotation, bases: &[&str]) -> LiveStock {
        let mut stock = design_stock(rotation, 0);
        stock.items = vec![
            StockItem {
                roll: Some(nw_world::own_content::StockRoll {
                    bases: bases.iter().map(|base| (*base).to_owned()).collect(),
                    gear_score: 700,
                    perks: 5,
                    bind_on_pickup: true,
                }),
                ..item("LightHead", StockLimit::Weekly)
            },
            item("Orb", StockLimit::Daily),
        ];
        live_stocks(
            &BTreeMap::from([("NP_Shop".to_owned(), stock)]),
            &LiveShopConfig::default(),
        )
        .remove(0)
    }

    #[test]
    fn a_rolled_item_is_one_item_per_period_for_everyone() {
        let rolls = rolls();
        let stock = rolled_stock(StockRotation::Weekly, &["Base_A", "Base_B", "Base_C"]);
        let week = period_of(&stock, CLOCK, NOON_S);
        let listed = listings(&stock, week, &rolls);
        assert_eq!(listed.len(), 2, "no count: every item");
        assert_eq!(
            listed,
            listings(&stock, week, &rolls),
            "the same on every ask"
        );
        let rolled = &listed[0];
        assert!(["Base_A", "Base_B", "Base_C"].contains(&rolled.item_id.as_str()));
        let values = rolled.values.as_ref().expect("rolled values");
        assert_eq!(values.gear_score, Some(700));
        assert_eq!(values.bound, Some(true));
        assert_eq!(
            stock.record_id(&rolled.entry.item),
            "ProjectNPShop_np_shop_lighthead"
        );
        assert_eq!(
            rolled_fields(Some(values)),
            format!(
                ",700,1,{}",
                values.perks.as_deref().unwrap_or_default().join(";")
            )
        );
        assert_eq!(
            (listed[1].item_id.as_str(), listed[1].values.as_ref()),
            ("Orb", None)
        );
        assert_eq!(rolled_fields(None), "");
        let offer = offer_of(rolled);
        assert_eq!(offer.item, Some((rolled.item_id.clone(), 1)));
        assert_eq!(offer.coins, 1_000);
        let bases: BTreeSet<String> = (0..12)
            .map(|n| {
                listings(&stock, week + n * WEEK_S, &rolls)[0]
                    .item_id
                    .clone()
            })
            .collect();
        assert!(
            bases.len() > 1,
            "the base changes from week to week: {bases:?}"
        );
        let fixed = rolled_stock(StockRotation::Fixed, &["Base_A", "Base_B", "Base_C"]);
        assert_eq!(
            period_of(&fixed, CLOCK, NOON_S),
            0,
            "a fixed stock keeps one roll"
        );
    }

    #[test]
    fn an_item_with_a_chance_is_there_in_some_periods_and_the_same_for_everyone() {
        let mut stock = rolled_stock(StockRotation::Weekly, &["Base_A"]);
        let mut rare = item("NP_Rare", StockLimit::Weekly);
        rare.one_of = [("Chair", 1), ("Lamp", 2), ("Rug", 3)]
            .map(|(item, weight)| StockPick {
                item: item.to_owned(),
                weight,
            })
            .to_vec();
        rare.chance_percent = Some(10);
        stock.items.push(rare);
        let rolls = rolls();
        let mut seen = BTreeMap::new();
        for week in 0..2_000 {
            let listed = listings(&stock, week, &rolls);
            assert_eq!(listed, listings(&stock, week, &rolls));
            assert_eq!(listed[1].item_id, "Orb", "the other slots stay in place");
            if let Some(rare) = listed.get(2) {
                assert_eq!(
                    stock.record_id(&rare.entry.item),
                    "ProjectNPShop_np_shop_np_rare",
                    "one weekly purchase, whichever item it is"
                );
                *seen.entry(rare.item_id.clone()).or_insert(0) += 1;
            }
        }
        let there: i32 = seen.values().sum();
        assert!((150..250).contains(&there), "about one in ten: {there}");
        assert_eq!(seen.len(), 3, "each of its items: {seen:?}");
        stock.items[2].chance_percent = None;
        let mut always = BTreeMap::new();
        for week in 0..6_000 {
            let listed = listings(&stock, week, &rolls);
            assert_eq!(listed.len(), 3, "always there");
            *always.entry(listed[2].item_id.clone()).or_insert(0) += 1;
        }
        for (item, share) in [("Chair", 1_000), ("Lamp", 2_000), ("Rug", 3_000)] {
            let count: i32 = always[item];
            assert!((count - share).abs() < 200, "{item} by its weight: {count}");
        }
    }

    #[test]
    fn a_roll_of_unknown_bases_is_left_out() {
        let stock = rolled_stock(StockRotation::Weekly, &["Base_Unknown"]);
        let listed = listings(&stock, 1, &rolls());
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].item_id, "Orb");
    }
}
