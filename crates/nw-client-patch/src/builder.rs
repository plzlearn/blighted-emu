// SPDX-License-Identifier: GPL-3.0-or-later
//! The owner's side: a patch description (TOML) checked against the real client files and
//! turned into a manifest; key generation; and a readable diff of patched entries.

use std::collections::BTreeMap;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use nw_formats::pak::PakArchive;
use nw_oodle::KrakenDecompressor;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde::{Deserialize, Serialize};

use crate::apply::apply_edits;
use crate::bundle::{Edit, ElementRef, FilePatch, Manifest, NewFile, PUBLIC_KEY_LEN};
use crate::canvas::Canvas;
use crate::{loc, lua, sha256_hex};

/// A patch description as the owner writes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Description {
    /// Must grow with every bundle sent to players.
    pub serial: u64,
    /// Short note, for logs.
    pub title: String,
    /// The client build the patch is made for.
    pub client_build: String,
    /// The files to change (`[[file]]`).
    #[serde(default, rename = "file", skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileDescription>,
    /// Our own files (`[[new_file]]`).
    #[serde(default, rename = "new_file", skip_serializing_if = "Vec::is_empty")]
    pub new_files: Vec<NewFileDescription>,
}

/// One file of our own: a Lua source compiled when the bundle is sealed, or a file as it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewFileDescription {
    /// The entry path in the override pak, for example `lyshineui/projectnp/presets.luac`
    /// (`RequireScript("LyShineUI.ProjectNP.Presets")`).
    pub path: String,
    /// A `.lua` source, relative to the description; compiled for the client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// A file taken as it is, relative to the description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

/// One file of a description.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileDescription {
    /// The game's pak, for example `DataStrm-part3.pak`.
    pub pak: String,
    /// The entry inside it.
    pub entry: String,
    /// The edits (`[[file.edit]]`), in order; none for a plain copy.
    #[serde(default, rename = "edit", skip_serializing_if = "Vec::is_empty")]
    pub edits: Vec<EditDescription>,
    /// A new file: the edited entry is written under this path, the entry stays as shipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_to: Option<String>,
}

/// One edit of a description. Elements are written as a name (`ButtonFeedback`), an id
/// (`0x2c4d49782723ba25`), or both (`ButtonFeedback@0x2c4d49782723ba25`) when the name is not
/// unique. Hashes and original texts are filled in from the real files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EditDescription {
    /// New text for one localization key.
    LocText {
        /// The key.
        key: String,
        /// Our text.
        text: String,
    },
    /// Enabled flag of one canvas element.
    CanvasEnabled {
        /// The element.
        element: String,
        /// Enabled when the canvas loads.
        enabled: bool,
    },
    /// Offsets of one canvas element.
    CanvasOffsets {
        /// The element.
        element: String,
        /// Left, top, right, bottom.
        offsets: [f32; 4],
    },
    /// Moves a canvas element to another parent.
    CanvasReparent {
        /// The element.
        element: String,
        /// Its parent now.
        from: String,
        /// The new parent.
        to: String,
        /// Position among the new parent's children.
        index: u32,
    },
    /// Replaces one Lua function.
    LuaFunction {
        /// Function path, `main/20`.
        function: String,
        /// Registers the code uses.
        max_stack: u8,
        /// The code, one instruction per line.
        code: String,
    },
    /// Appends one row to a game data table (`.datasheet`).
    DatasheetRow {
        /// The column that names rows (`VariantID`, `NPCId`, `ShopId`).
        key_column: String,
        /// The new row's name; no row may have it yet.
        key: String,
        /// The row to start from, by name; none starts from empty cells.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
        /// Cells to set, by column name.
        #[serde(default)]
        cells: std::collections::BTreeMap<String, String>,
    },
}

/// Why a description cannot be built.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// The description is not valid TOML of this shape.
    #[error("description: {0}")]
    Description(String),
    /// A pak or entry cannot be read.
    #[error("{0}")]
    Source(String),
    /// An edit cannot be made on the real file.
    #[error("{entry}: edit {edit}: {reason}")]
    Edit {
        /// Entry.
        entry: String,
        /// 1-based edit.
        edit: usize,
        /// What is wrong.
        reason: String,
    },
    /// The result breaks a bundle rule.
    #[error(transparent)]
    Bundle(#[from] crate::BundleError),
    /// One mod's part cannot be built.
    #[error("mod {id}: {source}")]
    Mod {
        /// The mod.
        id: String,
        /// Why.
        source: Box<BuildError>,
    },
    /// Enabled mods change the same thing.
    #[error("the enabled mods conflict:
  {}", .0.join("
  "))]
    Conflict(Vec<String>),
    /// A key file cannot be written or read.
    #[error("key file {path}: {reason}")]
    Key {
        /// The file.
        path: String,
        /// What is wrong.
        reason: String,
    },
}

