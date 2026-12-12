// SPDX-License-Identifier: AGPL-3.0-or-later
//! ProjectNP: the house market maker. The `[market]` section of the director's configuration
//! names items, prices and stock; one "Market" character of the world database keeps a sell
//! order of each item open at every settlement (and a buy order, for the items that have a
//! `buy` quantity), so the trading post has goods on a world with few players.
//!
//! Every [`MarketConfig::refresh_ms`] the market:
//! 1. takes what the trading post owes its character (the coins of its sales, the items players
//!    sold to its buy orders, the units of its canceled or expired orders) and drops them: the
//!    market is an endless source and sink of coins and items;
//! 2. looks at its open orders and posts a fresh full order for each listing with fewer units
//!    left than [`MarketConfig::restock_below`] of its stock (canceling the rest of the old
//!    one), and cancels the orders of items no longer listed.
//!
//! Each new order's price is the listing's price moved by up to [`MarketConfig::price_jitter`]
//! either way, so the market does not look like one seller. Orders go through the same world
//! database calls as a player's, so every sim shows and completes them as any other order.

use std::collections::HashMap;
use std::time::Duration;

use nw_common::time::unix_ms;
use nw_content::generated::MasterItemDefinitions;
use nw_db::{
    CharacterOrders, NewCharacter, NewOrder, Order, OrderItem, OrderKind, OrderStatus, PgPool,
    SavedItemRolls, cancel_order, character_orders, characters_for_account, insert_character,
    post_order, take_deliveries,
};
use nw_formats::objectstream::lowercase_crc32;
use serde::Deserialize;
use uuid::Uuid;

/// The account of the market character: no real account has it (accounts are v4 ids).
pub const MARKET_ACCOUNT: Uuid = Uuid::from_u128(0x4d61_726b_6574_4000_8000_0000_0000_0001);
/// Milliseconds per day.
const MS_PER_DAY: u64 = 86_400_000;
/// Hundredths of a coin per coin.
const HUNDREDTHS_PER_COIN: f64 = 100.0;
/// The `BindOnPickup` value of an item that binds when taken: it cannot be traded.
const BINDS_ON_PICKUP: i64 = 1;
/// Most open orders the market looks at in one refresh.
const MAX_LISTED_ORDERS: u32 = 100_000;
/// The trading tax the market's own orders keep back from it: none (it drops its proceeds).
const MARKET_TAX: f64 = 0.0;
/// Metric: orders the market posted.
pub const METRIC_POSTED: &str = "director_market_orders_posted_total";
/// Metric: deliveries the market took (sales, purchases, returns).
pub const METRIC_DELIVERIES: &str = "director_market_deliveries_total";
/// Metric: refreshes that failed.
pub const METRIC_FAILED: &str = "director_market_failed_refreshes_total";

fn default_name() -> String {
    "Market".to_owned()
}
const fn default_refresh_ms() -> u64 {
    60_000
}
const fn default_order_days() -> u32 {
    7
}
const fn default_jitter() -> f64 {
    0.1
}
const fn default_restock_below() -> f64 {
    0.5
}
const fn default_buy_price_share() -> f64 {
    0.6
}
fn default_tier_prices() -> Vec<f64> {
    vec![0.05, 0.25, 0.75, 2.5, 8.0]
}
const fn default_stock() -> u32 {
    100
}

/// One item of `[[market.items]]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketItemConfig {
    /// The item id.
    pub item: String,
    /// The price of one unit, coins; none: the price of its tier ([`MarketConfig::tier_prices`]).
    #[serde(default)]
    pub price: Option<f64>,
    /// The units of each sell order.
    #[serde(default = "default_stock")]
    pub stock: u32,
    /// The units of each buy order; 0: the market does not buy it.
    #[serde(default)]
    pub buy: u32,
}

