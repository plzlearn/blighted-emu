// SPDX-License-Identifier: MIT OR Apache-2.0
//! The optimized asset catalog (`assetcatalog_optimized.catalog` in `Engine.pak`): the catalog
//! the client resolves asset paths through (Observed in build 25810808 on 2026-12-08: assets
//! added to [`crate::asset_catalog`]'s `assetcatalog.catalog` in an override pak stay "not
//! registered"; the Azoth launcher overrides this file instead, and its added assets load).
//!
//! The file is little-endian. A 20-byte header (the magic `RAOC`, version 2, the file's size as
//! 64 bits, the count of assets with a sub id) is followed by, back to back:
//! - the assets with a sub id, 48 bytes each: GUID, sub id, 12 zero bytes, where (below), size
//!   (64 bits);
//! - a count, then the assets of sub id 0, 32 bytes each: GUID, where, size;
//! - a count (the first count again), then the path map of the assets with a sub id, 48 bytes
//!   each: the path's name GUID ([`path_guid`]), the asset's GUID, its sub id, 12 zero bytes;
//! - a count (the second again), then the path map of the assets of sub id 0, 32 bytes each:
//!   the path's name GUID and the asset's GUID;
//! - a count, then the types, 48 bytes each: a GUID and a 32-byte NUL-ended name, the extension
//!   of its files (`luac`, `dynamicuicanvas`, `dds`; several types share a name);
//! - the directory names: a length, then NUL-ended names without the trailing `/`;
//! - the file names: a length, then NUL-ended names without the extension.
//!
//! "Where" packs a type index (bits 0-7), a file-name offset (bits 8-35) and a directory-name
//! offset (bits 36-63): `lyshineui/buildbanner/buildbanner.luac` is type 22 (`luac`), file name
//! `buildbanner`, directory `lyshineui/buildbanner`.
//!
//! Nothing is sorted (the tables are in hash order) and the Azoth launcher's catalog appends its
//! assets to the ends of all four tables, keeping the rest in place: [`add_optimized_assets`]
//! does the same.

use std::collections::{HashMap, HashSet};

use crate::asset_catalog::{
    AssetCatalogError, AssetKey, CatalogAsset, ExtendedCatalog, GUID_LEN, NewAsset, path_guid,
};

/// The optimized catalog's entry in `Engine.pak`.
pub const OPTIMIZED_CATALOG_ENTRY: &str = "assetcatalog_optimized.catalog";

const MAGIC: &[u8; 4] = b"RAOC";
const VERSION: u32 = 2;
const VERSION_AT: usize = 4;
const FILE_SIZE_AT: usize = 8;
const ASSET_COUNT_AT: usize = 0x10;
const HEADER_LEN: usize = 0x14;
const U32_LEN: usize = 4;
const U64_LEN: usize = 8;
/// The game's file is padded with zeros to a multiple of this.
const ALIGN: usize = 4;

/// An asset with a sub id.
const ASSET_LEN: usize = 48;
const ASSET_SUB_ID: usize = 16;
const ASSET_WHERE: usize = 32;
const ASSET_SIZE: usize = 40;
/// An asset of sub id 0.
const PLAIN_LEN: usize = 32;
const PLAIN_WHERE: usize = 16;
const PLAIN_SIZE: usize = 24;
/// A path-map entry of an asset with a sub id.
const PATH_LEN: usize = 48;
const PATH_SUB_ID: usize = 32;
/// A path-map entry of an asset of sub id 0.
const PLAIN_PATH_LEN: usize = 32;
const TYPE_LEN: usize = 48;
const TYPE_NAME: usize = GUID_LEN;
const TYPE_NAME_LEN: usize = TYPE_LEN - GUID_LEN;

const TYPE_BITS: u32 = 8;
const OFFSET_BITS: u32 = 28;
const OFFSET_MASK: u64 = (1 << OFFSET_BITS) - 1;

fn u32_at(bytes: &[u8], at: usize) -> Result<u32, AssetCatalogError> {
    bytes
        .get(at..at + U32_LEN)
        .and_then(|slice| <[u8; U32_LEN]>::try_from(slice).ok())
        .map(u32::from_le_bytes)
        .ok_or(AssetCatalogError::Truncated { at })
}

fn u64_at(bytes: &[u8], at: usize) -> Result<u64, AssetCatalogError> {
    bytes
        .get(at..at + U64_LEN)
        .and_then(|slice| <[u8; U64_LEN]>::try_from(slice).ok())
        .map(u64::from_le_bytes)
        .ok_or(AssetCatalogError::Truncated { at })
}

fn count_at(bytes: &[u8], at: usize) -> Result<usize, AssetCatalogError> {
    usize::try_from(u32_at(bytes, at)?).map_err(|_| AssetCatalogError::Truncated { at })
}

fn guid_at(bytes: &[u8], at: usize) -> Result<[u8; GUID_LEN], AssetCatalogError> {
    bytes
        .get(at..at + GUID_LEN)
        .and_then(|slice| <[u8; GUID_LEN]>::try_from(slice).ok())
        .ok_or(AssetCatalogError::Truncated { at })
}

