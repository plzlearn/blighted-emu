// SPDX-License-Identifier: GPL-3.0-or-later
//! Applying a manifest to the player's install: read each named entry from the game's own pak,
//! check its hash, apply the edits, and write every changed entry to the override pak.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use nw_formats::asset_catalog::{ASSET_CATALOG_PAK, NewAsset};
use nw_formats::optimized_catalog::{
    OPTIMIZED_CATALOG_ENTRY, add_optimized_assets, resize_optimized_assets,
};
use nw_formats::pak::{PakArchive, PakEntry};
use nw_oodle::KrakenDecompressor;
use serde::{Deserialize, Serialize};

use crate::bundle::{BundleError, Edit, FilePatch, Manifest, PUBLIC_KEY_LEN, open_bundle};
use crate::zip_writer::{StoredEntry, write_stored_zip};
use crate::{PATCH_PAK_NAME, canvas, datasheet_rows, loc, lua, sha256_hex};

/// What the launcher keeps next to the override pak: the serial applied and how to tell that
/// nothing changed since.
pub const STATE_FILE_NAME: &str = "projectnp-patch.state.json";
const TEMP_SUFFIX: &str = ".tmp";

/// Why a manifest cannot be applied at all. (A single file that cannot be patched is not an
/// error: it is skipped and reported in [`Report::files`].)
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    /// The bundle is refused.
    #[error(transparent)]
    Bundle(#[from] BundleError),
    /// A newer bundle was applied before; an older one is never applied over it.
    #[error("bundle {offered} is older than the applied bundle {applied}")]
    Older {
        /// Serial applied.
        applied: u64,
        /// Serial offered.
        offered: u64,
    },
    /// A file in the assets folder cannot be read or written.
    #[error("{}: {source}", .path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// The error.
        #[source]
        source: std::io::Error,
    },
    /// The override pak would be too large for a plain ZIP.
    #[error("the override pak would be too large")]
    TooLarge,
}

/// What happened to one file of the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum FileOutcome {
    /// Edited and written to the override pak.
    Applied,
    /// Left as shipped.
    Skipped {
        /// Why.
        reason: String,
    },
}

/// The [`FileReport::pak`] of a file carried in the bundle ([`crate::NewFile`]).
pub const NEW_FILE_SOURCE: &str = "(bundle)";

/// One file of the manifest and its outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileReport {
    /// The game's pak.
    pub pak: String,
    /// The entry.
    pub entry: String,
    /// What happened.
    pub outcome: FileOutcome,
}

/// The result of [`apply`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The bundle's serial.
    pub serial: u64,
    /// One report per file of the manifest.
    pub files: Vec<FileReport>,
    /// Whether an override pak now exists.
    pub pak_written: bool,
}

