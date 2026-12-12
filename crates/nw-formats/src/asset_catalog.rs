// SPDX-License-Identifier: MIT OR Apache-2.0
//! The asset catalog (`assetcatalog.catalog` in `Engine.pak`): every asset's id, type, size and
//! path, and the map the game resolves a path through (creature-animation note, 2026-09-18;
//! whole layout Observed in build 25810808 on 2026-12-08).
//!
//! The file is little-endian. A 40-byte header (the magic `RASC`, version 1, the file's size, the
//! offsets of the sections below and the record count) is followed by:
//! - the records, 40 bytes each: an asset id (an index into the GUID table and a sub id), the
//!   same asset id again, a type (an index into the type table), a zero word, the size (64-bit),
//!   and the path: a directory and a file, offsets into two tables of NUL-ended strings;
//! - an empty section (one zero word);
//! - the path map: a count, then 12-byte entries: the GUID index of a path's name GUID
//!   ([`path_guid`]) and the asset id it names. The game finds an asset by path through it: an
//!   asset that has a record but no path entry is "not registered" (Observed in game);
//! - the legacy map: a count, then 16-byte entries, an old asset id and the asset id it is now;
//! - the GUIDs (16 bytes each), the type GUIDs, the directory names and the file names.
//!
//! Nothing is sorted (records and maps are in hash order), so the game builds its own lookups
//! when it loads the file, and [`add_assets`] adds assets at the ends of the tables.

use std::collections::{HashMap, HashSet};

use sha1::{Digest, Sha1};

/// The catalog's entry in `Engine.pak`.
pub const ASSET_CATALOG_ENTRY: &str = "assetcatalog.catalog";
/// The pak that holds the catalog.
pub const ASSET_CATALOG_PAK: &str = "Engine.pak";
/// The sub id of a `.dynamicslice` asset id (Observed: `slices/characters/boar.dynamicslice` is
/// `db96d765…` sub 2, the id a boar's spawn card names).
pub const SLICE_SUB_ID: u32 = 2;
/// The file extension of a dynamic slice (the slice a spawner or a placement spawns).
pub const DYNAMIC_SLICE_EXTENSION: &str = ".dynamicslice";

const MAGIC: &[u8; 4] = b"RASC";
const VERSION: u32 = 1;
const VERSION_AT: usize = 4;
const FILE_SIZE_AT: usize = 0x08;
const GUID_TABLE_AT: usize = 0x10;
const TYPE_TABLE_AT: usize = 0x14;
const DIRECTORY_NAMES_AT: usize = 0x18;
const FILE_NAMES_AT: usize = 0x1c;
const END_AT: usize = 0x20;
const RECORD_COUNT_AT: usize = 0x24;
/// Where the records start: right after the header.
const RECORDS_AT: usize = 0x28;
const RECORD_LEN: usize = 40;
const RECORD_GUID_INDEX: usize = 0;
const RECORD_SUB_ID: usize = 4;
const RECORD_TYPE: usize = 16;
const RECORD_SIZE: usize = 24;
const RECORD_DIRECTORY: usize = 32;
const RECORD_FILE: usize = 36;
const PATH_ENTRY_LEN: usize = 12;
const LEGACY_ENTRY_LEN: usize = 16;
/// Bytes of a GUID.
pub const GUID_LEN: usize = 16;
const U32_LEN: usize = 4;

