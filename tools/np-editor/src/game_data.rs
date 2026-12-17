// SPDX-License-Identifier: AGPL-3.0-or-later
//! The game install as the editor reads it: an index of every file in the paks, and the levels
//! and regions found in it.
//!
//! Later paks win over earlier ones (sorted by path), so an override pak such as `zz-*.pak`
//! replaces a stock file, as it does in the client.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

use nw_formats::pak::find_paks;
use nw_oodle::KrakenDecompressor;

use crate::area::Area;
use crate::pak_dir::{DirEntry, PakDirError, read_directory, read_entry};

/// The folder of the level files inside the paks.
pub const LEVELS_PREFIX: &str = "sharedassets/coatlicue/";
/// The folder of a level's regions, under the level's folder.
const REGIONS_FOLDER: &str = "regions";
/// The prefix of a region's folder name (`r_+04_+01`).
const REGION_PREFIX: &str = "r_";
/// The file name of a region's heightmap.
const HEIGHTMAP_FILE: &str = "region.heightmap";
/// The file name of a region's water tree.
const WATER_FILE: &str = "region.waterqt";
/// The folder of a region's capital files.
const CAPITALS_FOLDER: &str = "capitals/";
/// The suffix of a capital file.
const CAPITALS_SUFFIX: &str = ".capitals.json";
/// Paks whose directories one worker reads at index time.
const PAKS_PER_WORKER: usize = 6;

/// Where one indexed file is: its pak and the values of its directory entry.
#[derive(Debug, Clone, Copy)]
struct Located {
    /// Index into [`GameData::paks`].
    pak: u32,
    method: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    header_offset: u64,
}

/// The files of one region that the editor reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegionFiles {
    /// Path of the heightmap, if the region has one.
    pub heightmap: Option<String>,
    /// Path of the water tree, if the region has one.
    pub water: Option<String>,
    /// Paths of the capital files, sorted.
    pub capitals: Vec<String>,
}

/// A region's place in its level's grid.
pub type RegionKey = (i32, i32);

/// The regions of one level.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Level {
    /// The regions by grid place.
    pub regions: BTreeMap<RegionKey, RegionFiles>,
}

impl Level {
    /// The grid places the level spans: (min x, min y, max x, max y).
    pub fn bounds(&self) -> Option<(i32, i32, i32, i32)> {
        let mut keys = self.regions.keys();
        let &(x, y) = keys.next()?;
        Some(keys.fold((x, y, x, y), |(x0, y0, x1, y1), &(x, y)| {
            (x0.min(x), y0.min(y), x1.max(x), y1.max(y))
        }))
    }
}

/// Error from reading the game install.
#[derive(Debug)]
pub enum GameDataError {
    /// The paks could not be listed.
    Pak(nw_formats::pak::PakError),
    /// A pak could not be read.
    PakFile(PathBuf, PakDirError),
    /// The install has no level files.
    NoLevels(PathBuf),
    /// The path is not in the index.
    Missing(String),
    /// A file of the area folder could not be read.
    Area(String),
}

impl std::fmt::Display for GameDataError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pak(error) => write!(f, "{error}"),
            Self::PakFile(pak, error) => write!(f, "{}: {error}", pak.display()),
            Self::NoLevels(dir) => write!(
                f,
                "no level files found under {}: is this the New World folder?",
                dir.display()
            ),
            Self::Missing(path) => write!(f, "the game has no file {path}"),
            Self::Area(error) => write!(f, "{error}"),
        }
    }
}

impl From<nw_formats::pak::PakError> for GameDataError {
    fn from(error: nw_formats::pak::PakError) -> Self {
        Self::Pak(error)
    }
}

/// The path of a game file as the index spells it: lowercase, with forward slashes.
pub fn game_path(path: &str) -> String {
    path.to_ascii_lowercase().replace('\\', "/")
}

/// The indexed game install.
pub struct GameData {
    /// The game folder.
    pub game_dir: PathBuf,
    /// Every pak, in load order.
    paks: Vec<PathBuf>,
    /// Every file by its [`game_path`].
    index: HashMap<Box<str>, Located>,
    /// The levels that have at least one region, by name.
    pub levels: BTreeMap<String, Level>,
    /// Open handles of the paks that have been read from; a reader takes one out and puts it
    /// back, so several threads read at once.
    open: Mutex<HashMap<u32, Vec<File>>>,
    /// The open area: a folder of changed and new files, read before the paks.
    area: RwLock<Option<Area>>,
}

