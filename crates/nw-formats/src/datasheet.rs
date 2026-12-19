// SPDX-License-Identifier: MIT OR Apache-2.0
//! Datasheets (`.datasheet`): binary tables of game rules.
//!
//! Layout (little-endian), observed on all 2,250 files of the pinned client:
//! - header: 15 × `u32` (60 bytes); index 2 = unique id offset, 4 = type name offset,
//!   14 = body offset;
//! - meta: 32 bytes; byte 8 = column count (`u32`), byte 12 = row count (`u32`);
//! - column index: 12 bytes per column = name CRC32, name offset, kind code;
//! - cell index: 8 bytes per cell, row by row = text offset + 4 value bytes (the text offset
//!   again for text, the `f32` for a number, 1 or 0 for a boolean; parsing keeps the text only);
//! - strings: NUL-terminated UTF-8. Every offset is relative to `HEADER_SIZE + body offset`.
//!
//! Many cells can point at the same string. Each string is decoded once, and the total text of
//! the parsed sheet is limited to [`MAX_DECODED_TEXT_BYTES`].

use std::collections::HashMap;
use std::collections::hash_map::Entry;

/// File name ending of datasheets.
pub const DATASHEET_EXTENSION: &str = ".datasheet";

const U32_SIZE: usize = 4;
const HEADER_SIZE: usize = 60;
const HEADER_UNIQUE_ID_OFFSET_INDEX: usize = 2;
const HEADER_TYPE_OFFSET_INDEX: usize = 4;
const HEADER_BODY_OFFSET_INDEX: usize = 14;
const META_SIZE: usize = 32;
const META_COLUMN_COUNT_OFFSET: usize = 8;
const META_ROW_COUNT_OFFSET: usize = 12;
const COLUMN_ENTRY_SIZE: usize = 12;
const COLUMN_NAME_OFFSET: usize = 4;
const COLUMN_KIND_OFFSET: usize = 8;
const CELL_ENTRY_SIZE: usize = 8;
const STRING_TERMINATOR: u8 = 0;
/// Smallest string: the terminator alone.
const MIN_STRING_SIZE: usize = 1;
/// Largest total of decoded text (all names and cells, each cell counted) in one datasheet.
/// The largest datasheet of the pinned client decodes to 5,158,304 bytes of text
/// (`javelindata_itemappearancedefinitions`); this limit is about 13 times that.
pub const MAX_DECODED_TEXT_BYTES: usize = 64 << 20;

/// Declared kind of a column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnKind {
    /// Text.
    String,
    /// Number (whole or decimal).
    Number,
    /// Boolean (`1`, `0`, `TRUE`, `FALSE`).
    Boolean,
}

impl ColumnKind {
    /// Code of a text column.
    pub const STRING_CODE: u32 = 1;
    /// Code of a number column.
    pub const NUMBER_CODE: u32 = 2;
    /// Code of a boolean column.
    pub const BOOLEAN_CODE: u32 = 3;

    /// The kind for a column code, or `None` for an unknown code.
    pub fn from_code(code: u32) -> Option<Self> {
        match code {
            Self::STRING_CODE => Some(Self::String),
            Self::NUMBER_CODE => Some(Self::Number),
            Self::BOOLEAN_CODE => Some(Self::Boolean),
            _ => None,
        }
    }
}

/// One column of a datasheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// Column name as stored in the file.
    pub name: String,
    /// Declared kind.
    pub kind: ColumnKind,
}

/// A parsed datasheet. Cell values are kept as their stored text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Datasheet {
    /// Table type name, for example `MasterItemDefinitions`.
    pub type_name: String,
    /// Unique id of this file.
    pub unique_id: String,
    /// Columns in file order.
    pub columns: Vec<Column>,
    /// Rows; each row has one text value per column. An empty cell is an empty string.
    pub rows: Vec<Vec<String>>,
}

