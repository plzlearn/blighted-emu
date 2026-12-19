// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of a mod that comes from the design files (`content/`, `[design]` in `mod.toml`):
//! each `add` of a kind the client reads too (an NPC look, NPC row, conversation state or shop,
//! [`nw_design::CLIENT_KINDS`]) becomes a `datasheet_row` edit of the shipped sheet it joins,
//! in the order the design merge appends rows on the servers, so a look gets the same row
//! number in the client's table as in the sims'. Field names go back to the sheet's columns by
//! the codegen naming rule ([`nw_content::naming`]).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use nw_content::bundle::ContentBundle;
use nw_content::fill::split_numbered;
use nw_content::layout::ContentLayout;
use nw_content::naming::field_base_name;
use nw_formats::datasheet::Datasheet;
use nw_formats::pak::PakArchive;

use crate::builder::{EditDescription, FileDescription, read_entry};
use crate::mods::Fragment;

/// The columns of one sheet by field name: plain columns, and numbered columns by their base's
/// field name and number (`conversation_state_id` 3 is `ConversationStateId3`).
struct Columns {
    plain: HashMap<String, String>,
    numbered: HashMap<(String, u32), String>,
}

impl Columns {
    fn of(sheet: &Datasheet) -> Self {
        let mut plain = HashMap::new();
        let mut numbered = HashMap::new();
        for column in &sheet.columns {
            let name = column.name.clone();
            plain
                .entry(field_base_name(&name))
                .or_insert_with(|| name.clone());
            if let Some((base, number)) = split_numbered(&name) {
                numbered
                    .entry((field_base_name(base), number))
                    .or_insert(name);
            }
        }
        Self { plain, numbered }
    }

    /// The cells of one design file field: a plain value, or a table of numbered values.
    fn cells(
        &self,
        field: &str,
        value: &toml::Value,
        out: &mut BTreeMap<String, String>,
    ) -> Result<(), String> {
        if let toml::Value::Table(numbers) = value {
            // The design merge replaces the whole numbered field, so the numbers the file does
            // not name are emptied, not kept from the base row.
            for ((name, _), column) in &self.numbered {
                if name == field {
                    out.insert(column.clone(), String::new());
                }
            }
            for (number, value) in numbers {
                let column = number
                    .parse::<u32>()
                    .ok()
                    .and_then(|number| self.numbered.get(&(field.to_owned(), number)))
                    .ok_or_else(|| format!("`{field}.{number}` has no column in the sheet"))?;
                out.insert(
                    column.clone(),
                    cell_text(value).map_err(|e| format!("`{field}.{number}`: {e}"))?,
                );
            }
            return Ok(());
        }
        let column = self
            .plain
            .get(field)
            .ok_or_else(|| format!("`{field}` has no column in the sheet"))?;
        out.insert(
            column.clone(),
            cell_text(value).map_err(|e| format!("`{field}`: {e}"))?,
        );
        Ok(())
    }
}

/// The text of one cell, as the datasheet writer reads it.
fn cell_text(value: &toml::Value) -> Result<String, String> {
    match value {
        toml::Value::String(text) => Ok(text.clone()),
        toml::Value::Integer(number) => Ok(number.to_string()),
        toml::Value::Float(number) => Ok(number.to_string()),
        toml::Value::Boolean(flag) => Ok(flag.to_string()),
        _ => Err("must be text, a number or true/false".to_owned()),
    }
}

/// The pak of every entry of the paks in `assets_dir`, by lower-case entry path.
fn pak_index(assets_dir: &Path) -> Result<HashMap<String, (String, String)>, String> {
    let mut paks: Vec<_> = std::fs::read_dir(assets_dir)
        .map_err(|e| format!("{}: {e}", assets_dir.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pak"))
        })
        .collect();
    paks.sort();
    let mut index = HashMap::new();
    for pak in paks {
        let name = pak
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // Our own paks (the patch, spikes) are not the shipped files.
        if name.starts_with("zz-") || name.eq_ignore_ascii_case("undying-patch.pak") {
            continue;
        }
        let Ok(mut archive) = PakArchive::open(&pak) else {
            continue;
        };
        for entry in archive.entries().unwrap_or_default() {
            index
                .entry(entry.path.to_ascii_lowercase())
                .or_insert_with(|| (name.clone(), entry.path.clone()));
        }
    }
    Ok(index)
}