/// Reads a description.
pub fn parse_description(text: &str) -> Result<Description, BuildError> {
    toml::from_str(text).map_err(|error| BuildError::Description(error.to_string()))
}

/// Reads one entry of a pak in `assets_dir`.
pub fn read_entry(assets_dir: &Path, pak: &str, entry: &str) -> Result<Vec<u8>, BuildError> {
    let path = assets_dir.join(pak);
    let source = |error: String| BuildError::Source(format!("{}: {error}", path.display()));
    let mut archive = PakArchive::open(&path).map_err(|e| source(e.to_string()))?;
    let entries = archive.entries().map_err(|e| source(e.to_string()))?;
    let found = entries
        .iter()
        .find(|e| e.path == entry)
        .ok_or_else(|| source(format!("no entry `{entry}`")))?;
    archive
        .read(found, &KrakenDecompressor)
        .map_err(|e| source(e.to_string()))
}

/// Builds the manifest from `description` and the real files in `assets_dir`: fills in hashes
/// and original texts, resolves element names, and applies every edit once to prove it fits.
/// Returns the manifest and one line per edit for the owner.
pub fn build(
    description: &Description,
    assets_dir: &Path,
) -> Result<(Manifest, Vec<String>), BuildError> {
    build_in(description, assets_dir, Path::new("."))
}

/// [`build`], with the `source` and `file` paths of `[[new_file]]` read relative to `base_dir`
/// (the description's folder).
pub fn build_in(
    description: &Description,
    assets_dir: &Path,
    base_dir: &Path,
) -> Result<(Manifest, Vec<String>), BuildError> {
    let mut files = Vec::new();
    let mut notes = Vec::new();
    for file in &description.files {
        let original = read_entry(assets_dir, &file.pak, &file.entry)?;
        let mut current = original.clone();
        let mut edits = Vec::new();
        for (at, edit) in file.edits.iter().enumerate() {
            let fail = |reason: String| BuildError::Edit {
                entry: file.entry.clone(),
                edit: at + 1,
                reason,
            };
            let resolved = resolve(edit, &current).map_err(fail)?;
            current = apply_edits(current, std::slice::from_ref(&resolved)).map_err(fail)?;
            notes.push(format!("{}: {}", file.entry, describe(&resolved)));
            edits.push(resolved);
        }
        if let Some(copy_to) = &file.copy_to {
            notes.push(format!("{}: written as the new file {copy_to}", file.entry));
        }
        files.push(FilePatch {
            pak: file.pak.clone(),
            entry: file.entry.clone(),
            sha256: sha256_hex(&original),
            size: original.len() as u64,
            edits,
            copy_to: file.copy_to.clone(),
        });
    }
    let mut new_files = Vec::new();
    for file in &description.new_files {
        let bytes = new_file_bytes(file, base_dir)?;
        notes.push(format!(
            "{}: new file of ours, {} bytes",
            file.path,
            bytes.len()
        ));
        new_files.push(NewFile::new(&file.path, &bytes));
    }
    let manifest = Manifest {
        serial: description.serial,
        title: description.title.clone(),
        client_build: description.client_build.clone(),
        files,
        new_files,
    };
    manifest.validate()?;
    Ok((manifest, notes))
}

/// The Lua compiler `seal` runs for a `source`: [`LUAC_ENV`], else `luac5.1`. It must be the
/// stock Lua 5.1 compiler of a 64-bit little-endian build, whose output has the client's header.
pub const LUAC_ENV: &str = "PROJECTNP_LUAC";
const DEFAULT_LUAC: &str = "luac5.1";
/// The two bytes before the Lua header in every script of the client (Observed in build
/// 25810808, `04 00`).
pub const CLIENT_SCRIPT_PREFIX: [u8; 2] = [0x04, 0x00];