/// Error from datasheet parsing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DatasheetError {
    /// A read goes past the end of the data.
    #[error("datasheet is truncated: {needed} bytes needed at offset {offset}, file has {len}")]
    Truncated {
        /// Start of the read.
        offset: usize,
        /// Bytes needed.
        needed: usize,
        /// File length.
        len: usize,
    },
    /// Row count × column count does not fit in memory sizes.
    #[error("datasheet has an impossible size: {rows} rows × {columns} columns")]
    TooLarge {
        /// Row count.
        rows: usize,
        /// Column count.
        columns: usize,
    },
    /// Rows are declared, but the datasheet has no columns.
    #[error("datasheet has {rows} rows but no columns")]
    RowsWithoutColumns {
        /// Row count.
        rows: usize,
    },
    /// A string has no NUL terminator.
    #[error("string at offset {offset} has no NUL terminator")]
    UnterminatedString {
        /// String start.
        offset: usize,
    },
    /// A string is not UTF-8.
    #[error("string at offset {offset} is not valid UTF-8")]
    InvalidUtf8 {
        /// String start.
        offset: usize,
    },
    /// A column kind code is not 1, 2 or 3.
    #[error("column `{column}` has unknown kind code {code}")]
    UnknownColumnKind {
        /// Column name.
        column: String,
        /// The code.
        code: u32,
    },
    /// The decoded text is larger than [`MAX_DECODED_TEXT_BYTES`].
    #[error("datasheet text is larger than the limit of {limit} bytes")]
    TextTooLarge {
        /// The limit.
        limit: usize,
    },
}

impl Datasheet {
    /// Parses a decoded `.datasheet` file.
    pub fn parse(bytes: &[u8]) -> Result<Self, DatasheetError> {
        let reader = ByteReader { bytes };
        let header = |index: usize| reader.u32_at(index * U32_SIZE);
        let mut strings = StringTable {
            reader: &reader,
            base: HEADER_SIZE + header(HEADER_BODY_OFFSET_INDEX)? as usize,
            decoded: HashMap::new(),
            total_bytes: 0,
        };
        let column_count = reader.u32_at(HEADER_SIZE + META_COLUMN_COUNT_OFFSET)? as usize;
        let row_count = reader.u32_at(HEADER_SIZE + META_ROW_COUNT_OFFSET)? as usize;
        // With no columns the cell index is empty, so the index check below cannot bound the rows.
        if column_count == 0 && row_count > 0 {
            return Err(DatasheetError::RowsWithoutColumns { rows: row_count });
        }
        let column_index = HEADER_SIZE + META_SIZE;
        let cell_index = column_index + column_count * COLUMN_ENTRY_SIZE;
        let too_large = DatasheetError::TooLarge {
            rows: row_count,
            columns: column_count,
        };
        let index_end = row_count
            .checked_mul(column_count)
            .and_then(|cells| cells.checked_mul(CELL_ENTRY_SIZE))
            .and_then(|size| size.checked_add(cell_index))
            .ok_or(too_large)?;
        // Check the whole index before allocating. With columns, every row takes at least one
        // cell entry, so the file length bounds the row and column allocations.
        if index_end > bytes.len() {
            return Err(DatasheetError::Truncated {
                offset: column_index,
                needed: index_end - column_index,
                len: bytes.len(),
            });
        }
        let type_name = strings.text(header(HEADER_TYPE_OFFSET_INDEX)?)?;
        let unique_id = strings.text(header(HEADER_UNIQUE_ID_OFFSET_INDEX)?)?;
        let columns = (0..column_count)
            .map(|column| {
                let entry = column_index + column * COLUMN_ENTRY_SIZE;
                let name = strings.text(reader.u32_at(entry + COLUMN_NAME_OFFSET)?)?;
                let code = reader.u32_at(entry + COLUMN_KIND_OFFSET)?;
                match ColumnKind::from_code(code) {
                    Some(kind) => Ok(Column { name, kind }),
                    None => Err(DatasheetError::UnknownColumnKind { column: name, code }),
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let rows = (0..row_count)
            .map(|row| {
                (0..column_count)
                    .map(|column| {
                        let entry = cell_index + (row * column_count + column) * CELL_ENTRY_SIZE;
                        strings.text(reader.u32_at(entry)?)
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            type_name,
            unique_id,
            columns,
            rows,
        })
    }
}

/// Decodes each string offset once and counts the text handed out, against
/// [`MAX_DECODED_TEXT_BYTES`].
struct StringTable<'a> {
    reader: &'a ByteReader<'a>,
    /// Absolute position that string offsets are relative to.
    base: usize,
    /// Decoded strings by absolute position.
    decoded: HashMap<usize, String>,
    /// Bytes of text handed out so far.
    total_bytes: usize,
}

impl StringTable<'_> {
    fn text(&mut self, offset: u32) -> Result<String, DatasheetError> {
        let position = self.base + offset as usize;
        let text = match self.decoded.entry(position) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(self.reader.string_at(position)?),
        };
        self.total_bytes = self
            .total_bytes
            .checked_add(text.len())
            .filter(|&total| total <= MAX_DECODED_TEXT_BYTES)
            .ok_or(DatasheetError::TextTooLarge {
                limit: MAX_DECODED_TEXT_BYTES,
            })?;
        Ok(text.clone())
    }
}

/// Bounds-checked little-endian reads.
struct ByteReader<'a> {
    bytes: &'a [u8],
}

impl ByteReader<'_> {
    fn u32_at(&self, offset: usize) -> Result<u32, DatasheetError> {
        let truncated = DatasheetError::Truncated {
            offset,
            needed: U32_SIZE,
            len: self.bytes.len(),
        };
        let slice = offset
            .checked_add(U32_SIZE)
            .and_then(|end| self.bytes.get(offset..end))
            .ok_or(truncated)?;
        let mut word = [0u8; U32_SIZE];
        word.copy_from_slice(slice);
        Ok(u32::from_le_bytes(word))
    }