/// The part made from the design files of `design_dir`: one `[[file]]` per shipped sheet that
/// gets rows, its edits in design set order. `layout` gives the retail tables (which sheet a
/// row joins); `assets_dir` the shipped sheets (their paks and columns). Refused when a design
/// file has a problem (the design check), or a field has no column in its sheet.
pub fn design_fragment(
    design_dir: &Path,
    layout: &ContentLayout,
    assets_dir: &Path,
) -> Result<Fragment, String> {
    let (set, mut errors) = nw_design::load_dir(design_dir);
    errors.extend(nw_design::check_schema(&set));
    if !errors.is_empty() {
        let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
        return Err(format!(
            "the design files have problems (`content-tool design --check`):\n{}",
            lines.join("\n")
        ));
    }
    let retail = ContentBundle::load_retail(layout)
        .map_err(|e| format!("retail content of build {}: {e}", layout.client_build()))?;
    let rows = nw_design::client_rows(&set, &retail.tables)?;
    let mut files: Vec<FileDescription> = Vec::new();
    if rows.is_empty() {
        return Ok(Fragment {
            client_build: layout.client_build().to_owned(),
            files,
            new_files: Vec::new(),
        });
    }
    let index = pak_index(assets_dir)?;
    let mut columns: HashMap<String, Columns> = HashMap::new();
    for row in rows {
        let file = row.file;
        let fail = |reason: String| format!("{}: {reason}", file.path.display());
        let (pak, entry) = index.get(&row.sheet.to_ascii_lowercase()).ok_or_else(|| {
            fail(format!(
                "no pak in {} holds `{}`",
                assets_dir.display(),
                row.sheet
            ))
        })?;
        if !columns.contains_key(entry) {
            let bytes = read_entry(assets_dir, pak, entry).map_err(|e| fail(e.to_string()))?;
            let sheet = Datasheet::parse(&bytes).map_err(|e| fail(format!("{entry}: {e}")))?;
            columns.insert(entry.clone(), Columns::of(&sheet));
        }
        let sheet = &columns[entry];
        let key_column = sheet
            .plain
            .get(row.key_field)
            .ok_or_else(|| fail(format!("`{entry}` has no id column `{}`", row.key_field)))?
            .clone();
        let mut cells = BTreeMap::new();
        for (field, value) in &file.fields {
            sheet
                .cells(field, value, &mut cells)
                .map_err(|e| fail(format!("{e} ({entry})")))?;
        }
        let edit = EditDescription::DatasheetRow {
            key_column,
            key: file.id.clone(),
            base: file.base.clone(),
            cells,
        };
        match files
            .iter_mut()
            .find(|f| f.pak == *pak && f.entry == *entry)
        {
            Some(existing) => existing.edits.push(edit),
            None => files.push(FileDescription {
                pak: pak.clone(),
                entry: entry.clone(),
                edits: vec![edit],
                copy_to: None,
            }),
        }
    }
    Ok(Fragment {
        client_build: layout.client_build().to_owned(),
        files,
        new_files: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet(columns: &[&str]) -> Columns {
        let mut plain = HashMap::new();
        let mut numbered = HashMap::new();
        for name in columns {
            plain.insert(field_base_name(name), (*name).to_owned());
            if let Some((base, number)) = split_numbered(name) {
                numbered.insert((field_base_name(base), number), (*name).to_owned());
            }
        }
        Columns { plain, numbered }
    }

    #[test]
    fn fields_go_back_to_their_columns() {
        let columns = sheet(&[
            "NPCId",
            "GenericName",
            "ShopId",
            "ConversationStateId1",
            "ConversationStateId2",
            "NPC_IdleAnimTimeline",
            "DisplayOnMap",
        ]);
        let fields: toml::Table = r#"
generic_name = "Vendor"
shop_id = "NP_Shop"
npc_idle_anim_timeline = "Idle"
display_on_map = false
conversation_state_id = { 2 = "17_CatacombStore_00" }
"#
        .parse()
        .expect("toml");
        let mut cells = BTreeMap::new();
        for (field, value) in &fields {
            columns.cells(field, value, &mut cells).expect("cells");
        }
        let expected: BTreeMap<String, String> = [
            ("GenericName", "Vendor"),
            ("ShopId", "NP_Shop"),
            ("NPC_IdleAnimTimeline", "Idle"),
            ("DisplayOnMap", "false"),
            ("ConversationStateId1", ""),
            ("ConversationStateId2", "17_CatacombStore_00"),
        ]
        .into_iter()
        .map(|(column, text)| (column.to_owned(), text.to_owned()))
        .collect();
        assert_eq!(cells, expected);
        assert!(columns.plain.contains_key("npc_id"));
    }

    #[test]
    fn a_field_without_a_column_is_named() {
        let columns = sheet(&["NPCId", "ConversationStateId1"]);
        let mut cells = BTreeMap::new();
        let error = columns
            .cells("title", &toml::Value::String("x".into()), &mut cells)
            .expect_err("no column");
        assert!(error.contains("`title`"), "{error}");
        let numbers: toml::Value = toml::Value::Table(
            [("7".to_owned(), toml::Value::String("x".into()))]
                .into_iter()
                .collect(),
        );
        let error = columns
            .cells("conversation_state_id", &numbers, &mut cells)
            .expect_err("no column");
        assert!(error.contains("conversation_state_id.7"), "{error}");
    }
}
