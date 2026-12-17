// SPDX-License-Identifier: AGPL-3.0-or-later
//! An area: a folder of changed and new world files in the game's own formats and at the game's
//! own paths. The editor reads it over the paks and saves into it; packed as a pak in the game's
//! `assets` folder, the client reads it the same way.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::capitals::Capital;
use crate::game_data::{RegionKey, game_path, region_folder};

/// What the pak of an area is called before the area's name. The client reads paks in the order
/// of their names, so this puts the area after every stock pak.
const PAK_PREFIX: &str = "zz-projectnp-";
/// The file ending of a pak.
const PAK_SUFFIX: &str = ".pak";
/// What an area's own capital files are called before the area's name.
const OWN_FILE_PREFIX: &str = "np_";
/// The key of a capital file's list.
const CAPITALS_KEY: &str = "Capitals";
/// The indent of the game's capital files.
const INDENT: &[u8] = b"    ";

/// An open area folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Area {
    /// The folder.
    pub dir: PathBuf,
    /// Its files: the game path of each, and its path under the folder as it is spelled there.
    files: BTreeMap<String, PathBuf>,
}

impl Area {
    /// Opens the folder at `dir`, creating it when it is not there, and lists its files.
    pub fn open(dir: &Path) -> Result<Self, String> {
        let failed = |error: std::io::Error| format!("{}: {error}", dir.display());
        std::fs::create_dir_all(dir).map_err(failed)?;
        let mut files = BTreeMap::new();
        let mut folders = vec![PathBuf::new()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(dir.join(&folder)).map_err(failed)? {
                let entry = entry.map_err(failed)?;
                let name = entry.file_name();
                // Dot files (a `.git` folder, editor leftovers) are not world files.
                if name.to_string_lossy().starts_with('.') {
                    continue;
                }
                let relative = folder.join(&name);
                if entry.file_type().map_err(failed)?.is_dir() {
                    folders.push(relative);
                } else {
                    files.insert(game_path(&relative.to_string_lossy()), relative);
                }
            }
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            files,
        })
    }

    /// The area's name: its folder's name in lowercase letters, digits and underscores.
    pub fn name(&self) -> String {
        let name: String = self
            .dir
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default()
            .chars()
            .map(|letter| {
                if letter.is_ascii_alphanumeric() {
                    letter
                } else {
                    '_'
                }
            })
            .collect();
        if name.is_empty() {
            "area".to_owned()
        } else {
            name
        }
    }

    /// The file name of the area's pak.
    pub fn pak_name(&self) -> String {
        format!("{PAK_PREFIX}{}{PAK_SUFFIX}", self.name())
    }

    /// The path of the capital file that holds the area's own new capitals of a region.
    pub fn own_capitals_file(&self, level: &str, key: RegionKey) -> String {
        let name = format!("{OWN_FILE_PREFIX}{}", self.name());
        format!(
            "{}capitals/{name}/{name}.capitals.json",
            region_folder(level, key)
        )
    }

    /// Whether the area has the file `path` (a game path).
    pub fn has(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }

    /// The area's game paths that pass `select`, sorted.
    pub fn paths(&self, select: impl Fn(&str) -> bool) -> Vec<String> {
        self.files
            .keys()
            .filter(|path| select(path))
            .cloned()
            .collect()
    }

    /// Number of files.
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Reads one file by its game path.
    pub fn read(&self, path: &str) -> Option<Result<Vec<u8>, String>> {
        let file = self.dir.join(self.files.get(path)?);
        Some(std::fs::read(&file).map_err(|error| format!("{}: {error}", file.display())))
    }

    /// Writes one file at its game path.
    pub fn write(&mut self, path: &str, bytes: &[u8]) -> Result<(), String> {
        let relative = self
            .files
            .get(path)
            .cloned()
            .unwrap_or_else(|| PathBuf::from(path));
        let file = self.dir.join(&relative);
        let failed = |error: std::io::Error| format!("{}: {error}", file.display());
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder).map_err(failed)?;
        }
        // Written beside the file and moved over it, so a failure leaves the old file whole.
        let partial = file.with_extension("partial");
        std::fs::write(&partial, bytes).map_err(failed)?;
        std::fs::rename(&partial, &file).map_err(failed)?;
        self.files.insert(path.to_owned(), relative);
        Ok(())
    }

    /// Removes one file, and the folders it leaves empty.
    pub fn remove(&mut self, path: &str) -> Result<(), String> {
        let Some(relative) = self.files.remove(path) else {
            return Ok(());
        };
        let file = self.dir.join(&relative);
        std::fs::remove_file(&file).map_err(|error| format!("{}: {error}", file.display()))?;
        let mut folder = relative.parent();
        while let Some(inner) = folder.filter(|inner| !inner.as_os_str().is_empty()) {
            // Fails on a folder that still holds something: that ends the climb.
            if std::fs::remove_dir(self.dir.join(inner)).is_err() {
                break;
            }
            folder = inner.parent();
        }
        Ok(())
    }

    /// The area's files as a pak: every file stored as it is, at its game path.
    pub fn pak(&self) -> Result<Vec<u8>, String> {
        let mut entries = Vec::with_capacity(self.files.len());
        for path in self.files.keys() {
            let bytes = self.read(path).ok_or("a listed file is gone")??;
            entries.push((path.clone(), bytes));
        }
        write_stored_zip(&entries).ok_or_else(|| "the area is too large for one pak".to_owned())
    }
}