/// The `[market]` section of the director's configuration.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketConfig {
    /// The name of the market character, which the trading post shows as the seller.
    #[serde(default = "default_name")]
    pub character_name: String,
    /// Time between two refreshes.
    #[serde(default = "default_refresh_ms")]
    pub refresh_ms: u64,
    /// How long each order is posted for, in days.
    #[serde(default = "default_order_days")]
    pub order_days: u32,
    /// How far each new order's price may move from the listing's price, a share (0.1: 10 %).
    #[serde(default = "default_jitter")]
    pub price_jitter: f64,
    /// An order with fewer units left than this share of its stock is posted fresh.
    #[serde(default = "default_restock_below")]
    pub restock_below: f64,
    /// A buy order's price as a share of the item's sell price.
    #[serde(default = "default_buy_price_share")]
    pub buy_price_share: f64,
    /// The price of an item without its own, coins, by tier: T1 first; a tier past the list takes
    /// its last price, tier 0 its first.
    #[serde(default = "default_tier_prices")]
    pub tier_prices: Vec<f64>,
    /// The settlements (wire ids) the market posts at; empty: every settlement of the level.
    #[serde(default)]
    pub settlements: Vec<u64>,
    /// The items.
    #[serde(default)]
    pub items: Vec<MarketItemConfig>,
}

impl MarketConfig {
    /// Why the section is refused, if it is.
    pub fn problem(&self) -> Option<&'static str> {
        let price = |value: f64| value.is_finite() && value > 0.0;
        if self.character_name.trim().is_empty() {
            return Some("character_name must not be empty");
        }
        if self.refresh_ms == 0 || self.order_days == 0 {
            return Some("refresh_ms and order_days must be above 0");
        }
        if !(0.0..1.0).contains(&self.price_jitter) {
            return Some("price_jitter must be at least 0 and below 1");
        }
        if !(0.0..=1.0).contains(&self.restock_below) {
            return Some("restock_below must be from 0 to 1");
        }
        if !(self.buy_price_share > 0.0 && self.buy_price_share <= 1.0) {
            return Some("buy_price_share must be above 0 and at most 1");
        }
        if self.tier_prices.is_empty() || !self.tier_prices.iter().copied().all(price) {
            return Some("tier_prices must list prices above 0");
        }
        if self
            .items
            .iter()
            .any(|item| item.item.trim().is_empty() || item.price.is_some_and(|p| !price(p)))
        {
            return Some("each item needs an id, and a price above 0 when it has one");
        }
        if self
            .items
            .iter()
            .any(|item| item.stock == 0 && item.buy == 0)
        {
            return Some("each item needs a stock or a buy quantity above 0");
        }
        None
    }

    /// The price of one unit of a tier-`tier` item without its own, coins.
    fn tier_price(&self, tier: u32) -> f64 {
        let index = usize::try_from(tier.saturating_sub(1)).unwrap_or(usize::MAX);
        self.tier_prices
            .get(index)
            .or(self.tier_prices.last())
            .copied()
            .unwrap_or(1.0)
    }
}

/// The order item of `row`, when the item may be traded: it has a trading category and does not
/// bind when taken. Its gear score is the item's fixed or highest one (0 for none); it has no
/// perks and no values of its own, so a buyer gets the item as its data makes it.
pub fn tradable_item(row: &MasterItemDefinitions) -> Option<OrderItem> {
    if row.bind_on_pickup == Some(BINDS_ON_PICKUP) {
        return None;
    }
    let category = row
        .trading_category
        .clone()
        .filter(|text| !text.is_empty())?;
    let unsigned = |value: Option<i64>| value.and_then(|value| u32::try_from(value).ok());
    Some(OrderItem {
        item_id: row.item_id.clone(),
        item_crc: lowercase_crc32(&row.item_id),
        category,
        family: row.trading_family.clone().unwrap_or_default(),
        group: row.trading_group.clone().unwrap_or_default(),
        tier: unsigned(row.tier).unwrap_or_default(),
        gear_score: unsigned(row.gear_score_override.or(row.max_gear_score)).unwrap_or_default(),
        required_level: unsigned(row.required_level),
        perks: Vec::new(),
        gem_perk_count: 0,
        rolls: SavedItemRolls::default(),
    })
}

/// The tradable items of `rows` by lowercase id; the first row of an id wins.
pub fn tradable_items<'a>(
    rows: impl IntoIterator<Item = &'a MasterItemDefinitions>,
) -> HashMap<String, OrderItem> {
    let mut items = HashMap::new();
    for row in rows {
        if let Some(item) = tradable_item(row) {
            items.entry(row.item_id.to_lowercase()).or_insert(item);
        }
    }
    items
}