/// What [`plan`] decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// This bundle is applied and nothing it read has changed.
    UpToDate,
    /// The bundle is new, or the game files or the override pak changed: apply it.
    Apply,
    /// A newer bundle was applied before.
    Older {
        /// Serial applied.
        applied: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SourceStamp {
    pak: String,
    size: u64,
    modified: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct State {
    serial: u64,
    /// SHA-256 of the override pak written; `None` when there is none.
    pak_sha256: Option<String>,
    /// The game's paks read, as they were.
    sources: Vec<SourceStamp>,
    /// Set by [`revert`]: stay stock until a newer bundle.
    #[serde(default)]
    reverted: bool,
    files: Vec<FileReport>,
}

fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> ApplyError + '_ {
    move |source| ApplyError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn read_state(assets_dir: &Path) -> Option<State> {
    let bytes = fs::read(assets_dir.join(STATE_FILE_NAME)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn stamp(assets_dir: &Path, pak: &str) -> Option<SourceStamp> {
    let metadata = fs::metadata(assets_dir.join(pak)).ok()?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_secs());
    Some(SourceStamp {
        pak: pak.to_owned(),
        size: metadata.len(),
        modified,
    })
}

/// Whether the files the state was made from are unchanged.
fn intact(assets_dir: &Path, state: &State) -> bool {
    let sources_same = state
        .sources
        .iter()
        .all(|source| stamp(assets_dir, &source.pak).as_ref() == Some(source));
    let pak = assets_dir.join(PATCH_PAK_NAME);
    let pak_same = match &state.pak_sha256 {
        Some(hash) => fs::read(&pak).is_ok_and(|bytes| sha256_hex(&bytes) == *hash),
        None => !pak.exists(),
    };
    sources_same && pak_same
}

/// Decides whether `manifest` must be applied to the install at `assets_dir`.
pub fn plan(assets_dir: &Path, manifest: &Manifest) -> Plan {
    match read_state(assets_dir) {
        Some(state) if state.serial > manifest.serial => Plan::Older {
            applied: state.serial,
        },
        Some(state) if state.serial == manifest.serial && state.reverted => Plan::UpToDate,
        Some(state) if state.serial == manifest.serial && intact(assets_dir, &state) => {
            Plan::UpToDate
        }
        _ => Plan::Apply,
    }
}

/// The launcher's one call: checks the bundle, and applies it when [`plan`] says so, calling
/// `on_apply(serial)` first (to show the player one line). `Ok(None)` when it was up to date.
pub fn update(
    assets_dir: &Path,
    bundle: &[u8],
    public_key: &[u8; PUBLIC_KEY_LEN],
    on_apply: impl FnOnce(u64),
) -> Result<Option<Report>, ApplyError> {
    let manifest = open_bundle(bundle, public_key)?;
    match plan(assets_dir, &manifest) {
        Plan::UpToDate => Ok(None),
        Plan::Older { applied } => Err(ApplyError::Older {
            applied,
            offered: manifest.serial,
        }),
        Plan::Apply => {
            on_apply(manifest.serial);
            apply(assets_dir, &manifest).map(Some)
        }
    }
}

/// Applies a checked manifest (from [`crate::open_bundle`]). The game's paks are only read.
pub fn apply(assets_dir: &Path, manifest: &Manifest) -> Result<Report, ApplyError> {
    if let Some(state) = read_state(assets_dir)
        && state.serial > manifest.serial
    {
        return Err(ApplyError::Older {
            applied: state.serial,
            offered: manifest.serial,
        });
    }
    let mut by_pak: BTreeMap<&str, Vec<&FilePatch>> = BTreeMap::new();
    for file in &manifest.files {
        by_pak.entry(file.pak.as_str()).or_default().push(file);
    }
    let mut written = Vec::new();
    let mut reports = Vec::new();
    let mut sources = Vec::new();
    // Paths the game's paks do not have: the catalog must list them, or the game cannot load them.
    let mut new_assets = Vec::new();
    // Edited files and their written sizes: the catalog must give each file's size, or the game
    // reads a grown file cut short (presets serials 19 to 25: the script did not load).
    let mut resized: Vec<(String, u64)> = Vec::new();
    for (pak, files) in by_pak {
        let path = assets_dir.join(pak);
        let opened = PakArchive::open(&path).and_then(|mut archive| {
            let entries = archive.entries()?;
            Ok((archive, entries))
        });
        let (mut archive, entries) = match opened {
            Ok(found) => found,
            Err(error) => {
                for file in files {
                    reports.push(skipped(file, format!("cannot read {pak}: {error}")));
                }
                continue;
            }
        };
        if let Some(stamp) = stamp(assets_dir, pak) {
            sources.push(stamp);
        }
        let index: BTreeMap<&str, &PakEntry> = entries
            .iter()
            .map(|entry| (entry.path.as_str(), entry))
            .collect();
        for file in files {
            match patch_one(&mut archive, &index, file) {
                Ok(data) => {
                    if file.copy_to.is_some() {
                        new_assets.push(NewAsset {
                            path: file.output_path().to_owned(),
                            size: data.len() as u64,
                            like: Some(file.entry.clone()),
                        });
                    } else {
                        // The catalog changes only where its size is not the written file's.
                        resized.push((file.entry.clone(), data.len() as u64));
                    }
                    written.push(StoredEntry {
                        path: file.output_path().to_owned(),
                        data,
                    });
                    reports.push(FileReport {
                        pak: file.pak.clone(),
                        entry: file.output_path().to_owned(),
                        outcome: FileOutcome::Applied,
                    });
                }
                Err(reason) => reports.push(skipped(file, reason)),
            }
        }
    }
    // Our own files: checked by `Manifest::validate` when the bundle was opened.
    for file in &manifest.new_files {
        let report = |outcome| FileReport {
            pak: NEW_FILE_SOURCE.to_owned(),
            entry: file.path.clone(),
            outcome,
        };
        match file.bytes() {
            Ok(data) => {
                new_assets.push(NewAsset {
                    path: file.path.clone(),
                    size: data.len() as u64,
                    like: None,
                });
                written.push(StoredEntry {
                    path: file.path.clone(),
                    data,
                });
                reports.push(report(FileOutcome::Applied));
            }
            Err(reason) => reports.push(report(FileOutcome::Skipped { reason })),
        }
    }
    if !new_assets.is_empty() || !resized.is_empty() {
        let report = |outcome| FileReport {
            pak: ASSET_CATALOG_PAK.to_owned(),
            entry: OPTIMIZED_CATALOG_ENTRY.to_owned(),
            outcome,
        };
        match extended_catalog(assets_dir, &new_assets, &resized) {
            Ok(Some(data)) => {
                written.push(StoredEntry {
                    path: OPTIMIZED_CATALOG_ENTRY.to_owned(),
                    data,
                });
                reports.push(report(FileOutcome::Applied));
            }
            Ok(None) => {}
            Err(reason) => reports.push(report(FileOutcome::Skipped {
                reason: format!(
                    "new paths or sizes not registered, the game will not load them: {reason}"
                ),
            })),
        }
        if let Some(stamp) = stamp(assets_dir, ASSET_CATALOG_PAK) {
            sources.push(stamp);
        }
    }
    let pak_path = assets_dir.join(PATCH_PAK_NAME);
    let pak_sha256 = if written.is_empty() {
        remove_if_present(&pak_path)?;
        None
    } else {
        let bytes = write_stored_zip(&written).ok_or(ApplyError::TooLarge)?;
        write_atomically(&pak_path, &bytes)?;
        Some(sha256_hex(&bytes))
    };
    let state = State {
        serial: manifest.serial,
        pak_sha256,
        sources,
        reverted: false,
        files: reports.clone(),
    };
    write_state(assets_dir, &state)?;
    Ok(Report {
        serial: manifest.serial,
        files: reports,
        pak_written: state.pak_sha256.is_some(),
    })
}

/// Removes the override pak; the install is stock again. The serial is kept, so the same
/// bundle is not applied again; a newer one is. `Ok(true)` when a pak was removed.
pub fn revert(assets_dir: &Path) -> Result<bool, ApplyError> {
    let pak_path = assets_dir.join(PATCH_PAK_NAME);
    let removed = pak_path.exists();
    remove_if_present(&pak_path)?;
    if let Some(mut state) = read_state(assets_dir) {
        state.pak_sha256 = None;
        state.reverted = true;
        write_state(assets_dir, &state)?;
    }
    Ok(removed)
}

fn skipped(file: &FilePatch, reason: String) -> FileReport {
    FileReport {
        pak: file.pak.clone(),
        entry: file.output_path().to_owned(),
        outcome: FileOutcome::Skipped { reason },
    }
}

/// Reads one entry, checks it is the file the manifest names, and applies its edits.
fn patch_one(
    archive: &mut PakArchive<fs::File>,
    index: &BTreeMap<&str, &PakEntry>,
    file: &FilePatch,
) -> Result<Vec<u8>, String> {
    let entry = index
        .get(file.entry.as_str())
        .ok_or_else(|| "the entry is not in this pak".to_owned())?;
    if entry.uncompressed_size != file.size {
        return Err(format!(
            "the entry is {} bytes, the patch was made for {} bytes (game updated?)",
            entry.uncompressed_size, file.size
        ));
    }
    let original = archive
        .read(entry, &KrakenDecompressor)
        .map_err(|error| error.to_string())?;
    let found = sha256_hex(&original);
    if found != file.sha256 {
        return Err(format!(
            "the entry has SHA-256 {found}, the patch was made for {} (game updated?)",
            file.sha256
        ));
    }
    apply_edits(original, &file.edits)
}

/// Applies `edits` in order to one entry's bytes.
pub(crate) fn apply_edits(mut bytes: Vec<u8>, edits: &[Edit]) -> Result<Vec<u8>, String> {
    let element = |e: &crate::ElementRef| e.id_value().ok_or_else(|| format!("bad id {}", e.id));
    for (at, edit) in edits.iter().enumerate() {
        let result = match edit {
            Edit::LocText {
                key,
                original,
                text,
            } => loc::set_text(&bytes, key, original, text).map_err(|e| e.to_string()),
            Edit::CanvasEnabled {
                element: e,
                enabled,
            } => canvas::set_enabled(&bytes, element(e)?, &e.name, *enabled)
                .map_err(|e| e.to_string()),
            Edit::CanvasOffsets {
                element: e,
                offsets,
            } => canvas::set_offsets(&bytes, element(e)?, &e.name, *offsets)
                .map_err(|e| e.to_string()),
            Edit::CanvasReparent {
                element: e,
                from,
                to,
                index,
            } => canvas::reparent(
                &bytes,
                (element(e)?, &e.name),
                (element(from)?, &from.name),
                (element(to)?, &to.name),
                *index,
            )
            .map_err(|e| e.to_string()),
            Edit::LuaFunction {
                function,
                sha256,
                max_stack,
                code,
            } => lua::replace_function(&bytes, function, sha256, *max_stack, code)
                .map_err(|e| e.to_string()),
            Edit::DatasheetRow {
                key_column,
                key,
                base,
                cells,
            } => datasheet_rows::append(&bytes, key_column, key, base.as_deref(), cells),
        };
        bytes = result.map_err(|reason| format!("edit {}: {reason}", at + 1))?;
    }
    Ok(bytes)
}

/// The game's optimized asset catalog (the one it resolves paths through) with `assets` added
/// and the edited files of `resized` at their new sizes; `None` when it needs no change.
fn extended_catalog(
    assets_dir: &Path,
    assets: &[NewAsset],
    resized: &[(String, u64)],
) -> Result<Option<Vec<u8>>, String> {
    let mut archive = PakArchive::open(&assets_dir.join(ASSET_CATALOG_PAK))
        .map_err(|error| format!("cannot read {ASSET_CATALOG_PAK}: {error}"))?;
    let entries = archive.entries().map_err(|error| error.to_string())?;
    let entry = entries
        .iter()
        .find(|entry| entry.path == OPTIMIZED_CATALOG_ENTRY)
        .ok_or_else(|| format!("{ASSET_CATALOG_PAK} has no {OPTIMIZED_CATALOG_ENTRY}"))?;
    let catalog = archive
        .read(entry, &KrakenDecompressor)
        .map_err(|error| error.to_string())?;
    let extended = add_optimized_assets(&catalog, assets).map_err(|error| error.to_string())?;
    let sizes: Vec<(&str, u64)> = resized
        .iter()
        .map(|(path, size)| (path.as_str(), *size))
        .collect();
    let (bytes, changed) =
        resize_optimized_assets(&extended.bytes, &sizes).map_err(|error| error.to_string())?;
    Ok((!extended.added.is_empty() || !changed.is_empty()).then_some(bytes))
}

fn remove_if_present(path: &Path) -> Result<(), ApplyError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(path)(error)),
    }
}