/// An asset catalog that cannot be read or extended.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AssetCatalogError {
    /// The file is not a version-1 `RASC` catalog.
    #[error("not an asset catalog (magic or version)")]
    NotACatalog,
    /// A section, record or string lies outside the file.
    #[error("asset catalog is truncated at byte {at}")]
    Truncated {
        /// The offset that was read.
        at: usize,
    },
    /// A path is not UTF-8.
    #[error("asset catalog path at byte {at} is not UTF-8")]
    NotUtf8 {
        /// The string's offset.
        at: usize,
    },
    /// The sections are not laid out as this reader knows them (a game update?): nothing is
    /// written.
    #[error("asset catalog layout not recognised: {0}")]
    Layout(&'static str),
    /// No asset to take a new asset's type and sub id from.
    #[error("no asset like {path} in the catalog to take its type from")]
    NoTemplate {
        /// The new asset.
        path: String,
    },
    /// The catalog would outgrow its 32-bit offsets.
    #[error("asset catalog would be too large")]
    TooLarge,
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32, AssetCatalogError> {
    bytes
        .get(at..at + U32_LEN)
        .and_then(|slice| <[u8; U32_LEN]>::try_from(slice).ok())
        .map(u32::from_le_bytes)
        .ok_or(AssetCatalogError::Truncated { at })
}

fn u64_at(bytes: &[u8], at: usize) -> Result<u64, AssetCatalogError> {
    bytes
        .get(at..at + 2 * U32_LEN)
        .and_then(|slice| <[u8; 2 * U32_LEN]>::try_from(slice).ok())
        .map(u64::from_le_bytes)
        .ok_or(AssetCatalogError::Truncated { at })
}

fn offset_at(bytes: &[u8], at: usize) -> Result<usize, AssetCatalogError> {
    usize::try_from(u32_at(bytes, at)?).map_err(|_| AssetCatalogError::Truncated { at })
}

fn string_at(bytes: &[u8], at: usize) -> Result<&str, AssetCatalogError> {
    let tail = bytes.get(at..).ok_or(AssetCatalogError::Truncated { at })?;
    let end = tail
        .iter()
        .position(|byte| *byte == 0)
        .ok_or(AssetCatalogError::Truncated { at })?;
    std::str::from_utf8(&tail[..end]).map_err(|_| AssetCatalogError::NotUtf8 { at })
}

fn word(value: usize) -> Result<[u8; U32_LEN], AssetCatalogError> {
    u32::try_from(value)
        .map(u32::to_le_bytes)
        .map_err(|_| AssetCatalogError::TooLarge)
}

/// An asset id: its GUID and sub id.
pub type AssetKey = ([u8; GUID_LEN], u32);

/// The GUID the catalog files a path under: the SHA-1 name GUID (version 5) of the lower-case
/// path. (Observed: `lyshineui/buildbanner/buildbanner.luac` is `61d479ae-1285-5066-bb8c-…`.)
#[must_use]
pub fn path_guid(path: &str) -> [u8; GUID_LEN] {
    let digest = Sha1::digest(path.to_ascii_lowercase().as_bytes());
    let mut guid = [0; GUID_LEN];
    guid.copy_from_slice(&digest[..GUID_LEN]);
    guid[6] = (guid[6] & 0x0f) | 0x50;
    guid[8] = (guid[8] & 0x3f) | 0x80;
    guid
}

/// A path's directory (with its trailing `/`) and file, as the catalog stores them.
fn split_path(path: &str) -> (&str, &str) {
    path.rfind('/')
        .map_or(("", path), |at| (&path[..=at], &path[at + 1..]))
}

/// A file name's extension, from its first `.` (`.loc.xml`).
fn extension(file: &str) -> &str {
    file.find('.').map_or("", |at| &file[at..])
}

/// The sections of a catalog.
struct Catalog<'a> {
    bytes: &'a [u8],
    guids_at: usize,
    directories_at: usize,
    files_at: usize,
    count: usize,
}

/// Where everything is, checked against the file ([`Catalog::layout`]).
struct Layout {
    types_at: usize,
    end: usize,
    records_end: usize,
    path_count: usize,
    path_entries_at: usize,
    path_end: usize,
}

impl<'a> Catalog<'a> {
    fn open(bytes: &'a [u8]) -> Result<Self, AssetCatalogError> {
        if bytes.get(..MAGIC.len()) != Some(MAGIC.as_slice())
            || u32_at(bytes, VERSION_AT)? != VERSION
        {
            return Err(AssetCatalogError::NotACatalog);
        }
        Ok(Self {
            bytes,
            guids_at: offset_at(bytes, GUID_TABLE_AT)?,
            directories_at: offset_at(bytes, DIRECTORY_NAMES_AT)?,
            files_at: offset_at(bytes, FILE_NAMES_AT)?,
            count: offset_at(bytes, RECORD_COUNT_AT)?,
        })
    }

    /// Checks that every section is where the header and the counts say, back to back.
    fn layout(&self) -> Result<Layout, AssetCatalogError> {
        let bytes = self.bytes;
        let end = offset_at(bytes, END_AT)?;
        if end != bytes.len() || offset_at(bytes, FILE_SIZE_AT)? != bytes.len() {
            return Err(AssetCatalogError::Layout(
                "the size in the header is not the file's",
            ));
        }
        let types_at = offset_at(bytes, TYPE_TABLE_AT)?;
        let records_end = self
            .count
            .checked_mul(RECORD_LEN)
            .and_then(|len| len.checked_add(RECORDS_AT))
            .ok_or(AssetCatalogError::Layout("record count"))?;
        if records_end > self.guids_at {
            return Err(AssetCatalogError::Layout("the records run into the GUIDs"));
        }
        if u32_at(bytes, records_end)? != 0 {
            return Err(AssetCatalogError::Layout(
                "the section after the records is not empty",
            ));
        }
        let path_count = offset_at(bytes, records_end + U32_LEN)?;
        let path_entries_at = records_end + 2 * U32_LEN;
        let path_end = path_count
            .checked_mul(PATH_ENTRY_LEN)
            .and_then(|len| len.checked_add(path_entries_at))
            .ok_or(AssetCatalogError::Layout("path count"))?;
        let legacy_count = offset_at(bytes, path_end)?;
        let legacy_end = legacy_count
            .checked_mul(LEGACY_ENTRY_LEN)
            .and_then(|len| len.checked_add(path_end + U32_LEN));
        if legacy_end != Some(self.guids_at) {
            return Err(AssetCatalogError::Layout(
                "the maps do not end at the GUIDs",
            ));
        }
        let tables_ok = self.guids_at <= types_at
            && (types_at - self.guids_at).is_multiple_of(GUID_LEN)
            && types_at <= self.directories_at
            && (self.directories_at - types_at).is_multiple_of(GUID_LEN)
            && self.directories_at <= self.files_at
            && self.files_at <= end;
        if !tables_ok {
            return Err(AssetCatalogError::Layout("GUID, type and name tables"));
        }
        Ok(Layout {
            types_at,
            end,
            records_end,
            path_count,
            path_entries_at,
            path_end,
        })
    }

