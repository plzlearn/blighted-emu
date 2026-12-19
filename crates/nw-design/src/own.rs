// SPDX-License-Identifier: AGPL-3.0-or-later
//! The shops and NPCs of our own: `shop_stock` files (what a shop sells, and how its stock
//! changes) and `npc_spawn` files (an NPC look placed on a level). They read into
//! [`nw_world::own_content`] for the design data; their references are checked against the
//! merged client tables, so a shop or look of a design file counts as much as a client one.

use nw_content::Tables;
use nw_content::starter::housing_item_rows;
use nw_world::own_content::{
    NpcSpawn, ShopStock, StockItem, StockLimit, StockPick, StockRoll, StockRotation,
    StockVisibility, TestClock,
};
use nw_world::script::DesignData;

use crate::error::{DesignError, Problem};
use crate::file::{Action, DesignFile, DesignSet, Kind, NPC_VARIATION_TABLE};
use crate::schema::position_of;

/// `visible_to` names in files.
pub(crate) const VISIBILITIES: [&str; 2] = ["everyone", "game_masters"];
/// `rotation` names in files.
pub(crate) const ROTATIONS: [&str; 3] = ["fixed", "daily", "weekly"];
/// `limit` names in files.
pub(crate) const LIMITS: [&str; 5] = ["repeatable", "timed", "daily", "weekly", "once"];
/// The `[[items]]` of a shop stock.
pub(crate) const ITEMS: &str = "items";
/// Most items a stock may list.
const MAX_ITEMS: usize = 1000;
/// Most items per purchase.
const MAX_QUANTITY: i64 = 10_000;
/// Highest price, in whole coins (more than any wallet holds).
const MAX_PRICE: i64 = 1_000_000_000;
/// Longest cooldown, in minutes (a year).
const MAX_COOLDOWN_MINUTES: i64 = 525_600;
/// Longest test week or day, in minutes (a week).
const MAX_TEST_MINUTES: i64 = 10_080;
/// Most base items of a rolled item.
const MAX_BASES: usize = 100;
/// Most items a picked item is picked from.
const MAX_PICKS: usize = 500;
/// Highest weight of an item of `one_of`.
const MAX_WEIGHT: i64 = 1_000;
/// Highest gear score of a rolled item.
const MAX_GEAR_SCORE: i64 = 1_000;
/// Most perk slots of an item.
const MAX_PERKS: i64 = 5;
/// The keys of one stock item.
const ITEM_KEYS: [&str; 13] = [
    "item",
    "roll",
    "pick",
    "one_of",
    "chance_percent",
    "bases",
    "gear_score",
    "perks",
    "bind_on_pickup",
    "quantity",
    "price",
    "limit",
    "cooldown_minutes",
];
/// The keys only a rolled item has.
const ROLL_KEYS: [&str; 4] = ["bases", "gear_score", "perks", "bind_on_pickup"];

fn problem(text: impl Into<String>) -> Problem {
    Problem::Content(text.into())
}

/// A whole number of `table`'s `key` in `min..=max`; `default` when it is not set.
fn number(
    table: &toml::Table,
    key: &str,
    min: i64,
    max: i64,
    default: Option<i64>,
) -> Result<i64, Problem> {
    match table.get(key) {
        None => default.ok_or_else(|| problem(format!("`{key}` is missing"))),
        Some(value) => match value.as_integer() {
            Some(number) if (min..=max).contains(&number) => Ok(number),
            _ => Err(problem(format!(
                "`{key}` must be a whole number from {min} to {max}"
            ))),
        },
    }
}

/// The text of `table`'s `key`, which must be one of `names`; `default` when it is not set.
fn choice<'a>(
    table: &'a toml::Table,
    key: &str,
    names: &[&'static str],
    default: Option<&'static str>,
) -> Result<&'a str, Problem> {
    match table.get(key) {
        None => default.ok_or_else(|| problem(format!("`{key}` is missing"))),
        Some(value) => value
            .as_str()
            .filter(|text| names.contains(text))
            .ok_or_else(|| problem(format!("`{key}` must be one of {}", names.join(", ")))),
    }
}

