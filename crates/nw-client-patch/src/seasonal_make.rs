// SPDX-License-Identifier: GPL-3.0-or-later
//! The owner's side of [`crate::seasonal`]: a recipe from a built event pak, the older build it
//! takes from and today's game. Each file of the pak becomes its base (the older build's file or
//! today's, the one that gives the smaller patch) and a patch when it differs.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use nw_formats::asset_catalog::ASSET_CATALOG_PAK;
use nw_formats::optimized_catalog::{OPTIMIZED_CATALOG_ENTRY, listed_paths};
use nw_formats::pak::find_paks;

use crate::seasonal::{
    Origin, PAK_PREFIX, PakReader, Recipe, RecipeFile, SeasonalError, SourcePak, SteamSource,
    tail_start,
};
use crate::{PATCH_PAK_NAME, delta, sha256_hex};

/// What to make a recipe of.
#[derive(Debug, Clone)]
pub struct MakeInput {
    /// The built event pak.
    pub event_pak: PathBuf,
    /// The older build's install root (with `assets`).
    pub source_root: PathBuf,
    /// Today's game install root (with `assets`).
    pub game_root: PathBuf,
    /// The event's schedule id.
    pub schedule: String,
    /// The recipe serial.
    pub serial: u64,
    /// Owner note.
    pub title: String,
    /// The pak name players get.
    pub pak: String,
    /// Steam app, depot and manifest of the older build.
    pub steam: (u32, u32, String),
}

/// What went into a recipe.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MakeReport {
    /// Files taken as they are from the older build.
    pub source_as_is: usize,
    /// Files taken as they are from today's game.
    pub game_as_is: usize,
    /// Files patched from the older build.
    pub source_patched: usize,
    /// Files patched from today's game.
    pub game_patched: usize,
    /// Files of our own.
    pub ours: usize,
    /// Bytes of all patches.
    pub patch_bytes: usize,
    /// Catalog rows taken from the older build.
    pub catalog_rows: usize,
    /// Paths the event pak's catalog lists that neither build lists (the interface update's).
    pub catalog_unknown: Vec<String>,
}

/// Every pak of one install, open, and where each path is first found.
struct Install {
    root: PathBuf,
    paks: Vec<(String, PakReader)>,
    by_path: HashMap<String, usize>,
}

impl Install {
    fn open(root: &Path, skip_ours: bool) -> Result<Self, SeasonalError> {
        let found = find_paks(root).map_err(|error| SeasonalError::Io {
            path: root.to_path_buf(),
            message: error.to_string(),
        })?;
        let mut paks = Vec::new();
        let mut by_path = HashMap::new();
        for path in found {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if skip_ours
                && (name == PATCH_PAK_NAME
                    || name.starts_with(PAK_PREFIX)
                    || name.contains("projectnp"))
            {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let reader = PakReader::open(&path)?;
            for entry in reader.paths() {
                by_path
                    .entry(entry.to_ascii_lowercase())
                    .or_insert(paks.len());
            }
            paks.push((rel, reader));
        }
        Ok(Self {
            root: root.to_path_buf(),
            paks,
            by_path,
        })
    }

    /// The file at `path`: its pak (relative to the root) and bytes.
    fn read(&mut self, path: &str) -> Result<Option<(String, Vec<u8>)>, SeasonalError> {
        let Some(&index) = self.by_path.get(&path.to_ascii_lowercase()) else {
            return Ok(None);
        };
        let (rel, reader) = &mut self.paks[index];
        Ok(Some((rel.clone(), reader.read(path)?)))
    }

    fn catalog_paths(&self) -> Result<HashSet<String>, SeasonalError> {
        let mut engine = PakReader::open(&self.root.join("assets").join(ASSET_CATALOG_PAK))?;
        let catalog = engine.read(OPTIMIZED_CATALOG_ENTRY)?;
        listed_paths(&catalog).map_err(|error| SeasonalError::Catalog(error.to_string()))
    }
}

fn total_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|item| {
            let path = item.path();
            if path.is_dir() {
                total_bytes(&path)
            } else {
                item.metadata().map(|meta| meta.len()).unwrap_or(0)
            }
        })
        .sum()
}

