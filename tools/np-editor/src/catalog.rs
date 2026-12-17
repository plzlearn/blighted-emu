// SPDX-License-Identifier: AGPL-3.0-or-later
//! The game's asset catalog (`assetcatalog.catalog`), read for one purpose: the path of an asset
//! id. Slices name their meshes, their materials and the slices they spawn by asset id, and a
//! mesh names its material that way too.
//!
//! The layout is the one `nw_formats::asset_catalog` documents: a 40-byte header, 40-byte records
//! (GUID index, sub id, type, size, directory and file name offsets), then the GUID table and the
//! name tables. That reader looks ids up by walking every record; this one walks them once and
//! keeps the ids of the file kinds the editor draws.

use std::collections::HashMap;

use crate::game_data::game_path;

/// The catalog's path in the paks.
pub const CATALOG_PATH: &str = "assetcatalog.catalog";
/// Bytes of a GUID.
pub const GUID_LEN: usize = 16;
/// The file kinds whose ids are kept.
const KEPT_SUFFIXES: [&str; 3] = [".dynamicslice", ".cgf", ".mtl"];

const MAGIC: &[u8; 4] = b"RASC";
const VERSION: u32 = 1;
const GUID_TABLE_AT: usize = 0x10;
const DIRECTORY_NAMES_AT: usize = 0x18;
const FILE_NAMES_AT: usize = 0x1c;
const RECORD_COUNT_AT: usize = 0x24;
const RECORDS_AT: usize = 0x28;
const RECORD_LEN: usize = 40;
const RECORD_SUB_ID: usize = 4;
const RECORD_DIRECTORY: usize = 32;
const RECORD_FILE: usize = 36;

/// An asset id: its GUID, in the byte order of its text form, and its sub id.
pub type AssetKey = ([u8; GUID_LEN], u32);

/// The paths of the assets the editor draws, by asset id.
#[derive(Debug, Default)]
pub struct AssetPaths {
    by_key: HashMap<AssetKey, Box<str>>,
    /// The first path of each GUID: a mesh names its material by GUID alone.
    by_guid: HashMap<[u8; GUID_LEN], Box<str>>,
}

impl AssetPaths {
    /// Reads the catalog `bytes`.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.get(..4) != Some(MAGIC.as_slice()) || word(bytes, 4)? != VERSION {
            return Err("not an asset catalog".to_owned());
        }
        let guids_at = word(bytes, GUID_TABLE_AT)? as usize;
        let directories_at = word(bytes, DIRECTORY_NAMES_AT)? as usize;
        let files_at = word(bytes, FILE_NAMES_AT)? as usize;
        let count = word(bytes, RECORD_COUNT_AT)? as usize;
        let mut paths = Self::default();
        for record in 0..count {
            let at = RECORDS_AT + record * RECORD_LEN;
            let file = text(bytes, files_at + word(bytes, at + RECORD_FILE)? as usize)?;
            if !KEPT_SUFFIXES
                .iter()
                .any(|suffix| ends_with_ignoring_case(file, suffix))
            {
                continue;
            }
            let directory = text(
                bytes,
                directories_at + word(bytes, at + RECORD_DIRECTORY)? as usize,
            )?;
            let guid_at = guids_at + word(bytes, at)? as usize * GUID_LEN;
            let guid: [u8; GUID_LEN] = bytes
                .get(guid_at..guid_at + GUID_LEN)
                .and_then(|slice| slice.try_into().ok())
                .ok_or("asset catalog is cut short")?;
            let sub_id = word(bytes, at + RECORD_SUB_ID)?;
            let path: Box<str> = game_path(&format!("{directory}{file}")).into();
            paths.by_guid.entry(guid).or_insert_with(|| path.clone());
            paths.by_key.insert((guid, sub_id), path);
        }
        Ok(paths)
    }

    /// The path of the asset `key`.
    pub fn path(&self, key: &AssetKey) -> Option<&str> {
        self.by_key.get(key).map(|path| &**path)
    }

    /// The path of an asset with this GUID, whatever its sub id.
    pub fn path_of_guid(&self, guid: &[u8; GUID_LEN]) -> Option<&str> {
        self.by_guid.get(guid).map(|path| &**path)
    }

    /// How many asset ids are kept.
    pub fn len(&self) -> usize {
        self.by_key.len()
    }
}

