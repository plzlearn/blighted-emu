// SPDX-License-Identifier: AGPL-3.0-or-later
//! The item catalog: every `MasterItemDefinitions` row of the merged content bundle (the one the
//! servers read, design files included) with its English name, and on request one item's card:
//! its perks, its weapon, armor or consumable row and every field it sets.

use std::collections::{BTreeMap, HashMap, HashSet};

use nw_content::Tables;
use nw_content::bundle::english;
use nw_content::generated::{
    ArmorItemDefinitions, ConsumableItemDefinitions, MasterItemDefinitions, PerkData,
    WeaponItemDefinitions,
};
use nw_content::item_icons::icon_key;
use serde::Serialize;
use serde_json::{Map, Value};

/// The rarity names, by rarity number.
pub const RARITIES: [&str; 5] = ["common", "uncommon", "rare", "epic", "legendary"];
/// Most hits one search returns.
pub const MAX_HITS: usize = 200;

/// One item in a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemSummary {
    /// `ItemID`.
    pub id: String,
    /// English name; the name key when it has no English text; the id when it has no name.
    pub name: String,
    /// `ItemType` (`Weapon`, `Armor`, `Resource`, ...).
    pub item_type: String,
    /// Tier, when set.
    pub tier: Option<i64>,
    /// Rarity, 0 (common) to 4 (legendary): `ForceRarity`, else one per perk slot.
    pub rarity: usize,
    /// Gear score: the override, else `min-max`.
    pub gear_score: Option<String>,
    /// The icon key, when the icons folder has the icon.
    pub icon: Option<String>,
}

/// A perk as a card shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PerkCard {
    /// `PerkID`, or the perk bucket id of a random perk.
    pub id: String,
    /// English name.
    pub name: Option<String>,
    /// English description (with the game's `${...}` value marks).
    pub description: Option<String>,
    /// The icon key, when the icons folder has it.
    pub icon: Option<String>,
    /// True for a perk bucket (a random perk from a list).
    pub random: bool,
}

/// What a search asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemQuery {
    /// Part of the name or id (any case).
    pub text: String,
    /// Only this `ItemType`.
    pub item_type: Option<String>,
    /// Only this tier.
    pub tier: Option<i64>,
    /// Only this rarity.
    pub rarity: Option<usize>,
    /// Hits to skip.
    pub offset: usize,
    /// Hits to return.
    pub limit: usize,
}

/// The catalog.
#[derive(Debug, Default)]
pub struct Catalog {
    items: Vec<ItemSummary>,
    rows: HashMap<String, MasterItemDefinitions>,
    weapons: HashMap<String, WeaponItemDefinitions>,
    armor: HashMap<String, ArmorItemDefinitions>,
    consumables: HashMap<String, ConsumableItemDefinitions>,
    perks: HashMap<String, PerkData>,
    text: HashMap<String, String>,
    icons: HashSet<String>,
}