/// The string at `offset` of a name table: up to the next NUL or the table's end.
fn string_in(table: &[u8], offset: usize) -> Result<&str, AssetCatalogError> {
    let tail = table
        .get(offset..)
        .ok_or(AssetCatalogError::Truncated { at: offset })?;
    let end = tail
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(tail.len());
    std::str::from_utf8(&tail[..end]).map_err(|_| AssetCatalogError::NotUtf8 { at: offset })
}

/// Adds `name` to a name table (NUL-separated, the last name ending at the table's end) and
/// gives its offset.
fn push_name(table: &mut Vec<u8>, name: &str) -> usize {
    if table.last().is_some_and(|byte| *byte != 0) {
        table.push(0);
    }
    let at = table.len();
    table.extend_from_slice(name.as_bytes());
    at
}

fn word(value: usize) -> Result<[u8; U32_LEN], AssetCatalogError> {
    u32::try_from(value)
        .map(u32::to_le_bytes)
        .map_err(|_| AssetCatalogError::TooLarge)
}

/// A table: where its entries start and how many there are.
#[derive(Clone, Copy)]
struct Table {
    at: usize,
    count: usize,
}

/// Where everything is, checked against the file.
struct Layout<'a> {
    bytes: &'a [u8],
    assets: Table,
    plain: Table,
    paths: Table,
    plain_paths: Table,
    types: Table,
    directories: &'a [u8],
    files: &'a [u8],
}

impl<'a> Layout<'a> {
    fn open(bytes: &'a [u8]) -> Result<Self, AssetCatalogError> {
        if bytes.get(..MAGIC.len()) != Some(MAGIC.as_slice())
            || u32_at(bytes, VERSION_AT)? != VERSION
        {
            return Err(AssetCatalogError::NotACatalog);
        }
        if usize::try_from(u64_at(bytes, FILE_SIZE_AT)?).ok() != Some(bytes.len()) {
            return Err(AssetCatalogError::Layout(
                "the size in the header is not the file's",
            ));
        }
        let mut at = HEADER_LEN;
        // The next table: `count` entries of `len` bytes, or (`None`) as many as the word before
        // it says.
        let mut table = |count: Option<usize>, len: usize| -> Result<Table, AssetCatalogError> {
            let count = match count {
                Some(count) => count,
                None => {
                    let count = count_at(bytes, at)?;
                    at += U32_LEN;
                    count
                }
            };
            let start = at;
            at = count
                .checked_mul(len)
                .and_then(|size| size.checked_add(start))
                .filter(|end| *end <= bytes.len())
                .ok_or(AssetCatalogError::Layout("a table runs past the end"))?;
            Ok(Table { at: start, count })
        };
        let assets = table(Some(count_at(bytes, ASSET_COUNT_AT)?), ASSET_LEN)?;
        let plain = table(None, PLAIN_LEN)?;
        let paths = table(None, PATH_LEN)?;
        let plain_paths = table(None, PLAIN_PATH_LEN)?;
        let types = table(None, TYPE_LEN)?;
        let directories = table(None, 1)?;
        let files = table(None, 1)?;
        // After the file names, only the zeros that pad the file to 4 bytes.
        let padding = &bytes[files.at + files.count..];
        if padding.len() >= ALIGN || padding.iter().any(|byte| *byte != 0) {
            return Err(AssetCatalogError::Layout(
                "the file names do not end the file",
            ));
        }
        if paths.count != assets.count || plain_paths.count != plain.count {
            return Err(AssetCatalogError::Layout(
                "the path maps and the asset tables differ in length",
            ));
        }
        Ok(Self {
            bytes,
            assets,
            plain,
            paths,
            plain_paths,
            types,
            directories: &bytes[directories.at..directories.at + directories.count],
            files: &bytes[files.at..files.at + files.count],
        })
    }