/// One order the market keeps open.
#[derive(Debug, Clone, PartialEq)]
pub struct Listing {
    /// Buy or sell.
    pub kind: OrderKind,
    /// The settlement (wire id).
    pub outpost: u64,
    /// The item.
    pub item: OrderItem,
    /// The price of one unit before the jitter, hundredths.
    pub price: u64,
    /// The units of a fresh order.
    pub quantity: u32,
}

/// The listings of `config` at `settlements` (or the configured ones), and a line for each item
/// left out (not an item, or not tradable).
pub fn listings(
    config: &MarketConfig,
    items: &HashMap<String, OrderItem>,
    settlements: &[u64],
) -> (Vec<Listing>, Vec<String>) {
    let outposts = if config.settlements.is_empty() {
        settlements
    } else {
        &config.settlements
    };
    let mut listings = Vec::new();
    let mut skipped = Vec::new();
    for wanted in &config.items {
        let Some(item) = items.get(&wanted.item.trim().to_lowercase()) else {
            skipped.push(format!("{}: no such tradable item", wanted.item));
            continue;
        };
        let coins = wanted.price.unwrap_or_else(|| config.tier_price(item.tier));
        let price = hundredths(coins);
        let buy_price = hundredths(coins * config.buy_price_share);
        for &outpost in outposts {
            for (kind, price, quantity) in [
                (OrderKind::Sell, price, wanted.stock),
                (OrderKind::Buy, buy_price, wanted.buy),
            ] {
                if quantity > 0 {
                    listings.push(Listing {
                        kind,
                        outpost,
                        item: item.clone(),
                        price,
                        quantity,
                    });
                }
            }
        }
    }
    (listings, skipped)
}

/// `coins` in hundredths, rounded, at least 1.
fn hundredths(coins: f64) -> u64 {
    let value = (coins * HUNDREDTHS_PER_COIN).round();
    if value.is_finite() && value >= 1.0 {
        // A finite price far below the coin range.
        value as u64
    } else {
        1
    }
}

/// `price` moved by up to `jitter` of it either way, by the random bits of `id` (a v4 order id);
/// at least 1.
pub fn jittered(price: u64, jitter: f64, id: Uuid) -> u64 {
    let bits = u16::from_le_bytes([id.as_bytes()[0], id.as_bytes()[1]]);
    let share = f64::from(bits) / f64::from(u16::MAX) * 2.0 - 1.0;
    hundredths(price as f64 * (1.0 + jitter * share) / HUNDREDTHS_PER_COIN)
}

/// What one refresh does: the orders to cancel and the orders to post.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Restock {
    /// Open orders of the market to cancel.
    pub cancel: Vec<Uuid>,
    /// New orders.
    pub post: Vec<NewOrder>,
}

/// Whether `order` is the market's open order of `listing`.
fn is_of(order: &Order, listing: &Listing) -> bool {
    order.kind == listing.kind
        && order.outpost == listing.outpost
        && order
            .item
            .item_id
            .eq_ignore_ascii_case(&listing.item.item_id)
}

/// The refresh of the market character `market` with its orders `orders` at `now_ms`: each
/// listing whose open units fell below [`MarketConfig::restock_below`] of its quantity gets a
/// fresh order and its old orders are canceled; open orders of no listing are canceled.
pub fn restock(
    config: &MarketConfig,
    listings: &[Listing],
    orders: &[Order],
    market: Uuid,
    now_ms: u64,
) -> Restock {
    let open: Vec<&Order> = orders
        .iter()
        .filter(|order| order.creator == market && order.status == OrderStatus::Available)
        .collect();
    let mut restock = Restock::default();
    for listing in listings {
        let mine: Vec<&&Order> = open.iter().filter(|order| is_of(order, listing)).collect();
        let units: u64 = mine.iter().map(|order| u64::from(order.open)).sum();
        let enough = (f64::from(listing.quantity) * config.restock_below).ceil();
        if units > 0 && units as f64 >= enough {
            continue;
        }
        restock.cancel.extend(mine.iter().map(|order| order.id));
        let id = Uuid::new_v4();
        restock.post.push(NewOrder {
            id,
            kind: listing.kind,
            creator: market,
            outpost: listing.outpost,
            item: listing.item.clone(),
            price: jittered(listing.price, config.price_jitter, id),
            quantity: listing.quantity,
            tax_rate: MARKET_TAX,
            created_ms: now_ms,
            expires_ms: now_ms.saturating_add(u64::from(config.order_days) * MS_PER_DAY),
            posting_fee: 0,
            max_open: u32::MAX,
        });
    }
    restock.cancel.extend(
        open.iter()
            .filter(|order| !listings.iter().any(|listing| is_of(order, listing)))
            .map(|order| order.id),
    );
    restock
}