const LOCAL_HEADER: u32 = 0x0403_4b50;
const CENTRAL_HEADER: u32 = 0x0201_4b50;
const END_RECORD: u32 = 0x0605_4b50;
const ZIP_VERSION: u16 = 20;
/// 1980-01-01 00:00, the earliest time a ZIP entry can hold.
const DOS_DATE: u16 = 0x0021;

/// Writes `entries` (path, contents) as a ZIP archive of stored entries, which is what the client
/// reads as a pak. `None` when it would need the 64-bit format.
pub fn write_stored_zip(entries: &[(String, Vec<u8>)]) -> Option<Vec<u8>> {
    fn put16(out: &mut Vec<u8>, value: u16) {
        out.extend_from_slice(&value.to_le_bytes());
    }
    fn put32(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_le_bytes());
    }
    let count = u16::try_from(entries.len()).ok()?;
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (path, data) in entries {
        let name = path.as_bytes();
        let name_len = u16::try_from(name.len()).ok()?;
        let size = u32::try_from(data.len()).ok()?;
        let offset = u32::try_from(out.len()).ok()?;
        let crc = crc32fast::hash(data);
        // Both headers share these fields: flags, method (0: stored), time, date, check sum,
        // packed size, size, name length, extra length.
        let shared = |out: &mut Vec<u8>| {
            put16(out, 0);
            put16(out, 0);
            put16(out, 0);
            put16(out, DOS_DATE);
            put32(out, crc);
            put32(out, size);
            put32(out, size);
            put16(out, name_len);
            put16(out, 0);
        };
        put32(&mut out, LOCAL_HEADER);
        put16(&mut out, ZIP_VERSION);
        shared(&mut out);
        out.extend_from_slice(name);
        out.extend_from_slice(data);

        put32(&mut central, CENTRAL_HEADER);
        put16(&mut central, ZIP_VERSION);
        put16(&mut central, ZIP_VERSION);
        shared(&mut central);
        // Comment length, disk number, internal attributes, external attributes.
        put16(&mut central, 0);
        put16(&mut central, 0);
        put16(&mut central, 0);
        put32(&mut central, 0);
        put32(&mut central, offset);
        central.extend_from_slice(name);
    }
    let central_offset = u32::try_from(out.len()).ok()?;
    let central_size = u32::try_from(central.len()).ok()?;
    out.extend_from_slice(&central);
    put32(&mut out, END_RECORD);
    put16(&mut out, 0);
    put16(&mut out, 0);
    put16(&mut out, count);
    put16(&mut out, count);
    put32(&mut out, central_size);
    put32(&mut out, central_offset);
    put16(&mut out, 0);
    Some(out)
}

/// A capital file with no capitals.
pub fn empty_document() -> Value {
    json!({ CAPITALS_KEY: [] })
}