    fn string_at(&self, offset: usize) -> Result<String, DatasheetError> {
        let tail = self.bytes.get(offset..).ok_or(DatasheetError::Truncated {
            offset,
            needed: MIN_STRING_SIZE,
            len: self.bytes.len(),
        })?;
        let length = tail
            .iter()
            .position(|&byte| byte == STRING_TERMINATOR)
            .ok_or(DatasheetError::UnterminatedString { offset })?;
        std::str::from_utf8(&tail[..length])
            .map(str::to_owned)
            .map_err(|_| DatasheetError::InvalidUtf8 { offset })
    }
}

/// Header word holding the size of the string area.
const HEADER_STRINGS_SIZE_INDEX: usize = 6;

/// Why a row cannot be appended.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AppendError {
    /// The file does not parse.
    #[error(transparent)]
    Parse(#[from] DatasheetError),
    /// The file's counts do not describe the layout this writer knows (the cell index ends
    /// where the strings start, the strings run to the end).
    #[error("datasheet layout is not the observed one: {0}")]
    Layout(&'static str),
    /// The row does not have one text per column.
    #[error("the row has {got} cells, the datasheet {columns} columns")]
    CellCount {
        /// Cells given.
        got: usize,
        /// Columns of the sheet.
        columns: usize,
    },
    /// A number or boolean cell's text is not one.
    #[error("column `{column}`: `{text}` is not a {kind}")]
    BadValue {
        /// Column name.
        column: String,
        /// The text.
        text: String,
        /// `number` or `boolean`.
        kind: &'static str,
    },
    /// A text holds a NUL, which ends strings in the file.
    #[error("column `{column}`: text holds a NUL")]
    Nul {
        /// Column name.
        column: String,
    },
    /// The file would pass the 32-bit offsets.
    #[error("datasheet would be larger than 4 GiB")]
    TooLarge,
}

/// The 4 value bytes of a cell (**Observed** on the pinned client, `docs/content-framework-plan.md`,
/// "Spike results"): a text cell's are its string offset, a number's its `f32`, a boolean's 1 or 0.
fn cell_value(column: &Column, text: &str, offset: u32) -> Result<[u8; U32_SIZE], AppendError> {
    let bad = |kind| AppendError::BadValue {
        column: column.name.clone(),
        text: text.to_owned(),
        kind,
    };
    Ok(match column.kind {
        ColumnKind::String => offset.to_le_bytes(),
        ColumnKind::Number if text.is_empty() => [0; U32_SIZE],
        // The file keeps single precision; the text keeps what was written.
        ColumnKind::Number => {
            (text.trim().parse::<f64>().map_err(|_| bad("number"))? as f32).to_le_bytes()
        }
        ColumnKind::Boolean => {
            let value = match text.trim().to_ascii_lowercase().as_str() {
                "" | "0" | "false" => 0u32,
                "1" | "true" => 1,
                _ => return Err(bad("boolean")),
            };
            value.to_le_bytes()
        }
    })
}

/// `bytes` (a `.datasheet`) with one more row at the end: `row` holds one text per column, in
/// column order, as [`Datasheet::rows`] gives them. Every other byte of the existing rows,
/// columns and strings stays as it is: the new cells and their strings go after the old ones,
/// and the body offset, the string area size and the row count grow.
pub fn append_row(bytes: &[u8], row: &[String]) -> Result<Vec<u8>, AppendError> {
    let sheet = Datasheet::parse(bytes)?;
    let columns = sheet.columns.len();
    if row.len() != columns {
        return Err(AppendError::CellCount {
            got: row.len(),
            columns,
        });
    }
    let word = |index: usize| -> Result<usize, AppendError> {
        let at = index * U32_SIZE;
        let slice = bytes
            .get(at..at + U32_SIZE)
            .ok_or(AppendError::Layout("short header"))?;
        Ok(u32::from_le_bytes(slice.try_into().unwrap_or_default()) as usize)
    };
    let strings_start = HEADER_SIZE + word(HEADER_BODY_OFFSET_INDEX)?;
    let cell_index = HEADER_SIZE + META_SIZE + columns * COLUMN_ENTRY_SIZE;
    if cell_index + sheet.rows.len() * columns * CELL_ENTRY_SIZE != strings_start {
        return Err(AppendError::Layout(
            "the cell index does not end at the strings",
        ));
    }
    if strings_start + word(HEADER_STRINGS_SIZE_INDEX)? != bytes.len() {
        return Err(AppendError::Layout("the strings do not run to the end"));
    }
    let mut strings = bytes[strings_start..].to_vec();
    let mut cells = Vec::with_capacity(columns * CELL_ENTRY_SIZE);
    for (column, text) in sheet.columns.iter().zip(row) {
        if text.as_bytes().contains(&STRING_TERMINATOR) {
            return Err(AppendError::Nul {
                column: column.name.clone(),
            });
        }
        let offset = u32::try_from(strings.len()).map_err(|_| AppendError::TooLarge)?;
        strings.extend_from_slice(text.as_bytes());
        strings.push(STRING_TERMINATOR);
        cells.extend_from_slice(&offset.to_le_bytes());
        cells.extend_from_slice(&cell_value(column, text, offset)?);
    }
    let to_word = |value: usize| u32::try_from(value).map_err(|_| AppendError::TooLarge);
    let mut out = Vec::with_capacity(strings_start + cells.len() + strings.len());
    out.extend_from_slice(&bytes[..strings_start]);
    out.extend_from_slice(&cells);
    let body = to_word(strings_start + cells.len() - HEADER_SIZE)?;
    out[HEADER_BODY_OFFSET_INDEX * U32_SIZE..][..U32_SIZE].copy_from_slice(&body.to_le_bytes());
    let size = to_word(strings.len())?;
    out[HEADER_STRINGS_SIZE_INDEX * U32_SIZE..][..U32_SIZE].copy_from_slice(&size.to_le_bytes());
    let rows = to_word(sheet.rows.len() + 1)?;
    out[HEADER_SIZE + META_ROW_COUNT_OFFSET..][..U32_SIZE].copy_from_slice(&rows.to_le_bytes());
    out.extend_from_slice(&strings);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIGNATURE: u32 = 0x12;
    /// Byte of a cell entry where its 4 value bytes start.
    const CELL_VALUE_OFFSET: usize = 4;
    const HEADER_WORDS: usize = 15;
    const META_WORDS: usize = 8;
    const META_COLUMN_COUNT_WORD: usize = 2;
    const META_ROW_COUNT_WORD: usize = 3;
    const UNKNOWN_KIND: u32 = 7;
    const NOT_UTF8: u8 = 0xFF;
    const SHARED_ROWS: usize = 64;
    const SHARED_TEXT_LEN: usize = 1024;

    fn add_string(strings: &mut Vec<u8>, text: &str) -> u32 {
        let offset = u32::try_from(strings.len()).unwrap();
        strings.extend_from_slice(text.as_bytes());
        strings.push(STRING_TERMINATOR);
        offset
    }

    /// Writes a datasheet with the observed layout.
    fn write_sheet(
        type_name: &str,
        unique_id: &str,
        columns: &[(&str, u32)],
        rows: &[&[&str]],
    ) -> Vec<u8> {
        let mut strings = Vec::new();
        let type_offset = add_string(&mut strings, type_name);
        let unique_id_offset = add_string(&mut strings, unique_id);
        let mut column_entries = Vec::new();
        for (name, code) in columns {
            let name_offset = add_string(&mut strings, name);
            for word in [0, name_offset, *code] {
                column_entries.extend_from_slice(&word.to_le_bytes());
            }
        }
        let mut cells = Vec::new();
        for row in rows {
            for (value, (name, code)) in row.iter().zip(columns) {
                let text_offset = add_string(&mut strings, value);
                cells.extend_from_slice(&text_offset.to_le_bytes());
                let column = Column {
                    name: (*name).to_owned(),
                    kind: ColumnKind::from_code(*code).unwrap_or(ColumnKind::String),
                };
                let value = cell_value(&column, value, text_offset).unwrap_or_default();
                cells.extend_from_slice(&value);
            }
        }
        let body_offset = META_SIZE + column_entries.len() + cells.len();
        let mut header = [0u32; HEADER_WORDS];
        header[0] = SIGNATURE;
        header[HEADER_STRINGS_SIZE_INDEX] = u32::try_from(strings.len()).unwrap();
        header[HEADER_UNIQUE_ID_OFFSET_INDEX] = unique_id_offset;
        header[HEADER_TYPE_OFFSET_INDEX] = type_offset;
        header[HEADER_BODY_OFFSET_INDEX] = u32::try_from(body_offset).unwrap();
        let mut meta = [0u32; META_WORDS];
        meta[META_COLUMN_COUNT_WORD] = u32::try_from(columns.len()).unwrap();
        meta[META_ROW_COUNT_WORD] = u32::try_from(rows.len()).unwrap();
        let mut out = Vec::new();
        for word in header.iter().chain(meta.iter()) {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out.extend_from_slice(&column_entries);
        out.extend_from_slice(&cells);
        out.extend_from_slice(&strings);
        out
    }

    fn sample() -> Vec<u8> {
        write_sheet(
            "MasterItemDefinitions",
            "Items_1",
            &[
                ("ItemID", ColumnKind::STRING_CODE),
                ("Tier", ColumnKind::NUMBER_CODE),
                ("CanBeSold", ColumnKind::BOOLEAN_CODE),
            ],
            &[&["sword_t1", "1", "TRUE"], &["shield_t2", "", "0"]],
        )
    }

    fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + U32_SIZE].copy_from_slice(&value.to_le_bytes());
    }

    /// A one-column sheet of `rows` cells that all point at the same text of `text_len` bytes.
    fn sheet_with_shared_text(rows: usize, text_len: usize) -> Vec<u8> {
        let shared = "x".repeat(text_len);
        let mut values = vec![""; rows];
        values[0] = &shared;
        let rows: Vec<&[&str]> = values.iter().map(std::slice::from_ref).collect();
        let mut bytes = write_sheet("T", "U", &[("A", ColumnKind::STRING_CODE)], &rows);
        let cell_index = HEADER_SIZE + META_SIZE + COLUMN_ENTRY_SIZE;
        let shared_offset =
            u32::from_le_bytes(bytes[cell_index..cell_index + U32_SIZE].try_into().unwrap());
        for row in 1..rows.len() {
            put_u32(
                &mut bytes,
                cell_index + row * CELL_ENTRY_SIZE,
                shared_offset,
            );
        }
        bytes
    }

    #[test]
    fn cells_sharing_one_text_parse() {
        let bytes = sheet_with_shared_text(SHARED_ROWS, SHARED_TEXT_LEN);
        let sheet = Datasheet::parse(&bytes).unwrap();
        assert_eq!(sheet.rows.len(), SHARED_ROWS);
        assert!(sheet.rows.iter().all(|row| row[0].len() == SHARED_TEXT_LEN));
    }

    #[test]
    fn shared_text_above_the_limit_is_rejected() {
        let bytes = sheet_with_shared_text(SHARED_ROWS, MAX_DECODED_TEXT_BYTES / SHARED_ROWS + 1);
        // `matches!` keeps the 64 MiB of parsed text out of the failure message.
        assert!(matches!(
            Datasheet::parse(&bytes),
            Err(DatasheetError::TextTooLarge {
                limit: MAX_DECODED_TEXT_BYTES
            })
        ));
    }

    #[test]
    fn parses_names_columns_and_rows() {
        let sheet = Datasheet::parse(&sample()).unwrap();
        assert_eq!(sheet.type_name, "MasterItemDefinitions");
        assert_eq!(sheet.unique_id, "Items_1");
        assert_eq!(
            sheet.columns,
            vec![
                Column {
                    name: "ItemID".to_owned(),
                    kind: ColumnKind::String
                },
                Column {
                    name: "Tier".to_owned(),
                    kind: ColumnKind::Number
                },
                Column {
                    name: "CanBeSold".to_owned(),
                    kind: ColumnKind::Boolean
                },
            ]
        );
        assert_eq!(
            sheet.rows,
            vec![vec!["sword_t1", "1", "TRUE"], vec!["shield_t2", "", "0"]]
        );
    }

    #[test]
    fn sheet_without_rows_parses() {
        let bytes = write_sheet("Empty", "E", &[("A", ColumnKind::STRING_CODE)], &[]);
        let sheet = Datasheet::parse(&bytes).unwrap();
        assert_eq!(sheet.columns.len(), 1);
        assert!(sheet.rows.is_empty());
    }

    #[test]
    fn every_truncation_is_an_error_not_a_panic() {
        let bytes = sample();
        for len in 0..bytes.len() {
            assert!(
                Datasheet::parse(&bytes[..len]).is_err(),
                "prefix of {len} bytes parsed"
            );
        }
    }

    #[test]
    fn unknown_column_kind_is_an_error() {
        let bytes = write_sheet("T", "U", &[("A", UNKNOWN_KIND)], &[]);
        assert_eq!(
            Datasheet::parse(&bytes),
            Err(DatasheetError::UnknownColumnKind {
                column: "A".to_owned(),
                code: UNKNOWN_KIND
            })
        );
    }

    #[test]
    fn huge_row_count_is_rejected() {
        let mut bytes = sample();
        put_u32(&mut bytes, HEADER_SIZE + META_ROW_COUNT_OFFSET, u32::MAX);
        assert!(matches!(
            Datasheet::parse(&bytes),
            Err(DatasheetError::Truncated { .. })
        ));
    }

    #[test]
    fn overflowing_cell_count_is_rejected() {
        let mut bytes = sample();
        put_u32(&mut bytes, HEADER_SIZE + META_COLUMN_COUNT_OFFSET, u32::MAX);
        put_u32(&mut bytes, HEADER_SIZE + META_ROW_COUNT_OFFSET, u32::MAX);
        assert!(matches!(
            Datasheet::parse(&bytes),
            Err(DatasheetError::TooLarge { .. })
        ));
    }

    #[test]
    fn rows_without_columns_are_rejected() {
        let mut bytes = write_sheet("T", "U", &[], &[]);
        put_u32(&mut bytes, HEADER_SIZE + META_ROW_COUNT_OFFSET, u32::MAX);
        assert!(matches!(
            Datasheet::parse(&bytes),
            Err(DatasheetError::RowsWithoutColumns { .. })
        ));
    }

    #[test]
    fn string_offset_outside_file_is_an_error() {
        let mut bytes = sample();
        put_u32(&mut bytes, HEADER_TYPE_OFFSET_INDEX * U32_SIZE, u32::MAX);
        assert!(matches!(
            Datasheet::parse(&bytes),
            Err(DatasheetError::Truncated { .. })
        ));
    }

    fn texts(row: &[&str]) -> Vec<String> {
        row.iter().map(|text| (*text).to_owned()).collect()
    }

    /// The 4 value bytes of cell `column` of row `row`.
    fn value_of(bytes: &[u8], columns: usize, row: usize, column: usize) -> [u8; U32_SIZE] {
        let at = HEADER_SIZE
            + META_SIZE
            + columns * COLUMN_ENTRY_SIZE
            + (row * columns + column) * CELL_ENTRY_SIZE
            + CELL_VALUE_OFFSET;
        bytes[at..at + U32_SIZE].try_into().unwrap()
    }

    #[test]
    fn an_appended_row_parses_after_the_old_rows_with_its_values() {
        let before = sample();
        let after = append_row(&before, &texts(&["helm_t3", "2.5", "true"])).unwrap();
        let sheet = Datasheet::parse(&after).unwrap();
        assert_eq!(sheet.rows.len(), 3);
        assert_eq!(sheet.rows[..2], Datasheet::parse(&before).unwrap().rows[..]);
        assert_eq!(sheet.rows[2], vec!["helm_t3", "2.5", "true"]);
        assert_eq!(value_of(&after, 3, 2, 1), 2.5f32.to_le_bytes());
        assert_eq!(value_of(&after, 3, 2, 2), 1u32.to_le_bytes());
        let text_offset = &after
            [HEADER_SIZE + META_SIZE + 3 * COLUMN_ENTRY_SIZE + 6 * CELL_ENTRY_SIZE..][..U32_SIZE];
        assert_eq!(
            &value_of(&after, 3, 2, 0)[..],
            text_offset,
            "a text's value is its offset"
        );
        // The old cells and strings are unchanged, and a second row appends again.
        assert_eq!(value_of(&after, 3, 0, 1), value_of(&before, 3, 0, 1));
        let twice = append_row(&after, &texts(&["ring_t1", "", "0"])).unwrap();
        assert_eq!(
            Datasheet::parse(&twice).unwrap().rows[3],
            vec!["ring_t1", "", "0"]
        );
    }

    #[test]
    fn rows_that_do_not_fit_are_refused() {
        let bytes = sample();
        assert_eq!(
            append_row(&bytes, &texts(&["x", "1"])),
            Err(AppendError::CellCount { got: 2, columns: 3 })
        );
        assert!(matches!(
            append_row(&bytes, &texts(&["x", "many", "1"])),
            Err(AppendError::BadValue { kind: "number", .. })
        ));
        assert!(matches!(
            append_row(&bytes, &texts(&["x", "1", "yes"])),
            Err(AppendError::BadValue {
                kind: "boolean",
                ..
            })
        ));
        assert!(matches!(
            append_row(&bytes, &texts(&["x\0y", "1", "1"])),
            Err(AppendError::Nul { .. })
        ));
        let mut short_strings = bytes.clone();
        put_u32(&mut short_strings, HEADER_STRINGS_SIZE_INDEX * U32_SIZE, 1);
        assert!(matches!(
            append_row(&short_strings, &texts(&["x", "1", "1"])),
            Err(AppendError::Layout(_))
        ));
    }

    #[test]
    fn invalid_utf8_is_an_error() {
        let mut bytes = sample();
        let type_offset = HEADER_SIZE + META_SIZE + 3 * COLUMN_ENTRY_SIZE + 6 * CELL_ENTRY_SIZE;
        bytes[type_offset] = NOT_UTF8;
        assert!(matches!(
            Datasheet::parse(&bytes),
            Err(DatasheetError::InvalidUtf8 { .. })
        ));
    }
}