fn new_file_bytes(file: &NewFileDescription, base_dir: &Path) -> Result<Vec<u8>, BuildError> {
    let fail = |reason: String| BuildError::Source(format!("new file {}: {reason}", file.path));
    match (&file.source, &file.file) {
        (Some(source), None) => {
            if !file.path.to_ascii_lowercase().ends_with(".luac") {
                return Err(fail("a `source` must become a .luac".into()));
            }
            let compiled = compile_lua(&base_dir.join(source)).map_err(fail)?;
            let mut bytes = CLIENT_SCRIPT_PREFIX.to_vec();
            bytes.extend_from_slice(&compiled);
            lua::parse(&bytes).map_err(|e| fail(format!("compiled script: {e}")))?;
            Ok(bytes)
        }
        (None, Some(path)) => {
            let path = base_dir.join(path);
            std::fs::read(&path).map_err(|e| fail(format!("{}: {e}", path.display())))
        }
        _ => Err(fail("give exactly one of `source` and `file`".into())),
    }
}

/// Compiles one Lua source with the Lua 5.1 compiler ([`LUAC_ENV`]); keeps debug information,
/// so the game's error messages name our lines.
fn compile_lua(source: &Path) -> Result<Vec<u8>, String> {
    let luac = std::env::var(LUAC_ENV).unwrap_or_else(|_| DEFAULT_LUAC.to_owned());
    let out = std::env::temp_dir().join(format!(
        "projectnp-client-patch-{}-{}.luac",
        std::process::id(),
        sha256_hex(source.to_string_lossy().as_bytes())
    ));
    let result = std::process::Command::new(&luac)
        .arg("-o")
        .arg(&out)
        .arg(source)
        .output()
        .map_err(|e| format!("cannot run `{luac}` (set {LUAC_ENV}): {e}"));
    let compiled = result.and_then(|output| {
        if output.status.success() {
            std::fs::read(&out).map_err(|e| e.to_string())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
        }
    });
    let _ignored = std::fs::remove_file(&out);
    compiled
}

fn resolve(edit: &EditDescription, bytes: &[u8]) -> Result<Edit, String> {
    let element = |text: &str| resolve_element(text, bytes);
    Ok(match edit {
        EditDescription::LocText { key, text } => Edit::LocText {
            key: key.clone(),
            original: loc::text_of(bytes, key).map_err(|e| e.to_string())?,
            text: text.clone(),
        },
        EditDescription::CanvasEnabled {
            element: e,
            enabled,
        } => Edit::CanvasEnabled {
            element: element(e)?,
            enabled: *enabled,
        },
        EditDescription::CanvasOffsets {
            element: e,
            offsets,
        } => Edit::CanvasOffsets {
            element: element(e)?,
            offsets: *offsets,
        },
        EditDescription::CanvasReparent {
            element: e,
            from,
            to,
            index,
        } => Edit::CanvasReparent {
            element: element(e)?,
            from: element(from)?,
            to: element(to)?,
            index: *index,
        },
        EditDescription::LuaFunction {
            function,
            max_stack,
            code,
        } => {
            let script = lua::parse(bytes).map_err(|e| e.to_string())?;
            let proto = lua::function(&script, function).map_err(|e| e.to_string())?;
            Edit::LuaFunction {
                function: function.clone(),
                sha256: lua::proto_sha256(proto),
                max_stack: *max_stack,
                code: code
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && !line.starts_with("--"))
                    .map(str::to_owned)
                    .collect(),
            }
        }
        // Checked against the real file when the edits are applied to it.
        EditDescription::DatasheetRow {
            key_column,
            key,
            base,
            cells,
        } => Edit::DatasheetRow {
            key_column: key_column.clone(),
            key: key.clone(),
            base: base.clone(),
            cells: cells.clone(),
        },
    })
}