impl Catalog {
    /// The catalog of `tables`, names from `text`; `icons` are the icon keys the icons folder has.
    pub fn new(tables: &Tables, text: &BTreeMap<String, String>, icons: HashSet<String>) -> Self {
        let mut catalog = Self {
            icons,
            ..Self::default()
        };
        let keyed = |key: &Option<String>| key.as_deref().and_then(|key| english(text, key));
        for row in tables.master_item_definitions.iter().flat_map(|t| &t.rows) {
            if catalog.rows.contains_key(&row.item_id) {
                continue;
            }
            for key in [&row.name, &row.description].into_iter().flatten() {
                if let Some(english) = english(text, key) {
                    catalog.text.insert(key.clone(), english.to_owned());
                }
            }
            let summary = ItemSummary {
                id: row.item_id.clone(),
                name: keyed(&row.name)
                    .map(str::to_owned)
                    .or_else(|| row.name.clone())
                    .unwrap_or_else(|| row.item_id.clone()),
                item_type: row.item_type.clone().unwrap_or_default(),
                tier: row.tier,
                rarity: rarity_of(row),
                gear_score: gear_score_of(row),
                icon: catalog.icon_of(row.icon_path.as_deref()),
            };
            catalog.items.push(summary);
            catalog.rows.insert(row.item_id.clone(), row.clone());
        }
        catalog.items.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.id.cmp(&b.id))
        });
        for row in tables.weapon_item_definitions.iter().flat_map(|t| &t.rows) {
            catalog
                .weapons
                .entry(row.weapon_id.clone())
                .or_insert_with(|| row.clone());
        }
        for row in tables.armor_item_definitions.iter().flat_map(|t| &t.rows) {
            catalog
                .armor
                .entry(row.weapon_id.clone())
                .or_insert_with(|| row.clone());
        }
        for row in tables
            .consumable_item_definitions
            .iter()
            .flat_map(|t| &t.rows)
        {
            catalog
                .consumables
                .entry(row.consumable_id.clone())
                .or_insert_with(|| row.clone());
        }
        for row in tables.perk_data.iter().flat_map(|t| &t.rows) {
            for key in [&row.display_name, &row.description].into_iter().flatten() {
                if let Some(english) = english(text, key) {
                    catalog.text.insert(key.clone(), english.to_owned());
                }
            }
            catalog
                .perks
                .entry(row.perk_id.clone())
                .or_insert_with(|| row.clone());
        }
        catalog
    }

    fn icon_of(&self, path: Option<&str>) -> Option<String> {
        path.and_then(icon_key)
            .filter(|key| self.icons.contains(key))
    }

    fn english(&self, key: &Option<String>) -> Option<String> {
        key.as_ref().and_then(|key| self.text.get(key).cloned())
    }

    /// Items in the catalog.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// True with no item.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Item types with their item counts, by name.
    pub fn types(&self) -> BTreeMap<String, usize> {
        let mut types = BTreeMap::new();
        for item in &self.items {
            *types.entry(item.item_type.clone()).or_insert(0) += 1;
        }
        types
    }

    /// The items that match `query` (by name), and how many match in all.
    pub fn search(&self, query: &ItemQuery) -> (Vec<&ItemSummary>, usize) {
        let text = query.text.trim().to_lowercase();
        let matching: Vec<&ItemSummary> = self
            .items
            .iter()
            .filter(|item| {
                text.is_empty()
                    || item.name.to_lowercase().contains(&text)
                    || item.id.to_lowercase().contains(&text)
            })
            .filter(|item| {
                query
                    .item_type
                    .as_ref()
                    .is_none_or(|kind| *kind == item.item_type)
            })
            .filter(|item| query.tier.is_none_or(|tier| item.tier == Some(tier)))
            .filter(|item| query.rarity.is_none_or(|rarity| item.rarity == rarity))
            .collect();
        let total = matching.len();
        let hits = matching
            .into_iter()
            .skip(query.offset)
            .take(query.limit.min(MAX_HITS))
            .collect();
        (hits, total)
    }

    /// The summary of item `id`.
    pub fn summary(&self, id: &str) -> Option<&ItemSummary> {
        self.items.iter().find(|item| item.id == id)
    }

    /// The card of item `id`: summary, description, perks, the linked rows and every field set.
    pub fn card(&self, id: &str) -> Option<Value> {
        let row = self.rows.get(id)?;
        let summary = self.summary(id)?;
        let fixed = [&row.perk1, &row.perk2, &row.perk3, &row.perk4, &row.perk5];
        let buckets = [
            &row.perk_bucket1,
            &row.perk_bucket2,
            &row.perk_bucket3,
            &row.perk_bucket4,
            &row.perk_bucket5,
        ];
        let mut perks: Vec<PerkCard> = fixed
            .into_iter()
            .flatten()
            .filter(|perk| !perk.is_empty())
            .map(|perk| self.perk_card(perk, false))
            .collect();
        perks.extend(
            buckets
                .into_iter()
                .flatten()
                .filter(|bucket| !bucket.is_empty())
                .map(|bucket| self.perk_card(bucket, true)),
        );
        let stats = row.item_stats_ref.as_deref().unwrap_or(&row.item_id);
        let linked = |value: Option<Value>| value.map(set_fields);
        Some(serde_json::json!({
            "item": summary,
            "name_key": row.name,
            "description": self.english(&row.description),
            "item_class": row.item_class.as_deref().map(|classes| classes.split('+').collect::<Vec<_>>()),
            "perks": perks,
            "weapon": linked(self.weapons.get(stats).and_then(|row| serde_json::to_value(row).ok())),
            "armor": linked(self.armor.get(stats).and_then(|row| serde_json::to_value(row).ok())),
            "consumable": linked(
                self.consumables
                    .get(stats)
                    .or_else(|| self.consumables.get(&row.item_id))
                    .and_then(|row| serde_json::to_value(row).ok())
            ),
            "fields": serde_json::to_value(row).map(set_fields).unwrap_or_default(),
        }))
    }

    fn perk_card(&self, id: &str, random: bool) -> PerkCard {
        let perk = self.perks.get(id);
        PerkCard {
            id: id.to_owned(),
            name: perk.and_then(|perk| self.english(&perk.display_name)),
            description: perk.and_then(|perk| self.english(&perk.description)),
            icon: perk.and_then(|perk| self.icon_of(perk.icon_path.as_deref())),
            random,
        }
    }

    /// Perks whose name or id holds `text`, for the builder's perk picker.
    pub fn find_perks(&self, text: &str, limit: usize) -> Vec<PerkCard> {
        let text = text.trim().to_lowercase();
        let mut found: Vec<PerkCard> = self
            .perks
            .keys()
            .map(|id| self.perk_card(id, false))
            .filter(|perk| {
                perk.id.to_lowercase().contains(&text)
                    || perk
                        .name
                        .as_ref()
                        .is_some_and(|name| name.to_lowercase().contains(&text))
            })
            .collect();
        found.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        found.truncate(limit);
        found
    }
}

