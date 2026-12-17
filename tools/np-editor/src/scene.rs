// SPDX-License-Identifier: AGPL-3.0-or-later
//! The capitals of the loaded region while they are edited: the working list, undo and redo,
//! and the capital files a save writes.

use std::collections::{BTreeSet, HashMap};
use std::hash::{BuildHasher, Hasher};

use serde_json::Value;

use crate::area::{empty_document, entries, entries_mut, name_entry, parse_document, place_entry};
use crate::capitals::{Capital, CapitalKind, parse_capitals};
use crate::game_data::capital_file_name;

/// The least and the most a capital's scale can be set to.
pub const SCALE_LIMITS: (f32, f32) = (0.05, 50.0);

/// One step of the undo list: a capital before and after.
#[derive(Debug, Clone, PartialEq)]
struct Change {
    index: usize,
    before: Capital,
    after: Capital,
}

/// What a save does to one capital file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileWrite {
    /// Write these bytes.
    Write(Vec<u8>),
    /// The file holds no capital anymore. These bytes are the file with an empty list; a file
    /// that only the area has is removed instead.
    Empty(Vec<u8>),
}

/// The capitals being edited.
#[derive(Debug, Default)]
pub struct Scene {
    /// Every capital; a capital keeps its index for as long as the region is open. The first
    /// capitals are the region's, in the order they were read; a deleted capital stays
    /// in the list with its `deleted` flag set.
    pub capitals: Vec<Capital>,
    /// Lowercase text of each capital, for the search box.
    pub search_text: Vec<String>,
    /// Paths of the capital files: the region's, then the ones the edits add.
    pub files: Vec<String>,
    /// The capitals as they were read.
    original: Vec<Capital>,
    /// How many of [`Scene::files`] the region had when it was read.
    loaded_files: usize,
    /// The capital entry of each added capital, as it goes into its file.
    templates: HashMap<usize, Value>,
    /// The capital files as they were read, each kept from the first time it is needed.
    documents: HashMap<usize, Value>,
    undo: Vec<Change>,
    redo: Vec<Change>,
    /// The length of the undo list when a drag began: changes to one capital since then are
    /// one step.
    drag: Option<usize>,
    /// Counts every change; what is drawn from the capitals compares it.
    pub revision: u64,
    /// The capitals that were changed at some time since the region was read.
    pub touched: BTreeSet<usize>,
    /// The files with changes that are not saved.
    unsaved: BTreeSet<usize>,
}

impl Scene {
    /// The scene of a region as it was read.
    pub fn new(capitals: Vec<Capital>, files: Vec<String>) -> Self {
        let mut scene = Self {
            search_text: Vec::with_capacity(capitals.len()),
            original: capitals.clone(),
            loaded_files: files.len(),
            capitals,
            files,
            ..Self::default()
        };
        for index in 0..scene.capitals.len() {
            let text = scene.text_of(&scene.capitals[index]);
            scene.search_text.push(text);
        }
        scene
    }

    fn text_of(&self, capital: &Capital) -> String {
        format!(
            "{} {} {}",
            capital.slice_name,
            self.file_name_of(capital),
            capital.id
        )
        .to_lowercase()
    }

    /// The capital at `index`, unless it is deleted.
    pub fn get(&self, index: usize) -> Option<&Capital> {
        self.capitals.get(index).filter(|capital| !capital.deleted)
    }

    /// How many capitals are not deleted.
    pub fn count(&self) -> usize {
        self.capitals
            .iter()
            .filter(|capital| !capital.deleted)
            .count()
    }

    /// The short name of the file a capital is in.
    pub fn file_name_of(&self, capital: &Capital) -> &str {
        self.files
            .get(capital.file)
            .map_or("", |path| capital_file_name(path))
    }

    /// Whether the capital was added since the region was read.
    pub fn is_added(&self, index: usize) -> bool {
        index >= self.original.len()
    }

    /// Whether the capital differs from how it was read.
    pub fn is_changed(&self, index: usize) -> bool {
        match (self.original.get(index), self.capitals.get(index)) {
            (Some(before), Some(now)) => before != now,
            _ => false,
        }
    }