    fn type_name(&self, index: usize) -> Result<&'a str, AssetCatalogError> {
        if index >= self.types.count {
            return Err(AssetCatalogError::Layout(
                "a type index past the type table",
            ));
        }
        let at = self.types.at + index * TYPE_LEN + TYPE_NAME;
        string_in(&self.bytes[at..at + TYPE_NAME_LEN], 0)
    }

    /// The type index and path packed in a "where".
    fn place(&self, packed: u64) -> Result<(usize, String), AssetCatalogError> {
        let type_index = usize::from(u8::try_from(packed & 0xff).unwrap_or(u8::MAX));
        let file_at = usize::try_from((packed >> TYPE_BITS) & OFFSET_MASK)
            .map_err(|_| AssetCatalogError::TooLarge)?;
        let directory_at = usize::try_from(packed >> (TYPE_BITS + OFFSET_BITS))
            .map_err(|_| AssetCatalogError::TooLarge)?;
        let directory = string_in(self.directories, directory_at)?;
        let file = string_in(self.files, file_at)?;
        let extension = self.type_name(type_index)?;
        let path = if directory.is_empty() {
            format!("{file}.{extension}")
        } else {
            format!("{directory}/{file}.{extension}")
        };
        Ok((type_index, path))
    }

    fn asset(&self, entry: usize) -> Result<(AssetKey, u64, u64), AssetCatalogError> {
        let at = self.assets.at + entry * ASSET_LEN;
        Ok((
            (
                guid_at(self.bytes, at)?,
                u32_at(self.bytes, at + ASSET_SUB_ID)?,
            ),
            u64_at(self.bytes, at + ASSET_WHERE)?,
            u64_at(self.bytes, at + ASSET_SIZE)?,
        ))
    }

    fn plain_asset(&self, entry: usize) -> Result<(AssetKey, u64, u64), AssetCatalogError> {
        let at = self.plain.at + entry * PLAIN_LEN;
        Ok((
            (guid_at(self.bytes, at)?, 0),
            u64_at(self.bytes, at + PLAIN_WHERE)?,
            u64_at(self.bytes, at + PLAIN_SIZE)?,
        ))
    }

    /// Every asset: its id, where and size.
    fn each_asset(&self) -> impl Iterator<Item = Result<(AssetKey, u64, u64), AssetCatalogError>> {
        (0..self.assets.count)
            .map(|entry| self.asset(entry))
            .chain((0..self.plain.count).map(|entry| self.plain_asset(entry)))
    }

    /// The asset ids the path map files under the path GUIDs `wanted`.
    fn named(
        &self,
        wanted: &HashSet<[u8; GUID_LEN]>,
    ) -> Result<HashMap<[u8; GUID_LEN], AssetKey>, AssetCatalogError> {
        let mut named = HashMap::new();
        for entry in 0..self.paths.count {
            let at = self.paths.at + entry * PATH_LEN;
            let key = guid_at(self.bytes, at)?;
            if wanted.contains(&key) {
                let asset = (
                    guid_at(self.bytes, at + GUID_LEN)?,
                    u32_at(self.bytes, at + PATH_SUB_ID)?,
                );
                named.entry(key).or_insert(asset);
            }
        }
        for entry in 0..self.plain_paths.count {
            let at = self.plain_paths.at + entry * PLAIN_PATH_LEN;
            let key = guid_at(self.bytes, at)?;
            if wanted.contains(&key) {
                named
                    .entry(key)
                    .or_insert((guid_at(self.bytes, at + GUID_LEN)?, 0));
            }
        }
        Ok(named)
    }
}

/// Finds `path` the way the game does: its name GUID in a path map, then the asset the map
/// names. `None` when the path is not registered.
///
/// # Errors
///
/// Returns [`AssetCatalogError`] when the bytes are not an optimized catalog laid out as known.
pub fn find_optimized_asset(
    bytes: &[u8],
    path: &str,
) -> Result<Option<CatalogAsset>, AssetCatalogError> {
    let layout = Layout::open(bytes)?;
    let guid = path_guid(path);
    let Some(key) = layout.named(&HashSet::from([guid]))?.remove(&guid) else {
        return Ok(None);
    };
    for asset in layout.each_asset() {
        let (found, packed, size) = asset?;
        if found == key {
            let (type_index, path) = layout.place(packed)?;
            return Ok(Some(CatalogAsset {
                key,
                type_index: u32::try_from(type_index).map_err(|_| AssetCatalogError::TooLarge)?,
                size,
                path,
            }));
        }
    }
    Ok(None)
}

/// Sets the recorded size of registered paths: `sizes` gives each path and its new size. The
/// game reads an asset as long as the catalog says: an edited file that grew and kept the old
/// size was read cut short (the mastery tree window script, serials 19 to 25). Returns the
/// catalog and the paths whose size changed; a path the catalog does not list is left out.
///
/// # Errors
///
/// Returns [`AssetCatalogError`] when the bytes are not an optimized catalog laid out as known.
pub fn resize_optimized_assets(
    bytes: &[u8],
    sizes: &[(&str, u64)],
) -> Result<(Vec<u8>, Vec<String>), AssetCatalogError> {
    let layout = Layout::open(bytes)?;
    let wanted: HashSet<[u8; GUID_LEN]> = sizes.iter().map(|(path, _)| path_guid(path)).collect();
    let named = layout.named(&wanted)?;
    let mut by_key: HashMap<AssetKey, (&str, u64)> = HashMap::new();
    for (path, size) in sizes {
        if let Some(key) = named.get(&path_guid(path)) {
            by_key.insert(*key, (path, *size));
        }
    }
    let mut out = bytes.to_vec();
    let mut changed = Vec::new();
    let mut set = |size_at: usize, key: AssetKey, old: u64| {
        if let Some((path, size)) = by_key.get(&key)
            && *size != old
        {
            out[size_at..size_at + U64_LEN].copy_from_slice(&size.to_le_bytes());
            changed.push((*path).to_owned());
        }
    };
    for entry in 0..layout.assets.count {
        let (key, _, old) = layout.asset(entry)?;
        set(layout.assets.at + entry * ASSET_LEN + ASSET_SIZE, key, old);
    }
    for entry in 0..layout.plain.count {
        let (key, _, old) = layout.plain_asset(entry)?;
        set(layout.plain.at + entry * PLAIN_LEN + PLAIN_SIZE, key, old);
    }
    Ok((out, changed))
}

/// A new asset's row: its path, asset GUID, type index, sub id and size.
struct Row<'p> {
    path: &'p str,
    guid: [u8; GUID_LEN],
    type_index: usize,
    sub_id: u32,
    size: u64,
}