    /// The offset of record `record`.
    const fn record_at(record: usize) -> usize {
        RECORDS_AT + record * RECORD_LEN
    }

    fn guid(&self, index: usize) -> Result<[u8; GUID_LEN], AssetCatalogError> {
        let at = self.guids_at + index * GUID_LEN;
        self.bytes
            .get(at..at + GUID_LEN)
            .and_then(|slice| <[u8; GUID_LEN]>::try_from(slice).ok())
            .ok_or(AssetCatalogError::Truncated { at })
    }

    /// The asset id of the record at `at`.
    fn key(&self, at: usize) -> Result<AssetKey, AssetCatalogError> {
        let sub_id = u32_at(self.bytes, at + RECORD_SUB_ID)?;
        let guid = self.guid(offset_at(self.bytes, at + RECORD_GUID_INDEX)?)?;
        Ok((guid, sub_id))
    }

    fn file(&self, at: usize) -> Result<&'a str, AssetCatalogError> {
        string_at(
            self.bytes,
            self.files_at + offset_at(self.bytes, at + RECORD_FILE)?,
        )
    }

    fn directory(&self, at: usize) -> Result<&'a str, AssetCatalogError> {
        string_at(
            self.bytes,
            self.directories_at + offset_at(self.bytes, at + RECORD_DIRECTORY)?,
        )
    }

    /// The directory and the file of the record at `at`.
    fn path(&self, at: usize) -> Result<(&'a str, &'a str), AssetCatalogError> {
        Ok((self.directory(at)?, self.file(at)?))
    }
}

/// The paths of the asset ids `wanted` (GUID and sub id) in the catalog `bytes`: directory and
/// file joined. An asset id the catalog does not have is left out.
///
/// # Errors
///
/// Returns [`AssetCatalogError`] when the bytes are not a catalog or are cut short.
pub fn paths_of(
    bytes: &[u8],
    wanted: &HashSet<AssetKey>,
) -> Result<HashMap<AssetKey, String>, AssetCatalogError> {
    let catalog = Catalog::open(bytes)?;
    let mut paths = HashMap::new();
    for record in 0..catalog.count {
        let at = Catalog::record_at(record);
        let key = catalog.key(at)?;
        if !wanted.contains(&key) {
            continue;
        }
        let (directory, file) = catalog.path(at)?;
        paths.insert(key, format!("{directory}{file}"));
    }
    Ok(paths)
}

/// The asset ids of the `.dynamicslice` files (sub id [`SLICE_SUB_ID`]) in folder `folder` and
/// below, by path, in the catalog `bytes`.
///
/// # Errors
///
/// Returns [`AssetCatalogError`] when the bytes are not a catalog or are cut short.
pub fn slice_assets_in(
    bytes: &[u8],
    folder: &str,
) -> Result<HashMap<String, AssetKey>, AssetCatalogError> {
    let catalog = Catalog::open(bytes)?;
    let mut assets = HashMap::new();
    for record in 0..catalog.count {
        let at = Catalog::record_at(record);
        let key = catalog.key(at)?;
        if key.1 != SLICE_SUB_ID {
            continue;
        }
        let (directory, file) = catalog.path(at)?;
        if directory.starts_with(folder) && file.ends_with(DYNAMIC_SLICE_EXTENSION) {
            assets.insert(format!("{directory}{file}"), key);
        }
    }
    Ok(assets)
}

/// An asset as the game finds it by path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogAsset {
    /// Its asset id.
    pub key: AssetKey,
    /// Its type: an index into the catalog's type table.
    pub type_index: u32,
    /// Its size in bytes.
    pub size: u64,
    /// The path its record names.
    pub path: String,
}