    /// Whether there are changes that are not saved.
    pub fn unsaved(&self) -> bool {
        !self.unsaved.is_empty()
    }

    /// Whether there is a step to undo, and one to redo.
    pub fn can_undo(&self) -> (bool, bool) {
        (!self.undo.is_empty(), !self.redo.is_empty())
    }

    fn put(&mut self, index: usize, capital: Capital) {
        self.unsaved.insert(self.capitals[index].file);
        self.unsaved.insert(capital.file);
        self.capitals[index] = capital;
        self.touched.insert(index);
        self.revision += 1;
    }

    /// Sets a capital, as one undo step, or as part of the drag's step while one is open.
    pub fn change(&mut self, index: usize, capital: Capital) {
        let Some(before) = self.capitals.get(index).cloned() else {
            return;
        };
        if before == capital {
            return;
        }
        self.redo.clear();
        let continued = self.drag.is_some_and(|start| self.undo.len() > start)
            && self.undo.last().is_some_and(|last| last.index == index);
        if continued {
            if let Some(last) = self.undo.last_mut() {
                last.after = capital.clone();
            }
        } else {
            self.undo.push(Change {
                index,
                before,
                after: capital.clone(),
            });
        }
        self.put(index, capital);
    }

    /// Opens a drag: until [`Scene::end_drag`], the changes to one capital are one undo step.
    pub fn begin_drag(&mut self) {
        self.drag = Some(self.undo.len());
    }

    /// Closes the drag.
    pub fn end_drag(&mut self) {
        self.drag = None;
    }

    /// Closes the drag and takes back what it changed.
    pub fn cancel_drag(&mut self) {
        let Some(start) = self.drag.take() else {
            return;
        };
        while self.undo.len() > start {
            if let Some(change) = self.undo.pop() {
                self.put(change.index, change.before);
            }
        }
    }

    /// Takes back the last step; returns the capital it was about.
    pub fn undo(&mut self) -> Option<usize> {
        self.drag = None;
        let change = self.undo.pop()?;
        self.put(change.index, change.before.clone());
        let index = change.index;
        self.redo.push(change);
        Some(index)
    }

    /// Does the last undone step again; returns the capital it was about.
    pub fn redo(&mut self) -> Option<usize> {
        self.drag = None;
        let change = self.redo.pop()?;
        self.put(change.index, change.after.clone());
        let index = change.index;
        self.undo.push(change);
        Some(index)
    }

    /// Deletes a capital.
    pub fn delete(&mut self, index: usize) {
        if let Some(capital) = self.get(index) {
            let mut gone = capital.clone();
            gone.deleted = true;
            self.change(index, gone);
        }
    }

    /// Puts a capital back as it was read.
    pub fn revert(&mut self, index: usize) {
        if let Some(before) = self.original.get(index).cloned() {
            self.change(index, before);
        }
    }

    /// The index of the file at `path`, adding it to the list when it is new.
    fn file_index(&mut self, path: &str) -> usize {
        match self.files.iter().position(|file| file == path) {
            Some(index) => index,
            None => {
                self.files.push(path.to_owned());
                self.files.len() - 1
            }
        }
    }

