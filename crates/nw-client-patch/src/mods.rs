// SPDX-License-Identifier: GPL-3.0-or-later
//! Client mods: each feature's client changes in a folder of their own
//! (`client-patches/<mod>/`), built together into one signed bundle.
//!
//! A mod folder holds a [`MOD_FILE`] ([`ModInfo`]) and either a committed part of a description
//! (`patch`) or a generator that writes that part from the player's own client (the part holds
//! the game's code then, so it is written under the work folder in `local-data/`, never
//! committed). A part is a [`Fragment`]: a description without `serial` and `title`.
//!
//! [`build_mods`] builds each enabled mod on its own against the real files, refuses mods that
//! change the same thing ([`conflicts`]), then merges them into one [`Description`] and builds
//! that, so the bundle proves the mods also fit together.
//!
//! Lua that several mods use lives once in the mods folder's [`SHARED_DIR`]: a mod names the
//! files it uses (`shared = ["hidden-channel"]`), each goes into the bundle at
//! [`SHARED_PREFIX`]`<name>.luac` once, and two mods adding the same shared file is no conflict.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::builder::{
    BuildError, Description, FileDescription, NewFileDescription, build_in, read_entry,
};
use crate::bundle::{Edit, Manifest};
use crate::lua;

/// Why a mod with no part, or more than one, is refused.
const ONE_SOURCE: &str = "give exactly one of `patch`, `[generator]` and `[design]`";
/// The file that makes a folder a mod.
pub const MOD_FILE: &str = "mod.toml";
/// The interpreter a generator runs with: this variable, else `python3`.
pub const PYTHON_ENV: &str = "PROJECTNP_PYTHON";
const DEFAULT_PYTHON: &str = "python3";
/// The file a generator writes, in the mod's work folder.
pub const GENERATED_PART: &str = "patch.toml";
/// The folder, next to the mods, of Lua that several mods use (`<name>.lua`).
pub const SHARED_DIR: &str = "shared";
/// Where a shared file goes in the bundle: `RequireScript("LyShineUI.ProjectNP.Shared.<Name>")`
/// loads `<name>.luac` there (the game lower-cases the path).
pub const SHARED_PREFIX: &str = "lyshineui/projectnp/shared/";

/// A mod's `mod.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModInfo {
    /// Same as the folder name: lower-case letters, digits and `-`.
    pub id: String,
    /// Short name.
    pub title: String,
    /// The mod's own version, for logs and the bundle title.
    pub version: String,
    /// What it does, one or two sentences.
    pub description: String,
    /// The server feature the mod needs, if any (shown by `mods list`; the build does not
    /// check the server).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_feature: Option<String>,
    /// A committed part of a description, relative to the mod folder, for mods that hold no
    /// game code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    /// A script that writes the part from the player's own client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generator: Option<Generator>,
    /// Design files whose rows the client needs too (NPC looks, NPC rows, talk, shops): the
    /// part is made from them ([`crate::design_part`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<DesignSource>,
    /// The shared Lua files it uses: names of `<mods folder>/`[`SHARED_DIR`]`/<name>.lua`
    /// (lower-case letters, digits and `-`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared: Vec<String>,
}

/// Where shared file `name` goes in the bundle.
pub fn shared_path(name: &str) -> String {
    format!("{SHARED_PREFIX}{}.luac", name.replace('-', ""))
}

/// The design files a mod's part is made from (`[design]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesignSource {
    /// The design folder, relative to the mod folder (`../../content`).
    pub dir: String,
    /// The file with the pinned client build, from the folder the tool runs in: that build's
    /// retail content (in the content folder, `NW_CONTENT_DIR`) says which sheet a row joins.
    #[serde(default = "default_client_build_config")]
    pub client_build_config: String,
}

fn default_client_build_config() -> String {
    "config/client-build.toml".to_owned()
}