/// Finds `path` the way the game does: its name GUID in the path map, then the record of the
/// asset id the map names. `None` when the path is not registered.
///
/// # Errors
///
/// Returns [`AssetCatalogError`] when the bytes are not a catalog or not laid out as known.
pub fn find_asset(bytes: &[u8], path: &str) -> Result<Option<CatalogAsset>, AssetCatalogError> {
    let catalog = Catalog::open(bytes)?;
    let layout = catalog.layout()?;
    let wanted = path_guid(path);
    let mut named = None;
    for entry in 0..layout.path_count {
        let at = layout.path_entries_at + entry * PATH_ENTRY_LEN;
        if catalog.guid(offset_at(bytes, at)?)? == wanted {
            named = Some((
                offset_at(bytes, at + U32_LEN)?,
                u32_at(bytes, at + 2 * U32_LEN)?,
            ));
            break;
        }
    }
    let Some((guid_index, sub_id)) = named else {
        return Ok(None);
    };
    for record in 0..catalog.count {
        let at = Catalog::record_at(record);
        if offset_at(bytes, at + RECORD_GUID_INDEX)? == guid_index
            && u32_at(bytes, at + RECORD_SUB_ID)? == sub_id
        {
            let (directory, file) = catalog.path(at)?;
            return Ok(Some(CatalogAsset {
                key: (catalog.guid(guid_index)?, sub_id),
                type_index: u32_at(bytes, at + RECORD_TYPE)?,
                size: u64_at(bytes, at + RECORD_SIZE)?,
                path: format!("{directory}{file}"),
            }));
        }
    }
    Ok(None)
}

/// An asset to add to the catalog ([`add_assets`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAsset {
    /// Its path: a pak entry (lower case, `/`-separated).
    pub path: String,
    /// Its size in bytes.
    pub size: u64,
    /// The path of a listed asset of the same kind, whose type and sub id it takes; `None`: the
    /// most common type and sub id of the listed assets with its file extension.
    pub like: Option<String>,
}

/// A catalog with assets added ([`add_assets`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtendedCatalog {
    /// The new catalog.
    pub bytes: Vec<u8>,
    /// The paths added (a path the catalog already lists is left as it is).
    pub added: Vec<String>,
}

/// Type and sub id.
type Kind = (u32, u32);

/// Adds `assets` to the catalog `bytes`: for each, a GUID (its path's name GUID, as asset id
/// with the sub id of its kind), a record, a path-map entry and its names. A path the catalog
/// already lists is left out.
///
/// # Errors
///
/// Returns [`AssetCatalogError`] when the bytes are not a catalog laid out as known, or no
/// listed asset gives a new asset's type.
pub fn add_assets(bytes: &[u8], assets: &[NewAsset]) -> Result<ExtendedCatalog, AssetCatalogError> {
    let catalog = Catalog::open(bytes)?;
    let layout = catalog.layout()?;

    // Which paths are listed already: their name GUIDs among the path map's keys.
    let mut by_guid: HashMap<[u8; GUID_LEN], Vec<usize>> = HashMap::new();
    let mut seen = HashSet::new();
    for (at, asset) in assets.iter().enumerate() {
        if seen.insert(asset.path.as_str()) {
            by_guid.entry(path_guid(&asset.path)).or_default().push(at);
        }
    }
    for entry in 0..layout.path_count {
        let key_at = layout.path_entries_at + entry * PATH_ENTRY_LEN;
        by_guid.remove(&catalog.guid(offset_at(bytes, key_at)?)?);
    }
    let mut to_add: Vec<&NewAsset> = by_guid
        .into_values()
        .flatten()
        .map(|at| &assets[at])
        .collect();
    to_add.sort_by(|a, b| a.path.cmp(&b.path));

    let kinds = kinds_of(&catalog, &to_add)?;
    let directories = directory_offsets(&catalog, &layout, &to_add);

    let guid_count = (layout.types_at - catalog.guids_at) / GUID_LEN;
    let directories_len = catalog.files_at - catalog.directories_at;
    let files_len = layout.end - catalog.files_at;
    let mut new_directories: Vec<u8> = Vec::new();
    let mut new_directory_at: HashMap<&str, usize> = HashMap::new();
    let mut new_files: Vec<u8> = Vec::new();
    let mut records = Vec::with_capacity(to_add.len() * RECORD_LEN);
    let mut path_entries = Vec::with_capacity(to_add.len() * PATH_ENTRY_LEN);
    let mut guids = Vec::with_capacity(to_add.len() * GUID_LEN);
    for (at, asset) in to_add.iter().enumerate() {
        let (type_index, sub_id) = kinds[at];
        let (directory, file) = split_path(&asset.path);
        let directory_at = match directories.get(directory) {
            Some(found) => *found,
            None => *new_directory_at.entry(directory).or_insert_with(|| {
                let offset = directories_len + new_directories.len();
                new_directories.extend_from_slice(directory.as_bytes());
                new_directories.push(0);
                offset
            }),
        };
        let file_at = files_len + new_files.len();
        new_files.extend_from_slice(file.as_bytes());
        new_files.push(0);
        let guid_index = word(guid_count + at)?;
        let sub = sub_id.to_le_bytes();
        for part in [
            guid_index.as_slice(),
            &sub,
            &guid_index,
            &sub,
            &type_index.to_le_bytes(),
            &[0; U32_LEN],
            &asset.size.to_le_bytes(),
            &word(directory_at)?,
            &word(file_at)?,
        ] {
            records.extend_from_slice(part);
        }
        path_entries.extend_from_slice(&guid_index);
        path_entries.extend_from_slice(&guid_index);
        path_entries.extend_from_slice(&sub);
        guids.extend_from_slice(&path_guid(&asset.path));
    }

    let mut out = Vec::with_capacity(
        bytes.len()
            + records.len()
            + path_entries.len()
            + guids.len()
            + new_directories.len()
            + new_files.len(),
    );
    out.extend_from_slice(&bytes[..layout.records_end]);
    out.extend_from_slice(&records);
    out.extend_from_slice(&bytes[layout.records_end..layout.records_end + U32_LEN]);
    out.extend_from_slice(&word(layout.path_count + to_add.len())?);
    out.extend_from_slice(&bytes[layout.path_entries_at..layout.path_end]);
    out.extend_from_slice(&path_entries);
    out.extend_from_slice(&bytes[layout.path_end..catalog.guids_at]);
    let guids_at = out.len();
    out.extend_from_slice(&bytes[catalog.guids_at..layout.types_at]);
    out.extend_from_slice(&guids);
    let types_at = out.len();
    out.extend_from_slice(&bytes[layout.types_at..catalog.directories_at]);
    let directories_at = out.len();
    out.extend_from_slice(&bytes[catalog.directories_at..catalog.files_at]);
    out.extend_from_slice(&new_directories);
    let files_at = out.len();
    out.extend_from_slice(&bytes[catalog.files_at..layout.end]);
    out.extend_from_slice(&new_files);
    let end = out.len();
    for (at, value) in [
        (FILE_SIZE_AT, end),
        (GUID_TABLE_AT, guids_at),
        (TYPE_TABLE_AT, types_at),
        (DIRECTORY_NAMES_AT, directories_at),
        (FILE_NAMES_AT, files_at),
        (END_AT, end),
        (RECORD_COUNT_AT, catalog.count + to_add.len()),
    ] {
        out[at..at + U32_LEN].copy_from_slice(&word(value)?);
    }
    Ok(ExtendedCatalog {
        bytes: out,
        added: to_add.iter().map(|asset| asset.path.clone()).collect(),
    })
}