    /// The capital file `file` as it was read, through `read`.
    fn document(
        &mut self,
        file: usize,
        read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<&Value, String> {
        if !self.documents.contains_key(&file) {
            let document = if file < self.loaded_files {
                let path = &self.files[file];
                parse_document(&read(path)?).map_err(|error| format!("{path}: {error}"))?
            } else {
                empty_document()
            };
            self.documents.insert(file, document);
        }
        Ok(&self.documents[&file])
    }

    /// The place of a capital that was read among the entries of its file.
    fn ordinal(&self, index: usize) -> Option<usize> {
        let file = self.original.get(index)?.file;
        Some(
            self.original[..index]
                .iter()
                .filter(|capital| capital.file == file)
                .count(),
        )
    }

    /// The entry of a capital as it is in its file, or as it will go there.
    fn entry_of(
        &mut self,
        index: usize,
        read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Value, String> {
        if let Some(template) = self.templates.get(&index) {
            return Ok(template.clone());
        }
        let ordinal = self.ordinal(index).ok_or("no such capital")?;
        let file = self.original[index].file;
        entries(self.document(file, read)?)
            .get(ordinal)
            .cloned()
            .ok_or_else(|| "the capital is not in its file".to_owned())
    }

    /// Adds a capital made from `entry` (a capital entry of some file) at `position`, turned
    /// `yaw` radians, into the file at `path`. It gets ids of its own. Returns its index.
    pub fn add(
        &mut self,
        mut entry: Value,
        path: &str,
        position: [f32; 3],
        yaw: Option<f32>,
    ) -> Result<usize, String> {
        let file = self.file_index(path);
        name_entry(&mut entry, &new_id(), &new_id());
        let text = format!("{{\"Capitals\": [{entry}]}}");
        let mut capital = parse_capitals(text.as_bytes(), file)
            .map_err(|error| error.to_string())?
            .pop()
            .ok_or("no capital in the entry")?;
        capital.position = position;
        if let Some(yaw) = yaw {
            capital.rotation = yaw_rotation(yaw);
        }
        let index = self.capitals.len();
        // The step from "not there" to "there": the list grows by a deleted capital first.
        let mut absent = capital.clone();
        absent.deleted = true;
        let text = self.text_of(&capital);
        self.capitals.push(absent);
        self.search_text.push(text);
        self.templates.insert(index, entry);
        self.change(index, capital);
        Ok(index)
    }

    /// Adds a copy of a capital at `position`, into the file at `path`.
    pub fn duplicate(
        &mut self,
        index: usize,
        path: &str,
        position: [f32; 3],
        read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<usize, String> {
        let source = self.get(index).cloned().ok_or("no such capital")?;
        let entry = self.entry_of(index, read)?;
        let copy = self.add(entry, path, position, None)?;
        // The entry holds the source's place as it was read; the copy takes the place the
        // source has now. Part of the same step: nothing was drawn in between.
        let mut placed = self.capitals[copy].clone();
        placed.rotation = source.rotation;
        placed.scale = source.scale;
        self.capitals[copy] = placed.clone();
        if let Some(last) = self.undo.last_mut() {
            last.after = placed;
        }
        Ok(copy)
    }

    /// What a save writes: every capital file with unsaved changes, as (path, what to do).
    pub fn files_to_write(
        &mut self,
        read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Vec<(String, FileWrite)>, String> {
        let mut writes = Vec::new();
        for file in self.unsaved.clone() {
            let mut document = self.document(file, read)?.clone();
            let list = entries_mut(&mut document).ok_or("no capital list")?;
            let mut ordinal = 0;
            let mut kept = Vec::with_capacity(list.len());
            for (index, before) in self.original.iter().enumerate() {
                if before.file != file {
                    continue;
                }
                let now = &self.capitals[index];
                if let Some(mut entry) = list.get(ordinal).cloned()
                    && !now.deleted
                {
                    if now != before {
                        place_entry(&mut entry, now, Some(before));
                    }
                    kept.push(entry);
                }
                ordinal += 1;
            }
            for index in self.original.len()..self.capitals.len() {
                let capital = &self.capitals[index];
                if capital.file != file || capital.deleted {
                    continue;
                }
                let mut entry = self.templates.get(&index).cloned().unwrap_or_default();
                place_entry(&mut entry, capital, None);
                kept.push(entry);
            }
            let empty = kept.is_empty();
            *list = kept;
            let bytes = crate::area::write_document(&document);
            let write = if empty {
                FileWrite::Empty(bytes)
            } else {
                FileWrite::Write(bytes)
            };
            writes.push((self.files[file].clone(), write));
        }
        Ok(writes)
    }

    /// Notes that everything is saved.
    pub fn saved(&mut self) {
        self.unsaved.clear();
    }
}

/// The rotation of a turn of `yaw` radians around the up axis: (x, y, z, w) in game axes.
pub fn yaw_rotation(yaw: f32) -> [f32; 4] {
    let (sin, cos) = (yaw / 2.0).sin_cos();
    [0.0, 0.0, sin, cos]
}

/// `capital` turned a further `angle` radians around the world's up axis, counterclockwise
/// seen from above.
pub fn turned(capital: &Capital, angle: f32) -> Capital {
    let [x, y, z, w] = capital.rotation;
    let (sin, cos) = (angle / 2.0).sin_cos();
    // The turn (0, 0, sin, cos) times the rotation: the turn happens in the world's axes.
    let rotation = [
        cos * x - sin * y,
        cos * y + sin * x,
        cos * z + sin * w,
        cos * w - sin * z,
    ];
    let length = rotation
        .iter()
        .map(|part| part * part)
        .sum::<f32>()
        .sqrt()
        .max(f32::MIN_POSITIVE);
    Capital {
        rotation: rotation.map(|part| part / length),
        ..capital.clone()
    }
}

/// `capital` with a scale, within [`SCALE_LIMITS`]. A capital that had none keeps none at 1.
pub fn scaled(capital: &Capital, scale: f32) -> Capital {
    let scale = scale.clamp(SCALE_LIMITS.0, SCALE_LIMITS.1);
    Capital {
        scale: (capital.scale.is_some() || scale != 1.0).then_some(scale),
        ..capital.clone()
    }
}

/// A new id for a capital or a footprint, in the form the game's files use.
pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNT: AtomicU64 = AtomicU64::new(0);
    // Two differently keyed hashers over the time and a count: 128 bits that do not repeat.
    let mut parts = [0_u64; 2];
    for part in &mut parts {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos()),
        );
        hasher.write_u64(COUNT.fetch_add(1, Ordering::Relaxed));
        hasher.write_u32(std::process::id());
        *part = hasher.finish();
    }
    let [high, low] = parts;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        high >> 32,
        (high >> 16) & 0xffff,
        high & 0xffff,
        low >> 48,
        low & 0xffff_ffff_ffff
    )
}

