// SPDX-License-Identifier: AGPL-3.0-or-later
//! ProjectNP: items found by their English name or id, for the GM chat command `!find`.
//!
//! Every `MasterItemDefinitions` row is an item; its name is the English text of its `Name` key.
//! A search matches an item when each word of the search is in its name or id (any case).

use std::collections::{BTreeMap, HashSet};

use crate::Tables;
use crate::bundle::english;

/// One item of the finder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundItem {
    /// The item id, as `!give` takes it.
    pub id: String,
    /// The English name; empty when the item has none.
    pub name: String,
    /// The item's tier, when it has one.
    pub tier: Option<i64>,
    /// The lower-case name and id the search reads.
    haystack: String,
}

/// Every item, searchable by name and id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemFinder {
    items: Vec<FoundItem>,
}

impl ItemFinder {
    /// The items of `tables`, named by `text`.
    pub fn from_tables(tables: &Tables, text: &BTreeMap<String, String>) -> Self {
        Self::build(
            tables
                .master_item_definitions
                .iter()
                .flat_map(|table| &table.rows)
                .map(|row| {
                    let name = row
                        .name
                        .as_deref()
                        .and_then(|key| english(text, key))
                        .unwrap_or_default();
                    (row.item_id.clone(), name.to_owned(), row.tier)
                }),
        )
    }

    /// The items of `rows` (id, English name, tier); the first row of an id (any case) wins.
    pub fn build(rows: impl IntoIterator<Item = (String, String, Option<i64>)>) -> Self {
        let mut seen = HashSet::new();
        let items = rows
            .into_iter()
            .filter(|(id, _, _)| !id.trim().is_empty() && seen.insert(id.to_lowercase()))
            .map(|(id, name, tier)| {
                let name = name.trim().to_owned();
                let haystack = format!("{} {}", name.to_lowercase(), id.to_lowercase());
                FoundItem {
                    id,
                    name,
                    tier,
                    haystack,
                }
            })
            .collect();
        Self { items }
    }

    /// How many items the finder holds.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the finder holds no item.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The items whose name or id holds every word of `query` (any case), best first: an exact
    /// name or id, then a name that starts with the query, then shorter names. None for an
    /// empty query.
    pub fn find(&self, query: &str) -> Vec<&FoundItem> {
        let query = query.trim().to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        if words.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<&FoundItem> = self
            .items
            .iter()
            .filter(|item| words.iter().all(|word| item.haystack.contains(word)))
            .collect();
        found.sort_by_cached_key(|item| {
            let name = item.name.to_lowercase();
            let exact = name == query || item.id.eq_ignore_ascii_case(&query);
            let starts = name.starts_with(&query);
            (
                !exact,
                !starts,
                item.name.is_empty(),
                item.name.len(),
                name,
                item.id.to_lowercase(),
            )
        });
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finder() -> ItemFinder {
        ItemFinder::build([
            ("1hSwordT2".to_owned(), "Iron Sword".to_owned(), Some(2)),
            (
                "1hSwordT5".to_owned(),
                "Orichalcum Sword".to_owned(),
                Some(5),
            ),
            ("1hswordt2".to_owned(), "Copy".to_owned(), Some(2)),
            ("IronIngotT2".to_owned(), "Iron Ingot".to_owned(), Some(2)),
            (
                "2hGreatSwordIronT2".to_owned(),
                "Iron Greatsword".to_owned(),
                Some(2),
            ),
            ("NoNameItem".to_owned(), String::new(), None),
        ])
    }

    #[test]
    fn every_word_must_match_the_name_or_id() {
        let finder = finder();
        assert_eq!(finder.len(), 5, "the second row of an id is dropped");
        let ids = |query: &str| -> Vec<String> {
            finder
                .find(query)
                .iter()
                .map(|item| item.id.clone())
                .collect()
        };
        assert_eq!(ids("iron sword"), ["1hSwordT2", "2hGreatSwordIronT2"]);
        assert_eq!(
            ids("IRON"),
            ["IronIngotT2", "1hSwordT2", "2hGreatSwordIronT2"]
        );
        assert_eq!(ids("sword t5"), ["1hSwordT5"]);
        assert_eq!(ids("nonameitem"), ["NoNameItem"], "an exact id comes first");
        assert!(ids("mithril").is_empty());
        assert!(ids("   ").is_empty());
    }

    #[test]
    fn an_exact_name_comes_first() {
        let finder = finder();
        let found = finder.find("iron ingot");
        assert_eq!(found[0].id, "IronIngotT2");
        assert_eq!(found[0].tier, Some(2));
    }
}