/// A listed asset for [`catalog_of`]: path, type index, sub id and size.
pub type ListedAsset<'p> = (&'p str, u32, u32, u64);

/// A catalog of exactly `assets` (each with its path's name GUID as asset id), laid out as the
/// game's, with `type_count` type GUIDs: for tests and tools.
///
/// # Panics
///
/// When the catalog would outgrow 32-bit offsets.
#[must_use]
pub fn catalog_of(assets: &[ListedAsset<'_>], type_count: usize) -> Vec<u8> {
    let mut directories: Vec<u8> = Vec::new();
    let mut directory_at: HashMap<&str, usize> = HashMap::new();
    let mut files = Vec::new();
    let mut records = Vec::new();
    let mut path_entries = Vec::new();
    let mut guids = Vec::new();
    let small = |value: usize| word(value).expect("a catalog for tests is small");
    for (at, (path, type_index, sub_id, size)) in assets.iter().enumerate() {
        let (directory, file) = split_path(path);
        let directory_offset = *directory_at.entry(directory).or_insert_with(|| {
            let offset = directories.len();
            directories.extend_from_slice(directory.as_bytes());
            directories.push(0);
            offset
        });
        let file_offset = files.len();
        files.extend_from_slice(file.as_bytes());
        files.push(0);
        let guid = small(at);
        let sub = sub_id.to_le_bytes();
        for part in [
            guid.as_slice(),
            &sub,
            &guid,
            &sub,
            &type_index.to_le_bytes(),
            &[0; U32_LEN],
            &size.to_le_bytes(),
            &small(directory_offset),
            &small(file_offset),
        ] {
            records.extend_from_slice(part);
        }
        for part in [guid, guid, sub] {
            path_entries.extend_from_slice(&part);
        }
        guids.extend_from_slice(&path_guid(path));
    }
    let mut bytes = vec![0; RECORDS_AT];
    bytes[..MAGIC.len()].copy_from_slice(MAGIC);
    bytes.extend_from_slice(&records);
    bytes.extend_from_slice(&[0; U32_LEN]);
    bytes.extend_from_slice(&small(assets.len()));
    bytes.extend_from_slice(&path_entries);
    bytes.extend_from_slice(&[0; U32_LEN]);
    let guids_at = bytes.len();
    bytes.extend_from_slice(&guids);
    let types_at = bytes.len();
    bytes.resize(types_at + type_count * GUID_LEN, 0xaa);
    let directories_at = bytes.len();
    bytes.extend_from_slice(&directories);
    let files_at = bytes.len();
    bytes.extend_from_slice(&files);
    let end = bytes.len();
    for (at, value) in [
        (VERSION_AT, 1),
        (FILE_SIZE_AT, end),
        (GUID_TABLE_AT, guids_at),
        (TYPE_TABLE_AT, types_at),
        (DIRECTORY_NAMES_AT, directories_at),
        (FILE_NAMES_AT, files_at),
        (END_AT, end),
        (RECORD_COUNT_AT, assets.len()),
    ] {
        bytes[at..at + U32_LEN].copy_from_slice(&small(value));
    }
    bytes
}

/// The type and sub id of each asset of `assets`: its `like` asset's, or the most common of its
/// extension's.
fn kinds_of(catalog: &Catalog<'_>, assets: &[&NewAsset]) -> Result<Vec<Kind>, AssetCatalogError> {
    let likes: HashSet<(&str, &str)> = assets
        .iter()
        .filter_map(|asset| asset.like.as_deref().map(split_path))
        .collect();
    let extensions: HashSet<&str> = assets
        .iter()
        .filter(|asset| asset.like.is_none())
        .map(|asset| extension(split_path(&asset.path).1))
        .collect();
    let mut like_kinds: HashMap<(&str, &str), Kind> = HashMap::new();
    let mut counts: HashMap<&str, HashMap<Kind, usize>> = HashMap::new();
    if !assets.is_empty() {
        for record in 0..catalog.count {
            let at = Catalog::record_at(record);
            let file = catalog.file(at)?;
            let kind = || -> Result<Kind, AssetCatalogError> {
                Ok((
                    u32_at(catalog.bytes, at + RECORD_TYPE)?,
                    u32_at(catalog.bytes, at + RECORD_SUB_ID)?,
                ))
            };
            let file_extension = extension(file);
            if extensions.contains(file_extension) {
                *counts
                    .entry(file_extension)
                    .or_default()
                    .entry(kind()?)
                    .or_default() += 1;
            }
            if likes.iter().any(|(_, like_file)| *like_file == file) {
                let directory = catalog.directory(at)?;
                if let Some(like) = likes.get(&(directory, file)) {
                    like_kinds.entry(*like).or_insert(kind()?);
                }
            }
        }
    }
    assets
        .iter()
        .map(|asset| {
            let found = match &asset.like {
                Some(like) => like_kinds.get(&split_path(like)).copied(),
                None => counts
                    .get(extension(split_path(&asset.path).1))
                    .and_then(|kinds| {
                        kinds
                            .iter()
                            .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
                            .map(|(kind, _)| *kind)
                    }),
            };
            found.ok_or_else(|| AssetCatalogError::NoTemplate {
                path: asset.path.clone(),
            })
        })
        .collect()
}

/// The offsets of the new assets' directories that the directory table already holds.
fn directory_offsets<'s>(
    catalog: &Catalog<'_>,
    layout: &Layout,
    assets: &[&'s NewAsset],
) -> HashMap<&'s str, usize> {
    let wanted: HashSet<&str> = assets
        .iter()
        .map(|asset| split_path(&asset.path).0)
        .collect();
    let mut found = HashMap::new();
    let table = &catalog.bytes[catalog.directories_at..catalog.files_at.min(layout.end)];
    let mut offset = 0;
    for name in table.split(|byte| *byte == 0) {
        if let Ok(name) = std::str::from_utf8(name)
            && let Some(directory) = wanted.get(name)
        {
            found.entry(*directory).or_insert(offset);
        }
        offset += name.len() + 1;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOAR: [u8; GUID_LEN] = [
        0xdb, 0x96, 0xd7, 0x65, 0xb5, 0x04, 0x59, 0xd9, 0x8c, 0x9e, 0x04, 0xad, 0xaa, 0x9c, 0x94,
        0x85,
    ];

    /// A catalog of two records of one GUID: the dynamic slice (sub 2) and another product.
    fn catalog() -> Vec<u8> {
        let directories = b"\0slices/characters/\0";
        let files = b"boar.dynamicslice\0boar.aislicemetadata\0";
        let records_end = RECORDS_AT + 2 * RECORD_LEN;
        let guids_at = records_end;
        let directories_at = guids_at + GUID_LEN;
        let files_at = directories_at + directories.len();
        let mut bytes = vec![0; directories_at];
        bytes[..4].copy_from_slice(MAGIC);
        let mut put = |at: usize, value: usize| {
            let value = u32::try_from(value).expect("small");
            bytes[at..at + U32_LEN].copy_from_slice(&value.to_le_bytes());
        };
        put(VERSION_AT, 1);
        put(GUID_TABLE_AT, guids_at);
        put(DIRECTORY_NAMES_AT, directories_at);
        put(FILE_NAMES_AT, files_at);
        put(RECORD_COUNT_AT, 2);
        for (record, (file, sub_id)) in [(0, 2), (18, 6)].into_iter().enumerate() {
            let at = RECORDS_AT + record * RECORD_LEN;
            put(at + RECORD_DIRECTORY, 1);
            put(at + RECORD_FILE, file);
            put(at + RECORD_GUID_INDEX, 0);
            put(at + RECORD_SUB_ID, sub_id);
        }
        bytes[guids_at..guids_at + GUID_LEN].copy_from_slice(&BOAR);
        bytes.extend_from_slice(directories);
        bytes.extend_from_slice(files);
        bytes
    }

    #[test]
    fn a_slice_id_gives_its_dynamic_slice() {
        let wanted = HashSet::from([(BOAR, SLICE_SUB_ID), ([0; GUID_LEN], SLICE_SUB_ID)]);
        let paths = paths_of(&catalog(), &wanted).expect("catalog");
        assert_eq!(paths.len(), 1, "an unknown id is left out");
        assert_eq!(
            paths.get(&(BOAR, SLICE_SUB_ID)).map(String::as_str),
            Some("slices/characters/boar.dynamicslice")
        );
    }

    #[test]
    fn a_folder_lists_its_dynamic_slices() {
        let assets = slice_assets_in(&catalog(), "slices/").expect("catalog");
        assert_eq!(
            assets,
            HashMap::from([(
                "slices/characters/boar.dynamicslice".to_owned(),
                (BOAR, SLICE_SUB_ID)
            )]),
            "the other product of the GUID is left out"
        );
        assert!(
            slice_assets_in(&catalog(), "slices/structures/")
                .expect("catalog")
                .is_empty()
        );
    }

    #[test]
    fn another_file_is_not_a_catalog() {
        assert_eq!(
            paths_of(b"PK\x03\x04", &HashSet::new()),
            Err(AssetCatalogError::NotACatalog)
        );
        let mut cut = catalog();
        cut.truncate(RECORDS_AT + RECORD_LEN / 2);
        assert!(matches!(
            paths_of(&cut, &HashSet::new()),
            Err(AssetCatalogError::Truncated { .. })
        ));
    }

    #[test]
    fn a_path_guid_is_the_name_guid_of_the_lower_case_path() {
        // Observed in build 25810808: the path-map key of buildbanner.luac.
        let expected = [
            0x61, 0xd4, 0x79, 0xae, 0x12, 0x85, 0x50, 0x66, 0xbb, 0x8c, 0x05, 0xac, 0x2e, 0xd8,
            0xdd, 0xa2,
        ];
        assert_eq!(
            path_guid("lyshineui/buildbanner/buildbanner.luac"),
            expected
        );
        assert_eq!(
            path_guid("LyShineUI/BuildBanner/BuildBanner.luac"),
            expected
        );
    }

    const SCRIPT: &str = "lyshineui/buildbanner/buildbanner.luac";
    const CANVAS: &str = "lyshineui/buildbanner/buildbanner.dynamicuicanvas";
    const SCRIPT_KIND: Kind = (21, 1);
    const CANVAS_KIND: Kind = (18, 2);

    /// A whole catalog laid out like the game's: two assets (a script and a canvas, each found
    /// by path through the path map), one legacy entry, two type GUIDs.
    fn full_catalog() -> Vec<u8> {
        let assets = [(SCRIPT, SCRIPT_KIND, 1596_u64), (CANVAS, CANVAS_KIND, 4096)];
        let mut directories = Vec::new();
        let mut files = Vec::new();
        let mut records = Vec::new();
        let mut path_entries = Vec::new();
        let mut guids = Vec::new();
        for (at, (path, (type_index, sub_id), size)) in assets.into_iter().enumerate() {
            let (directory, file) = split_path(path);
            if directories.is_empty() {
                directories.extend_from_slice(directory.as_bytes());
                directories.push(0);
            }
            let file_at = u32::try_from(files.len()).expect("small");
            files.extend_from_slice(file.as_bytes());
            files.push(0);
            // GUID 2 * at: the asset; 2 * at + 1: its path's name GUID.
            let guid = u32::try_from(2 * at).expect("small");
            guids.extend_from_slice(&[u8::try_from(at + 1).expect("small"); GUID_LEN]);
            guids.extend_from_slice(&path_guid(path));
            for value in [guid, sub_id, guid, sub_id, type_index, 0] {
                records.extend_from_slice(&value.to_le_bytes());
            }
            records.extend_from_slice(&size.to_le_bytes());
            records.extend_from_slice(&0_u32.to_le_bytes());
            records.extend_from_slice(&file_at.to_le_bytes());
            for value in [guid + 1, guid, sub_id] {
                path_entries.extend_from_slice(&value.to_le_bytes());
            }
        }
        let mut bytes = vec![0; RECORDS_AT];
        bytes[..4].copy_from_slice(MAGIC);
        bytes.extend_from_slice(&records);
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        bytes.extend_from_slice(&2_u32.to_le_bytes());
        bytes.extend_from_slice(&path_entries);
        bytes.extend_from_slice(&1_u32.to_le_bytes());
        for value in [0_u32, 9, 0, SCRIPT_KIND.1] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        let guids_at = bytes.len();
        bytes.extend_from_slice(&guids);
        let types_at = bytes.len();
        bytes.extend_from_slice(&[0xaa; 2 * GUID_LEN]);
        let directories_at = bytes.len();
        bytes.extend_from_slice(&directories);
        let files_at = bytes.len();
        bytes.extend_from_slice(&files);
        let end = bytes.len();
        for (at, value) in [
            (VERSION_AT, 1),
            (FILE_SIZE_AT, end),
            (GUID_TABLE_AT, guids_at),
            (TYPE_TABLE_AT, types_at),
            (DIRECTORY_NAMES_AT, directories_at),
            (FILE_NAMES_AT, files_at),
            (END_AT, end),
            (RECORD_COUNT_AT, 2),
        ] {
            bytes[at..at + U32_LEN].copy_from_slice(&word(value).expect("small"));
        }
        bytes
    }

    fn found(bytes: &[u8], path: &str) -> Option<(Kind, u64, String)> {
        find_asset(bytes, path)
            .expect("catalog")
            .map(|asset| ((asset.type_index, asset.key.1), asset.size, asset.path))
    }

    #[test]
    fn a_listed_path_is_found_through_the_path_map() {
        let bytes = full_catalog();
        assert_eq!(
            found(&bytes, SCRIPT),
            Some((SCRIPT_KIND, 1596, SCRIPT.to_owned()))
        );
        assert_eq!(
            found(&bytes, "lyshineui/projectnp/projectnptest.luac"),
            None
        );
        let built = catalog_of(
            &[
                (SCRIPT, SCRIPT_KIND.0, SCRIPT_KIND.1, 1596),
                (CANVAS, CANVAS_KIND.0, CANVAS_KIND.1, 4096),
            ],
            2,
        );
        assert_eq!(found(&built, SCRIPT), found(&bytes, SCRIPT));
        assert_eq!(found(&built, CANVAS), found(&bytes, CANVAS));
    }

    #[test]
    fn added_assets_are_found_and_the_rest_is_kept() {
        let before = full_catalog();
        let assets = [
            NewAsset {
                path: "lyshineui/projectnp/projectnptest.luac".into(),
                size: 2412,
                like: None,
            },
            NewAsset {
                path: "lyshineui/buildbanner/projectnpbanner.dynamicuicanvas".into(),
                size: 5000,
                like: Some(CANVAS.into()),
            },
            NewAsset {
                path: SCRIPT.into(),
                size: 1,
                like: None,
            },
        ];
        let extended = add_assets(&before, &assets).expect("added");
        assert_eq!(
            extended.added,
            [
                "lyshineui/buildbanner/projectnpbanner.dynamicuicanvas",
                "lyshineui/projectnp/projectnptest.luac"
            ],
            "a path already listed is left out"
        );
        let after = &extended.bytes;
        assert_eq!(
            found(after, "lyshineui/projectnp/projectnptest.luac"),
            Some((
                SCRIPT_KIND,
                2412,
                "lyshineui/projectnp/projectnptest.luac".to_owned()
            ))
        );
        assert_eq!(
            found(
                after,
                "lyshineui/buildbanner/projectnpbanner.dynamicuicanvas"
            ),
            Some((
                CANVAS_KIND,
                5000,
                "lyshineui/buildbanner/projectnpbanner.dynamicuicanvas".to_owned()
            ))
        );
        assert_eq!(found(after, SCRIPT), found(&before, SCRIPT));
        assert_eq!(found(after, CANVAS), found(&before, CANVAS));
        let catalog = Catalog::open(after).expect("open");
        let layout = catalog.layout().expect("still laid out as known");
        assert_eq!(catalog.count, 4);
        assert_eq!(layout.path_count, 4);
        // The new asset's id is its path's name GUID, and the reused directory is not repeated.
        let script = find_asset(after, "lyshineui/projectnp/projectnptest.luac")
            .expect("catalog")
            .expect("found");
        assert_eq!(
            script.key.0,
            path_guid("lyshineui/projectnp/projectnptest.luac")
        );
        let directories = &after[catalog.directories_at..catalog.files_at];
        assert_eq!(
            directories,
            b"lyshineui/buildbanner/\0lyshineui/projectnp/\0"
        );
        // Adding nothing new gives the same bytes.
        let again = add_assets(after, &assets).expect("again");
        assert!(again.added.is_empty());
        assert_eq!(&again.bytes, after);
    }

    #[test]
    fn an_asset_of_an_unknown_kind_or_an_unknown_layout_is_refused() {
        let bytes = full_catalog();
        let unknown = NewAsset {
            path: "lyshineui/projectnp/notes.txt".into(),
            size: 1,
            like: None,
        };
        assert_eq!(
            add_assets(&bytes, &[unknown]),
            Err(AssetCatalogError::NoTemplate {
                path: "lyshineui/projectnp/notes.txt".into()
            })
        );
        let mut changed = bytes.clone();
        let records_end = RECORDS_AT + 2 * RECORD_LEN;
        changed[records_end] = 1;
        assert!(matches!(
            add_assets(&changed, &[]),
            Err(AssetCatalogError::Layout(_))
        ));
        let mut cut = bytes;
        cut.pop();
        assert!(matches!(
            add_assets(&cut, &[]),
            Err(AssetCatalogError::Layout(_))
        ));
    }
}