/// A slice that some capital of the level places: what the Add list offers.
#[derive(Debug, Clone, PartialEq)]
pub struct PaletteEntry {
    /// One capital that places the slice.
    pub sample: Capital,
    /// The capital file of that capital, and its place among the file's entries.
    pub file: String,
    pub ordinal: usize,
    /// How many capitals of the level place the slice.
    pub uses: usize,
    /// Lowercase slice name and variant, for the search box; no two entries share it.
    pub search_text: String,
}

impl PaletteEntry {
    /// The name the Add list shows: the slice's short name, with its variant if it has one.
    pub fn label(&self) -> String {
        match &self.sample.variant_name {
            Some(variant) => format!("{} ({variant})", self.sample.short_name()),
            None => self.sample.short_name().to_owned(),
        }
    }
}

/// The slices placed by the capitals of `files` (path, bytes), by name. Spawners and plots are
/// left out: the first are generated for one place, the second are not slices.
pub fn palette_of(files: impl Iterator<Item = (String, Vec<u8>)>) -> Vec<PaletteEntry> {
    let mut found: HashMap<String, PaletteEntry> = HashMap::new();
    for (path, bytes) in files {
        let Ok(capitals) = parse_capitals(&bytes, 0) else {
            continue;
        };
        for (ordinal, capital) in capitals.into_iter().enumerate() {
            if capital.kind() != CapitalKind::Slice {
                continue;
            }
            // Each variant of a slice is its own choice: the variant decides what it shows.
            let variant = capital.variant_name.as_deref().unwrap_or_default();
            let key = format!("{} {variant}", capital.slice_name)
                .trim()
                .to_lowercase();
            match found.get_mut(&key) {
                Some(entry) => entry.uses += 1,
                None => {
                    found.insert(
                        key.clone(),
                        PaletteEntry {
                            sample: capital,
                            file: path.clone(),
                            ordinal,
                            uses: 1,
                            search_text: key,
                        },
                    );
                }
            }
        }
    }
    let mut palette: Vec<PaletteEntry> = found.into_values().collect();
    sort_palette(&mut palette);
    palette
}