/// The stock of a `shop_stock` file.
pub(crate) fn stock_of(file: &DesignFile) -> Result<ShopStock, Problem> {
    let fields = &file.fields;
    let visible_to = match choice(fields, "visible_to", &VISIBILITIES, Some("everyone"))? {
        "game_masters" => StockVisibility::GameMasters,
        _ => StockVisibility::Everyone,
    };
    let rotation = match choice(fields, "rotation", &ROTATIONS, None)? {
        "fixed" => StockRotation::Fixed,
        "daily" => StockRotation::Daily,
        _ => StockRotation::Weekly,
    };
    let list = fields
        .get(ITEMS)
        .and_then(toml::Value::as_array)
        .filter(|list| !list.is_empty())
        .ok_or_else(|| problem("`[[items]]` must list at least one item"))?;
    if list.len() > MAX_ITEMS {
        return Err(problem(format!("at most {MAX_ITEMS} items")));
    }
    let items = list
        .iter()
        .enumerate()
        .map(|(index, value)| {
            item_of(value).map_err(|error| problem(format!("item {}: {error}", index + 1)))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if rotation == StockRotation::Fixed && items.iter().any(|item| item.chance_percent.is_some()) {
        return Err(problem(
            "a fixed stock never changes: `chance_percent` needs a daily or weekly one",
        ));
    }
    let mut names = std::collections::BTreeSet::new();
    if let Some(name) = items
        .iter()
        .map(|item| item.item.to_ascii_lowercase())
        .find(|name| !names.insert(name.clone()))
    {
        return Err(problem(format!(
            "`{name}` is listed twice: each item or roll is listed once"
        )));
    }
    let count = if rotation == StockRotation::Fixed {
        if fields.contains_key("count") {
            return Err(problem("a fixed stock sells every item: leave out `count`"));
        }
        items.len()
    } else if fields.contains_key("count") {
        let most = i64::try_from(items.len()).unwrap_or(i64::MAX);
        let count = number(fields, "count", 1, most, None).map_err(|_| {
            problem(format!(
                "`count`, the items on sale per period, must be from 1 to {most}"
            ))
        })?;
        usize::try_from(count).unwrap_or_default()
    } else {
        0
    };
    let seed = number(fields, "seed", 0, i64::from(u32::MAX), Some(0))?;
    let test_clock = match fields.get("test_clock") {
        None => None,
        Some(value) => {
            let table = value.as_table().ok_or_else(|| {
                problem("`test_clock` must be { week_minutes = ..., day_minutes = ... }")
            })?;
            if let Some(key) = table
                .keys()
                .find(|key| !["week_minutes", "day_minutes"].contains(&key.as_str()))
            {
                return Err(problem(format!("`test_clock`: unknown key `{key}`")));
            }
            let minutes = |key| {
                number(table, key, 1, MAX_TEST_MINUTES, None)
                    .map(|minutes| u32::try_from(minutes).unwrap_or(1))
                    .map_err(|error| problem(format!("`test_clock`: {error}")))
            };
            Some(TestClock {
                week_minutes: minutes("week_minutes")?,
                day_minutes: minutes("day_minutes")?,
            })
        }
    };
    Ok(ShopStock {
        visible_to,
        rotation,
        count,
        seed: u32::try_from(seed).unwrap_or_default(),
        test_clock,
        items,
    })
}

fn item_of(value: &toml::Value) -> Result<StockItem, Problem> {
    let table = value.as_table().ok_or_else(|| problem("not a table"))?;
    if let Some(key) = table.keys().find(|key| !ITEM_KEYS.contains(&key.as_str())) {
        return Err(problem(format!("unknown key `{key}`")));
    }
    let text = |key: &str| {
        table
            .get(key)
            .map(|value| {
                value
                    .as_str()
                    .filter(|text| !text.trim().is_empty())
                    .ok_or_else(|| problem(format!("`{key}` must be text")))
            })
            .transpose()
    };
    let refuse =
        |keys: &[&str], reason: &str| match keys.iter().find(|key| table.contains_key(**key)) {
            Some(key) => Err(problem(format!("`{key}` is only for {reason}"))),
            None => Ok(()),
        };
    if !table.contains_key("roll") && (table.contains_key("item") || table.contains_key("pick")) {
        refuse(&ROLL_KEYS, "a rolled item (`roll`)")?;
    }
    if !table.contains_key("pick") {
        refuse(&["one_of"], "a picked item (`pick`)")?;
    }
    let (item, roll, one_of) = match (text("item")?, text("roll")?, text("pick")?) {
        (Some(item), None, None) => (item, None, Vec::new()),
        (None, Some(name), None) => (name, Some(roll_of(table)?), Vec::new()),
        (None, None, Some(name)) => {
            let items = picks_of(table)?;
            (name, None, items)
        }
        (None, None, None) => {
            return Err(problem(
                "`item` (the item id), `roll` (a rolled item's name) or `pick` (a picked item's name) is missing",
            ));
        }
        _ => {
            return Err(problem(
                "give `item` (an item), `roll` (a rolled item's name) or `pick` (a picked item's name), not both",
            ));
        }
    };
    let chance_percent = table
        .contains_key("chance_percent")
        .then(|| number(table, "chance_percent", 1, 100, None))
        .transpose()?
        .map(|chance| u32::try_from(chance).unwrap_or(100));
    let quantity = number(table, "quantity", 1, MAX_QUANTITY, Some(1))?;
    if roll.is_some() && quantity != 1 {
        return Err(problem(
            "a rolled item is sold one at a time: leave out `quantity`",
        ));
    }
    let price = number(table, "price", 0, MAX_PRICE, None)?;
    let limit = match choice(table, "limit", &LIMITS, Some("repeatable"))? {
        "timed" => StockLimit::Timed {
            cooldown_minutes: u32::try_from(number(
                table,
                "cooldown_minutes",
                1,
                MAX_COOLDOWN_MINUTES,
                None,
            )?)
            .unwrap_or_default(),
        },
        other => {
            if table.contains_key("cooldown_minutes") {
                return Err(problem(
                    "`cooldown_minutes` is only for `limit = \"timed\"`",
                ));
            }
            match other {
                "once" => StockLimit::Once,
                "daily" => StockLimit::Daily,
                "weekly" => StockLimit::Weekly,
                _ => StockLimit::Repeatable,
            }
        }
    };
    Ok(StockItem {
        item: item.to_owned(),
        quantity: u32::try_from(quantity).unwrap_or(1),
        price: u64::try_from(price).unwrap_or_default(),
        limit,
        roll,
        one_of,
        chance_percent,
    })
}

/// The `one_of` of a picked item: item ids (weight 1) and `{ item, weight }` tables.
fn picks_of(table: &toml::Table) -> Result<Vec<StockPick>, Problem> {
    let bad = || {
        problem(format!(
            "a picked item needs `one_of`, a list of 1 to {MAX_PICKS} item ids or {{ item = \"...\", weight = ... }}"
        ))
    };
    let list = table
        .get("one_of")
        .and_then(toml::Value::as_array)
        .filter(|list| !list.is_empty() && list.len() <= MAX_PICKS)
        .ok_or_else(bad)?;
    let mut names = std::collections::BTreeSet::new();
    list.iter()
        .map(|value| {
            let (item, weight) = match value {
                toml::Value::Table(pick) => {
                    if let Some(key) = pick
                        .keys()
                        .find(|key| !["item", "weight"].contains(&key.as_str()))
                    {
                        return Err(problem(format!("`one_of`: unknown key `{key}`")));
                    }
                    let weight = number(pick, "weight", 1, MAX_WEIGHT, Some(1))
                        .map_err(|error| problem(format!("`one_of`: {error}")))?;
                    (pick.get("item").and_then(toml::Value::as_str), weight)
                }
                value => (value.as_str(), 1),
            };
            let item = item
                .filter(|item| !item.trim().is_empty())
                .ok_or_else(bad)?;
            if !names.insert(item.to_ascii_lowercase()) {
                return Err(problem(format!("`one_of` lists `{item}` twice")));
            }
            Ok(StockPick {
                item: item.to_owned(),
                weight: u32::try_from(weight).unwrap_or(1),
            })
        })
        .collect()
}

/// The list of 1 to `most` item ids under `table`'s `key`; `None` when it is no such list.
fn ids_of(table: &toml::Table, key: &str, most: usize) -> Option<Vec<String>> {
    table
        .get(key)
        .and_then(toml::Value::as_array)
        .filter(|ids| !ids.is_empty() && ids.len() <= most)?
        .iter()
        .map(|id| {
            id.as_str()
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned)
        })
        .collect()
}

/// The roll of a rolled stock item: its `bases`, `gear_score`, `perks` and `bind_on_pickup`.
fn roll_of(table: &toml::Table) -> Result<StockRoll, Problem> {
    let bases = ids_of(table, "bases", MAX_BASES).ok_or_else(|| {
        problem(format!(
            "a rolled item needs `bases`, a list of 1 to {MAX_BASES} item ids"
        ))
    })?;
    let gear_score = number(table, "gear_score", 1, MAX_GEAR_SCORE, None)?;
    let perks = number(table, "perks", 0, MAX_PERKS, None)?;
    let bind_on_pickup = match table.get("bind_on_pickup") {
        None => false,
        Some(toml::Value::Boolean(bind)) => *bind,
        Some(_) => return Err(problem("`bind_on_pickup` must be true or false")),
    };
    Ok(StockRoll {
        bases,
        gear_score: u32::try_from(gear_score).unwrap_or_default(),
        perks: u32::try_from(perks).unwrap_or_default(),
        bind_on_pickup,
    })
}

/// The spawn of an `npc_spawn` file.
pub(crate) fn spawn_of(file: &DesignFile) -> Result<NpcSpawn, Problem> {
    let fields = &file.fields;
    let look = fields
        .get("look")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| problem("`look` (an NPC look id) is missing"))?;
    let position = fields
        .get("position")
        .and_then(position_of)
        .ok_or_else(|| problem("`position` must be [x, y, z] in meters"))?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let yaw = match fields.get("yaw") {
        None => 0.0,
        Some(toml::Value::Float(degrees)) if degrees.is_finite() => *degrees as f32,
        Some(toml::Value::Integer(degrees)) => *degrees as f32,
        Some(_) => return Err(problem("`yaw` must be a number of degrees")),
    };
    Ok(NpcSpawn {
        look: look.to_owned(),
        position,
        yaw,
    })
}