/// Writes next to `path`, then renames over it, so a reader never sees half a file.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), ApplyError> {
    let mut temp = path.as_os_str().to_owned();
    temp.push(TEMP_SUFFIX);
    let temp = PathBuf::from(temp);
    fs::write(&temp, bytes).map_err(io_error(&temp))?;
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        io_error(path)(error)
    })
}

fn write_state(assets_dir: &Path, state: &State) -> Result<(), ApplyError> {
    let mut bytes = serde_json::to_vec_pretty(state).map_err(|error| ApplyError::Io {
        path: assets_dir.join(STATE_FILE_NAME),
        source: std::io::Error::other(error),
    })?;
    bytes.push(b'\n');
    write_atomically(&assets_dir.join(STATE_FILE_NAME), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::tests::test_key;
    use crate::bundle::{ElementRef, seal};
    use crate::canvas::Canvas;

    const PAK: &str = "DataStrm-part3.pak";
    const LOC_ENTRY: &str = "localization/en-us/globalcommontext.loc.xml";
    const CANVAS_ENTRY: &str = "lyshineui/escapemenu/escapemenu.dynamicuicanvas";
    const LUA_ENTRY: &str = "lyshineui/escapemenu/escapemenu.luac";
    const LOC: &str = "<resources>\n\t<string key=\"ui_escapemenu_submit_feedback\">Submit Feedback</string>\n</resources>\n";

    /// A stand-in game install: one pak with a loc file, a canvas and a script (all synthetic).
    fn install() -> (tempfile::TempDir, Vec<u8>) {
        let dir = tempfile::tempdir().expect("dir");
        let pak = write_stored_zip(&[
            StoredEntry {
                path: LOC_ENTRY.into(),
                data: LOC.as_bytes().to_vec(),
            },
            StoredEntry {
                path: CANVAS_ENTRY.into(),
                data: canvas::tests::sample(),
            },
            StoredEntry {
                path: LUA_ENTRY.into(),
                data: lua::tests::sample_script(),
            },
            StoredEntry {
                path: "other/untouched.txt".into(),
                data: b"x".to_vec(),
            },
        ])
        .expect("pak");
        fs::write(dir.path().join(PAK), &pak).expect("write");
        let catalog = nw_formats::optimized_catalog::optimized_catalog_of(
            &[
                (LOC_ENTRY, 0, 0, LOC.len() as u64),
                (CANVAS_ENTRY, 1, 2, 4096),
                (LUA_ENTRY, 2, 1, 1596),
            ],
            &["xml", "dynamicuicanvas", "luac"],
        )
        .expect("catalog");
        let engine = write_stored_zip(&[StoredEntry {
            path: OPTIMIZED_CATALOG_ENTRY.into(),
            data: catalog,
        }])
        .expect("pak");
        fs::write(dir.path().join(ASSET_CATALOG_PAK), engine).expect("write");
        (dir, pak)
    }

    /// The asset the override pak's catalog lists at `path`: (type, sub id, size).
    fn registered(written: &BTreeMap<String, Vec<u8>>, path: &str) -> Option<(u32, u32, u64)> {
        nw_formats::optimized_catalog::find_optimized_asset(&written[OPTIMIZED_CATALOG_ENTRY], path)
            .expect("catalog")
            .map(|asset| (asset.type_index, asset.key.1, asset.size))
    }

    fn element(id: u64, name: &str) -> ElementRef {
        ElementRef {
            id: format!("{id:#x}"),
            name: name.into(),
        }
    }

    fn file(entry: &str, data: &[u8], edits: Vec<Edit>) -> FilePatch {
        FilePatch {
            pak: PAK.into(),
            entry: entry.into(),
            sha256: sha256_hex(data),
            size: data.len() as u64,
            edits,
            copy_to: None,
        }
    }

    #[test]
    fn a_copy_is_a_new_entry_and_the_source_stays_as_shipped() {
        let (dir, _) = install();
        let mut copy = file(
            CANVAS_ENTRY,
            &canvas::tests::sample(),
            vec![Edit::CanvasEnabled {
                element: element(23, "ButtonNewsletter"),
                enabled: false,
            }],
        );
        copy.copy_to = Some("lyshineui/projectnp/test.dynamicuicanvas".into());
        let plain_copy = FilePatch {
            edits: Vec::new(),
            copy_to: Some("localization/en-us/projectnp.loc.xml".into()),
            ..file(LOC_ENTRY, LOC.as_bytes(), Vec::new())
        };
        let manifest = Manifest {
            serial: 1,
            title: "copies".into(),
            client_build: "test".into(),
            files: vec![copy, plain_copy],
            new_files: Vec::new(),
        };
        manifest.validate().expect("valid");
        let report = apply(dir.path(), &manifest).expect("applied");
        assert!(
            report
                .files
                .iter()
                .all(|f| f.outcome == FileOutcome::Applied),
            "{report:?}"
        );
        let written = read_override(dir.path());
        assert_eq!(
            written.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                OPTIMIZED_CATALOG_ENTRY,
                "localization/en-us/projectnp.loc.xml",
                "lyshineui/projectnp/test.dynamicuicanvas"
            ],
            "only the new paths and the catalog; the sources are not overridden"
        );
        assert_eq!(
            written["localization/en-us/projectnp.loc.xml"],
            LOC.as_bytes()
        );
        let canvas = &written["lyshineui/projectnp/test.dynamicuicanvas"];
        let elements = Canvas::parse(canvas).expect("canvas").elements();
        assert!(
            !elements
                .iter()
                .any(|e| e.name == "ButtonNewsletter" && e.enabled)
        );
        // Each copy is registered as its source's kind, with its own size.
        assert_eq!(
            registered(&written, "lyshineui/projectnp/test.dynamicuicanvas"),
            Some((1, 2, canvas.len() as u64))
        );
        assert_eq!(
            registered(&written, "localization/en-us/projectnp.loc.xml"),
            Some((0, 0, LOC.len() as u64))
        );
        assert_eq!(registered(&written, CANVAS_ENTRY), Some((1, 2, 4096)));
        assert_eq!(
            report.files.last().map(|f| f.pak.as_str()),
            Some(ASSET_CATALOG_PAK)
        );
    }

    #[test]
    fn without_the_catalog_new_paths_are_written_and_reported_unregistered() {
        let (dir, _) = install();
        fs::remove_file(dir.path().join(ASSET_CATALOG_PAK)).expect("remove");
        let script = lua::tests::sample_script();
        let manifest = Manifest {
            serial: 1,
            title: "ours".into(),
            client_build: "test".into(),
            files: Vec::new(),
            new_files: vec![crate::NewFile::new(
                "lyshineui/projectnp/presets.luac",
                &script,
            )],
        };
        let report = apply(dir.path(), &manifest).expect("applied");
        assert_eq!(report.files[0].outcome, FileOutcome::Applied);
        assert!(
            matches!(&report.files[1].outcome, FileOutcome::Skipped { reason } if reason.starts_with("new paths or sizes not registered")),
            "{report:?}"
        );
        let written = read_override(dir.path());
        assert!(!written.contains_key(OPTIMIZED_CATALOG_ENTRY));
        // A bundle never writes the catalog itself.
        let own_catalog = Manifest {
            files: vec![FilePatch {
                copy_to: Some(OPTIMIZED_CATALOG_ENTRY.into()),
                ..file(LUA_ENTRY, &script, Vec::new())
            }],
            ..manifest
        };
        assert!(own_catalog.validate().is_err());
    }

    #[test]
    fn new_files_of_ours_are_written_and_checked() {
        let (dir, _) = install();
        let script = lua::tests::sample_script();
        let manifest = Manifest {
            serial: 1,
            title: "ours".into(),
            client_build: "test".into(),
            files: Vec::new(),
            new_files: vec![
                crate::NewFile::new("lyshineui/projectnp/presets.luac", &script),
                crate::NewFile::new("localization/en-us/projectnp.loc.xml", LOC.as_bytes()),
            ],
        };
        manifest.validate().expect("valid");
        let report = apply(dir.path(), &manifest).expect("applied");
        assert!(
            report
                .files
                .iter()
                .all(|f| f.outcome == FileOutcome::Applied)
        );
        assert_eq!(report.files[0].pak, NEW_FILE_SOURCE);
        let written = read_override(dir.path());
        assert_eq!(written["lyshineui/projectnp/presets.luac"], script);
        // Registered as the catalog's scripts are, so RequireScript finds it.
        assert_eq!(
            registered(&written, "lyshineui/projectnp/presets.luac"),
            Some((2, 1, script.len() as u64))
        );
        let refused = |file: crate::NewFile| {
            Manifest {
                new_files: vec![file],
                ..manifest.clone()
            }
            .validate()
            .is_err()
        };
        assert!(refused(crate::NewFile::new("a/b.luac", b"not a script")));
        assert!(refused(crate::NewFile::new("a/b.dll", b"MZ")), "file type");
        assert!(refused(crate::NewFile::new("../b.luac", &script)), "path");
        let mut tampered = crate::NewFile::new("a/b.luac", &script);
        tampered.sha256 = "0".repeat(64);
        assert!(refused(tampered), "hash");
        let twice = Manifest {
            files: vec![FilePatch {
                copy_to: Some("lyshineui/projectnp/presets.luac".into()),
                ..file(LUA_ENTRY, &script, Vec::new())
            }],
            ..manifest.clone()
        };
        assert!(
            twice.validate().is_err(),
            "a copy and a new file on one path"
        );
    }

    #[test]
    fn copies_must_keep_the_file_type_and_a_new_path() {
        let base = || file(LOC_ENTRY, LOC.as_bytes(), Vec::new());
        let manifest = |file: FilePatch| Manifest {
            serial: 1,
            title: "t".into(),
            client_build: "test".into(),
            files: vec![file],
            new_files: Vec::new(),
        };
        assert!(manifest(base()).validate().is_err(), "no edits and no copy");
        for bad in [
            "localization/en-us/projectnp.luac",
            LOC_ENTRY,
            "../projectnp.loc.xml",
            "/abs.loc.xml",
        ] {
            let file = FilePatch {
                copy_to: Some(bad.into()),
                ..base()
            };
            assert!(manifest(file).validate().is_err(), "{bad}");
        }
        let both = Manifest {
            files: vec![
                FilePatch {
                    copy_to: Some("a/x.loc.xml".into()),
                    ..base()
                },
                FilePatch {
                    copy_to: Some("A/X.loc.xml".into()),
                    ..base()
                },
            ],
            ..manifest(base())
        };
        assert!(both.validate().is_err(), "the same new path twice");
    }

    fn manifest(serial: u64) -> Manifest {
        let script = lua::parse(&lua::tests::sample_script()).expect("lua");
        let feedback = lua::proto_sha256(lua::function(&script, "main/1").expect("f"));
        Manifest {
            serial,
            title: "Esc menu".into(),
            client_build: "test".into(),
            files: vec![
                file(
                    LOC_ENTRY,
                    LOC.as_bytes(),
                    vec![Edit::LocText {
                        key: "ui_escapemenu_submit_feedback".into(),
                        original: "Submit Feedback".into(),
                        text: "Layers".into(),
                    }],
                ),
                file(
                    CANVAS_ENTRY,
                    &canvas::tests::sample(),
                    vec![
                        Edit::CanvasReparent {
                            element: element(21, "ButtonFeedback"),
                            from: element(2, "SupportButtonsContainer"),
                            to: element(1, "GameButtonsContainer"),
                            index: 0,
                        },
                        Edit::CanvasOffsets {
                            element: element(22, "ButtonHelp"),
                            offsets: [0.0, 55.0, 308.0, 105.0],
                        },
                        Edit::CanvasEnabled {
                            element: element(23, "ButtonNewsletter"),
                            enabled: false,
                        },
                    ],
                ),
                file(
                    LUA_ENTRY,
                    &lua::tests::sample_script(),
                    vec![Edit::LuaFunction {
                        function: "main/1".into(),
                        sha256: feedback,
                        max_stack: 6,
                        code: vec!["LOADK 1 '!layer'".into(), "RETURN 0 1".into()],
                    }],
                ),
            ],
            new_files: Vec::new(),
        }
    }

    fn read_override(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut archive = PakArchive::open(&dir.join(PATCH_PAK_NAME)).expect("override pak");
        archive
            .entries()
            .expect("entries")
            .iter()
            .map(|entry| {
                (
                    entry.path.clone(),
                    archive.read(entry, &KrakenDecompressor).expect("read"),
                )
            })
            .collect()
    }

    #[test]
    fn a_bundle_is_applied_into_the_override_pak_and_the_game_pak_stays() {
        let (dir, game_pak) = install();
        let (key, public) = test_key();
        let bundle = seal(&manifest(1), &key).expect("sealed");
        let mut shown = None;
        let report = update(dir.path(), &bundle, &public, |serial| shown = Some(serial))
            .expect("applied")
            .expect("a report");
        assert_eq!(shown, Some(1));
        assert!(report.pak_written);
        assert!(
            report
                .files
                .iter()
                .all(|f| f.outcome == FileOutcome::Applied),
            "{report:?}"
        );
        assert_eq!(fs::read(dir.path().join(PAK)).expect("read"), game_pak);
        let entries = read_override(dir.path());
        assert_eq!(
            entries.len(),
            4,
            "only the changed entries, and the catalog with their new sizes"
        );
        for path in [LOC_ENTRY, CANVAS_ENTRY, LUA_ENTRY] {
            assert_eq!(
                registered(&entries, path).map(|(_, _, size)| size),
                Some(entries[path].len() as u64),
                "{path}: the catalog gives the edited file's size"
            );
        }
        assert_eq!(
            loc::text_of(&entries[LOC_ENTRY], "ui_escapemenu_submit_feedback").expect("text"),
            "Layers"
        );
        let canvas = Canvas::parse(&entries[CANVAS_ENTRY]).expect("canvas");
        let elements = canvas.elements();
        let children = |id: u64| {
            elements
                .iter()
                .find(|e| e.id == id)
                .expect("e")
                .children
                .clone()
        };
        assert_eq!(children(1), [21, 11, 12]);
        assert_eq!(children(2), [22, 23]);
        let script = lua::parse(&entries[LUA_ENTRY]).expect("lua");
        assert_eq!(
            lua::disassemble(lua::function(&script, "main/1").expect("f")),
            ["LOADK 1 '!layer'", "RETURN 0 1"]
        );
        // The second start finds it up to date and shows nothing.
        let again = update(dir.path(), &bundle, &public, |_| panic!("not again")).expect("ok");
        assert_eq!(again, None);
    }

    #[test]
    fn a_changed_game_file_is_skipped_and_the_rest_applied() {
        let (dir, _) = install();
        let mut changed = manifest(1);
        changed.files[0].sha256 = sha256_hex(b"another build");
        let report = apply(dir.path(), &changed).expect("applied");
        assert!(matches!(
            report.files[0].outcome,
            FileOutcome::Skipped { .. }
        ));
        assert_eq!(report.files[1].outcome, FileOutcome::Applied);
        assert!(!read_override(dir.path()).contains_key(LOC_ENTRY));
        // An edit that does not fit skips its whole file.
        let mut bad_edit = manifest(2);
        bad_edit.files[1].edits.push(Edit::CanvasEnabled {
            element: element(22, "NotItsName"),
            enabled: false,
        });
        let report = apply(dir.path(), &bad_edit).expect("applied");
        assert!(
            matches!(&report.files[1].outcome, FileOutcome::Skipped { reason } if reason.starts_with("edit 4"))
        );
        assert!(!read_override(dir.path()).contains_key(CANVAS_ENTRY));
    }

    #[test]
    fn an_older_bundle_is_refused_and_a_game_update_reapplies() {
        let (dir, _) = install();
        let (key, public) = test_key();
        update(
            dir.path(),
            &seal(&manifest(5), &key).expect("s"),
            &public,
            |_| {},
        )
        .expect("5");
        assert!(matches!(
            update(
                dir.path(),
                &seal(&manifest(4), &key).expect("s"),
                &public,
                |_| {}
            ),
            Err(ApplyError::Older {
                applied: 5,
                offered: 4
            })
        ));
        // The game updates its pak: the same bundle is applied again, and finds the entries
        // changed, so no override is left.
        let replaced = write_stored_zip(&[StoredEntry {
            path: LOC_ENTRY.into(),
            data: b"<resources></resources>".to_vec(),
        }])
        .expect("pak");
        fs::write(dir.path().join(PAK), replaced).expect("write");
        let report = update(
            dir.path(),
            &seal(&manifest(5), &key).expect("s"),
            &public,
            |_| {},
        )
        .expect("ok")
        .expect("re-applied");
        assert!(!report.pak_written);
        assert!(!dir.path().join(PATCH_PAK_NAME).exists());
    }

    #[test]
    fn revert_and_an_empty_bundle_leave_the_install_stock() {
        let (dir, _) = install();
        let (key, public) = test_key();
        let bundle = seal(&manifest(1), &key).expect("s");
        update(dir.path(), &bundle, &public, |_| {}).expect("applied");
        assert!(revert(dir.path()).expect("reverted"));
        assert!(!dir.path().join(PATCH_PAK_NAME).exists());
        assert_eq!(
            update(dir.path(), &bundle, &public, |_| {}).expect("ok"),
            None,
            "stays stock"
        );
        // A deleted override pak (not a revert) is written again.
        let newer = seal(&manifest(2), &key).expect("s");
        update(dir.path(), &newer, &public, |_| {}).expect("applied");
        fs::remove_file(dir.path().join(PATCH_PAK_NAME)).expect("rm");
        assert!(
            update(dir.path(), &newer, &public, |_| {})
                .expect("ok")
                .is_some()
        );
        // An empty bundle removes it.
        let mut empty = manifest(3);
        empty.files.clear();
        let report = update(dir.path(), &seal(&empty, &key).expect("s"), &public, |_| {})
            .expect("ok")
            .expect("applied");
        assert!(!report.pak_written);
        assert!(!dir.path().join(PATCH_PAK_NAME).exists());
    }

    #[test]
    fn a_bundle_with_a_bad_signature_changes_nothing() {
        let (dir, _) = install();
        let (key, _) = test_key();
        let (_, other) = test_key();
        let bundle = seal(&manifest(1), &key).expect("s");
        assert!(matches!(
            update(dir.path(), &bundle, &other, |_| panic!("no")),
            Err(ApplyError::Bundle(BundleError::BadSignature))
        ));
        assert!(!dir.path().join(PATCH_PAK_NAME).exists());
        assert!(!dir.path().join(STATE_FILE_NAME).exists());
    }
}
