// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rows of design files that the client needs too: an NPC's look, NPC row, talk and shop
//! are read by the client from its own tables, so an `add` of these kinds must also reach the
//! client's copy, as a row appended to the shipped datasheet (the client mod bundle,
//! `nw_client_patch::design_part`). This module says which shipped sheet each row joins.

use nw_content::Tables;

use crate::error::Problem;
use crate::file::{Action, DesignFile, DesignSet, Kind, Row, RowVisitor, is_record_table};

/// The kinds whose added rows the client needs too.
pub const CLIENT_KINDS: [Kind; 4] = [
    Kind::NpcLook,
    Kind::Npc,
    Kind::ConversationState,
    Kind::Shop,
];

/// Where the client's copy of one added row goes.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientRow<'a> {
    /// The design file.
    pub file: &'a DesignFile,
    /// The shipped datasheet entry the row is appended to (`source_path` of its client table).
    pub sheet: String,
    /// The field of the row's id (`variant_id`, `npc_id`, ...).
    pub key_field: &'static str,
}

/// The `add` files of `set` whose rows the client needs, in set order (the order the design
/// merge appends them in, so the client's rows get the same numbers), each with the shipped
/// sheet it joins: the NPC variation table for a look; for the other kinds the sheet of the
/// `base` row, or the kind's only sheet. The base must be a client record (`retail` holds the
/// retail tables), as the client's copy is made from the shipped row.
pub fn client_rows<'a>(set: &'a DesignSet, retail: &Tables) -> Result<Vec<ClientRow<'a>>, String> {
    let mut rows = Vec::new();
    let mut problems = Vec::new();
    for file in set
        .files
        .iter()
        .filter(|file| file.action == Action::Add && CLIENT_KINDS.contains(&file.kind))
    {
        match file.kind.visit_row(SheetOf { file, retail }) {
            Some(Ok((sheet, key_field))) => rows.push(ClientRow {
                file,
                sheet,
                key_field,
            }),
            Some(Err(problem)) => problems.push(format!("{}: {problem}", file.path.display())),
            None => {}
        }
    }
    if problems.is_empty() {
        Ok(rows)
    } else {
        Err(problems.join("\n"))
    }
}

struct SheetOf<'a> {
    file: &'a DesignFile,
    retail: &'a Tables,
}

impl RowVisitor for SheetOf<'_> {
    type Output = Result<(String, &'static str), Problem>;

    fn visit<T: Row>(self) -> Self::Output {
        let tables: Vec<_> = T::tables(self.retail)
            .iter()
            .filter(|table| is_record_table(table))
            .collect();
        let sheet = match (&self.file.base, tables.as_slice()) {
            (Some(base), _) => tables
                .iter()
                .find(|table| {
                    table
                        .rows
                        .iter()
                        .any(|row| row.key().eq_ignore_ascii_case(base))
                })
                .ok_or_else(|| {
                    Problem::Content(format!(
                        "the client gets this row too, so `base` must be a client record; \
                         no client record `{base}`"
                    ))
                })?,
            (None, [only]) => only,
            (None, []) => return Err(Problem::NoTable),
            (None, _) => {
                return Err(Problem::Content(
                    "the client keeps this kind in several sheets: name a `base`, whose sheet \
                     gets the row"
                        .to_owned(),
                ));
            }
        };
        Ok((sheet.source_path.clone(), T::KEY_FIELD))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nw_content::generated::{NPCData, VariationData};
    use nw_content::table::Table;

    use super::*;
    use crate::file::NPC_VARIATION_TABLE;
    use crate::load::parse_file;

    fn file(text: &str, path: &str) -> DesignFile {
        parse_file(text, Path::new(path)).expect("design file")
    }

    fn row<T: serde::de::DeserializeOwned>(json: serde_json::Value) -> T {
        serde_json::from_value(json).expect("row")
    }

    fn npc(id: &str) -> NPCData {
        row(serde_json::json!({
            "npc_id": id,
            "generic_name": "@npc",
            "conversation_state_id": {},
        }))
    }

    fn retail() -> Tables {
        let mut tables = Tables::default();
        tables.variation_data.push(Table {
            source_path: "variations_gatherables.datasheet".to_owned(),
            unique_id: "Gatherable".to_owned(),
            rows: vec![row::<VariationData>(
                serde_json::json!({ "variant_id": "Tree" }),
            )],
        });
        tables.variation_data.push(Table {
            source_path: "variations_npcs.datasheet".to_owned(),
            unique_id: NPC_VARIATION_TABLE.to_owned(),
            rows: vec![row(serde_json::json!({ "variant_id": "Merchant" }))],
        });
        for (sheet, id) in [("npcs_a.datasheet", "NPC_A"), ("npcs_b.datasheet", "NPC_B")] {
            tables.npc_data.push(Table {
                source_path: sheet.to_owned(),
                unique_id: sheet.to_owned(),
                rows: vec![npc(id)],
            });
        }
        tables
    }

    fn add(kind: &str, id: &str, base: Option<&str>, path: &str) -> DesignFile {
        let base = base
            .map(|base| format!("base = \"{base}\"\n"))
            .unwrap_or_default();
        file(
            &format!("schema = 1\nkind = \"{kind}\"\naction = \"add\"\nid = \"{id}\"\n{base}"),
            path,
        )
    }

    #[test]
    fn rows_join_the_sheet_of_their_base_or_the_npc_table() {
        let set = DesignSet {
            files: vec![
                add("npc_look", "NP_Look", None, "npcs/looks/NP_Look.toml"),
                add("npc", "NPC_NP", Some("NPC_B"), "npcs/types/NPC_NP.toml"),
                add("loot_table", "LT_NP", None, "loot/tables/LT_NP.toml"),
            ],
        };
        let rows = client_rows(&set, &retail()).expect("rows");
        let found: Vec<_> = rows
            .iter()
            .map(|row| (row.file.id.as_str(), row.sheet.as_str(), row.key_field))
            .collect();
        assert_eq!(
            found,
            [
                ("NP_Look", "variations_npcs.datasheet", "variant_id"),
                ("NPC_NP", "npcs_b.datasheet", "npc_id"),
            ]
        );
    }

    #[test]
    fn a_row_without_a_known_sheet_is_refused() {
        for (base, expected) in [(None, "several sheets"), (Some("NPC_Z"), "`NPC_Z`")] {
            let set = DesignSet {
                files: vec![add("npc", "NPC_NP", base, "npcs/types/NPC_NP.toml")],
            };
            let error = client_rows(&set, &retail()).expect_err("refused");
            assert!(error.contains(expected), "{error}");
        }
    }
}