/// The schema check of the own kinds of this module.
pub(crate) fn check_own(file: &DesignFile, errors: &mut Vec<DesignError>) {
    let result = match file.kind {
        Kind::ShopStock => stock_of(file).map(drop),
        Kind::NpcSpawn => spawn_of(file).map(drop),
        _ => Ok(()),
    };
    if let Err(problem) = result {
        errors.push(DesignError::file(&file.path, problem));
    }
}

/// Checks the references of the shops and NPCs against the merged `tables`: a stock's shop and
/// items, a spawn's look, a look's NPC row and an NPC row's shop.
pub fn check_content(set: &DesignSet, tables: &Tables) -> Vec<DesignError> {
    let shop = |id: &str| {
        has(
            tables
                .shop_data
                .iter()
                .flat_map(|t| &t.rows)
                .map(|r| r.shop_id.as_str()),
            id,
        )
    };
    let item = |id: &str| {
        has(
            tables
                .master_item_definitions
                .iter()
                .flat_map(|t| &t.rows)
                .map(|r| r.item_id.as_str()),
            id,
        ) || housing_item_rows(tables).any(|row| {
            row.house_item_id
                .as_deref()
                .is_some_and(|known| known.eq_ignore_ascii_case(id))
        })
    };
    let look = |id: &str| {
        has(
            tables
                .variation_data
                .iter()
                .filter(|t| t.unique_id.eq_ignore_ascii_case(NPC_VARIATION_TABLE))
                .flat_map(|t| &t.rows)
                .filter_map(|r| r.variant_id.as_deref()),
            id,
        )
    };
    let npc = |id: &str| {
        has(
            tables
                .npc_data
                .iter()
                .flat_map(|t| &t.rows)
                .map(|r| r.npc_id.as_str()),
            id,
        )
    };
    let mut errors = Vec::new();
    let mut missing = |file: &DesignFile, field: &str, what: &str, id: &str| {
        errors.push(DesignError::field(
            &file.path,
            field,
            problem(format!(
                "no {what} `{id}` in the client data or the design files"
            )),
        ));
    };
    for file in set
        .files
        .iter()
        .filter(|file| file.action != Action::Disable)
    {
        let text = |key: &str| file.fields.get(key).and_then(toml::Value::as_str);
        match file.kind {
            Kind::ShopStock => {
                if !shop(&file.id) {
                    missing(file, "id", "shop", &file.id);
                }
                if let Ok(stock) = stock_of(file) {
                    for entry in &stock.items {
                        match &entry.roll {
                            None if !entry.one_of.is_empty() => {
                                for pick in entry.one_of.iter().filter(|pick| !item(&pick.item)) {
                                    missing(file, ITEMS, "item", &pick.item);
                                }
                            }
                            None if !item(&entry.item) => {
                                missing(file, ITEMS, "item", &entry.item);
                            }
                            None => {}
                            Some(roll) => {
                                for base in roll.bases.iter().filter(|base| !item(base)) {
                                    missing(file, ITEMS, "item", base);
                                }
                            }
                        }
                    }
                }
            }
            Kind::NpcSpawn => {
                if let Some(id) = text("look").filter(|id| !look(id)) {
                    missing(file, "look", "NPC look", id);
                }
            }
            Kind::NpcLook => {
                if let Some(id) = text("npc_id").filter(|id| !npc(id)) {
                    missing(file, "npc_id", "NPC", id);
                }
            }
            Kind::Npc => {
                if let Some(id) = text("shop_id").filter(|id| !shop(id)) {
                    missing(file, "shop_id", "shop", id);
                }
            }
            _ => {}
        }
    }
    errors
}