/// The GUID of a text such as `{86C99A5D-9244-51F1-A2D0-E9F445865E66}`; braces and dashes are
/// optional.
pub fn parse_guid(text: &str) -> Option<[u8; GUID_LEN]> {
    let hex: Vec<u8> = text
        .bytes()
        .filter(|byte| !matches!(byte, b'{' | b'}' | b'-'))
        .collect();
    if hex.len() != GUID_LEN * 2 {
        return None;
    }
    let mut guid = [0; GUID_LEN];
    for (slot, pair) in guid.iter_mut().zip(hex.chunks(2)) {
        *slot = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(guid)
}

/// The asset id of a capital's `sliceAssetId` text, `{GUID}:subIdHex`.
pub fn parse_asset_id(text: &str) -> Option<AssetKey> {
    let (guid, sub_id) = text.rsplit_once(':')?;
    Some((parse_guid(guid)?, u32::from_str_radix(sub_id, 16).ok()?))
}

fn ends_with_ignoring_case(text: &str, suffix: &str) -> bool {
    text.len() >= suffix.len()
        && text.as_bytes()[text.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
}

fn word(bytes: &[u8], at: usize) -> Result<u32, String> {
    bytes
        .get(at..at + 4)
        .and_then(|slice| slice.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| "asset catalog is cut short".to_owned())
}

fn text(bytes: &[u8], at: usize) -> Result<&str, String> {
    let tail = bytes.get(at..).ok_or("asset catalog is cut short")?;
    let end = tail
        .iter()
        .position(|byte| *byte == 0)
        .ok_or("asset catalog name has no end")?;
    std::str::from_utf8(&tail[..end]).map_err(|_| "asset catalog name is not UTF-8".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A catalog with one record per `(guid, sub id, directory, file)`.
    fn catalog(assets: &[([u8; GUID_LEN], u32, &str, &str)]) -> Vec<u8> {
        let mut guids: Vec<u8> = Vec::new();
        let mut directories = Vec::new();
        let mut files = Vec::new();
        let mut records = Vec::new();
        for (index, (guid, sub_id, directory, file)) in assets.iter().enumerate() {
            records.extend((index as u32).to_le_bytes());
            records.extend(sub_id.to_le_bytes());
            records.extend([0; 24]);
            records.extend((directories.len() as u32).to_le_bytes());
            records.extend((files.len() as u32).to_le_bytes());
            guids.extend(guid);
            directories.extend(directory.bytes().chain([0]));
            files.extend(file.bytes().chain([0]));
        }
        let guids_at = RECORDS_AT + records.len();
        let directories_at = guids_at + guids.len();
        let files_at = directories_at + directories.len();
        let mut bytes = Vec::new();
        bytes.extend(MAGIC);
        bytes.extend(VERSION.to_le_bytes());
        bytes.extend([0; 8]);
        bytes.extend((guids_at as u32).to_le_bytes());
        bytes.extend((directories_at as u32).to_le_bytes());
        bytes.extend((directories_at as u32).to_le_bytes());
        bytes.extend((files_at as u32).to_le_bytes());
        bytes.extend([0; 4]);
        bytes.extend((assets.len() as u32).to_le_bytes());
        bytes.extend(records);
        bytes.extend(guids);
        bytes.extend(directories);
        bytes.extend(files);
        bytes
    }

    #[test]
    fn kept_kinds_are_found_by_id_and_by_guid() {
        let bytes = catalog(&[
            ([1; GUID_LEN], 2, "Slices/POIs/", "Temple.dynamicslice"),
            ([2; GUID_LEN], 0, "objects/", "wall.cgf"),
            ([3; GUID_LEN], 7, "textures/", "wall_diff.dds"),
            ([4; GUID_LEN], 5, "materials/", "wall.mtl"),
        ]);
        let paths = AssetPaths::parse(&bytes).expect("catalog");
        assert_eq!(paths.len(), 3);
        assert_eq!(
            paths.path(&([1; GUID_LEN], 2)),
            Some("slices/pois/temple.dynamicslice")
        );
        assert_eq!(paths.path(&([1; GUID_LEN], 3)), None);
        assert_eq!(paths.path(&([3; GUID_LEN], 7)), None);
        assert_eq!(
            paths.path_of_guid(&[4; GUID_LEN]),
            Some("materials/wall.mtl")
        );
    }

    #[test]
    fn a_cut_catalog_is_an_error() {
        let bytes = catalog(&[([2; GUID_LEN], 0, "objects/", "wall.cgf")]);
        assert!(AssetPaths::parse(&bytes[..bytes.len() - 12]).is_err());
        assert!(AssetPaths::parse(b"RASX").is_err());
    }

    #[test]
    fn asset_id_texts_parse() {
        let key = parse_asset_id("{CBB4712C-CB06-5AA4-AAC6-7B02791EA649}:2").expect("asset id");
        assert_eq!(key.0[..4], [0xcb, 0xb4, 0x71, 0x2c]);
        assert_eq!(key.0[15], 0x49);
        assert_eq!(key.1, 2);
        assert_eq!(parse_guid("{CBB4712C}"), None);
    }
}