/// Reads a capital file as it is, keeping what the editor does not know.
pub fn parse_document(bytes: &[u8]) -> Result<Value, String> {
    let document: Value = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    if !document.get(CAPITALS_KEY).is_some_and(Value::is_array) {
        return Err(format!("no {CAPITALS_KEY} list"));
    }
    Ok(document)
}

/// The capital entries of a document.
pub fn entries(document: &Value) -> &[Value] {
    document
        .get(CAPITALS_KEY)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// The capital entries of a document, to change.
pub fn entries_mut(document: &mut Value) -> Option<&mut Vec<Value>> {
    document.get_mut(CAPITALS_KEY)?.as_array_mut()
}

/// A capital file's bytes, laid out as the game's own files are.
pub fn write_document(document: &Value) -> Vec<u8> {
    use serde::Serialize;
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(INDENT);
    let mut writer = serde_json::Serializer::with_formatter(&mut out, formatter);
    document
        .serialize(&mut writer)
        .expect("a JSON value writes to memory");
    out
}

fn number(value: f32) -> Value {
    json!(f64::from(value))
}

/// Puts `values` under `key` of an entry, in the entry's own order when the key is there.
fn set_numbers(entry: &mut Map<String, Value>, key: &str, values: &[(&str, f32)]) {
    let slot = entry
        .entry(key.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if !slot.is_object() {
        *slot = Value::Object(Map::new());
    }
    if let Some(fields) = slot.as_object_mut() {
        for (name, value) in values {
            fields.insert((*name).to_owned(), number(*value));
        }
    }
}

/// Writes the place of `capital` into its entry. With `before`, only what differs from it is
/// written, so an entry keeps the exact text of what was not changed.
pub fn place_entry(entry: &mut Value, capital: &Capital, before: Option<&Capital>) {
    let Some(entry) = entry.as_object_mut() else {
        return;
    };
    if before.is_none_or(|before| before.position != capital.position) {
        let [x, y, z] = capital.position;
        set_numbers(entry, "worldPosition", &[("x", x), ("y", y), ("z", z)]);
    }
    if before.is_none_or(|before| before.rotation != capital.rotation) {
        let [x, y, z, w] = capital.rotation;
        set_numbers(entry, "rotation", &[("x", x), ("y", y), ("z", z), ("w", w)]);
    }
    if before.is_none_or(|before| before.scale != capital.scale) {
        match capital.scale {
            Some(scale) => {
                entry.insert("scale".to_owned(), number(scale));
            }
            None => {
                entry.shift_remove("scale");
            }
        }
    }
}

/// Gives an entry copied from another capital its own ids: the capital's and its footprint's.
pub fn name_entry(entry: &mut Value, id: &str, footprint_id: &str) {
    let Some(entry) = entry.as_object_mut() else {
        return;
    };
    entry.insert("id".to_owned(), Value::String(id.to_owned()));
    if let Some(footprint) = entry.get_mut("footprint").and_then(Value::as_object_mut) {
        footprint.insert("id".to_owned(), Value::String(footprint_id.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capitals::parse_capitals;
    use crate::pak_dir::{read_directory, read_entry};

    const FILE: &str = "{\n    \"Capitals\": [\n        {\n            \"id\": \"a\",\n            \"worldPosition\": {\n                \"x\": 8339.0,\n                \"y\": 3984.6376953125,\n                \"z\": 100.5\n            },\n            \"rotation\": {\n                \"x\": 0.0,\n                \"y\": 0.0,\n                \"z\": 0.8191520571708679,\n                \"w\": 0.5735764503479004\n            },\n            \"scale\": 1.2000000476837158,\n            \"footprint\": {\n                \"type\": \"Circle\",\n                \"id\": \"fa\",\n                \"radius\": 3.0,\n                \"params\": {\n                    \"edgeNoise\": 0.5\n                }\n            },\n            \"sliceName\": \"POIs/Temple\",\n            \"sliceAssetId\": \"{CBB4712C-CB06-5AA4-AAC6-7B02791EA649}:2\"\n        }\n    ]\n}";

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("np-editor-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_capital_file_writes_back_byte_for_byte() {
        let document = parse_document(FILE.as_bytes()).expect("parse");
        assert_eq!(String::from_utf8(write_document(&document)).unwrap(), FILE);
        assert!(parse_document(b"{\"Capitals\": 3}").is_err());
        assert_eq!(entries(&empty_document()).len(), 0);
    }

    #[test]
    fn a_moved_capital_changes_only_its_place_in_the_file() {
        let mut document = parse_document(FILE.as_bytes()).expect("parse");
        let before = parse_capitals(FILE.as_bytes(), 0)
            .expect("capitals")
            .remove(0);
        let mut after = before.clone();
        after.position = [8340.5, 3_984.637_7, 101.0];
        place_entry(
            &mut entries_mut(&mut document).unwrap()[0],
            &after,
            Some(&before),
        );
        let text = String::from_utf8(write_document(&document)).unwrap();
        let expected = FILE
            .replace("\"x\": 8339.0", "\"x\": 8340.5")
            .replace("\"z\": 100.5", "\"z\": 101.0");
        assert_eq!(text, expected);
        // The file reads back as the moved capital.
        assert_eq!(parse_capitals(text.as_bytes(), 0).unwrap()[0], after);

        // A copy gets its own ids, and every part of its place is written.
        let mut copy = entries(&document)[0].clone();
        name_entry(&mut copy, "new", "new-footprint");
        let mut placed = after.clone();
        placed.scale = None;
        placed.rotation = [0.0, 0.0, 0.0, 1.0];
        place_entry(&mut copy, &placed, None);
        assert_eq!(copy["id"], "new");
        assert_eq!(copy["footprint"]["id"], "new-footprint");
        assert_eq!(copy["footprint"]["params"]["edgeNoise"], 0.5);
        assert_eq!(copy["rotation"]["w"], 1.0);
        assert!(copy.get("scale").is_none());
        let keys: Vec<&String> = copy.as_object().unwrap().keys().collect();
        assert_eq!(keys[..3], ["id", "worldPosition", "rotation"]);
    }

    #[test]
    fn an_area_lists_writes_and_removes_its_files() {
        let dir = scratch("area").join("My Area-2");
        let mut area = Area::open(&dir).expect("open");
        assert_eq!(area.len(), 0);
        assert_eq!(area.name(), "my_area_2");
        assert_eq!(area.pak_name(), "zz-projectnp-my_area_2.pak");
        let own = area.own_capitals_file("world", (4, 1));
        assert_eq!(
            own,
            "sharedassets/coatlicue/world/regions/r_+04_+01/capitals/np_my_area_2/np_my_area_2.capitals.json"
        );
        area.write(&own, b"{}").expect("write");
        area.write("other/file.bin", &[1, 2, 3]).expect("write");
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git/config"), b"x").unwrap();

        let reopened = Area::open(&dir).expect("reopen");
        assert_eq!(reopened, area);
        assert!(reopened.has(&own));
        assert_eq!(reopened.read("other/file.bin").unwrap().unwrap(), [1, 2, 3]);
        assert!(reopened.read("missing").is_none());
        assert_eq!(
            reopened.paths(|path| path.ends_with(".json")),
            std::slice::from_ref(&own)
        );

        area.remove(&own).expect("remove");
        assert!(!area.has(&own));
        // The emptied folders went with the file; the other file's folder stays.
        assert!(!dir.join("sharedassets").exists());
        assert!(dir.join("other").exists());
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn an_area_packs_into_a_pak_the_reader_reads() {
        let dir = scratch("pak");
        let mut area = Area::open(&dir).expect("open");
        area.write("levels/a/b.capitals.json", FILE.as_bytes())
            .expect("write");
        area.write("levels/a/empty.bin", b"").expect("write");
        let pak = area.pak().expect("pak");
        let file = dir.join("out.pak");
        std::fs::write(&file, &pak).expect("write pak");
        let mut reader = std::fs::File::open(&file).expect("open pak");
        let listed = read_directory(&mut reader).expect("directory");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].path, "levels/a/b.capitals.json");
        let read =
            read_entry(&mut reader, &listed[0], &nw_oodle::KrakenDecompressor).expect("read");
        assert_eq!(read, FILE.as_bytes());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
