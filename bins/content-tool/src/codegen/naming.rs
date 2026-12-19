// SPDX-License-Identifier: AGPL-3.0-or-later
//! Naming rules for generated fields and modules (M1 spec section 4.2).

use std::collections::BTreeSet;

pub use nw_content::naming::{field_base_name, snake_case};

const WORD_SEPARATOR: char = '_';
/// Words reserved by Rust edition 2024 that `syn` still accepts as plain identifiers.
const EDITION_RESERVED_WORDS: [&str; 1] = ["gen"];
/// Struct names that would clash with the names the generated code imports or uses.
pub const RESERVED_STRUCT_NAMES: [&str; 12] = [
    "Tables",
    "Table",
    "TableCounts",
    "RowView",
    "FillError",
    "FromDatasheet",
    "Datasheet",
    "Option",
    "String",
    "Vec",
    "Result",
    "BTreeMap",
];
/// Module names that would clash with the crates and path roots the generated code uses.
pub const RESERVED_MODULE_NAMES: [&str; 8] = [
    "serde",
    "std",
    "core",
    "alloc",
    "nw_formats",
    "crate",
    "self",
    "super",
];
/// The second field with the same name gets `_2`, the third `_3`, and so on.
const FIRST_COLLISION_SUFFIX: usize = 2;

/// A generated field name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldName {
    /// The name without `r#`.
    pub text: String,
    /// True when the name is a Rust keyword and must be written as `r#name`.
    pub raw: bool,
}

/// The struct name for a table type: splits on `_`, uppercases the first character of each part
/// and joins the parts (`unknown` becomes `Unknown`, `Foo_BarBaz` becomes `FooBarBaz`).
pub fn struct_name(type_name: &str) -> String {
    type_name
        .split(WORD_SEPARATOR)
        .flat_map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .into_iter()
                .flat_map(char::to_uppercase)
                .chain(chars)
        })
        .collect()
}

/// Field names for columns given in sorted order. Equal names get `_2`, `_3`, ... in that order.
pub fn field_names<'a>(columns: impl IntoIterator<Item = &'a str>) -> Vec<FieldName> {
    let mut used = BTreeSet::new();
    columns
        .into_iter()
        .map(|column| {
            let base = field_base_name(column);
            let mut text = base.clone();
            let mut suffix = FIRST_COLLISION_SUFFIX;
            while !used.insert(text.clone()) {
                text = format!("{base}{WORD_SEPARATOR}{suffix}");
                suffix += 1;
            }
            let raw = is_keyword(&text);
            FieldName { text, raw }
        })
        .collect()
}

/// True when `name` can be used as a Rust type or module name as it is: it matches
/// `[A-Za-z_][A-Za-z0-9_]*` exactly, is not an edition-reserved word, and `syn` accepts it as an
/// identifier (which refuses keywords).
pub fn is_valid_type_name(name: &str) -> bool {
    let mut chars = name.chars();
    let is_plain = chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == WORD_SEPARATOR)
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == WORD_SEPARATOR);
    is_plain
        && !EDITION_RESERVED_WORDS.contains(&name)
        && syn::parse_str::<syn::Ident>(name).is_ok()
}

/// The struct or module name of a table type that is reserved by the generated code, if any.
pub fn reserved_name<'a>(struct_name: &'a str, module: &'a str) -> Option<&'a str> {
    if RESERVED_STRUCT_NAMES.contains(&struct_name) {
        Some(struct_name)
    } else if RESERVED_MODULE_NAMES.contains(&module) {
        Some(module)
    } else {
        None
    }
}