/// `Name`, `0xID` or `Name@0xID` to an element of the canvas.
fn resolve_element(text: &str, bytes: &[u8]) -> Result<ElementRef, String> {
    let canvas = Canvas::parse(bytes).map_err(|e| e.to_string())?;
    let elements = canvas.elements();
    let (name, id) = match text.split_once('@') {
        Some((name, id)) => (Some(name), Some(id)),
        None if text.starts_with("0x") => (None, Some(text)),
        None => (Some(text), None),
    };
    let id = id
        .map(|id| {
            ElementRef {
                id: id.to_owned(),
                name: String::new(),
            }
            .id_value()
            .ok_or_else(|| format!("bad element id `{id}`"))
        })
        .transpose()?;
    let matching: Vec<_> = elements
        .iter()
        .filter(|e| name.is_none_or(|n| e.name == n) && id.is_none_or(|i| e.id == i))
        .collect();
    match matching.as_slice() {
        [one] => Ok(ElementRef {
            id: format!("{:#x}", one.id),
            name: one.name.clone(),
        }),
        [] => Err(format!("no element `{text}`")),
        many => Err(format!(
            "`{text}` names {} elements ({}); write Name@0xID",
            many.len(),
            many.iter()
                .map(|e| format!("{:#x}", e.id))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn describe(edit: &Edit) -> String {
    match edit {
        Edit::LocText {
            key,
            original,
            text,
        } => format!("loc `{key}`: `{original}` -> `{text}`"),
        Edit::CanvasEnabled { element, enabled } => {
            format!(
                "element {} ({}): enabled = {enabled}",
                element.name, element.id
            )
        }
        Edit::CanvasOffsets { element, offsets } => {
            format!(
                "element {} ({}): offsets = {offsets:?}",
                element.name, element.id
            )
        }
        Edit::CanvasReparent {
            element,
            from,
            to,
            index,
        } => format!(
            "element {} ({}): moved from {} to {} at {index}",
            element.name, element.id, from.name, to.name
        ),
        Edit::LuaFunction { function, code, .. } => {
            format!(
                "function {function}: replaced by {} instructions",
                code.len()
            )
        }
        Edit::DatasheetRow {
            key_column,
            key,
            base,
            cells,
        } => format!(
            "row {key_column} = {key}: {} cell(s) set, {}",
            cells.len(),
            base.as_ref()
                .map_or("from empty cells".to_owned(), |base| format!(
                    "copied from {base}"
                ))
        ),
    }
}

/// A new owner key: writes the PKCS#8 key (base64) to `path`, readable by the owner only, and
/// returns the public key. Refuses to overwrite a file.
pub fn keygen(path: &Path) -> Result<[u8; PUBLIC_KEY_LEN], BuildError> {
    let key_error = |reason: String| BuildError::Key {
        path: path.display().to_string(),
        reason,
    };
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
        .map_err(|_| key_error("cannot make a key".into()))?;
    let public = public_key_of(pkcs8.as_ref()).map_err(key_error)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| key_error(e.to_string()))?;
    let text = format!("{}\n", BASE64.encode(pkcs8.as_ref()));
    std::io::Write::write_all(&mut file, text.as_bytes()).map_err(|e| key_error(e.to_string()))?;
    Ok(public)
}

/// Reads a key file written by [`keygen`] and returns the PKCS#8 bytes.
pub fn read_key(path: &Path) -> Result<Vec<u8>, BuildError> {
    let key_error = |reason: String| BuildError::Key {
        path: path.display().to_string(),
        reason,
    };
    let text = std::fs::read_to_string(path).map_err(|e| key_error(e.to_string()))?;
    let pkcs8 = BASE64
        .decode(text.trim())
        .map_err(|_| key_error("not a key file".into()))?;
    public_key_of(&pkcs8).map_err(key_error)?;
    Ok(pkcs8)
}

/// The public key of a PKCS#8 Ed25519 key.
pub fn public_key_of(pkcs8: &[u8]) -> Result<[u8; PUBLIC_KEY_LEN], String> {
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| "not an Ed25519 key".to_owned())?;
    pair.public_key()
        .as_ref()
        .try_into()
        .map_err(|_| "bad public key".to_owned())
}

/// What changed between an entry as shipped and as patched, one line per change.
pub fn diff_entry(entry: &str, before: &[u8], after: &[u8]) -> Vec<String> {
    let lower = entry.to_ascii_lowercase();
    if lower.ends_with(".loc.xml") {
        let map = |bytes: &[u8]| -> BTreeMap<String, String> {
            nw_formats::loc::parse_loc_xml(bytes)
                .map(|file| file.entries.into_iter().collect())
                .unwrap_or_default()
        };
        let (old, new) = (map(before), map(after));
        return new
            .iter()
            .filter(|(key, text)| old.get(*key) != Some(text))
            .map(|(key, text)| {
                format!(
                    "loc {key}: `{}` -> `{text}`",
                    old.get(key).cloned().unwrap_or_default()
                )
            })
            .collect();
    }
    if lower.ends_with(".luac") {
        return match (lua::parse(before), lua::parse(after)) {
            (Ok(old), Ok(new)) => {
                let mut lines = Vec::new();
                diff_protos("main", &old.main, &new.main, &mut lines);
                lines
            }
            _ => vec!["(not a script)".into()],
        };
    }
    match (Canvas::parse(before), Canvas::parse(after)) {
        (Ok(old), Ok(new)) => {
            let old = old.elements();
            let new = new.elements();
            let names: BTreeMap<u64, String> = new.iter().map(|e| (e.id, e.name.clone())).collect();
            let name = |id: &u64| names.get(id).cloned().unwrap_or_else(|| format!("{id:#x}"));
            let mut lines = Vec::new();
            for after in &new {
                let Some(before) = old.iter().find(|e| e.id == after.id) else {
                    lines.push(format!("{} ({:#x}): new", after.name, after.id));
                    continue;
                };
                if before.enabled != after.enabled {
                    lines.push(format!(
                        "{}: enabled {} -> {}",
                        after.name, before.enabled, after.enabled
                    ));
                }
                if before.offsets != after.offsets {
                    lines.push(format!(
                        "{}: offsets {:?} -> {:?}",
                        after.name, before.offsets, after.offsets
                    ));
                }
                if before.children != after.children {
                    let list = |ids: &[u64]| ids.iter().map(name).collect::<Vec<_>>().join(", ");
                    lines.push(format!(
                        "{}: children [{}] -> [{}]",
                        after.name,
                        list(&before.children),
                        list(&after.children)
                    ));
                }
            }
            lines
        }
        _ => vec!["(not a canvas)".into()],
    }
}

fn diff_protos(path: &str, old: &lua::Proto, new: &lua::Proto, lines: &mut Vec<String>) {
    if lua::proto_sha256(old) == lua::proto_sha256(new) {
        return;
    }
    if old.code != new.code || old.constants != new.constants {
        lines.push(format!("function {path} is now:"));
        lines.extend(
            lua::disassemble(new)
                .into_iter()
                .map(|line| format!("    {line}")),
        );
    }
    for (at, (a, b)) in old.protos.iter().zip(&new.protos).enumerate() {
        diff_protos(&format!("{path}/{at}"), a, b, lines);
    }
    if old.protos.len() != new.protos.len() {
        lines.push(format!(
            "function {path}: {} -> {} nested functions",
            old.protos.len(),
            new.protos.len()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zip_writer::{StoredEntry, write_stored_zip};

    const PAK: &str = "DataStrm-part3.pak";
    const LOC: &str =
        "<resources>\n\t<string key=\"ui_a\">Submit Feedback</string>\n</resources>\n";

    fn install() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("dir");
        let pak = write_stored_zip(&[
            StoredEntry {
                path: "localization/en-us/a.loc.xml".into(),
                data: LOC.as_bytes().to_vec(),
            },
            StoredEntry {
                path: "ui/menu.dynamicuicanvas".into(),
                data: crate::canvas::tests::sample(),
            },
            StoredEntry {
                path: "ui/menu.luac".into(),
                data: lua::tests::sample_script(),
            },
        ])
        .expect("pak");
        std::fs::write(dir.path().join(PAK), pak).expect("write");
        dir
    }

    const DESCRIPTION: &str = r#"
serial = 7
title = "Esc menu"
client_build = "test"

[[file]]
pak = "DataStrm-part3.pak"
entry = "localization/en-us/a.loc.xml"
[[file.edit]]
kind = "loc_text"
key = "ui_a"
text = "Layers"

[[file]]
pak = "DataStrm-part3.pak"
entry = "ui/menu.dynamicuicanvas"
[[file.edit]]
kind = "canvas_reparent"
element = "ButtonFeedback"
from = "SupportButtonsContainer"
to = "0x1"
index = 2
[[file.edit]]
kind = "canvas_enabled"
element = "ButtonHelp@0x16"
enabled = false

[[file]]
pak = "DataStrm-part3.pak"
entry = "ui/menu.luac"
[[file.edit]]
kind = "lua_function"
function = "main/1"
max_stack = 6
code = """
-- send !layer
LOADK 1 '!layer'
RETURN 0 1
"""
"#;

    #[test]
    fn a_description_builds_a_manifest_with_hashes_from_the_real_files() {
        let dir = install();
        let description = parse_description(DESCRIPTION).expect("parsed");
        let (manifest, notes) = build(&description, dir.path()).expect("built");
        assert_eq!(manifest.serial, 7);
        assert_eq!(manifest.files.len(), 3);
        assert_eq!(manifest.files[0].sha256, sha256_hex(LOC.as_bytes()));
        assert_eq!(
            manifest.files[0].edits[0],
            Edit::LocText {
                key: "ui_a".into(),
                original: "Submit Feedback".into(),
                text: "Layers".into()
            }
        );
        assert!(
            matches!(&manifest.files[1].edits[0], Edit::CanvasReparent { element, to, .. } if element.id == "0x15" && to.name == "GameButtonsContainer")
        );
        assert!(
            matches!(&manifest.files[2].edits[0], Edit::LuaFunction { code, .. } if code.len() == 2)
        );
        assert_eq!(notes.len(), 4);
        // Applying the result and diffing the entries shows each change.
        let applied = crate::apply(dir.path(), &manifest).expect("applied");
        assert!(applied.pak_written);
        let after =
            read_entry(dir.path(), crate::PATCH_PAK_NAME, "ui/menu.dynamicuicanvas").expect("read");
        let before = read_entry(dir.path(), PAK, "ui/menu.dynamicuicanvas").expect("read");
        let lines = diff_entry("ui/menu.dynamicuicanvas", &before, &after);
        assert!(lines.iter().any(|l| l == "GameButtonsContainer: children [ButtonSettings, ButtonUnstuck] -> [ButtonSettings, ButtonUnstuck, ButtonFeedback]"), "{lines:?}");
        assert!(
            lines
                .iter()
                .any(|l| l == "ButtonHelp: enabled true -> false"),
            "{lines:?}"
        );
        let lua_after =
            read_entry(dir.path(), crate::PATCH_PAK_NAME, "ui/menu.luac").expect("read");
        let lua_lines = diff_entry("ui/menu.luac", &lua::tests::sample_script(), &lua_after);
        assert_eq!(
            lua_lines,
            [
                "function main/1 is now:",
                "    LOADK 1 '!layer'",
                "    RETURN 0 1"
            ]
        );
    }

    #[test]
    fn descriptions_that_do_not_fit_the_real_files_are_refused() {
        let dir = install();
        let wrong_key = DESCRIPTION.replace("key = \"ui_a\"", "key = \"ui_missing\"");
        assert!(matches!(
            build(&parse_description(&wrong_key).expect("p"), dir.path()),
            Err(BuildError::Edit { edit: 1, .. })
        ));
        let ambiguous = DESCRIPTION.replace("ButtonHelp@0x16", "0x99");
        assert!(build(&parse_description(&ambiguous).expect("p"), dir.path()).is_err());
        let unknown_kind = DESCRIPTION.replace("kind = \"loc_text\"", "kind = \"write_file\"");
        assert!(parse_description(&unknown_kind).is_err());
        let missing = DESCRIPTION.replace("entry = \"ui/menu.luac\"", "entry = \"ui/none.luac\"");
        assert!(matches!(
            build(&parse_description(&missing).expect("p"), dir.path()),
            Err(BuildError::Source(_))
        ));
    }

    /// The committed description against the real client: built from the real files, applied to
    /// a folder whose paks are links to the real ones (the install is only read), and read back.
    #[cfg(unix)]
    #[test]
    #[ignore = "needs the client install: NW_GAME_DIR, else ~/nw-client/1.460.6033.6024067"]
    fn the_committed_description_applies_to_the_real_client() {
        let game = std::env::var_os("NW_GAME_DIR").map_or_else(
            || {
                Path::new(&std::env::var_os("HOME").expect("HOME"))
                    .join("nw-client/1.460.6033.6024067")
            },
            std::path::PathBuf::from,
        );
        let real = game.join("assets");
        let description_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../config/client-patch/projectnp-ui.toml");
        let text = std::fs::read_to_string(&description_path).expect("description");
        let (manifest, notes) =
            build(&parse_description(&text).expect("parsed"), &real).expect("fits the real files");
        for note in &notes {
            println!("{note}");
        }
        // Each patched entry is in one game pak only, so no other game pak holds a copy.
        let wanted: std::collections::BTreeSet<&str> =
            manifest.files.iter().map(|f| f.entry.as_str()).collect();
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        for pak in nw_formats::pak::find_paks(&game).expect("paks") {
            let Ok(mut archive) = PakArchive::open(&pak) else {
                continue;
            };
            for entry in archive.entries().unwrap_or_default() {
                if wanted.contains(entry.path.as_str()) {
                    *seen.entry(entry.path).or_default() += 1;
                }
            }
        }
        assert!(
            wanted.iter().all(|entry| seen.get(*entry) == Some(&1)),
            "{seen:?}"
        );
        let copy = tempfile::tempdir().expect("dir");
        for file in &manifest.files {
            let link = copy.path().join(&file.pak);
            if !link.exists() {
                std::os::unix::fs::symlink(real.join(&file.pak), link).expect("link");
            }
        }
        let report = crate::apply(copy.path(), &manifest).expect("applied");
        assert!(
            report
                .files
                .iter()
                .all(|f| f.outcome == crate::FileOutcome::Applied),
            "{report:?}"
        );
        assert!(
            !real.join(crate::PATCH_PAK_NAME).exists(),
            "the install is untouched"
        );
        for file in &manifest.files {
            let before = read_entry(&real, &file.pak, &file.entry).expect("before");
            let after = read_entry(copy.path(), crate::PATCH_PAK_NAME, &file.entry).expect("after");
            let lines = diff_entry(&file.entry, &before, &after);
            println!(
                "== {} ({} -> {} bytes)",
                file.entry,
                before.len(),
                after.len()
            );
            for line in &lines {
                println!("   {line}");
            }
            assert!(!lines.is_empty(), "{} changed", file.entry);
        }
        let read =
            |entry: &str| read_entry(copy.path(), crate::PATCH_PAK_NAME, entry).expect("read");
        assert_eq!(
            loc::text_of(
                &read("localization/en-us/globalcommontext.loc.xml"),
                "ui_escapemenu_submit_feedback"
            )
            .expect("text"),
            "Layers"
        );
        let esc = read("lyshineui/escapemenu/escapemenu.dynamicuicanvas");
        let elements = Canvas::parse(&esc).expect("canvas").elements();
        let named = |name: &str| {
            elements
                .iter()
                .find(|e| e.name == name)
                .expect(name)
                .clone()
        };
        assert_eq!(
            named("GameButtonsContainer").children[1],
            named("ButtonFeedback").id
        );
        assert!(
            !named("SupportButtonsContainer")
                .children
                .contains(&named("ButtonFeedback").id)
        );
        let season = read("lyshineui/seasonsrewards/seasonsrewardsscreen.dynamicuicanvas");
        let elements = Canvas::parse(&season).expect("canvas").elements();
        for name in ["SeasonTimer", "ActivePurchaseButtons"] {
            assert!(
                !elements
                    .iter()
                    .find(|e| e.name == name)
                    .expect(name)
                    .enabled,
                "{name}"
            );
        }
        let shipped = read_entry(
            &real,
            "DataStrm-part3.pak",
            "lyshineui/escapemenu/escapemenu.luac",
        )
        .expect("shipped script");
        assert_eq!(
            lua::write(&lua::parse(&shipped).expect("lua")),
            shipped,
            "reads and writes back"
        );
        let script = lua::parse(&read("lyshineui/escapemenu/escapemenu.luac")).expect("lua");
        let code = lua::disassemble(lua::function(&script, "main/20").expect("main/20"));
        assert!(code.contains(&"LOADK 3 '!layer'".to_owned()), "{code:?}");
    }

    #[test]
    fn keygen_writes_a_private_file_and_refuses_to_overwrite() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("owner.key");
        let public = keygen(&path).expect("made");
        let pkcs8 = read_key(&path).expect("read");
        assert_eq!(public_key_of(&pkcs8).expect("public"), public);
        assert!(keygen(&path).is_err(), "no overwrite");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let manifest = build(
            &parse_description(DESCRIPTION).expect("p"),
            install().path(),
        )
        .expect("built")
        .0;
        let bundle = crate::seal(&manifest, &pkcs8).expect("sealed");
        assert_eq!(
            crate::open_bundle(&bundle, &public).expect("opens"),
            manifest
        );
    }
}