impl GameData {
    /// Indexes the paks of the install at `game_dir`.
    pub fn open(game_dir: &Path) -> Result<Self, GameDataError> {
        let paks = find_paks(game_dir)?;
        let directory = |path: &PathBuf| {
            let in_pak = |error: PakDirError| GameDataError::PakFile(path.clone(), error);
            let mut file = File::open(path).map_err(|error| in_pak(error.into()))?;
            read_directory(&mut file).map_err(in_pak)
        };
        let listed: Vec<Result<Vec<DirEntry>, GameDataError>> = std::thread::scope(|scope| {
            let workers: Vec<_> = paks
                .chunks(PAKS_PER_WORKER)
                .map(|some| scope.spawn(move || some.iter().map(directory).collect::<Vec<_>>()))
                .collect();
            workers
                .into_iter()
                .flat_map(|worker| worker.join().expect("a pak directory reader panicked"))
                .collect()
        });
        let mut index = HashMap::new();
        for (pak, entries) in listed.into_iter().enumerate() {
            for entry in entries? {
                index.insert(
                    game_path(&entry.path).into_boxed_str(),
                    Located {
                        pak: pak as u32,
                        method: entry.method,
                        crc32: entry.crc32,
                        compressed_size: entry.compressed_size,
                        uncompressed_size: entry.uncompressed_size,
                        header_offset: entry.header_offset,
                    },
                );
            }
        }
        let levels = levels_of(index.keys().map(|path| &**path));
        if levels.is_empty() {
            return Err(GameDataError::NoLevels(game_dir.to_path_buf()));
        }
        Ok(Self {
            game_dir: game_dir.to_path_buf(),
            paks,
            index,
            levels,
            open: Mutex::new(HashMap::new()),
            area: RwLock::new(None),
        })
    }

    /// Opens an area over the paks, or closes the open one with `None`.
    pub fn set_area(&self, area: Option<Area>) {
        *self
            .area
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = area;
    }

    /// Looks at the open area, if there is one.
    pub fn area<T>(&self, look: impl FnOnce(&Area) -> T) -> Option<T> {
        self.area
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(look)
    }

    /// Changes the open area, if there is one.
    pub fn area_mut<T>(&self, change: impl FnOnce(&mut Area) -> T) -> Option<T> {
        self.area
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
            .map(change)
    }

    /// The capital files of a region, sorted: the paks' and the open area's.
    pub fn capital_files(&self, level: &str, key: RegionKey) -> Vec<String> {
        let mut files = self
            .levels
            .get(level)
            .and_then(|found| found.regions.get(&key))
            .map(|files| files.capitals.clone())
            .unwrap_or_default();
        let folder = format!("{}{CAPITALS_FOLDER}", region_folder(level, key));
        let own = self.area(|area| {
            area.paths(|path| path.starts_with(&folder) && path.ends_with(CAPITALS_SUFFIX))
        });
        for path in own.unwrap_or_default() {
            if !files.contains(&path) {
                files.push(path);
            }
        }
        files.sort();
        files
    }

    /// Number of paks in the install.
    pub fn pak_count(&self) -> usize {
        self.paks.len()
    }

    /// Number of indexed files.
    pub fn indexed_files(&self) -> usize {
        self.index.len()
    }

    /// Whether the paks have the file `path` (a [`game_path`]), whatever the open area has.
    pub fn in_paks(&self, path: &str) -> bool {
        self.index.contains_key(path)
    }

    /// Whether the install or the open area has the file `path` (a [`game_path`]).
    pub fn has(&self, path: &str) -> bool {
        self.index.contains_key(path) || self.area(|area| area.has(path)) == Some(true)
    }

    /// The indexed paths that pass `select`, sorted.
    pub fn paths(&self, select: impl Fn(&str) -> bool) -> Vec<&str> {
        let mut paths: Vec<&str> = self
            .index
            .keys()
            .map(|path| &**path)
            .filter(|path| select(path))
            .collect();
        paths.sort_unstable();
        paths
    }

    /// The decoded size of the file `path`, if the install has it.
    pub fn size_of(&self, path: &str) -> Option<u64> {
        Some(self.index.get(path)?.uncompressed_size)
    }

    /// Where the file `path` is read from: the open area, or the file name of its pak.
    pub fn pak_of(&self, path: &str) -> Option<String> {
        let key = game_path(path);
        if let Some(Some(name)) = self.area(|area| area.has(&key).then(|| area.name())) {
            return Some(format!("area {name}"));
        }
        let located = self.index.get(key.as_str())?;
        self.paks
            .get(located.pak as usize)?
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    }