/// How a mod's part is written from the player's own client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Generator {
    /// The script, relative to the mod folder. It runs as
    /// `python3 <script> <out-part.toml> <listing>...`.
    pub script: String,
    /// Shipped Lua scripts it reads: each is disassembled to a listing (`== function main/3`
    /// then one instruction per line, as `projectnp-client-patch lua` prints) and passed in order.
    #[serde(default, rename = "listing", skip_serializing_if = "Vec::is_empty")]
    pub listings: Vec<Listing>,
}

/// One shipped script a generator reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listing {
    /// The game's pak.
    pub pak: String,
    /// The `.luac` entry.
    pub entry: String,
}

/// A mod found on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct Mod {
    /// Its `mod.toml`.
    pub info: ModInfo,
    /// Its folder.
    pub dir: PathBuf,
}

/// Which mods are built into the bundle (`local-data/client-patch/mods.toml`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModsConfig {
    /// Mod ids, in build order.
    #[serde(default)]
    pub enabled: Vec<String>,
}

/// A mod's part of a description: a [`Description`] without `serial` and `title`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fragment {
    /// The client build the part is made for; every enabled mod must agree.
    pub client_build: String,
    /// The files to change.
    #[serde(default, rename = "file")]
    pub files: Vec<FileDescription>,
    /// Our own files.
    #[serde(default, rename = "new_file")]
    pub new_files: Vec<NewFileDescription>,
}

/// A mod ready to build: its part, and the folder its `source`/`file` paths are relative to.
#[derive(Debug, Clone, PartialEq)]
pub struct ModPart {
    /// The mod id.
    pub id: String,
    /// The part.
    pub fragment: Fragment,
    /// The folder the part's paths are relative to.
    pub base_dir: PathBuf,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Reads one mod folder.
pub fn read_mod(dir: &Path) -> Result<Mod, String> {
    let path = dir.join(MOD_FILE);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let info: ModInfo = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let folder = dir.file_name().map(|n| n.to_string_lossy().into_owned());
    if !valid_id(&info.id) || folder.as_deref() != Some(info.id.as_str()) {
        return Err(format!(
            "{}: id `{}` must be the folder name, in lower-case letters, digits and `-`",
            path.display(),
            info.id
        ));
    }
    let sources = [
        info.patch.is_some(),
        info.generator.is_some(),
        info.design.is_some(),
    ];
    if sources.into_iter().filter(|given| *given).count() != 1 {
        return Err(format!("{}: {ONE_SOURCE}", path.display()));
    }
    if let Some(name) = info.shared.iter().find(|name| !valid_id(name)) {
        return Err(format!(
            "{}: shared file `{name}` must be lower-case letters, digits and `-`",
            path.display()
        ));
    }
    Ok(Mod {
        info,
        dir: dir.to_owned(),
    })
}

/// Every mod under `mods_dir` (each folder with a [`MOD_FILE`]), sorted by id.
pub fn discover(mods_dir: &Path) -> Result<Vec<Mod>, String> {
    let mut mods = Vec::new();
    for entry in std::fs::read_dir(mods_dir).map_err(|e| format!("{}: {e}", mods_dir.display()))? {
        let dir = entry.map_err(|e| e.to_string())?.path();
        if dir.join(MOD_FILE).is_file() {
            mods.push(read_mod(&dir)?);
        }
    }
    mods.sort_by(|a, b| a.info.id.cmp(&b.info.id));
    Ok(mods)
}

/// Reads the mods config; a missing file enables no mod.
pub fn read_config(path: &Path) -> Result<ModsConfig, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ModsConfig::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Writes the mods config (and its folder).
pub fn write_config(path: &Path, config: &ModsConfig) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let text = format!(
        "# The client mods built into the served bundle (docs/client-patch.md, \"Client mods\").\n{}",
        toml::to_string(config).map_err(|e| e.to_string())?
    );
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

/// The enabled mods, in config order; an unknown or doubled id is refused.
pub fn enabled<'a>(mods: &'a [Mod], config: &ModsConfig) -> Result<Vec<&'a Mod>, String> {
    let mut out: Vec<&Mod> = Vec::new();
    for id in &config.enabled {
        let found = mods
            .iter()
            .find(|m| &m.info.id == id)
            .ok_or_else(|| format!("enabled mod `{id}` is not in the mods folder"))?;
        if out.iter().any(|m| m.info.id == *id) {
            return Err(format!("mod `{id}` is enabled twice"));
        }
        out.push(found);
    }
    Ok(out)
}