/// Field names only hold ASCII letters, digits and `_` and never start with a digit, so a field
/// name that is not a valid identifier as it is must be a keyword or an edition-reserved word.
fn is_keyword(name: &str) -> bool {
    !is_valid_type_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(columns: &[&str]) -> Vec<String> {
        field_names(columns.iter().copied())
            .into_iter()
            .map(|name| name.text)
            .collect()
    }

    #[test]
    fn snake_case_splits_words_and_acronyms() {
        assert_eq!(snake_case("ItemID"), "item_id");
        assert_eq!(snake_case("AITargetingData"), "ai_targeting_data");
        assert_eq!(
            snake_case("MasterItemDefinitions"),
            "master_item_definitions"
        );
        assert_eq!(
            snake_case("GatheringVFX_Offzet_Z"),
            "gathering_vfx_offzet_z"
        );
        assert_eq!(snake_case("Idle_VFX"), "idle_vfx");
        assert_eq!(snake_case("IdleVFX"), "idle_vfx");
        assert_eq!(snake_case("Tier2Bonus"), "tier2_bonus");
    }

    #[test]
    fn struct_names_are_upper_camel_case() {
        assert_eq!(struct_name("unknown"), "Unknown");
        assert_eq!(
            struct_name("OutpostRush_NoPerksBalanceData"),
            "OutpostRushNoPerksBalanceData"
        );
        assert_eq!(struct_name("AITargetingData"), "AITargetingData");
    }

    #[test]
    fn symbols_become_words_or_separators() {
        assert_eq!(field_base_name("%Increase"), "pct_increase");
        assert_eq!(field_base_name("Dungeon-"), "dungeon_minus");
        assert_eq!(field_base_name("Dungeon+"), "dungeon_plus");
        assert_eq!(
            field_base_name("ADSFriction-KBAM-PVP"),
            "ads_friction_kbam_pvp"
        );
        assert_eq!(
            field_base_name(" UseAttackerPosForReaction"),
            "use_attacker_pos_for_reaction"
        );
    }

    #[test]
    fn leading_digit_and_empty_names_are_fixed() {
        assert_eq!(field_base_name("2HandDamage"), "n_2_hand_damage");
        assert_eq!(field_base_name("--"), "minus");
        assert_eq!(field_base_name("??"), "field");
    }

    #[test]
    fn non_raw_keywords_get_a_suffix() {
        assert_eq!(field_base_name("Self"), "self_");
        assert_eq!(field_base_name("Crate"), "crate_");
    }

    #[test]
    fn colliding_names_get_numbered_suffixes() {
        assert_eq!(
            texts(&["GatherableEntryID", "GatherableEntryId"]),
            vec!["gatherable_entry_id", "gatherable_entry_id_2"]
        );
        assert_eq!(texts(&["A", "A_2", "a"]), vec!["a", "a_2", "a_3"]);
        assert_eq!(
            texts(&["Dungeon", "Dungeon+", "Dungeon-"]),
            vec!["dungeon", "dungeon_plus", "dungeon_minus"]
        );
    }

    #[test]
    fn edition_reserved_words_are_marked_raw() {
        assert_eq!(
            field_names(["Gen"]),
            vec![FieldName {
                text: "gen".into(),
                raw: true
            }]
        );
        assert!(!is_valid_type_name("gen"));
    }

    #[test]
    fn keywords_are_marked_raw() {
        assert_eq!(
            field_names(["Type"]),
            vec![FieldName {
                text: "type".into(),
                raw: true
            }]
        );
        assert_eq!(
            field_names(["Tier"]),
            vec![FieldName {
                text: "tier".into(),
                raw: false
            }]
        );
    }

    #[test]
    fn type_names_must_be_plain_ascii_identifiers() {
        for name in [
            "Foo ",
            " Foo",
            "Foo/**/",
            "Foo//x",
            "\u{dc}nder",
            "2Foo",
            "Foo-Bar",
        ] {
            assert!(!is_valid_type_name(name), "`{name}` was accepted");
        }
        assert!(is_valid_type_name("_Foo2"));
    }

    #[test]
    fn type_names_must_be_identifiers() {
        assert!(is_valid_type_name("MasterItemDefinitions"));
        assert!(!is_valid_type_name("Bad-Name"));
        assert!(!is_valid_type_name("type"));
        assert!(!is_valid_type_name(""));
    }
}
