// SPDX-License-Identifier: AGPL-3.0-or-later
//! The shops and NPCs of the design files (`shop_stock` and `npc_spawn`, `content/README.md`):
//! what the design step writes into the design data (`design.json`) for the sims.

use serde::{Deserialize, Serialize};

/// The stock of one shop (`shops/stock/<shop id>.toml`): what it sells, to whom, and how its
/// stock changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShopStock {
    /// Who sees and buys the stock.
    pub visible_to: StockVisibility,
    /// When the items on sale change, and rolled items roll again.
    pub rotation: StockRotation,
    /// The items on sale in each period of a rotating stock; 0 for every item. A fixed stock
    /// sells every item.
    pub count: usize,
    /// Mixed into each period's pick and rolls: another seed gives other periods.
    pub seed: u32,
    /// For tests: a short week and day in place of the game's resets, for the rotation and the
    /// daily and weekly limits; `None` in play.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_clock: Option<TestClock>,
    /// The items, in file order.
    pub items: Vec<StockItem>,
}

/// A short week and day for tests ([`ShopStock::test_clock`]): each starts at a whole multiple
/// of its length since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestClock {
    /// Minutes per week.
    pub week_minutes: u32,
    /// Minutes per day.
    pub day_minutes: u32,
}

/// Who sees and buys a shop's stock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StockVisibility {
    /// Every player.
    Everyone,
    /// Only game masters (for tests); the others see the shop's own list.
    GameMasters,
}

/// When the items on sale of a shop change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StockRotation {
    /// Never: every item is on sale, and rolled items keep one roll.
    Fixed,
    /// At each daily reset.
    Daily,
    /// At each weekly reset.
    Weekly,
}

/// One item of a shop's stock: an item, (with `roll`) an item made for each period, or (with
/// `one_of`) an item picked for each period.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StockItem {
    /// The item's id (`ItemID`); for a rolled or picked item, the listing's name, which its
    /// purchases are kept under.
    pub item: String,
    /// Items per purchase.
    pub quantity: u32,
    /// Coins per purchase, in whole coins.
    pub price: u64,
    /// How often one player may buy it.
    pub limit: StockLimit,
    /// For a rolled item: how each period's item is made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roll: Option<StockRoll>,
    /// For a picked item: the items each period's one is picked from; else empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub one_of: Vec<StockPick>,
    /// The chance, in percent, that a period has it on sale; `None` for every period.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chance_percent: Option<u32>,
}

/// One of the items a picked stock item ([`StockItem::one_of`]) is picked from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StockPick {
    /// The item's id (`ItemID`).
    pub item: String,
    /// Its share of the picks: an item of weight 3 comes three times as often as one of weight 1.
    pub weight: u32,
}

/// How a rolled stock item is made for each period: one of its base items, at a gear score, with
/// perks drawn from the base item's own perk buckets. Every player sees the same item in one
/// period.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StockRoll {
    /// The base items (`ItemID`) the period's item is picked from.
    pub bases: Vec<String>,
    /// Its gear score.
    pub gear_score: u32,
    /// How many of the base item's perk slots are filled (its fixed perks count), drawn from its
    /// perk buckets whatever their chance; at most 5.
    pub perks: u32,
    /// Whether it binds to the buyer.
    pub bind_on_pickup: bool,
}

/// How often one player may buy a stock item. Each player's purchases count on their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum StockLimit {
    /// As often as the player likes.
    Repeatable,
    /// Once per `cooldown_minutes` minutes from that player's purchase.
    Timed {
        /// Minutes from a purchase until the player may buy it again.
        cooldown_minutes: u32,
    },
    /// Once between two daily resets.
    Daily,
    /// Once between two weekly resets.
    Weekly,
    /// Once, ever.
    Once,
}

/// An NPC the sims place (`npcs/spawns/<map>/<id>.toml`): a look of the NPC variation table at
/// a place of its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NpcSpawn {
    /// The `VariantID` of its row of the NPC variation table (`npc_look`): model, name, NPC row
    /// and with it the conversation and shop.
    pub look: String,
    /// Where it stands, world meters (x, y, z).
    pub position: [f32; 3],
    /// Its turn about the vertical axis, degrees.
    pub yaw: f32,
}