    /// Reads one file by its path, from the open area if it has the file, else from the paks.
    /// The path's case and slashes do not matter.
    pub fn read(&self, path: &str) -> Result<Vec<u8>, GameDataError> {
        let key = game_path(path);
        if let Some(Some(read)) = self.area(|area| area.read(&key)) {
            return read.map_err(GameDataError::Area);
        }
        let located = *self
            .index
            .get(key.as_str())
            .ok_or_else(|| GameDataError::Missing(path.to_owned()))?;
        let pak = &self.paks[located.pak as usize];
        let in_pak = |error: PakDirError| GameDataError::PakFile(pak.clone(), error);
        let pooled = self
            .open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&located.pak)
            .and_then(Vec::pop);
        let mut file = match pooled {
            Some(file) => file,
            None => File::open(pak).map_err(|error| in_pak(error.into()))?,
        };
        let entry = DirEntry {
            path: key,
            method: located.method,
            compressed_size: located.compressed_size,
            uncompressed_size: located.uncompressed_size,
            crc32: located.crc32,
            header_offset: located.header_offset,
        };
        let read = read_entry(&mut file, &entry, &KrakenDecompressor).map_err(in_pak);
        self.open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(located.pak)
            .or_default()
            .push(file);
        read
    }
}

/// The grid place of a region folder name such as `r_+04_+01`.
pub fn parse_region_name(name: &str) -> Option<RegionKey> {
    let (x, y) = name.strip_prefix(REGION_PREFIX)?.split_once('_')?;
    Some((x.parse().ok()?, y.parse().ok()?))
}

/// The folder of a region of a level, with its last slash.
pub fn region_folder(level: &str, key: RegionKey) -> String {
    format!(
        "{LEVELS_PREFIX}{level}/{REGIONS_FOLDER}/{}/",
        region_name(key)
    )
}

/// The folder name of the region at a grid place.
pub fn region_name(key: RegionKey) -> String {
    format!("{REGION_PREFIX}{:+03}_{:+03}", key.0, key.1)
}

/// Groups lowercase level paths into levels and regions.
fn levels_of<'a>(paths: impl Iterator<Item = &'a str>) -> BTreeMap<String, Level> {
    let mut levels: BTreeMap<String, Level> = BTreeMap::new();
    for path in paths {
        let Some(rest) = path.strip_prefix(LEVELS_PREFIX) else {
            continue;
        };
        let mut parts = rest.splitn(4, '/');
        let (Some(level), Some(folder), Some(region), Some(file)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if folder != REGIONS_FOLDER {
            continue;
        }
        let Some(key) = parse_region_name(region) else {
            continue;
        };
        let is_capitals = file.starts_with(CAPITALS_FOLDER) && file.ends_with(CAPITALS_SUFFIX);
        if file != HEIGHTMAP_FILE && file != WATER_FILE && !is_capitals {
            continue;
        }
        let files = levels
            .entry(level.to_owned())
            .or_default()
            .regions
            .entry(key)
            .or_default();
        if file == HEIGHTMAP_FILE {
            files.heightmap = Some(path.to_owned());
        } else if file == WATER_FILE {
            files.water = Some(path.to_owned());
        } else {
            files.capitals.push(path.to_owned());
        }
    }
    for level in levels.values_mut() {
        for files in level.regions.values_mut() {
            files.capitals.sort();
        }
    }
    levels
}

/// The short name of a capital file: its file name without the suffix.
pub fn capital_file_name(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(CAPITALS_SUFFIX).unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_names_parse_and_format() {
        assert_eq!(parse_region_name("r_+04_+01"), Some((4, 1)));
        assert_eq!(parse_region_name("r_-01_+12"), Some((-1, 12)));
        assert_eq!(parse_region_name("regions"), None);
        assert_eq!(region_name((4, 1)), "r_+04_+01");
        assert_eq!(region_name((-1, 12)), "r_-01_+12");
    }

    #[test]
    fn level_paths_group_by_level_and_region() {
        let paths = [
            "sharedassets/coatlicue/world/regions/r_+00_+01/region.heightmap",
            "sharedassets/coatlicue/world/regions/r_+00_+01/region.waterqt",
            "sharedassets/coatlicue/world/regions/r_+00_+01/capitals/b/b.capitals.json",
            "sharedassets/coatlicue/world/regions/r_+00_+01/capitals/a/a.capitals.json",
            "sharedassets/coatlicue/world/regions/r_+00_+01/capitals/a/a.chunks",
            "sharedassets/coatlicue/world/regions/r_+02_+01/region.heightmap",
            "sharedassets/coatlicue/world/world.json",
            "sharedassets/coatlicue/other/regions/r_+00_+00/region.distribution",
        ];
        let levels = levels_of(paths.into_iter());
        assert_eq!(levels.len(), 1);
        let world = &levels["world"];
        assert_eq!(world.bounds(), Some((0, 1, 2, 1)));
        let region = &world.regions[&(0, 1)];
        assert!(region.heightmap.is_some() && region.water.is_some());
        assert_eq!(
            region.capitals,
            [
                "sharedassets/coatlicue/world/regions/r_+00_+01/capitals/a/a.capitals.json",
                "sharedassets/coatlicue/world/regions/r_+00_+01/capitals/b/b.capitals.json",
            ]
        );
        assert_eq!(capital_file_name(&region.capitals[0]), "a");
    }
}