/// True when `ids` holds `id` (any case: the client finds records by the crc32 of the
/// lower-case id).
fn has<'a>(mut ids: impl Iterator<Item = &'a str>, id: &str) -> bool {
    ids.any(|known| known.eq_ignore_ascii_case(id))
}

/// Adds the shop stocks and NPC spawns of `set` to `data`; files that do not read are left out
/// (the check reports them).
pub(crate) fn add_own_content(set: &DesignSet, data: &mut DesignData) {
    for file in set.files.iter().filter(|file| file.action == Action::Add) {
        match file.kind {
            Kind::ShopStock => {
                if let Ok(stock) = stock_of(file) {
                    data.shops.insert(file.id.clone(), stock);
                }
            }
            Kind::NpcSpawn => {
                if let (Some(map), Ok(spawn)) = (&file.map, spawn_of(file)) {
                    data.levels
                        .entry(map.clone())
                        .or_default()
                        .npc_spawns
                        .insert(file.id.clone(), spawn);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nw_content::generated::{MasterItemDefinitions, NPCData, ShopData, VariationData};
    use nw_content::table::Table;

    use super::*;
    use crate::load::parse_file;
    use crate::rows::apply_tables;
    use crate::schema::check_schema;

    const STOCK: &str = r#"schema = 1
kind = "shop_stock"
action = "add"
id = "NP_LiveShop"
visible_to = "game_masters"
rotation = "weekly"
count = 2
seed = 7

[[items]]
item = "Item_A"
price = 100

[[items]]
item = "Item_B"
quantity = 5
price = 2500
limit = "timed"
cooldown_minutes = 1440

[[items]]
item = "Item_C"
price = 10000
limit = "once"
"#;

    const SPAWN: &str = r#"schema = 1
kind = "npc_spawn"
action = "add"
id = "np_vendor"
map = "lv"
look = "NP_Look"
position = [1.0, 2.0, 3]
yaw = 90
"#;

    fn file(text: &str, path: &str) -> DesignFile {
        parse_file(text, Path::new(path)).expect("design file")
    }

    fn set(files: &[(&str, &str)]) -> DesignSet {
        DesignSet {
            files: files.iter().map(|(text, path)| file(text, path)).collect(),
        }
    }

    fn problems(text: &str, path: &str) -> Vec<String> {
        check_schema(&set(&[(text, path)]))
            .into_iter()
            .map(|error| error.to_string())
            .collect()
    }

    #[test]
    fn a_stock_reads_its_rotation_and_items_with_their_limits() {
        let stock = stock_of(&file(STOCK, "shops/stock/NP_LiveShop.toml")).expect("stock");
        assert_eq!(stock.visible_to, StockVisibility::GameMasters);
        assert_eq!(stock.rotation, StockRotation::Weekly);
        assert_eq!((stock.count, stock.seed), (2, 7));
        assert_eq!(stock.items.len(), 3);
        assert_eq!(stock.items[0].quantity, 1);
        assert_eq!(stock.items[0].limit, StockLimit::Repeatable);
        assert_eq!(
            stock.items[1].limit,
            StockLimit::Timed {
                cooldown_minutes: 1440
            }
        );
        assert_eq!(stock.items[2].limit, StockLimit::Once);
        assert!(problems(STOCK, "shops/stock/NP_LiveShop.toml").is_empty());
    }

    #[test]
    fn bad_stocks_are_refused_with_their_reason() {
        let cases = [
            ("count = 2", "count = 4", "`count`"),
            (
                "rotation = \"weekly\"",
                "rotation = \"hourly\"",
                "`rotation`",
            ),
            (
                "rotation = \"weekly\"\ncount = 2",
                "rotation = \"fixed\"\ncount = 2",
                "fixed",
            ),
            (
                "limit = \"once\"",
                "limit = \"once\"\ncooldown_minutes = 5",
                "only for",
            ),
            (
                "cooldown_minutes = 1440",
                "",
                "item 2: `cooldown_minutes` is missing",
            ),
            ("price = 100", "price = -1", "item 1: `price`"),
            (
                "item = \"Item_A\"",
                "item = \"Item_A\"\ncolor = 1",
                "unknown key `color`",
            ),
        ];
        for (from, to, expected) in cases {
            let text = STOCK.replacen(from, to, 1);
            let found = problems(&text, "shops/stock/NP_LiveShop.toml");
            assert!(
                found.iter().any(|problem| problem.contains(expected)),
                "{to}: {found:?}"
            );
        }
    }

    const ROLLED: &str = r#"schema = 1
kind = "shop_stock"
action = "add"
id = "NP_LiveShop"
rotation = "weekly"
test_clock = { week_minutes = 20, day_minutes = 5 }

[[items]]
roll = "LightHead"
bases = ["Item_A", "Item_B"]
gear_score = 700
perks = 5
bind_on_pickup = true
price = 25000
limit = "weekly"

[[items]]
item = "Item_C"
quantity = 3
price = 10000
limit = "daily"
"#;

    #[test]
    fn a_stock_reads_rolled_items_reset_limits_and_its_test_clock() {
        let stock = stock_of(&file(ROLLED, "shops/stock/NP_LiveShop.toml")).expect("stock");
        assert_eq!(stock.count, 0, "no count: every item, every week");
        assert_eq!(
            stock.test_clock,
            Some(TestClock {
                week_minutes: 20,
                day_minutes: 5
            })
        );
        let rolled = &stock.items[0];
        assert_eq!(
            (rolled.item.as_str(), rolled.limit),
            ("LightHead", StockLimit::Weekly)
        );
        assert_eq!(
            rolled.roll,
            Some(StockRoll {
                bases: vec!["Item_A".to_owned(), "Item_B".to_owned()],
                gear_score: 700,
                perks: 5,
                bind_on_pickup: true,
            })
        );
        assert_eq!(stock.items[1].limit, StockLimit::Daily);
        assert_eq!(stock.items[1].roll, None);
        assert!(problems(ROLLED, "shops/stock/NP_LiveShop.toml").is_empty());
        let mut tables = client_tables();
        let design = set(&[
            (SHOP, "shops/NP_LiveShop.toml"),
            (ROLLED, "shops/stock/NP_LiveShop.toml"),
        ]);
        assert_eq!(apply_tables(&design, &mut tables), Vec::new());
        assert_eq!(check_content(&design, &tables), Vec::new());
        let missing = set(&[
            (SHOP, "shops/NP_LiveShop.toml"),
            (
                ROLLED.replace("\"Item_B\"]", "\"Item_Q\"]").as_str(),
                "shops/stock/NP_LiveShop.toml",
            ),
        ]);
        let mut tables = client_tables();
        assert_eq!(apply_tables(&missing, &mut tables), Vec::new());
        let found = check_content(&missing, &tables);
        assert!(found[0].to_string().contains("item `Item_Q`"), "{found:?}");
    }

    #[test]
    fn a_stock_reads_an_item_that_is_only_sometimes_there() {
        let picked = ROLLED.replacen(
            "item = \"Item_C\"",
            "pick = \"Rare\"\none_of = [\"Item_B\", { item = \"Item_C\", weight = 3 }]\nchance_percent = 10",
            1,
        );
        let stock = stock_of(&file(&picked, "shops/stock/NP_LiveShop.toml")).expect("stock");
        let rare = &stock.items[1];
        assert_eq!(rare.item, "Rare");
        let picks: Vec<_> = rare
            .one_of
            .iter()
            .map(|pick| (pick.item.as_str(), pick.weight))
            .collect();
        assert_eq!(picks, [("Item_B", 1), ("Item_C", 3)]);
        assert_eq!(rare.chance_percent, Some(10));
        assert_eq!(stock.items[0].chance_percent, None);
        for (from, to, expected) in [
            (
                "chance_percent = 10",
                "chance_percent = 0",
                "`chance_percent`",
            ),
            (
                "one_of = [\"Item_B\", { item = \"Item_C\", weight = 3 }]",
                "",
                "`one_of`",
            ),
            (
                "pick = \"Rare\"",
                "item = \"Item_C\"",
                "only for a picked item",
            ),
            (
                "pick = \"Rare\"",
                "pick = \"Rare\"\nperks = 2",
                "only for a rolled item",
            ),
            ("weight = 3", "weight = 0", "`weight`"),
            ("weight = 3", "wieght = 3", "unknown key"),
            ("[\"Item_B\", {", "[\"item_c\", {", "twice"),
            (
                "rotation = \"weekly\"",
                "rotation = \"fixed\"",
                "never changes",
            ),
        ] {
            let found = problems(
                &picked.replacen(from, to, 1),
                "shops/stock/NP_LiveShop.toml",
            );
            assert!(
                found.iter().any(|problem| problem.contains(expected)),
                "{to}: {found:?}"
            );
        }
        let design = set(&[
            (SHOP, "shops/NP_LiveShop.toml"),
            (
                picked
                    .replace("\"Item_C\", weight", "\"Item_Q\", weight")
                    .as_str(),
                "shops/stock/NP_LiveShop.toml",
            ),
        ]);
        let mut tables = client_tables();
        assert_eq!(apply_tables(&design, &mut tables), Vec::new());
        let found = check_content(&design, &tables);
        assert!(found[0].to_string().contains("item `Item_Q`"), "{found:?}");
    }

    #[test]
    fn bad_rolled_items_are_refused_with_their_reason() {
        let cases = [
            (
                "roll = \"LightHead\"",
                "roll = \"LightHead\"\nitem = \"Item_A\"",
                "not both",
            ),
            (
                "roll = \"LightHead\"",
                "roll = \"LightHead\"\nquantity = 2",
                "one at a time",
            ),
            ("perks = 5", "perks = 6", "`perks`"),
            ("gear_score = 700", "", "`gear_score` is missing"),
            ("bases = [\"Item_A\", \"Item_B\"]", "bases = []", "`bases`"),
            (
                "bind_on_pickup = true",
                "bind_on_pickup = 1",
                "true or false",
            ),
            (
                "item = \"Item_C\"",
                "item = \"Item_C\"\nperks = 2",
                "only for a rolled item",
            ),
            ("item = \"Item_C\"", "item = \"lighthead\"", "listed twice"),
            ("day_minutes = 5", "day_minutes = 0", "`test_clock`"),
            ("limit = \"daily\"", "limit = \"hourly\"", "`limit`"),
        ];
        for (from, to, expected) in cases {
            let text = ROLLED.replacen(from, to, 1);
            let found = problems(&text, "shops/stock/NP_LiveShop.toml");
            assert!(
                found.iter().any(|problem| problem.contains(expected)),
                "{to}: {found:?}"
            );
        }
    }

    #[test]
    fn a_spawn_reads_its_look_place_and_turn() {
        let spawn = spawn_of(&file(SPAWN, "npcs/spawns/lv/np_vendor.toml")).expect("spawn");
        assert_eq!(spawn.look, "NP_Look");
        assert_eq!(spawn.position, [1.0, 2.0, 3.0]);
        assert!((spawn.yaw - 90.0).abs() < f32::EPSILON);
        assert!(problems(SPAWN, "npcs/spawns/lv/np_vendor.toml").is_empty());
        let no_map = SPAWN.replace("map = \"lv\"\n", "");
        assert!(!problems(&no_map, "npcs/spawns/np_vendor.toml").is_empty());
    }

    fn row<T: serde::de::DeserializeOwned>(json: serde_json::Value) -> T {
        serde_json::from_value(json).expect("row")
    }

    fn client_tables() -> Tables {
        let mut tables = Tables::default();
        tables.variation_data.push(Table {
            source_path: "variations_gatherables.datasheet".to_owned(),
            unique_id: "Gatherable".to_owned(),
            rows: vec![row(serde_json::json!({ "variant_id": "Tree" }))],
        });
        tables.variation_data.push(Table {
            source_path: "variations_npcs.datasheet".to_owned(),
            unique_id: NPC_VARIATION_TABLE.to_owned(),
            rows: vec![row::<VariationData>(serde_json::json!({
                "variant_id": "Merchant",
                "npc_id": "NPC_Merchant",
            }))],
        });
        tables.npc_data.push(Table {
            source_path: "npcs.datasheet".to_owned(),
            unique_id: "NPCs".to_owned(),
            rows: vec![row::<NPCData>(serde_json::json!({
                "npc_id": "NPC_Merchant",
                "generic_name": "@merchant",
                "conversation_state_id": {},
            }))],
        });
        tables.shop_data.push(Table {
            source_path: "shops.datasheet".to_owned(),
            unique_id: "Shops".to_owned(),
            rows: vec![row::<ShopData>(serde_json::json!({
                "shop_id": "CatacombsShop",
                "shop_name": "@shop",
                "progression_id": "CatacombsShop",
                "display_progress_panel": true,
            }))],
        });
        tables.master_item_definitions.push(Table {
            source_path: "items.datasheet".to_owned(),
            unique_id: "Items".to_owned(),
            rows: ["Item_A", "Item_B", "Item_C"]
                .into_iter()
                .map(|id| row::<MasterItemDefinitions>(serde_json::json!({ "item_id": id })))
                .collect(),
        });
        tables
    }

    const LOOK: &str = r#"schema = 1
kind = "npc_look"
action = "add"
id = "NP_Look"
base = "Merchant"
npc_id = "NPC_NP"
"#;

    const NPC: &str = r#"schema = 1
kind = "npc"
action = "add"
id = "NPC_NP"
base = "NPC_Merchant"
shop_id = "NP_LiveShop"
"#;

    const SHOP: &str = r#"schema = 1
kind = "shop"
action = "add"
id = "NP_LiveShop"
base = "CatacombsShop"
shop_name = "ProjectNP Shop"
"#;

    #[test]
    fn a_shop_npc_chain_merges_with_the_look_at_the_end_of_the_npc_table() {
        let design = set(&[
            (LOOK, "npcs/looks/NP_Look.toml"),
            (NPC, "npcs/types/NPC_NP.toml"),
            (SHOP, "shops/NP_LiveShop.toml"),
            (STOCK, "shops/stock/NP_LiveShop.toml"),
            (SPAWN, "npcs/spawns/lv/np_vendor.toml"),
        ]);
        assert!(
            check_schema(&design).is_empty(),
            "{:?}",
            check_schema(&design)
        );
        let mut tables = client_tables();
        assert_eq!(apply_tables(&design, &mut tables), Vec::new());
        assert_eq!(check_content(&design, &tables), Vec::new());
        let npc_looks = &tables.variation_data[1].rows;
        assert_eq!(npc_looks.len(), 2, "the look joins the NPC table itself");
        assert_eq!(npc_looks[1].variant_id.as_deref(), Some("NP_Look"));
        assert_eq!(npc_looks[1].npc_id.as_deref(), Some("NPC_NP"));
        assert_eq!(tables.variation_data[0].rows.len(), 1);
        let mut data = DesignData::default();
        add_own_content(&design, &mut data);
        assert_eq!(data.shops["NP_LiveShop"].items.len(), 3);
        assert_eq!(data.levels["lv"].npc_spawns["np_vendor"].look, "NP_Look");
    }

    #[test]
    fn missing_references_are_named() {
        let design = set(&[
            (
                STOCK.replace("Item_B", "Item_Z").as_str(),
                "shops/stock/NP_LiveShop.toml",
            ),
            (SPAWN, "npcs/spawns/lv/np_vendor.toml"),
            (NPC, "npcs/types/NPC_NP.toml"),
        ]);
        let mut tables = client_tables();
        assert_eq!(apply_tables(&design, &mut tables), Vec::new());
        let found: Vec<String> = check_content(&design, &tables)
            .iter()
            .map(ToString::to_string)
            .collect();
        for expected in ["shop `NP_LiveShop`", "item `Item_Z`", "NPC look `NP_Look`"] {
            assert!(
                found.iter().any(|problem| problem.contains(expected)),
                "{expected}: {found:?}"
            );
        }
        assert_eq!(found.len(), 4, "the NPC's shop is missing too: {found:?}");
    }

    #[test]
    fn a_look_cannot_match_a_row_of_another_variation_table() {
        let tree = LOOK.replace("base = \"Merchant\"", "base = \"Tree\"");
        let design = set(&[(&tree, "npcs/looks/NP_Look.toml")]);
        let mut tables = client_tables();
        let errors = apply_tables(&design, &mut tables);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].problem, Problem::UnknownBase);
    }
}