/// The market's character: the one named `name` of the market account, made when missing.
///
/// # Errors
///
/// Returns [`nw_db::DbError`] when the world database fails.
pub async fn market_character(world: &PgPool, name: &str) -> Result<Uuid, nw_db::DbError> {
    let characters = characters_for_account(world, MARKET_ACCOUNT).await?;
    if let Some(character) = characters
        .iter()
        .find(|character| character.name.eq_ignore_ascii_case(name))
    {
        return Ok(character.id);
    }
    let made = insert_character(
        world,
        &NewCharacter {
            id: Uuid::new_v4(),
            account_id: MARKET_ACCOUNT,
            name: name.to_owned(),
            appearance: serde_json::json!({}),
        },
    )
    .await?;
    tracing::info!(character = %made.id, name, "market character made");
    Ok(made.id)
}

/// One refresh of the market character `market` at `now_ms`: takes its deliveries, then cancels
/// and posts as [`restock`] says. Returns the deliveries taken and the orders posted.
///
/// # Errors
///
/// Returns [`nw_db::DbError`] when the world database fails; what was done before stays done.
pub async fn refresh_once(
    world: &PgPool,
    config: &MarketConfig,
    listings: &[Listing],
    market: Uuid,
    now_ms: u64,
) -> Result<(usize, usize), nw_db::DbError> {
    let taken = take_deliveries(world, &[market]).await?.len();
    metrics::counter!(METRIC_DELIVERIES).increment(taken as u64);
    let orders: Vec<Order> = character_orders(
        world,
        &CharacterOrders {
            character: market,
            open: true,
            closed: false,
            created: true,
            completed: false,
            kinds: vec![OrderKind::Buy, OrderKind::Sell],
            start: 0,
            limit: MAX_LISTED_ORDERS,
        },
    )
    .await?
    .into_iter()
    .map(|(order, _)| order)
    .collect();
    let plan = restock(config, listings, &orders, market, now_ms);
    for order in &plan.cancel {
        // An order a player completed in the meantime is no longer open: nothing to cancel.
        if let Err(refusal) = cancel_order(world, *order, market, now_ms).await? {
            tracing::debug!(%order, ?refusal, "market order not canceled");
        }
    }
    let mut posted = 0;
    for order in &plan.post {
        if post_order(world, order, None).await?.is_ok() {
            posted += 1;
        }
    }
    metrics::counter!(METRIC_POSTED).increment(posted as u64);
    Ok((taken, posted))
}