/// Makes the recipe that rebuilds `input.event_pak`.
///
/// # Errors
///
/// Returns [`SeasonalError`] when a pak cannot be read or the recipe breaks a rule.
pub fn make_recipe(input: &MakeInput) -> Result<(Recipe, MakeReport), SeasonalError> {
    let mut source = Install::open(&input.source_root, false)?;
    let mut game = Install::open(&input.game_root, true)?;
    let mut event = PakReader::open(&input.event_pak)?;
    let mut report = MakeReport::default();

    let event_catalog = event.read(OPTIMIZED_CATALOG_ENTRY)?;
    let event_paths =
        listed_paths(&event_catalog).map_err(|error| SeasonalError::Catalog(error.to_string()))?;
    let game_paths = game.catalog_paths()?;
    let source_paths = source.catalog_paths()?;
    let mut catalog = Vec::new();
    for path in event_paths.difference(&game_paths) {
        if source_paths.contains(path) {
            catalog.push(path.clone());
        } else {
            report.catalog_unknown.push(path.clone());
        }
    }
    catalog.sort();
    report.catalog_unknown.sort();
    report.catalog_rows = catalog.len();

    let mut names: Vec<String> = event
        .paths()
        .map(str::to_owned)
        .filter(|path| !path.eq_ignore_ascii_case(OPTIMIZED_CATALOG_ENTRY))
        .collect();
    names.sort();
    let mut files = Vec::with_capacity(names.len());
    let mut source_paks = BTreeSet::new();
    source_paks.insert(format!("assets/{ASSET_CATALOG_PAK}"));
    for path in names {
        let bytes = event.read(&path)?;
        let sha256 = sha256_hex(&bytes);
        let mut options = Vec::new();
        if let Some((pak, base)) = source.read(&path)? {
            options.push((Origin::Source, pak, base));
        }
        if let Some((pak, base)) = game.read(&path)? {
            options.push((Origin::Game, pak, base));
        }
        let same = options
            .iter()
            .position(|(_, _, base)| sha256_hex(base) == sha256);
        let (from, pak, base, patch) = match same {
            Some(index) => {
                let (from, pak, base) = options.swap_remove(index);
                (from, pak, base, None)
            }
            None => {
                let mut best: Option<(Origin, String, Vec<u8>, Vec<u8>)> = None;
                for (from, pak, base) in options {
                    let patch = delta::diff(&base, &bytes);
                    if best
                        .as_ref()
                        .is_none_or(|found| patch.len() < found.3.len())
                    {
                        best = Some((from, pak, base, patch));
                    }
                }
                let (from, pak, base, patch) = best.unwrap_or_else(|| {
                    (
                        Origin::Ours,
                        String::new(),
                        Vec::new(),
                        delta::diff(&[], &bytes),
                    )
                });
                report.patch_bytes += patch.len();
                (from, pak, base, Some(patch))
            }
        };
        match (from, patch.is_some()) {
            (Origin::Source, false) => report.source_as_is += 1,
            (Origin::Source, true) => report.source_patched += 1,
            (Origin::Game, false) => report.game_as_is += 1,
            (Origin::Game, true) => report.game_patched += 1,
            (Origin::Ours, _) => report.ours += 1,
        }
        if from == Origin::Source {
            source_paks.insert(pak.clone());
        }
        files.push(RecipeFile {
            path,
            size: bytes.len() as u64,
            sha256,
            from,
            pak,
            entry: None,
            base_sha256: sha256_hex(&base),
            patch: patch.map(|patch| BASE64.encode(patch)),
        });
    }

    let mut engine = PakReader::open(&input.source_root.join("assets").join(ASSET_CATALOG_PAK))?;
    let source_catalog = engine.read(OPTIMIZED_CATALOG_ENTRY)?;
    let paks = source_paks
        .into_iter()
        .map(|path| {
            let full = input.source_root.join(&path);
            let size = std::fs::metadata(&full)
                .map_err(|error| SeasonalError::Io {
                    path: full.clone(),
                    message: error.to_string(),
                })?
                .len();
            let ranges = needed_ranges(&full, &path, &files, size)?;
            Ok(SourcePak { path, size, ranges })
        })
        .collect::<Result<Vec<_>, SeasonalError>>()?;
    let (app, depot, manifest) = input.steam.clone();
    let recipe = Recipe {
        schedule: input.schedule.clone(),
        serial: input.serial,
        title: input.title.clone(),
        pak: input.pak.clone(),
        source: SteamSource {
            app,
            depot,
            manifest,
            bytes: total_bytes(&input.source_root),
            paks,
            catalog_sha256: sha256_hex(&source_catalog),
        },
        catalog,
        files,
    };
    recipe.validate()?;
    Ok((recipe, report))
}

/// The byte ranges of the older pak `full` (`rel` under the build's root, `size` bytes) that
/// the recipe reads: each source file's entry, the catalog entry if it holds the catalog, and
/// the central directory to the end; sorted, with touching ranges joined.
fn needed_ranges(
    full: &Path,
    rel: &str,
    files: &[RecipeFile],
    size: u64,
) -> Result<Vec<[u64; 2]>, SeasonalError> {
    let mut reader = PakReader::open(full)?;
    let mut spans = Vec::new();
    for file in files {
        if file.from == Origin::Source && file.pak == rel {
            spans.push(reader.span(file.base_entry())?);
        }
    }
    if rel.eq_ignore_ascii_case(&format!("assets/{ASSET_CATALOG_PAK}")) {
        spans.push(reader.span(OPTIMIZED_CATALOG_ENTRY)?);
    }
    spans.push(tail_start(reader.central_directory_start(), size)..size);
    spans.sort_by_key(|span| span.start);
    let mut ranges: Vec<[u64; 2]> = Vec::with_capacity(spans.len());
    for span in spans {
        match ranges.last_mut() {
            Some(last) if span.start <= last[1] => last[1] = last[1].max(span.end),
            _ => ranges.push([span.start, span.end]),
        }
    }
    Ok(ranges)
}
