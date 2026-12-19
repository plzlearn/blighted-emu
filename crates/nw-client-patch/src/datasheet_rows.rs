// SPDX-License-Identifier: GPL-3.0-or-later
//! `datasheet_row` edits: one more row at the end of a `.datasheet` (a game data table), named by
//! its key column, starting from a copy of another row or from empty cells. The client loads a
//! data table with appended rows from the override pak (**Observed**,
//! `docs/content-framework-plan.md`, "Spike results"); this is how ProjectNP adds NPCs, shops
//! and the rows they name.

use std::collections::BTreeMap;

use nw_formats::datasheet::{Datasheet, append_row};

/// The index of the column named `name` (any case).
fn column_index(sheet: &Datasheet, name: &str) -> Result<usize, String> {
    sheet
        .columns
        .iter()
        .position(|column| column.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("no column `{name}`"))
}

/// The row whose cell in column `column` is `key` (any case).
fn row_named<'a>(sheet: &'a Datasheet, column: usize, key: &str) -> Option<&'a Vec<String>> {
    sheet
        .rows
        .iter()
        .find(|row| row[column].eq_ignore_ascii_case(key))
}

/// `bytes` with row `key` appended: a copy of row `base` (else empty cells), with `key` in
/// `key_column` and `cells` set. Refused when a row is named `key` already, or when a column
/// or the base row does not exist.
pub fn append(
    bytes: &[u8],
    key_column: &str,
    key: &str,
    base: Option<&str>,
    cells: &BTreeMap<String, String>,
) -> Result<Vec<u8>, String> {
    let sheet = Datasheet::parse(bytes).map_err(|error| error.to_string())?;
    let key_at = column_index(&sheet, key_column)?;
    if row_named(&sheet, key_at, key).is_some() {
        return Err(format!("a row `{key}` is there already"));
    }
    let mut row = match base {
        Some(base) => row_named(&sheet, key_at, base)
            .ok_or_else(|| format!("no base row `{base}`"))?
            .clone(),
        None => vec![String::new(); sheet.columns.len()],
    };
    row[key_at] = key.to_owned();
    for (column, text) in cells {
        let at = column_index(&sheet, column)?;
        if at == key_at {
            return Err(format!("column `{column}` is the key column; set `key`"));
        }
        row[at] = text.clone();
    }
    append_row(bytes, &row).map_err(|error| error.to_string())
}

/// The row of `key` in `key_column` of `bytes`, by column name: for describing and testing.
pub fn row_of(
    bytes: &[u8],
    key_column: &str,
    key: &str,
) -> Result<Option<BTreeMap<String, String>>, String> {
    let sheet = Datasheet::parse(bytes).map_err(|error| error.to_string())?;
    let key_at = column_index(&sheet, key_column)?;
    Ok(row_named(&sheet, key_at, key).map(|row| {
        sheet
            .columns
            .iter()
            .map(|column| column.name.clone())
            .zip(row.iter().cloned())
            .collect()
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const STRING: u32 = 1;
    const NUMBER: u32 = 2;
    const BOOLEAN: u32 = 3;

    /// A small shop table with the observed layout: header, meta, columns, cells, strings.
    pub(crate) fn shop_sheet() -> Vec<u8> {
        let columns = [
            ("ShopId", STRING),
            ("ShopName", STRING),
            ("Rank", NUMBER),
            ("OnMap", BOOLEAN),
        ];
        let mut strings = Vec::new();
        let mut add = |text: &str| {
            let offset = u32::try_from(strings.len()).unwrap();
            strings.extend_from_slice(text.as_bytes());
            strings.push(0);
            offset
        };
        let type_offset = add("ShopData");
        let mut column_index = Vec::new();
        for (name, code) in columns {
            let offset = add(name);
            for word in [0, offset, code] {
                column_index.extend_from_slice(&word.to_le_bytes());
            }
        }
        let mut cells = Vec::new();
        for row in [
            ["CatacombsShop", "@catacombs", "1", "1"],
            ["TestShop", "Test", "", "0"],
        ] {
            for (text, (_, code)) in row.iter().zip(columns) {
                let offset = add(text);
                cells.extend_from_slice(&offset.to_le_bytes());
                let value = match code {
                    STRING => offset,
                    NUMBER => text.parse::<f32>().unwrap_or(0.0).to_bits(),
                    _ => u32::from(*text == "1"),
                };
                cells.extend_from_slice(&value.to_le_bytes());
            }
        }
        let mut header = [0u32; 15];
        header[2] = type_offset;
        header[4] = type_offset;
        header[6] = u32::try_from(strings.len()).unwrap();
        header[14] = u32::try_from(32 + column_index.len() + cells.len()).unwrap();
        let mut meta = [0u32; 8];
        meta[2] = 4;
        meta[3] = 2;
        let mut out = Vec::new();
        for word in header.iter().chain(&meta) {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out.extend(column_index);
        out.extend(cells);
        out.extend(strings);
        out
    }

    fn cells(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(column, text)| ((*column).to_owned(), (*text).to_owned()))
            .collect()
    }

    #[test]
    fn a_row_copies_its_base_and_sets_its_cells() {
        let after = append(
            &shop_sheet(),
            "shopid",
            "ProjectNP_Curios",
            Some("catacombsshop"),
            &cells(&[("ShopName", "Curiosities")]),
        )
        .unwrap();
        let row = row_of(&after, "ShopId", "ProjectNP_Curios")
            .unwrap()
            .unwrap();
        assert_eq!(row["ShopName"], "Curiosities");
        assert_eq!(row["Rank"], "1", "copied from the base");
        assert_eq!(row["OnMap"], "1");
        let sheet = Datasheet::parse(&after).unwrap();
        assert_eq!(sheet.rows.len(), 3);
        assert_eq!(sheet.rows[2][0], "ProjectNP_Curios", "appended last");
    }

    #[test]
    fn a_row_without_a_base_starts_empty() {
        let after = append(
            &shop_sheet(),
            "ShopId",
            "Mine",
            None,
            &cells(&[("Rank", "3")]),
        )
        .unwrap();
        let row = row_of(&after, "ShopId", "Mine").unwrap().unwrap();
        assert_eq!(
            (
                row["ShopName"].as_str(),
                row["Rank"].as_str(),
                row["OnMap"].as_str()
            ),
            ("", "3", "")
        );
    }

    #[test]
    fn rows_that_do_not_fit_are_refused() {
        let sheet = shop_sheet();
        let refused = |key: &str, base: Option<&str>, set: &[(&str, &str)]| {
            append(&sheet, "ShopId", key, base, &cells(set)).unwrap_err()
        };
        assert!(refused("testshop", None, &[]).contains("there already"));
        assert!(refused("New", Some("Missing"), &[]).contains("no base row"));
        assert!(refused("New", None, &[("Colour", "red")]).contains("no column"));
        assert!(refused("New", None, &[("ShopId", "Other")]).contains("key column"));
        assert!(refused("New", None, &[("Rank", "high")]).contains("not a number"));
        assert!(append(&sheet, "Missing", "New", None, &cells(&[])).is_err());
    }
}