/// Runs the market until the runtime stops: finds or makes its character, then refreshes every
/// [`MarketConfig::refresh_ms`]. A failed refresh is logged and tried again at the next one.
pub async fn run_market(world: PgPool, config: MarketConfig, listings: Vec<Listing>) {
    let mut timer = tokio::time::interval(Duration::from_millis(config.refresh_ms));
    let mut market = None;
    loop {
        timer.tick().await;
        let character = match market {
            Some(character) => character,
            None => match market_character(&world, &config.character_name).await {
                Ok(character) => *market.insert(character),
                Err(error) => {
                    metrics::counter!(METRIC_FAILED).increment(1);
                    tracing::warn!(%error, "market character not ready");
                    continue;
                }
            },
        };
        match refresh_once(&world, &config, &listings, character, unix_ms()).await {
            Ok((taken, posted)) if taken > 0 || posted > 0 => {
                tracing::info!(taken, posted, "market restocked");
            }
            Ok(_) => {}
            Err(error) => {
                metrics::counter!(METRIC_FAILED).increment(1);
                tracing::warn!(%error, "market refresh failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nw_db::OrderEnd;

    const NOW_MS: u64 = 1_798_761_600_000;
    const TOWN: u64 = 0xb325_909b_3cc6_434f;
    const OTHER_TOWN: u64 = 7;

    fn config(items: Vec<MarketItemConfig>) -> MarketConfig {
        let mut config: MarketConfig = toml_section("");
        config.items = items;
        config
    }

    fn toml_section(text: &str) -> MarketConfig {
        serde_json::from_value(serde_json::to_value(toml_like(text)).expect("value"))
            .expect("config")
    }

    /// The JSON of a few `key = value` lines (numbers only), so the defaults read as from a file.
    fn toml_like(text: &str) -> serde_json::Map<String, serde_json::Value> {
        text.lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| {
                (
                    key.trim().to_owned(),
                    serde_json::from_str(value.trim()).expect("number"),
                )
            })
            .collect()
    }

    fn item(id: &str, price: Option<f64>, stock: u32, buy: u32) -> MarketItemConfig {
        MarketItemConfig {
            item: id.to_owned(),
            price,
            stock,
            buy,
        }
    }

    fn row(
        id: &str,
        tier: i64,
        category: Option<&str>,
        binds: Option<i64>,
    ) -> MasterItemDefinitions {
        let mut row: MasterItemDefinitions =
            serde_json::from_value(serde_json::json!({ "item_id": id }))
                .unwrap_or_else(|_| panic!("a row of only an id reads; add the missing defaults"));
        row.tier = Some(tier);
        row.trading_category = category.map(str::to_owned);
        row.trading_family = Some("RawResources".to_owned());
        row.bind_on_pickup = binds;
        row
    }

    fn catalog() -> HashMap<String, OrderItem> {
        let rows = [
            row("IngotT2", 2, Some("Resources"), None),
            row("FluxT3", 5, None, Some(1)),
            row("BoundThing", 2, Some("Resources"), Some(1)),
            row("WoodT4", 4, Some("Resources"), None),
        ];
        tradable_items(&rows)
    }

    fn order(listing: &Listing, open: u32, status: OrderStatus, creator: Uuid) -> Order {
        Order {
            id: Uuid::new_v4(),
            kind: listing.kind,
            status,
            version: 1,
            creator,
            outpost: listing.outpost,
            item: listing.item.clone(),
            price: listing.price,
            posted: listing.quantity,
            open,
            end: OrderEnd::None,
            tax_rate: 0.0,
            created_ms: NOW_MS,
            expires_ms: NOW_MS + MS_PER_DAY,
            completed_ms: None,
            updated_ms: NOW_MS,
        }
    }

    #[test]
    fn the_defaults_read_and_bad_values_are_refused() {
        let config = toml_section("");
        assert_eq!(config.character_name, "Market");
        assert_eq!(config.problem(), None);
        assert_eq!(config.tier_price(0), 0.05);
        assert_eq!(config.tier_price(4), 2.5);
        assert_eq!(config.tier_price(9), 8.0);
        assert!(toml_section("price_jitter = 1.0").problem().is_some());
        assert!(toml_section("buy_price_share = 0").problem().is_some());
        assert!(toml_section("refresh_ms = 0").problem().is_some());
        let zero = super::tests::config(vec![item("IngotT2", None, 0, 0)]);
        assert!(zero.problem().is_some());
        let free = super::tests::config(vec![item("IngotT2", Some(0.0), 5, 0)]);
        assert!(free.problem().is_some());
    }

    #[test]
    fn only_tradable_items_are_listed_at_each_settlement() {
        let items = catalog();
        assert_eq!(
            items.len(),
            2,
            "a bound item and one without a category are left out"
        );
        let config = config(vec![
            item("ingott2", Some(0.4), 50, 20),
            item("WoodT4", None, 10, 0),
            item("FluxT3", None, 10, 0),
            item("Nothing", None, 10, 0),
        ]);
        let (listings, skipped) = listings(&config, &items, &[TOWN, OTHER_TOWN]);
        assert_eq!(skipped.len(), 2);
        assert!(skipped[0].starts_with("FluxT3"));
        // Iron ingots: a sell and a buy order at each town; wyrdwood: a sell order at each.
        assert_eq!(listings.len(), 6);
        let ingot_sell = &listings[0];
        assert_eq!(
            (
                ingot_sell.kind,
                ingot_sell.outpost,
                ingot_sell.price,
                ingot_sell.quantity
            ),
            (OrderKind::Sell, TOWN, 40, 50)
        );
        assert_eq!(ingot_sell.item.item_id, "IngotT2");
        assert_eq!(ingot_sell.item.category, "Resources");
        let ingot_buy = &listings[1];
        assert_eq!(
            (ingot_buy.kind, ingot_buy.price, ingot_buy.quantity),
            (OrderKind::Buy, 24, 20)
        );
        let wood = &listings[4];
        assert_eq!(
            (wood.item.item_id.as_str(), wood.price),
            ("WoodT4", 250),
            "tier 4 price"
        );
        let mut only_one = config.clone();
        only_one.settlements = vec![OTHER_TOWN];
        assert!(
            super::listings(&only_one, &items, &[TOWN, OTHER_TOWN])
                .0
                .iter()
                .all(|l| l.outpost == OTHER_TOWN)
        );
    }

    #[test]
    fn a_price_moves_by_at_most_the_jitter() {
        let low = Uuid::from_bytes([0; 16]);
        let high = Uuid::from_bytes([0xff; 16]);
        assert_eq!(jittered(1_000, 0.1, low), 900);
        assert_eq!(jittered(1_000, 0.1, high), 1_100);
        assert_eq!(jittered(1_000, 0.0, high), 1_000);
        assert_eq!(jittered(1, 0.5, low), 1, "never below 1");
        for _ in 0..100 {
            let price = jittered(1_000, 0.1, Uuid::new_v4());
            assert!((900..=1_100).contains(&price), "{price}");
        }
    }

    #[test]
    fn a_listing_is_posted_fresh_when_it_runs_low() {
        let market = Uuid::new_v4();
        let player = Uuid::new_v4();
        let config = config(vec![
            item("IngotT2", Some(1.0), 100, 0),
            item("WoodT4", Some(1.0), 10, 0),
        ]);
        let (listings, _) = listings(&config, &catalog(), &[TOWN]);
        let (ingots, wood) = (&listings[0], &listings[1]);
        // Nothing posted yet: both are posted.
        let first = restock(&config, &listings, &[], market, NOW_MS);
        assert!(first.cancel.is_empty());
        assert_eq!(first.post.len(), 2);
        let posted = &first.post[0];
        assert_eq!(
            (posted.creator, posted.outpost, posted.quantity),
            (market, TOWN, 100)
        );
        assert_eq!(posted.expires_ms, NOW_MS + 7 * MS_PER_DAY);
        assert!((90..=110).contains(&posted.price));
        // Ingots half sold: kept. Wood down to 4 of 10: canceled and posted fresh.
        let half = order(ingots, 50, OrderStatus::Available, market);
        let low = order(wood, 4, OrderStatus::Available, market);
        let next = restock(
            &config,
            &listings,
            &[half.clone(), low.clone()],
            market,
            NOW_MS,
        );
        assert_eq!(next.cancel, vec![low.id]);
        assert_eq!(next.post.len(), 1);
        assert_eq!(next.post[0].item.item_id, "WoodT4");
        // A sold-out order waiting for its proceeds counts for nothing; a player's order neither.
        let sold = order(wood, 0, OrderStatus::Completed, market);
        let players = order(wood, 10, OrderStatus::Available, player);
        let again = restock(
            &config,
            &listings,
            &[half.clone(), sold, players],
            market,
            NOW_MS,
        );
        assert!(again.cancel.is_empty());
        assert_eq!(again.post.len(), 1);
        // An item taken off the list: its open orders are canceled.
        let fewer = &listings[..1];
        let dropped = restock(&config, fewer, &[half, low.clone()], market, NOW_MS);
        assert_eq!(dropped.cancel, vec![low.id]);
        assert!(dropped.post.is_empty());
    }
}