/// One asset as a catalog lists it, with its own ids: what [`listed_assets`] reads from one
/// catalog and [`add_listed_assets`] adds to another (the assets of an older build, whose files
/// refer to each other by these ids, not by their paths' name GUIDs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedAsset {
    /// Its path, lower case.
    pub path: String,
    /// The asset's GUID.
    pub guid: [u8; GUID_LEN],
    /// Its sub id (0 for most).
    pub sub_id: u32,
    /// Its type's GUID.
    pub type_guid: [u8; GUID_LEN],
    /// Its type's name (the extension of its files).
    pub type_name: String,
    /// Its size in bytes.
    pub size: u64,
}

/// Every path the catalog `bytes` lists (lower case).
///
/// # Errors
///
/// Returns [`AssetCatalogError`] when the bytes are not an optimized catalog laid out as known.
pub fn listed_paths(bytes: &[u8]) -> Result<HashSet<String>, AssetCatalogError> {
    let layout = Layout::open(bytes)?;
    let mut paths = HashSet::with_capacity(layout.assets.count + layout.plain.count);
    for asset in layout.each_asset() {
        let (_, packed, _) = asset?;
        paths.insert(layout.place(packed)?.1.to_ascii_lowercase());
    }
    Ok(paths)
}

/// The assets the catalog `bytes` lists at `paths`, with their ids, types and sizes; a path it
/// does not list is left out.
///
/// # Errors
///
/// Returns [`AssetCatalogError`] when the bytes are not an optimized catalog laid out as known.
pub fn listed_assets(bytes: &[u8], paths: &[&str]) -> Result<Vec<ListedAsset>, AssetCatalogError> {
    let layout = Layout::open(bytes)?;
    let wanted: HashSet<[u8; GUID_LEN]> = paths.iter().map(|path| path_guid(path)).collect();
    let named = layout.named(&wanted)?;
    let mut by_key: HashMap<AssetKey, Vec<String>> = HashMap::new();
    for path in paths {
        if let Some(key) = named.get(&path_guid(path)) {
            by_key
                .entry(*key)
                .or_default()
                .push(path.to_ascii_lowercase());
        }
    }
    let mut found = Vec::new();
    for asset in layout.each_asset() {
        let (key, packed, size) = asset?;
        let Some(at_paths) = by_key.remove(&key) else {
            continue;
        };
        let (type_index, _) = layout.place(packed)?;
        let type_guid = guid_at(layout.bytes, layout.types.at + type_index * TYPE_LEN)?;
        let type_name = layout.type_name(type_index)?.to_owned();
        for path in at_paths {
            found.push(ListedAsset {
                path,
                guid: key.0,
                sub_id: key.1,
                type_guid,
                type_name: type_name.clone(),
                size,
            });
        }
    }
    Ok(found)
}

/// Adds `assets` to the optimized catalog `bytes` with their own ids, at the ends of the tables
/// as [`add_optimized_assets`] does. Each takes the type of the same GUID and name, else the
/// first of the same name. A path the catalog already lists is left as it is.
///
/// # Errors
///
/// Returns [`AssetCatalogError`] when the bytes are not an optimized catalog laid out as known,
/// or it has no type of an asset's name.
pub fn add_listed_assets(
    bytes: &[u8],
    assets: &[ListedAsset],
) -> Result<ExtendedCatalog, AssetCatalogError> {
    let layout = Layout::open(bytes)?;
    let wanted: HashSet<[u8; GUID_LEN]> =
        assets.iter().map(|asset| path_guid(&asset.path)).collect();
    let named = layout.named(&wanted)?;
    let mut types: Vec<([u8; GUID_LEN], &str)> = Vec::with_capacity(layout.types.count);
    for index in 0..layout.types.count {
        types.push((
            guid_at(layout.bytes, layout.types.at + index * TYPE_LEN)?,
            layout.type_name(index)?,
        ));
    }
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for asset in assets {
        let guid = path_guid(&asset.path);
        if named.contains_key(&guid) || !seen.insert(guid) {
            continue;
        }
        let type_index = types
            .iter()
            .position(|(type_guid, name)| *type_guid == asset.type_guid && *name == asset.type_name)
            .or_else(|| types.iter().position(|(_, name)| *name == asset.type_name))
            .ok_or_else(|| AssetCatalogError::NoTemplate {
                path: asset.path.clone(),
            })?;
        rows.push(Row {
            path: &asset.path,
            guid: asset.guid,
            type_index,
            sub_id: asset.sub_id,
            size: asset.size,
        });
    }
    Ok(ExtendedCatalog {
        bytes: append(&layout, &rows)?,
        added: rows.iter().map(|row| row.path.to_owned()).collect(),
    })
}