/// Disassembles every function of a script as `projectnp-client-patch lua` prints it.
pub fn listing(script: &lua::Script) -> String {
    fn walk(path: &str, proto: &lua::Proto, out: &mut String) {
        out.push_str(&format!("== function {path}\n"));
        for line in lua::disassemble(proto) {
            out.push_str(&format!("    {line}\n"));
        }
        for (at, child) in proto.protos.iter().enumerate() {
            walk(&format!("{path}/{at}"), child, out);
        }
    }
    let mut out = String::new();
    walk("main", &script.main, &mut out);
    out
}

/// Makes a mod's part: reads its committed `patch`, or writes the listings it asks for into
/// `work_dir/<id>/` and runs its generator there.
pub fn prepare(module: &Mod, assets_dir: &Path, work_dir: &Path) -> Result<ModPart, String> {
    let id = &module.info.id;
    let fail = |reason: String| format!("mod {id}: {reason}");
    if let Some(design) = &module.info.design {
        if module.info.patch.is_some() || module.info.generator.is_some() {
            return Err(fail(ONE_SOURCE.into()));
        }
        let config = Path::new(&design.client_build_config);
        let build = nw_content::client_build::load_client_build(config)
            .map_err(|e| fail(format!("{}: {e}", config.display())))?;
        let layout =
            nw_content::layout::ContentLayout::new(nw_content::layout::content_dir(), &build);
        let fragment =
            crate::design_part::design_fragment(&module.dir.join(&design.dir), &layout, assets_dir)
                .map_err(fail)?;
        return Ok(ModPart {
            id: id.clone(),
            fragment,
            base_dir: module.dir.clone(),
        });
    }
    let (path, base_dir) = match (&module.info.patch, &module.info.generator) {
        (Some(patch), None) => (module.dir.join(patch), module.dir.clone()),
        (None, Some(generator)) => {
            let out_dir = work_dir.join(id);
            std::fs::create_dir_all(&out_dir)
                .map_err(|e| fail(format!("{}: {e}", out_dir.display())))?;
            let mut listings = Vec::new();
            for wanted in &generator.listings {
                let bytes = read_entry(assets_dir, &wanted.pak, &wanted.entry)
                    .map_err(|e| fail(e.to_string()))?;
                let script =
                    lua::parse(&bytes).map_err(|e| fail(format!("{}: {e}", wanted.entry)))?;
                let stem = wanted
                    .entry
                    .rsplit('/')
                    .next()
                    .unwrap_or(&wanted.entry)
                    .trim_end_matches(".luac");
                let path = out_dir.join(format!("{stem}.txt"));
                std::fs::write(&path, listing(&script))
                    .map_err(|e| fail(format!("{}: {e}", path.display())))?;
                listings.push(path);
            }
            let out = out_dir.join(GENERATED_PART);
            let python = std::env::var(PYTHON_ENV).unwrap_or_else(|_| DEFAULT_PYTHON.to_owned());
            let output = std::process::Command::new(&python)
                .arg(module.dir.join(&generator.script))
                .arg(&out)
                .args(&listings)
                .output()
                .map_err(|e| fail(format!("cannot run `{python}` (set {PYTHON_ENV}): {e}")))?;
            if !output.status.success() {
                return Err(fail(format!(
                    "generator failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )));
            }
            (out, out_dir)
        }
        _ => return Err(fail(ONE_SOURCE.into())),
    };
    let text =
        std::fs::read_to_string(&path).map_err(|e| fail(format!("{}: {e}", path.display())))?;
    let mut fragment: Fragment =
        toml::from_str(&text).map_err(|e| fail(format!("{}: {e}", path.display())))?;
    let shared_dir = module
        .dir
        .parent()
        .unwrap_or(Path::new("."))
        .join(SHARED_DIR);
    for name in &module.info.shared {
        let source = shared_dir.join(format!("{name}.lua"));
        if !source.is_file() {
            return Err(fail(format!(
                "shared file `{name}`: {} not found",
                source.display()
            )));
        }
        fragment.new_files.push(NewFileDescription {
            path: shared_path(name),
            source: Some(
                std::path::absolute(&source)
                    .unwrap_or(source)
                    .to_string_lossy()
                    .into_owned(),
            ),
            file: None,
        });
    }
    Ok(ModPart {
        id: id.clone(),
        fragment,
        base_dir,
    })
}

/// What one edit changes, for [`conflicts`].
#[derive(Debug, Clone, PartialEq)]
enum Target {
    Loc(String),
    Element(String),
    Function(String),
    /// A datasheet row of ours, by key (any case): two mods adding the same row. Different
    /// rows of one sheet are appended in config order.
    Row(String),
}

impl Target {
    fn of(edit: &Edit) -> Self {
        match edit {
            Edit::LocText { key, .. } => Self::Loc(key.clone()),
            Edit::CanvasEnabled { element, .. }
            | Edit::CanvasOffsets { element, .. }
            | Edit::CanvasReparent { element, .. } => Self::Element(element.id.clone()),
            Edit::LuaFunction { function, .. } => Self::Function(function.clone()),
            Edit::DatasheetRow { key, .. } => Self::Row(key.to_ascii_lowercase()),
        }
    }

    /// The same thing, or (for functions) one inside the other.
    fn overlaps(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Function(a), Self::Function(b)) => {
                a == b || b.starts_with(&format!("{a}/")) || a.starts_with(&format!("{b}/"))
            }
            (a, b) => a == b,
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Loc(key) => format!("localization key {key}"),
            Self::Element(id) => format!("canvas element {id}"),
            Self::Function(path) => format!("function {path}"),
            Self::Row(key) => format!("datasheet row {key}"),
        }
    }
}

/// Everything two different mods both change, one line each: the same new path (a new file
/// or a `copy_to`; a shared file of the same bytes is no conflict), the same edit target in the same entry (a function, a function inside
/// it, a localization key, a canvas element), or different client builds. Takes each mod's
/// manifest as built on its own, so element names are resolved to ids.
pub fn conflicts(mods: &[(String, Manifest)]) -> Vec<String> {
    let mut found = Vec::new();
    let mut builds: Vec<(&str, &str)> = Vec::new();
    // Lower-case new path -> (mod, the shared file's sha256).
    let mut new_paths: BTreeMap<String, (&str, Option<String>)> = BTreeMap::new();
    // (lower-case output path, target, mod).
    let mut targets: Vec<(String, Target, &str)> = Vec::new();
    for (id, manifest) in mods {
        if let Some((other, build)) = builds
            .iter()
            .find(|(_, build)| *build != manifest.client_build)
        {
            found.push(format!(
                "{other} is for client build {build}, {id} for {}",
                manifest.client_build
            ));
        }
        builds.push((id, &manifest.client_build));
        let mut claim = |path: &str, shared: Option<String>| {
            let key = path.to_ascii_lowercase();
            match new_paths.get(&key) {
                Some((_, Some(theirs))) if shared.as_deref() == Some(theirs.as_str()) => {}
                Some((other, _)) if *other != id.as_str() => {
                    found.push(format!("{other} and {id} both add {path}"));
                }
                _ => {
                    new_paths.insert(key, (id, shared));
                }
            }
        };
        for file in &manifest.files {
            if let Some(copy_to) = &file.copy_to {
                claim(copy_to, None);
            }
        }
        for file in &manifest.new_files {
            let shared = file
                .path
                .to_ascii_lowercase()
                .starts_with(SHARED_PREFIX)
                .then(|| file.sha256.clone());
            claim(&file.path, shared);
        }
        for file in &manifest.files {
            let output = file.output_path().to_ascii_lowercase();
            for edit in &file.edits {
                let target = Target::of(edit);
                if let Some((_, theirs, other)) = targets.iter().find(|(path, theirs, other)| {
                    *other != id.as_str() && *path == output && theirs.overlaps(&target)
                }) {
                    let what = if *theirs == target {
                        target.describe()
                    } else {
                        format!("{} and {}", theirs.describe(), target.describe())
                    };
                    found.push(format!(
                        "{other} and {id} both edit {what} of {}",
                        file.output_path()
                    ));
                }
                targets.push((output.clone(), target, id));
            }
        }
    }
    found.dedup();
    found
}

/// `path` relative to `base_dir`, as an absolute (or base-joined) path string.
fn rebase(path: &str, base_dir: &Path) -> String {
    let joined = base_dir.join(path);
    std::path::absolute(&joined)
        .unwrap_or(joined)
        .to_string_lossy()
        .into_owned()
}

/// One description from every part, in order: the edits of one entry (and one `copy_to`) go
/// into one `[[file]]`, a new path (a shared file several mods use) comes once, and
/// `source`/`file` paths become absolute.
pub fn merge(parts: &[ModPart], serial: u64, title: &str) -> Description {
    let mut files: Vec<FileDescription> = Vec::new();
    let mut new_files = Vec::new();
    for part in parts {
        for file in &part.fragment.files {
            let key = |f: &FileDescription| {
                (
                    f.pak.to_ascii_lowercase(),
                    f.entry.to_ascii_lowercase(),
                    f.copy_to.as_ref().map(|c| c.to_ascii_lowercase()),
                )
            };
            match files.iter_mut().find(|f| key(f) == key(file)) {
                Some(existing) => existing.edits.extend(file.edits.iter().cloned()),
                None => files.push(file.clone()),
            }
        }
        for file in &part.fragment.new_files {
            let path = file.path.to_ascii_lowercase();
            if new_files
                .iter()
                .any(|f: &NewFileDescription| f.path.to_ascii_lowercase() == path)
            {
                continue;
            }
            new_files.push(NewFileDescription {
                path: file.path.clone(),
                source: file.source.as_deref().map(|p| rebase(p, &part.base_dir)),
                file: file.file.as_deref().map(|p| rebase(p, &part.base_dir)),
            });
        }
    }
    Description {
        serial,
        title: title.to_owned(),
        client_build: parts
            .first()
            .map(|p| p.fragment.client_build.clone())
            .unwrap_or_default(),
        files,
        new_files,
    }
}

/// The bundle title for these mods: `Project NP mods: a 1.0, b 0.2`.
pub fn bundle_title(mods: &[&Mod]) -> String {
    const MAX: usize = 200;
    let names: Vec<String> = mods
        .iter()
        .map(|m| format!("{} {}", m.info.id, m.info.version))
        .collect();
    let title = format!("Project NP mods: {}", names.join(", "));
    if title.chars().count() <= MAX {
        title
    } else {
        format!("Project NP mods: {} mods", mods.len())
    }
}

/// Builds every part on its own against the real files in `assets_dir`, refuses conflicts,
/// then builds the merged description. Returns it, its manifest and one note per edit.
pub fn build_mods(
    parts: &[ModPart],
    assets_dir: &Path,
    serial: u64,
    title: &str,
) -> Result<(Description, Manifest, Vec<String>), BuildError> {
    if parts.is_empty() {
        return Err(BuildError::Description("no mod is enabled".into()));
    }
    let mut built = Vec::new();
    for part in parts {
        let alone = Description {
            serial: 1,
            title: part.id.clone(),
            client_build: part.fragment.client_build.clone(),
            files: part.fragment.files.clone(),
            new_files: part.fragment.new_files.clone(),
        };
        let (manifest, _) =
            build_in(&alone, assets_dir, &part.base_dir).map_err(|source| BuildError::Mod {
                id: part.id.clone(),
                source: Box::new(source),
            })?;
        built.push((part.id.clone(), manifest));
    }
    let found = conflicts(&built);
    if !found.is_empty() {
        return Err(BuildError::Conflict(found));
    }
    let description = merge(parts, serial, title);
    let (manifest, notes) = build_in(&description, assets_dir, Path::new("."))?;
    Ok((description, manifest, notes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zip_writer::{StoredEntry, write_stored_zip};

    const PAK: &str = "DataStrm-part3.pak";
    const LOC: &str = "<resources>\n\t<string key=\"ui_a\">Submit Feedback</string>\n\t<string key=\"ui_b\">Help</string>\n</resources>\n";

    fn install() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("dir");
        let pak = write_stored_zip(&[
            StoredEntry {
                path: "localization/en-us/a.loc.xml".into(),
                data: LOC.as_bytes().to_vec(),
            },
            StoredEntry {
                path: "ui/menu.luac".into(),
                data: lua::tests::sample_script(),
            },
        ])
        .expect("pak");
        std::fs::write(dir.path().join(PAK), pak).expect("write");
        std::fs::write(dir.path().join("extra.loc.xml"), LOC).expect("write");
        dir
    }

    fn part(id: &str, text: &str, base_dir: &Path) -> ModPart {
        ModPart {
            id: id.into(),
            fragment: toml::from_str(text).expect("fragment"),
            base_dir: base_dir.to_owned(),
        }
    }

    fn loc_edit(key: &str, text: &str) -> String {
        format!(
            r#"client_build = "test"
[[file]]
pak = "DataStrm-part3.pak"
entry = "localization/en-us/a.loc.xml"
[[file.edit]]
kind = "loc_text"
key = "{key}"
text = "{text}"
"#
        )
    }

    fn lua_edit(function: &str) -> String {
        format!(
            r#"client_build = "test"
[[file]]
pak = "DataStrm-part3.pak"
entry = "ui/menu.luac"
[[file.edit]]
kind = "lua_function"
function = "{function}"
max_stack = 6
code = """
LOADK 1 '!x'
RETURN 0 1
"""
"#
        )
    }

    const NEW_FILE: &str = r#"client_build = "test"
[[new_file]]
path = "localization/en-us/projectnp.loc.xml"
file = "extra.loc.xml"
"#;

    #[test]
    fn mods_that_change_different_things_merge_into_one_bundle() {
        let dir = install();
        let parts = [
            part("a", &loc_edit("ui_a", "Layers"), dir.path()),
            part("b", &loc_edit("ui_b", "Guide"), dir.path()),
            part("c", &lua_edit("main/1"), dir.path()),
            part("d", NEW_FILE, dir.path()),
        ];
        let (description, manifest, _) =
            build_mods(&parts, dir.path(), 9, "Project NP mods: a, b, c, d").expect("built");
        assert_eq!(manifest.serial, 9);
        // The two loc edits of one entry are one file with two edits.
        assert_eq!(manifest.files.len(), 2);
        assert_eq!(manifest.files[0].edits.len(), 2);
        assert_eq!(manifest.new_files.len(), 1);
        // The merged description is valid TOML that builds the same manifest.
        let text = toml::to_string(&description).expect("toml");
        let again = crate::builder::parse_description(&text).expect("parsed");
        assert_eq!(
            build_in(&again, dir.path(), Path::new("."))
                .expect("built")
                .0,
            manifest
        );
    }

    #[test]
    fn mods_that_change_the_same_thing_are_refused() {
        let dir = install();
        let refused = |parts: &[ModPart]| match build_mods(parts, dir.path(), 1, "t") {
            Err(BuildError::Conflict(lines)) => lines,
            other => panic!("not refused: {other:?}"),
        };
        let same_function = refused(&[
            part("a", &lua_edit("main/1"), dir.path()),
            part("b", &lua_edit("main/1"), dir.path()),
        ]);
        assert_eq!(
            same_function,
            ["a and b both edit function main/1 of ui/menu.luac"]
        );
        let nested = refused(&[
            part("a", &lua_edit("main"), dir.path()),
            part("b", &lua_edit("main/1"), dir.path()),
        ]);
        assert_eq!(
            nested,
            ["a and b both edit function main and function main/1 of ui/menu.luac"]
        );
        let same_key = refused(&[
            part("a", &loc_edit("ui_a", "One"), dir.path()),
            part("b", &loc_edit("ui_a", "Two"), dir.path()),
        ]);
        assert_eq!(
            same_key,
            ["a and b both edit localization key ui_a of localization/en-us/a.loc.xml"]
        );
        let same_path = refused(&[
            part("a", NEW_FILE, dir.path()),
            part("b", NEW_FILE, dir.path()),
        ]);
        assert_eq!(
            same_path,
            ["a and b both add localization/en-us/projectnp.loc.xml"]
        );
        let other_build = NEW_FILE
            .replace("\"test\"", "\"other\"")
            .replace("projectnp.loc.xml", "b.loc.xml");
        let builds = refused(&[
            part("a", NEW_FILE, dir.path()),
            part("b", &other_build, dir.path()),
        ]);
        assert_eq!(builds, ["a is for client build test, b for other"]);
    }

    #[test]
    fn a_broken_mod_is_named() {
        let dir = install();
        let parts = [
            part("a", &loc_edit("ui_a", "One"), dir.path()),
            part("b", &loc_edit("ui_missing", "Two"), dir.path()),
        ];
        assert!(matches!(
            build_mods(&parts, dir.path(), 1, "t"),
            Err(BuildError::Mod { id, .. }) if id == "b"
        ));
    }

    #[test]
    fn mod_folders_config_and_generators() {
        let root = tempfile::tempdir().expect("dir");
        let mods_dir = root.path().join("mods");
        let static_mod = mods_dir.join("static-text");
        std::fs::create_dir_all(&static_mod).expect("dir");
        std::fs::write(
            static_mod.join(MOD_FILE),
            "id = \"static-text\"\ntitle = \"T\"\nversion = \"1.0.0\"\ndescription = \"D\"\npatch = \"patch.toml\"\n",
        )
        .expect("write");
        std::fs::write(static_mod.join("patch.toml"), loc_edit("ui_a", "X")).expect("write");
        // A folder without mod.toml is not a mod.
        std::fs::create_dir_all(mods_dir.join("notes")).expect("dir");
        let mods = discover(&mods_dir).expect("found");
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].info.server_feature, None);

        let wrong = mods_dir.join("wrong");
        std::fs::create_dir_all(&wrong).expect("dir");
        std::fs::write(
            wrong.join(MOD_FILE),
            "id = \"other\"\ntitle = \"T\"\nversion = \"1\"\ndescription = \"D\"\npatch = \"p.toml\"\n",
        )
        .expect("write");
        assert!(discover(&mods_dir).is_err(), "id must be the folder name");
        std::fs::remove_dir_all(&wrong).expect("rm");

        let config_path = root.path().join("local/mods.toml");
        assert_eq!(
            read_config(&config_path).expect("none"),
            ModsConfig::default()
        );
        let config = ModsConfig {
            enabled: vec!["static-text".into()],
        };
        write_config(&config_path, &config).expect("written");
        assert_eq!(read_config(&config_path).expect("read"), config);
        assert_eq!(enabled(&mods, &config).expect("on").len(), 1);
        let unknown = ModsConfig {
            enabled: vec!["nope".into()],
        };
        assert!(enabled(&mods, &unknown).is_err());

        let install = install();
        let ready = prepare(&mods[0], install.path(), root.path()).expect("prepared");
        assert_eq!(ready.base_dir, static_mod);
        assert_eq!(ready.fragment.files.len(), 1);
    }

    #[test]
    fn a_shared_file_comes_once_and_is_no_conflict() {
        let file = |id: &str, path: &str, bytes: &[u8]| {
            (
                id.to_owned(),
                Manifest {
                    serial: 1,
                    title: id.into(),
                    client_build: "test".into(),
                    files: Vec::new(),
                    new_files: vec![crate::bundle::NewFile::new(path, bytes)],
                },
            )
        };
        let shared = shared_path("hidden-channel");
        assert_eq!(shared, "lyshineui/projectnp/shared/hiddenchannel.luac");
        assert!(conflicts(&[file("a", &shared, b"x"), file("b", &shared, b"x")]).is_empty());
        assert_eq!(
            conflicts(&[file("a", &shared, b"x"), file("b", &shared, b"y")]),
            [format!("a and b both add {shared}")]
        );
        let own = "lyshineui/projectnp/a.luac";
        assert_eq!(
            conflicts(&[file("a", own, b"x"), file("b", own, b"x")]),
            [format!("a and b both add {own}")],
            "only shared files may be added twice"
        );

        let new_file = |path: &str| NewFileDescription {
            path: path.into(),
            source: Some("s.lua".into()),
            file: None,
        };
        let with = |id: &str, files: Vec<NewFileDescription>| ModPart {
            id: id.into(),
            fragment: Fragment {
                client_build: "test".into(),
                files: Vec::new(),
                new_files: files,
            },
            base_dir: PathBuf::from("."),
        };
        let merged = merge(
            &[
                with("a", vec![new_file(&shared), new_file(own)]),
                with("b", vec![new_file(&shared)]),
            ],
            1,
            "t",
        );
        assert_eq!(merged.new_files.len(), 2);
    }

    #[test]
    fn a_mod_names_its_shared_files() {
        let root = tempfile::tempdir().expect("dir");
        let mods_dir = root.path().join("mods");
        let dir = mods_dir.join("uses-shared");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("patch.toml"), "client_build = \"test\"\n").expect("write");
        let info = |shared: &str| {
            format!(
                "id = \"uses-shared\"\ntitle = \"T\"\nversion = \"1\"\ndescription = \"D\"\npatch = \"patch.toml\"\nshared = [{shared}]\n"
            )
        };
        std::fs::write(dir.join(MOD_FILE), info("\"Bad_Name\"")).expect("write");
        assert!(read_mod(&dir).is_err(), "names are checked");
        std::fs::write(dir.join(MOD_FILE), info("\"hidden-channel\"")).expect("write");
        let module = read_mod(&dir).expect("read");
        let install = install();
        assert!(
            prepare(&module, install.path(), root.path()).is_err(),
            "a missing shared file is refused"
        );
        std::fs::create_dir_all(mods_dir.join(SHARED_DIR)).expect("dir");
        std::fs::write(
            mods_dir.join(SHARED_DIR).join("hidden-channel.lua"),
            "return {}\n",
        )
        .expect("write");
        let part = prepare(&module, install.path(), root.path()).expect("prepared");
        assert_eq!(part.fragment.new_files.len(), 1);
        assert_eq!(
            part.fragment.new_files[0].path,
            "lyshineui/projectnp/shared/hiddenchannel.luac"
        );
        assert!(Path::new(part.fragment.new_files[0].source.as_deref().unwrap()).is_absolute());
        // The shared folder is no mod.
        assert_eq!(discover(&mods_dir).expect("found").len(), 1);
    }

    #[test]
    fn titles_stay_short() {
        let module = |id: &str| Mod {
            info: ModInfo {
                id: id.into(),
                title: "T".into(),
                version: "1.0.0".into(),
                description: "D".into(),
                server_feature: None,
                patch: Some("p.toml".into()),
                generator: None,
                design: None,
                shared: Vec::new(),
            },
            dir: PathBuf::new(),
        };
        let a = module("a");
        assert_eq!(bundle_title(&[&a]), "Project NP mods: a 1.0.0");
        let long: Vec<Mod> = (0..40).map(|n| module(&format!("mod-{n}"))).collect();
        let refs: Vec<&Mod> = long.iter().collect();
        assert_eq!(bundle_title(&refs), "Project NP mods: 40 mods");
    }
}