/// Puts the list in the order of the names it shows.
fn sort_palette(palette: &mut [PaletteEntry]) {
    palette.sort_by_cached_key(|entry| (entry.label().to_lowercase(), entry.search_text.clone()));
}

/// The palettes of different files as one.
pub fn merge_palettes(parts: Vec<Vec<PaletteEntry>>) -> Vec<PaletteEntry> {
    let mut found: HashMap<String, PaletteEntry> = HashMap::new();
    for entry in parts.into_iter().flatten() {
        match found.get_mut(&entry.search_text) {
            Some(known) => known.uses += entry.uses,
            None => {
                found.insert(entry.search_text.clone(), entry);
            }
        }
    }
    let mut palette: Vec<PaletteEntry> = found.into_values().collect();
    sort_palette(&mut palette);
    palette
}

/// The capital entry of a palette slice, read from its file through `read`.
pub fn palette_entry_json(
    entry: &PaletteEntry,
    read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
) -> Result<Value, String> {
    let document = parse_document(&read(&entry.file)?)?;
    entries(&document)
        .get(entry.ordinal)
        .cloned()
        .ok_or_else(|| format!("{} has no entry {}", entry.file, entry.ordinal))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOWN: &str = r#"{
    "Capitals": [
        {
            "id": "a",
            "worldPosition": {
                "x": 100.0,
                "y": 200.0,
                "z": 50.0
            },
            "rotation": {
                "x": 0.0,
                "y": 0.0,
                "z": 0.0,
                "w": 1.0
            },
            "footprint": {
                "type": "Circle",
                "id": "fa",
                "radius": 3.0
            },
            "sliceName": "POIs/Temple",
            "sliceAssetId": "{CBB4712C-CB06-5AA4-AAC6-7B02791EA649}:2"
        },
        {
            "id": "b",
            "worldPosition": {
                "x": 10.0,
                "y": 20.0,
                "z": 5.0
            },
            "rotation": {
                "x": 0.0,
                "y": 0.0,
                "z": 0.0,
                "w": 1.0
            },
            "scale": 2.0,
            "footprint": {
                "type": "Circle",
                "id": "fb",
                "radius": 1.0
            },
            "sliceName": "POIs/Hut",
            "sliceAssetId": "{00000000-0000-0000-0000-000000000001}:2"
        }
    ]
}"#;
    const TOWN_PATH: &str = "r/capitals/town/town.capitals.json";
    const OWN_PATH: &str = "r/capitals/np_test/np_test.capitals.json";

    fn read(path: &str) -> Result<Vec<u8>, String> {
        if path == TOWN_PATH {
            Ok(TOWN.as_bytes().to_vec())
        } else {
            Err(format!("no file {path}"))
        }
    }

    fn scene() -> Scene {
        let capitals = parse_capitals(TOWN.as_bytes(), 0).expect("parse");
        Scene::new(capitals, vec![TOWN_PATH.to_owned()])
    }

    fn moved(scene: &Scene, index: usize, x: f32) -> Capital {
        let mut capital = scene.capitals[index].clone();
        capital.position[0] = x;
        capital
    }

    #[test]
    fn changes_undo_and_redo_one_step_at_a_time() {
        let mut scene = scene();
        assert!(!scene.unsaved());
        scene.change(0, moved(&scene, 0, 110.0));
        scene.change(0, moved(&scene, 0, 120.0));
        assert!(scene.unsaved() && scene.is_changed(0) && !scene.is_changed(1));
        assert_eq!(scene.can_undo(), (true, false));
        assert_eq!(scene.undo(), Some(0));
        assert_eq!(scene.capitals[0].position[0], 110.0);
        assert_eq!(scene.redo(), Some(0));
        assert_eq!(scene.capitals[0].position[0], 120.0);
        assert_eq!(scene.undo(), Some(0));
        assert_eq!(scene.undo(), Some(0));
        assert_eq!(scene.undo(), None);
        assert!(!scene.is_changed(0));
        // A new change forgets what was undone.
        scene.change(1, moved(&scene, 1, 11.0));
        assert_eq!(scene.can_undo(), (true, false));
        // Setting a capital to what it is, is no step.
        scene.change(1, scene.capitals[1].clone());
        scene.undo();
        assert_eq!(scene.can_undo(), (false, true));
    }

    #[test]
    fn a_drag_is_one_step_and_can_be_taken_back() {
        let mut scene = scene();
        scene.begin_drag();
        for x in [101.0, 102.0, 103.0] {
            scene.change(0, moved(&scene, 0, x));
        }
        scene.end_drag();
        assert_eq!(scene.capitals[0].position[0], 103.0);
        scene.undo();
        assert_eq!(scene.capitals[0].position[0], 100.0);
        assert_eq!(scene.can_undo(), (false, true));

        scene.begin_drag();
        scene.change(0, moved(&scene, 0, 150.0));
        scene.change(0, moved(&scene, 0, 160.0));
        scene.cancel_drag();
        assert_eq!(scene.capitals[0].position[0], 100.0);
        assert_eq!(scene.can_undo(), (false, false));
    }

    #[test]
    fn a_save_writes_moved_deleted_and_new_capitals() {
        let mut scene = scene();
        scene.change(0, moved(&scene, 0, 101.5));
        scene.delete(1);
        assert_eq!(scene.count(), 1);
        assert!(scene.get(1).is_none());
        let copy = scene
            .duplicate(0, OWN_PATH, [300.0, 400.0, 60.0], &read)
            .expect("duplicate");
        assert_eq!(copy, 2);
        assert!(scene.is_added(copy));
        assert_eq!(scene.file_name_of(&scene.capitals[copy]), "np_test");
        assert_ne!(scene.capitals[copy].id, "a");
        assert_eq!(scene.capitals[copy].slice_name, "POIs/Temple");

        let writes = scene.files_to_write(&read).expect("writes");
        assert_eq!(writes.len(), 2);
        let (path, FileWrite::Write(town)) = &writes[0] else {
            panic!("the town file is written");
        };
        assert_eq!(path, TOWN_PATH);
        // The town file lost the hut, and the temple's x is the only other difference.
        let cut = TOWN
            .find(",\n        {\n            \"id\": \"b\"")
            .unwrap();
        let expected = format!("{}\n    ]\n}}", &TOWN[..cut]).replace("100.0", "101.5");
        assert_eq!(String::from_utf8(town.clone()).unwrap(), expected);

        let (path, FileWrite::Write(own)) = &writes[1] else {
            panic!("the area's own file is written");
        };
        assert_eq!(path, OWN_PATH);
        let read_back = parse_capitals(own, 1).expect("own file parses");
        assert_eq!(read_back.len(), 1);
        assert_eq!(read_back[0], scene.capitals[copy]);
        let document = parse_document(own).unwrap();
        assert_ne!(entries(&document)[0]["footprint"]["id"], "fa");

        scene.saved();
        assert!(!scene.unsaved());
        // Undoing the copy empties the area's own file: the next save says so.
        assert_eq!(scene.undo(), Some(copy));
        assert!(scene.get(copy).is_none());
        let writes = scene.files_to_write(&read).expect("writes");
        assert!(matches!(
            &writes[..],
            [(path, FileWrite::Empty(_))] if path == OWN_PATH
        ));
        // Undoing the rest writes the town file as it was read.
        scene.undo();
        scene.undo();
        let writes = scene.files_to_write(&read).expect("writes");
        let (_, FileWrite::Write(town)) = &writes[0] else {
            panic!("the town file is written");
        };
        assert_eq!(String::from_utf8(town.clone()).unwrap(), TOWN);
    }

    #[test]
    fn a_copy_of_a_copy_keeps_the_source_as_it_is_now() {
        let mut scene = scene();
        scene.change(1, scaled(&turned(&scene.capitals[1], 1.0), 3.0));
        let first = scene
            .duplicate(1, OWN_PATH, [1.0, 2.0, 3.0], &read)
            .expect("duplicate");
        let second = scene
            .duplicate(first, OWN_PATH, [4.0, 5.0, 6.0], &read)
            .expect("duplicate");
        assert_eq!(scene.capitals[second].scale, Some(3.0));
        assert!((scene.capitals[second].yaw() - 1.0).abs() < 1e-5);
        assert_ne!(scene.capitals[second].id, scene.capitals[first].id);
        // One undo step each.
        scene.undo();
        assert!(scene.get(second).is_none() && scene.get(first).is_some());
        scene.redo();
        assert_eq!(scene.capitals[second].scale, Some(3.0));
    }

    #[test]
    fn turning_adds_to_the_yaw_and_keeps_a_tilt() {
        let flat = Capital {
            rotation: yaw_rotation(0.5),
            ..Capital::default()
        };
        assert!((flat.yaw() - 0.5).abs() < 1e-6);
        assert!((turned(&flat, 0.25).yaw() - 0.75).abs() < 1e-6);
        // Tilted a quarter turn around x: turning in the world's axes keeps the tilt angle.
        let tilted = Capital {
            rotation: [0.5_f32.sqrt(), 0.0, 0.0, 0.5_f32.sqrt()],
            ..Capital::default()
        };
        let [x, y, z, w] = turned(&tilted, std::f32::consts::FRAC_PI_2).rotation;
        assert!((x - 0.5).abs() < 1e-6 && (y - 0.5).abs() < 1e-6);
        assert!((z - 0.5).abs() < 1e-6 && (w - 0.5).abs() < 1e-6);

        assert_eq!(scaled(&flat, 1.0).scale, None);
        assert_eq!(scaled(&flat, 2.0).scale, Some(2.0));
        assert_eq!(scaled(&scaled(&flat, 2.0), 1.0).scale, Some(1.0));
        assert_eq!(scaled(&flat, 0.0).scale, Some(SCALE_LIMITS.0));
    }

    #[test]
    fn new_ids_look_like_the_games_and_differ() {
        let (a, b) = (new_id(), new_id());
        assert_ne!(a, b);
        let lengths: Vec<usize> = a.split('-').map(str::len).collect();
        assert_eq!(lengths, [8, 4, 4, 4, 12]);
        assert!(
            a.chars()
                .all(|letter| letter == '-' || letter.is_ascii_hexdigit())
        );
    }

    #[test]
    fn the_palette_lists_each_placed_slice_once() {
        let files = vec![
            (TOWN_PATH.to_owned(), TOWN.as_bytes().to_vec()),
            (
                "other".to_owned(),
                TOWN.replace("POIs/Hut", "pois/temple").into_bytes(),
            ),
            (
                "third".to_owned(),
                TOWN.replace(
                    "\"sliceName\": \"POIs/Hut\",",
                    "\"sliceName\": \"POIs/Hut\", \"variantName\": \"Big\",",
                )
                .into_bytes(),
            ),
        ];
        let palette = merge_palettes(vec![
            palette_of(files.clone().into_iter().take(1)),
            palette_of(files.into_iter().skip(1)),
        ]);
        let names: Vec<(String, usize)> = palette
            .iter()
            .map(|entry| (entry.label(), entry.uses))
            .collect();
        let expected = [("Hut", 1), ("Hut (Big)", 1), ("Temple", 4)];
        assert_eq!(names, expected.map(|(name, uses)| (name.to_owned(), uses)));
        let hut = palette_entry_json(&palette[0], &read).expect("entry");
        assert_eq!(hut["id"], "b");

        let mut scene = scene();
        let index = scene
            .add(hut, OWN_PATH, [7.0, 8.0, 9.0], Some(0.0))
            .expect("add");
        assert_eq!(scene.capitals[index].position, [7.0, 8.0, 9.0]);
        assert_eq!(scene.capitals[index].scale, Some(2.0));
        assert!(scene.search_text[index].contains("np_test"));
    }
}