/// Adds `assets` to the optimized catalog `bytes`: for each, an asset (its path's name GUID as
/// asset GUID, with the type and sub id of its kind), a path-map entry and its names, at the
/// ends of the tables. A path the catalog already lists is left out.
///
/// # Errors
///
/// Returns [`AssetCatalogError`] when the bytes are not an optimized catalog laid out as known,
/// or no listed asset gives a new asset's type.
pub fn add_optimized_assets(
    bytes: &[u8],
    assets: &[NewAsset],
) -> Result<ExtendedCatalog, AssetCatalogError> {
    let layout = Layout::open(bytes)?;
    let mut unique: Vec<&NewAsset> = Vec::new();
    let mut seen = HashSet::new();
    for asset in assets {
        if seen.insert(asset.path.to_ascii_lowercase()) {
            unique.push(asset);
        }
    }
    let wanted: HashSet<[u8; GUID_LEN]> = unique
        .iter()
        .map(|asset| path_guid(&asset.path))
        .chain(
            unique
                .iter()
                .filter_map(|asset| asset.like.as_deref().map(path_guid)),
        )
        .collect();
    let named = layout.named(&wanted)?;
    let mut to_add: Vec<&NewAsset> = unique
        .into_iter()
        .filter(|asset| !named.contains_key(&path_guid(&asset.path)))
        .collect();
    to_add.sort_by(|a, b| a.path.cmp(&b.path));
    let kinds = kinds_of(&layout, &named, &to_add)?;
    let rows: Vec<Row<'_>> = to_add
        .iter()
        .zip(kinds)
        .map(|(asset, (type_index, sub_id))| Row {
            path: &asset.path,
            guid: path_guid(&asset.path),
            type_index,
            sub_id,
            size: asset.size,
        })
        .collect();
    Ok(ExtendedCatalog {
        bytes: append(&layout, &rows)?,
        added: to_add.iter().map(|asset| asset.path.clone()).collect(),
    })
}

/// The type index and sub id of each asset: its `like` asset's, or the most common of the
/// listed assets whose type is named as its extension.
fn kinds_of(
    layout: &Layout<'_>,
    named: &HashMap<[u8; GUID_LEN], AssetKey>,
    assets: &[&NewAsset],
) -> Result<Vec<(usize, u32)>, AssetCatalogError> {
    if assets.is_empty() {
        return Ok(Vec::new());
    }
    let like_keys: HashSet<AssetKey> = assets
        .iter()
        .filter_map(|asset| asset.like.as_deref())
        .filter_map(|like| named.get(&path_guid(like)).copied())
        .collect();
    let mut like_types: HashMap<AssetKey, usize> = HashMap::new();
    let mut counts: HashMap<&str, HashMap<(usize, u32), usize>> = HashMap::new();
    let mut type_names = Vec::with_capacity(layout.types.count);
    for index in 0..layout.types.count {
        type_names.push(layout.type_name(index)?);
    }
    for asset in layout.each_asset() {
        let (key, packed, _) = asset?;
        let type_index = usize::from(u8::try_from(packed & 0xff).unwrap_or(u8::MAX));
        let Some(name) = type_names.get(type_index) else {
            continue;
        };
        *counts
            .entry(name)
            .or_default()
            .entry((type_index, key.1))
            .or_default() += 1;
        if like_keys.contains(&key) {
            like_types.insert(key, type_index);
        }
    }
    assets
        .iter()
        .map(|asset| {
            let file = asset.path.rsplit('/').next().unwrap_or(&asset.path);
            let found = match &asset.like {
                Some(like) => named
                    .get(&path_guid(like))
                    .and_then(|key| like_types.get(key).map(|type_index| (*type_index, key.1))),
                None => file.rsplit_once('.').and_then(|(_, extension)| {
                    counts.get(extension).and_then(|kinds| {
                        kinds
                            .iter()
                            .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
                            .map(|(kind, _)| *kind)
                    })
                }),
            };
            // The file name is stored without the extension its type names.
            found
                .filter(|(type_index, _)| {
                    type_names.get(*type_index).is_some_and(|name| {
                        file.strip_suffix(name)
                            .is_some_and(|stem| stem.len() > 1 && stem.ends_with('.'))
                    })
                })
                .ok_or_else(|| AssetCatalogError::NoTemplate {
                    path: asset.path.clone(),
                })
        })
        .collect()
}