/// Rarity 0 to 4: `ForceRarity` when set, else one per filled perk or perk bucket slot.
pub fn rarity_of(row: &MasterItemDefinitions) -> usize {
    if let Some(forced) = row.force_rarity.filter(|rarity| *rarity > 0) {
        return usize::try_from(forced).unwrap_or(0).min(RARITIES.len() - 1);
    }
    let slots = [
        &row.perk1,
        &row.perk2,
        &row.perk3,
        &row.perk4,
        &row.perk5,
        &row.perk_bucket1,
        &row.perk_bucket2,
        &row.perk_bucket3,
        &row.perk_bucket4,
        &row.perk_bucket5,
    ];
    slots
        .into_iter()
        .filter(|slot| slot.as_deref().is_some_and(|slot| !slot.is_empty()))
        .count()
        .min(RARITIES.len() - 1)
}

/// The gear score: the override, else `min-max` (one number when they are equal).
pub fn gear_score_of(row: &MasterItemDefinitions) -> Option<String> {
    if let Some(score) = row.gear_score_override.filter(|score| *score > 0) {
        return Some(score.to_string());
    }
    match (row.min_gear_score, row.max_gear_score) {
        (Some(min), Some(max)) if min > 0 && min == max => Some(min.to_string()),
        (Some(min), Some(max)) if min > 0 || max > 0 => Some(format!("{min}-{max}")),
        _ => None,
    }
}

/// The fields of a row that are set (not null, not empty text).
fn set_fields(value: Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .filter(|(_, value)| !(value.is_null() || value.as_str() == Some("")))
                .collect::<Map<String, Value>>(),
        ),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use nw_content::table::Table;

    use super::*;

    fn item(id: &str, name: &str, perks: usize) -> MasterItemDefinitions {
        let mut row: MasterItemDefinitions = serde_json::from_value(serde_json::json!({
            "item_id": id,
            "name": format!("@{name}"),
            "item_type": "Weapon",
            "tier": 3,
            "icon_path": format!("lyshineui/images/icons/items/weapon/{id}.dds"),
            "min_gear_score": 100,
            "max_gear_score": 200,
        }))
        .expect("item row");
        let slots = [
            &mut row.perk1,
            &mut row.perk2,
            &mut row.perk3,
            &mut row.perk4,
            &mut row.perk5,
        ];
        for slot in slots.into_iter().take(perks) {
            *slot = Some("perk_a".to_owned());
        }
        row
    }

    fn tables(rows: Vec<MasterItemDefinitions>) -> Tables {
        let mut tables = Tables::default();
        tables.master_item_definitions.push(Table {
            source_path: String::new(),
            unique_id: String::new(),
            rows,
        });
        tables.perk_data.push(Table {
            source_path: String::new(),
            unique_id: String::new(),
            rows: vec![
                serde_json::from_value(serde_json::json!({
                    "perk_id": "perk_a",
                    "display_name": "@perk_a_name",
                    "channel": 0,
                    "condition_event": "",
                    "perk_type": "Generated",
                }))
                .expect("perk row"),
            ],
        });
        tables
    }

    #[test]
    fn items_get_names_rarity_and_icons_and_are_found() {
        let text = BTreeMap::from([
            ("sword_name".to_owned(), "Iron Sword".to_owned()),
            ("perk_a_name".to_owned(), "Keen".to_owned()),
        ]);
        let icons = HashSet::from(["sword".to_owned()]);
        let catalog = Catalog::new(
            &tables(vec![
                item("sword", "sword_name", 2),
                item("axe", "axe_name", 0),
            ]),
            &text,
            icons,
        );
        assert_eq!(catalog.len(), 2);
        let sword = catalog.summary("sword").expect("sword");
        assert_eq!(sword.name, "Iron Sword");
        assert_eq!((sword.rarity, sword.icon.as_deref()), (2, Some("sword")));
        assert_eq!(sword.gear_score.as_deref(), Some("100-200"));
        let axe = catalog.summary("axe").expect("axe");
        assert_eq!(
            (axe.name.as_str(), axe.icon.as_deref()),
            ("@axe_name", None)
        );
        let query = ItemQuery {
            text: "IRON".to_owned(),
            limit: 10,
            ..ItemQuery::default()
        };
        let (hits, total) = catalog.search(&query);
        assert_eq!((hits.len(), total), (1, 1));
        let card = catalog.card("sword").expect("card");
        assert_eq!(card["perks"][0]["name"], "Keen");
        assert_eq!(card["fields"]["tier"], 3);
        assert!(card["fields"].get("description").is_none());
        assert_eq!(catalog.find_perks("kee", 5).len(), 1);
    }

    #[test]
    fn forced_rarity_wins_and_a_fixed_gear_score_is_one_number() {
        let mut row = item("x", "x", 1);
        row.force_rarity = Some(4);
        row.gear_score_override = Some(600);
        assert_eq!(
            (rarity_of(&row), gear_score_of(&row).as_deref()),
            (4, Some("600"))
        );
        let mut flat = item("y", "y", 0);
        flat.max_gear_score = Some(100);
        assert_eq!(gear_score_of(&flat).as_deref(), Some("100"));
    }
}