#[cfg(all(test, feature = "local-data"))]
mod local_data_tests {
    use super::*;
    use crate::local_data::*;
    use crate::pak::{DecompressError, Decompressor, EntryMethod, PakArchive, find_paks};

    /// Stored entries never call the decompressor.
    struct NoOodle;

    impl Decompressor for NoOodle {
        fn decompress(
            &self,
            _input: &[u8],
            _uncompressed_size: usize,
        ) -> Result<Vec<u8>, DecompressError> {
            Err(DecompressError(
                "nw-formats tests have no Oodle decoder".to_owned(),
            ))
        }
    }

    #[test]
    fn stored_datasheets_of_the_pinned_build_parse() {
        let mut parsed = 0;
        for path in find_paks(&game_dir()).unwrap() {
            let mut pak = PakArchive::open(&path).unwrap();
            for entry in pak.entries().unwrap() {
                if entry.method == EntryMethod::Store && entry.path.ends_with(DATASHEET_EXTENSION) {
                    let bytes = pak.read(&entry, &NoOodle).unwrap();
                    Datasheet::parse(&bytes)
                        .unwrap_or_else(|error| panic!("{}: {error}", entry.path));
                    parsed += 1;
                }
            }
        }
        assert_eq!(parsed, PINNED_STORED_DATASHEETS);
    }
}