/// The catalog of `layout` with `rows` added at the ends of its tables.
fn append(layout: &Layout<'_>, rows: &[Row<'_>]) -> Result<Vec<u8>, AssetCatalogError> {
    let bytes = layout.bytes;
    let mut directory_at: HashMap<&str, usize> = HashMap::new();
    let mut offset = 0;
    for name in layout.directories.split(|byte| *byte == 0) {
        if let Ok(name) = std::str::from_utf8(name) {
            directory_at.entry(name).or_insert(offset);
        }
        offset += name.len() + 1;
    }
    let mut directories = layout.directories.to_vec();
    let mut files = layout.files.to_vec();
    let mut assets = Vec::new();
    let mut plain = Vec::new();
    let mut paths = Vec::new();
    let mut plain_paths = Vec::new();
    for row in rows {
        let (directory, file) = row.path.rsplit_once('/').unwrap_or(("", row.path));
        let extension = layout.type_name(row.type_index)?;
        let stem = file
            .strip_suffix(extension)
            .and_then(|stem| stem.strip_suffix('.'))
            .ok_or_else(|| AssetCatalogError::NoTemplate {
                path: row.path.to_owned(),
            })?;
        let directory_offset = match directory_at.get(directory) {
            Some(found) => *found,
            None => {
                let at = push_name(&mut directories, directory);
                directory_at.insert(directory, at);
                at
            }
        };
        let file_offset = push_name(&mut files, stem);
        let fits = |offset: usize| u64::try_from(offset).ok().filter(|v| *v <= OFFSET_MASK);
        let (Some(file_offset), Some(directory_offset), Ok(type_index)) = (
            fits(file_offset),
            fits(directory_offset),
            u8::try_from(row.type_index),
        ) else {
            return Err(AssetCatalogError::TooLarge);
        };
        let packed = u64::from(type_index)
            | (file_offset << TYPE_BITS)
            | (directory_offset << (TYPE_BITS + OFFSET_BITS));
        let name_guid = path_guid(row.path);
        let guid = row.guid;
        if row.sub_id == 0 {
            plain.extend_from_slice(&guid);
            plain.extend_from_slice(&packed.to_le_bytes());
            plain.extend_from_slice(&row.size.to_le_bytes());
            plain_paths.extend_from_slice(&name_guid);
            plain_paths.extend_from_slice(&guid);
        } else {
            assets.extend_from_slice(&guid);
            assets.extend_from_slice(&row.sub_id.to_le_bytes());
            assets.extend_from_slice(&[0; ASSET_WHERE - ASSET_SUB_ID - U32_LEN]);
            assets.extend_from_slice(&packed.to_le_bytes());
            assets.extend_from_slice(&row.size.to_le_bytes());
            paths.extend_from_slice(&name_guid);
            paths.extend_from_slice(&guid);
            paths.extend_from_slice(&row.sub_id.to_le_bytes());
            paths.extend_from_slice(&[0; PATH_LEN - PATH_SUB_ID - U32_LEN]);
        }
    }
    let asset_count = layout.assets.count + assets.len() / ASSET_LEN;
    let plain_count = layout.plain.count + plain.len() / PLAIN_LEN;
    let section = |table: Table, len: usize| &bytes[table.at..table.at + table.count * len];
    let mut out = Vec::with_capacity(
        bytes.len() + assets.len() + plain.len() + paths.len() + plain_paths.len() + files.len()
            - layout.files.len()
            + directories.len()
            - layout.directories.len(),
    );
    out.extend_from_slice(&bytes[..HEADER_LEN]);
    out[ASSET_COUNT_AT..ASSET_COUNT_AT + U32_LEN].copy_from_slice(&word(asset_count)?);
    out.extend_from_slice(section(layout.assets, ASSET_LEN));
    out.extend_from_slice(&assets);
    out.extend_from_slice(&word(plain_count)?);
    out.extend_from_slice(section(layout.plain, PLAIN_LEN));
    out.extend_from_slice(&plain);
    out.extend_from_slice(&word(asset_count)?);
    out.extend_from_slice(section(layout.paths, PATH_LEN));
    out.extend_from_slice(&paths);
    out.extend_from_slice(&word(plain_count)?);
    out.extend_from_slice(section(layout.plain_paths, PLAIN_PATH_LEN));
    out.extend_from_slice(&plain_paths);
    out.extend_from_slice(&word(layout.types.count)?);
    out.extend_from_slice(section(layout.types, TYPE_LEN));
    out.extend_from_slice(&word(directories.len())?);
    out.extend_from_slice(&directories);
    out.extend_from_slice(&word(files.len())?);
    out.extend_from_slice(&files);
    out.resize(out.len().next_multiple_of(ALIGN), 0);
    let size = u64::try_from(out.len()).map_err(|_| AssetCatalogError::TooLarge)?;
    out[FILE_SIZE_AT..FILE_SIZE_AT + U64_LEN].copy_from_slice(&size.to_le_bytes());
    Ok(out)
}

/// A listed asset for [`optimized_catalog_of`]: path, type index, sub id and size.
pub type OptimizedAsset<'p> = (&'p str, usize, u32, u64);

/// An optimized catalog of exactly `assets` (each with its path's name GUID as asset GUID) and
/// the types named `types`, laid out as the game's: for tests and tools.
///
/// # Errors
///
/// Returns [`AssetCatalogError`] when an asset's file name does not end in its type's name.
pub fn optimized_catalog_of(
    assets: &[OptimizedAsset<'_>],
    types: &[&str],
) -> Result<Vec<u8>, AssetCatalogError> {
    let mut empty = Vec::new();
    empty.extend_from_slice(MAGIC);
    empty.extend_from_slice(&VERSION.to_le_bytes());
    // Size (set below) and asset count, then the counts of the three empty tables after.
    empty.extend_from_slice(&[0; U64_LEN + U32_LEN]);
    empty.extend_from_slice(&[0; 3 * U32_LEN]);
    empty.extend_from_slice(&word(types.len())?);
    for name in types {
        let mut entry = [0; TYPE_LEN];
        let name = name.as_bytes();
        let len = name.len().min(TYPE_NAME_LEN - 1);
        entry[TYPE_NAME..TYPE_NAME + len].copy_from_slice(&name[..len]);
        empty.extend_from_slice(&entry);
    }
    // Two name tables, each the empty name at offset 0 (as the game's start).
    for _ in 0..2 {
        empty.extend_from_slice(&word(1)?);
        empty.push(0);
    }
    empty.resize(empty.len().next_multiple_of(ALIGN), 0);
    let size = u64::try_from(empty.len()).map_err(|_| AssetCatalogError::TooLarge)?;
    empty[FILE_SIZE_AT..FILE_SIZE_AT + U64_LEN].copy_from_slice(&size.to_le_bytes());
    let layout = Layout::open(&empty)?;
    let rows: Vec<Row<'_>> = assets
        .iter()
        .map(|(path, type_index, sub_id, size)| Row {
            path,
            guid: path_guid(path),
            type_index: *type_index,
            sub_id: *sub_id,
            size: *size,
        })
        .collect();
    append(&layout, &rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCRIPT: &str = "lyshineui/buildbanner/buildbanner.luac";
    const CANVAS: &str = "lyshineui/buildbanner/buildbanner.dynamicuicanvas";
    const TEXTURE: &str = "lyshineui/images/icon.dds";
    const TYPES: [&str; 4] = ["skin", "dds", "dynamicuicanvas", "luac"];

    fn catalog() -> Vec<u8> {
        optimized_catalog_of(
            &[
                (SCRIPT, 3, 1, 687),
                (CANVAS, 2, 2, 4096),
                (TEXTURE, 1, 0, 300),
            ],
            &TYPES,
        )
        .expect("catalog")
    }

    fn found(bytes: &[u8], path: &str) -> Option<(u32, u32, u64, String)> {
        find_optimized_asset(bytes, path)
            .expect("catalog")
            .map(|asset| (asset.type_index, asset.key.1, asset.size, asset.path))
    }

    #[test]
    fn listed_paths_are_found_through_the_path_maps() {
        let bytes = catalog();
        assert_eq!(found(&bytes, SCRIPT), Some((3, 1, 687, SCRIPT.to_owned())));
        assert_eq!(found(&bytes, CANVAS), Some((2, 2, 4096, CANVAS.to_owned())));
        assert_eq!(
            found(&bytes, TEXTURE),
            Some((1, 0, 300, TEXTURE.to_owned()))
        );
        assert_eq!(
            found(&bytes, "LyShineUI/BuildBanner/BuildBanner.luac"),
            found(&bytes, SCRIPT),
            "paths are not case-sensitive"
        );
        assert_eq!(
            found(&bytes, "lyshineui/projectnp/projectnptest.luac"),
            None
        );
    }

    #[test]
    fn edited_assets_get_their_new_size() {
        let bytes = catalog();
        let (resized, changed) = resize_optimized_assets(
            &bytes,
            &[(SCRIPT, 1_032), (TEXTURE, 300), ("lyshineui/none.luac", 5)],
        )
        .expect("resize");
        assert_eq!(
            changed,
            [SCRIPT.to_owned()],
            "only a size that differs changes"
        );
        assert_eq!(resized.len(), bytes.len());
        assert_eq!(
            found(&resized, SCRIPT),
            Some((3, 1, 1_032, SCRIPT.to_owned()))
        );
        assert_eq!(found(&resized, CANVAS), found(&bytes, CANVAS));
        assert_eq!(found(&resized, TEXTURE), found(&bytes, TEXTURE));
    }

    #[test]
    fn the_stored_names_have_no_slash_or_extension() {
        let bytes = catalog();
        let layout = Layout::open(&bytes).expect("layout");
        // As the game's: each name after a NUL, the last one up to the table's end.
        assert_eq!(
            layout.directories,
            b"\0lyshineui/buildbanner\0lyshineui/images"
        );
        assert_eq!(layout.files, b"\0buildbanner\0buildbanner\0icon");
        assert_eq!(bytes.len() % ALIGN, 0, "padded as the game's");
        let (_, packed, _) = layout.asset(0).expect("asset");
        assert_eq!(packed & 0xff, 3);
        assert_eq!((packed >> 8) & OFFSET_MASK, 1);
        assert_eq!(packed >> 36, 1);
    }

    #[test]
    fn added_assets_are_appended_and_found() {
        let before = catalog();
        let assets = [
            NewAsset {
                path: "lyshineui/projectnp/projectnptest.luac".into(),
                size: 1881,
                like: None,
            },
            NewAsset {
                path: "lyshineui/buildbanner/projectnpbanner.dynamicuicanvas".into(),
                size: 10483,
                like: Some(CANVAS.into()),
            },
            NewAsset {
                path: "lyshineui/images/projectnp.dds".into(),
                size: 64,
                like: None,
            },
            NewAsset {
                path: SCRIPT.into(),
                size: 1,
                like: None,
            },
        ];
        let extended = add_optimized_assets(&before, &assets).expect("added");
        assert_eq!(
            extended.added,
            [
                "lyshineui/buildbanner/projectnpbanner.dynamicuicanvas",
                "lyshineui/images/projectnp.dds",
                "lyshineui/projectnp/projectnptest.luac",
            ],
            "a path already listed is left out"
        );
        let after = &extended.bytes;
        assert_eq!(
            found(after, "lyshineui/projectnp/projectnptest.luac"),
            Some((
                3,
                1,
                1881,
                "lyshineui/projectnp/projectnptest.luac".to_owned()
            ))
        );
        assert_eq!(
            found(
                after,
                "lyshineui/buildbanner/projectnpbanner.dynamicuicanvas"
            ),
            Some((
                2,
                2,
                10483,
                "lyshineui/buildbanner/projectnpbanner.dynamicuicanvas".to_owned()
            ))
        );
        assert_eq!(
            found(after, "lyshineui/images/projectnp.dds"),
            Some((1, 0, 64, "lyshineui/images/projectnp.dds".to_owned()))
        );
        for path in [SCRIPT, CANVAS, TEXTURE] {
            assert_eq!(found(after, path), found(&before, path));
        }
        // The old rows stay first, in their order; only the new directory is added.
        let old = Layout::open(&before).expect("before");
        let new = Layout::open(after).expect("after");
        assert_eq!(new.assets.count, 4);
        assert_eq!(new.plain.count, 2);
        assert_eq!(
            &after[new.assets.at..new.assets.at + old.assets.count * ASSET_LEN],
            &before[old.assets.at..old.assets.at + old.assets.count * ASSET_LEN]
        );
        assert!(new.directories.ends_with(b"\0lyshineui/projectnp"));
        assert_eq!(
            new.directories.len(),
            old.directories.len() + "\0lyshineui/projectnp".len()
        );
        // A table that ends in a NUL (as Azoth's do) gets no second one.
        let mut table = b"\0a\0".to_vec();
        assert_eq!(push_name(&mut table, "b"), 3);
        assert_eq!(table, b"\0a\0b");
        let again = add_optimized_assets(after, &assets).expect("again");
        assert!(again.added.is_empty());
        assert_eq!(&again.bytes, after);
    }

    #[test]
    fn an_unknown_kind_or_layout_is_refused() {
        let bytes = catalog();
        assert_eq!(
            add_optimized_assets(
                &bytes,
                &[NewAsset {
                    path: "lyshineui/projectnp/notes.txt".into(),
                    size: 1,
                    like: None,
                }]
            ),
            Err(AssetCatalogError::NoTemplate {
                path: "lyshineui/projectnp/notes.txt".into()
            })
        );
        assert_eq!(
            add_optimized_assets(
                &bytes,
                &[NewAsset {
                    path: "lyshineui/projectnp/script.lua".into(),
                    size: 1,
                    like: Some(SCRIPT.into()),
                }]
            ),
            Err(AssetCatalogError::NoTemplate {
                path: "lyshineui/projectnp/script.lua".into()
            }),
            "a copy must keep its type's extension"
        );
        let mut cut = bytes.clone();
        cut.pop();
        assert!(matches!(
            add_optimized_assets(&cut, &[]),
            Err(AssetCatalogError::Layout(_))
        ));
        assert_eq!(
            add_optimized_assets(b"RASC\x01\0\0\0", &[]),
            Err(AssetCatalogError::NotACatalog)
        );
    }

    #[test]
    fn listed_assets_move_to_another_catalog_with_their_own_ids() {
        const OLD_SCRIPT: &str = "lyshineui/eventshop/eventshop.luac";
        const OLD_CANVAS: &str = "lyshineui/winter/tree.dynamicuicanvas";
        let older = optimized_catalog_of(
            &[
                (OLD_SCRIPT, 0, 0, 900),
                (OLD_CANVAS, 1, 7, 1234),
                (SCRIPT, 0, 1, 10),
            ],
            &["luac", "dynamicuicanvas"],
        )
        .expect("catalog");
        let mut listed =
            listed_assets(&older, &[OLD_CANVAS, OLD_SCRIPT, SCRIPT, "none.luac"]).expect("listed");
        listed.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(
            listed
                .iter()
                .map(|asset| asset.path.as_str())
                .collect::<Vec<_>>(),
            [SCRIPT, OLD_SCRIPT, OLD_CANVAS]
        );
        // Give the canvas an id of its own, as the old build's assets have.
        listed[2].guid = [9; GUID_LEN];
        let current = catalog();
        let extended = add_listed_assets(&current, &listed).expect("added");
        assert_eq!(
            extended.added,
            [OLD_SCRIPT, OLD_CANVAS],
            "a listed path stays as it is"
        );
        assert_eq!(found(&extended.bytes, SCRIPT), found(&current, SCRIPT));
        assert_eq!(
            found(&extended.bytes, OLD_SCRIPT),
            Some((3, 0, 900, OLD_SCRIPT.to_owned()))
        );
        let canvas = find_optimized_asset(&extended.bytes, OLD_CANVAS)
            .expect("catalog")
            .expect("found");
        assert_eq!(
            (canvas.key, canvas.type_index, canvas.size),
            (([9; GUID_LEN], 7), 2, 1234)
        );
        let paths = listed_paths(&extended.bytes).expect("paths");
        assert_eq!(paths.len(), 5);
        assert!(paths.contains(OLD_CANVAS) && paths.contains(TEXTURE));
        let unknown = ListedAsset {
            type_name: "slicedata".into(),
            ..listed[2].clone()
        };
        assert!(matches!(
            add_listed_assets(&current, &[unknown]),
            Err(AssetCatalogError::NoTemplate { .. })
        ));
    }
}
