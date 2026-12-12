// SPDX-License-Identifier: GPL-3.0-or-later
//! UI canvas edits on the binary ObjectStream (version 3) of a `.dynamicuicanvas` file.
//!
//! The file is read into a tree of byte spans and each edit is a set of splices on the original
//! bytes, so every byte the edit does not name stays as shipped. An element is an entity with a
//! `UiElementComponent` (the component with `IsEnabled` and `ChildEntityIdOrder`); its parent is
//! the element whose `ChildEntityIdOrder` lists it, so a move only changes those two lists.

use nw_formats::objectstream::{lowercase_crc32, parse_object_stream};

const BINARY_TAG: u8 = 0x00;
const STREAM_VERSION: u32 = 3;
const END_MARKER: u8 = 0x00;
const FLAG_HAS_VERSION: u8 = 0x80;
const FLAG_HAS_NAME: u8 = 0x40;
const FLAG_SIZE_FIELD: u8 = 0x20;
const FLAG_HAS_VALUE: u8 = 0x10;
const FLAG_ELEMENT_HEADER: u8 = 0x08;
const SIZE_BITS: u8 = 0x07;
const UUID_SIZE: usize = 16;
const MAX_DEPTH: usize = 128;
const HEADER_LEN: usize = 5;
const ID_LEN: usize = 8;
const BOOL_LEN: usize = 1;
const FLOAT_LEN: usize = 4;
const OFFSET_NAMES: [&str; 4] = ["left", "top", "right", "bottom"];

/// Why a canvas edit cannot be made.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CanvasEditError {
    /// The bytes are not a binary ObjectStream version 3.
    #[error("not a binary canvas: {0}")]
    NotCanvas(String),
    /// No entity, or more than one, has this id.
    #[error("element {id:#x} appears {count} times")]
    ElementCount {
        /// Entity id.
        id: u64,
        /// How often it appears.
        count: usize,
    },
    /// The entity has another name.
    #[error("element {id:#x} is named `{found}`, expected `{expected}`")]
    Name {
        /// Entity id.
        id: u64,
        /// Name in the file.
        found: String,
        /// Name the edit gives.
        expected: String,
    },
    /// The entity lacks the component or field the edit needs.
    #[error("element {id:#x} has no {what}")]
    Shape {
        /// Entity id.
        id: u64,
        /// What is missing.
        what: &'static str,
    },
    /// The element is not a child of the parent the edit names, or already a child of the target.
    #[error("element {id:#x} is not where the edit expects: {reason}")]
    Parent {
        /// Entity id.
        id: u64,
        /// What is wrong.
        reason: String,
    },
    /// The result does not read back as the edit meant.
    #[error("the edited canvas does not read back: {0}")]
    ReadBack(String),
}

/// One element of the stream with its byte span.
#[derive(Debug, Clone)]
struct Node {
    start: usize,
    end: usize,
    name_crc: Option<u32>,
    value_start: usize,
    value_len: usize,
    children: Vec<Node>,
}

impl Node {
    fn child(&self, name: &str) -> Option<&Node> {
        let crc = lowercase_crc32(name);
        self.children.iter().find(|c| c.name_crc == Some(crc))
    }

    fn value<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        &bytes[self.value_start..self.value_start + self.value_len]
    }

    /// The end marker of the child list: the last byte of the element.
    fn list_end(&self) -> usize {
        self.end - 1
    }
}

fn parse(bytes: &[u8]) -> Result<Node, CanvasEditError> {
    let bad = |reason: &str| CanvasEditError::NotCanvas(reason.to_owned());
    if bytes.len() < HEADER_LEN || bytes[0] != BINARY_TAG {
        return Err(bad("no binary tag"));
    }
    if u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) != STREAM_VERSION {
        return Err(bad("not version 3"));
    }
    let mut at = HEADER_LEN;
    let mut roots = read_list(bytes, &mut at, 1)?;
    if at != bytes.len() || roots.len() != 1 {
        return Err(bad("not one root element"));
    }
    Ok(roots.remove(0))
}

fn read_list(bytes: &[u8], at: &mut usize, depth: usize) -> Result<Vec<Node>, CanvasEditError> {
    let truncated = || CanvasEditError::NotCanvas("truncated".into());
    let mut list = Vec::new();
    loop {
        let start = *at;
        let flags = *bytes.get(start).ok_or_else(truncated)?;
        *at += 1;
        if flags == END_MARKER {
            return Ok(list);
        }
        if depth > MAX_DEPTH || flags & FLAG_ELEMENT_HEADER == 0 {
            return Err(CanvasEditError::NotCanvas(
                "bad element header or too deep".into(),
            ));
        }
        let take = |at: &mut usize, len: usize| -> Result<usize, CanvasEditError> {
            let begin = *at;
            let end = begin
                .checked_add(len)
                .filter(|&e| e <= bytes.len())
                .ok_or_else(truncated)?;
            *at = end;
            Ok(begin)
        };
        let name_crc = if flags & FLAG_HAS_NAME != 0 {
            let p = take(at, 4)?;
            Some(u32::from_be_bytes([
                bytes[p],
                bytes[p + 1],
                bytes[p + 2],
                bytes[p + 3],
            ]))
        } else {
            None
        };
        if flags & FLAG_HAS_VERSION != 0 {
            take(at, 1)?;
        }
        take(at, UUID_SIZE)?;
        let value_len = if flags & FLAG_HAS_VALUE == 0 {
            0
        } else if flags & FLAG_SIZE_FIELD == 0 {
            usize::from(flags & SIZE_BITS)
        } else {
            let width = usize::from(flags & SIZE_BITS);
            if ![1, 2, 4].contains(&width) {
                return Err(CanvasEditError::NotCanvas("bad size field".into()));
            }
            let p = take(at, width)?;
            bytes[p..p + width]
                .iter()
                .fold(0usize, |size, b| (size << 8) | usize::from(*b))
        };
        let value_start = take(at, value_len)?;
        let children = read_list(bytes, at, depth + 1)?;
        list.push(Node {
            start,
            end: *at,
            name_crc,
            value_start,
            value_len,
            children,
        });
    }
}

/// One entity of the canvas, with the parts the edits use.
struct Entity<'a> {
    id: u64,
    name: String,
    node: &'a Node,
}

fn entities<'a>(root: &'a Node, bytes: &[u8], out: &mut Vec<Entity<'a>>) {
    if let Some(entity) = as_entity(root, bytes) {
        out.push(entity);
    }
    for child in &root.children {
        entities(child, bytes, out);
    }
}

fn as_entity<'a>(node: &'a Node, bytes: &[u8]) -> Option<Entity<'a>> {
    node.child("Components")?;
    let name = node.child("name")?;
    let id = id_of(node.child("id")?, bytes)?;
    Some(Entity {
        id,
        name: String::from_utf8_lossy(name.value(bytes)).into_owned(),
        node,
    })
}

/// The `u64` of an `EntityId` element (its inner `id` field).
fn id_of(entity_id: &Node, bytes: &[u8]) -> Option<u64> {
    let inner = entity_id.child("id")?;
    let value: [u8; ID_LEN] = inner.value(bytes).try_into().ok()?;
    Some(u64::from_be_bytes(value))
}

/// The component of `entity` that has every one of `fields`.
fn component<'a>(entity: &'a Entity<'_>, fields: &[&str]) -> Option<&'a Node> {
    let components = entity.node.child("Components")?;
    let mut found = components
        .children
        .iter()
        .filter(|c| fields.iter().all(|field| c.child(field).is_some()));
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// The canvas as parsed, for edits.
pub struct Canvas<'b> {
    bytes: &'b [u8],
    root: Node,
}

/// One canvas element, as listed by [`Canvas::elements`].
#[derive(Debug, Clone, PartialEq)]
pub struct ElementInfo {
    /// Entity id.
    pub id: u64,
    /// Entity name.
    pub name: String,
    /// The `IsEnabled` flag.
    pub enabled: bool,
    /// Left, top, right, bottom, when the element has a 2D transform.
    pub offsets: Option<[f32; 4]>,
    /// Child entity ids, in sort order as stored.
    pub children: Vec<u64>,
}

impl<'b> Canvas<'b> {
    /// Reads `bytes`.
    pub fn parse(bytes: &'b [u8]) -> Result<Self, CanvasEditError> {
        Ok(Self {
            bytes,
            root: parse(bytes)?,
        })
    }

    fn entity(&self, id: u64, name: &str) -> Result<Entity<'_>, CanvasEditError> {
        let mut all = Vec::new();
        entities(&self.root, self.bytes, &mut all);
        let mut matching: Vec<Entity<'_>> = all.into_iter().filter(|e| e.id == id).collect();
        if matching.len() != 1 {
            return Err(CanvasEditError::ElementCount {
                id,
                count: matching.len(),
            });
        }
        let entity = matching.remove(0);
        if entity.name != name {
            return Err(CanvasEditError::Name {
                id,
                found: entity.name,
                expected: name.to_owned(),
            });
        }
        Ok(entity)
    }

    /// Every element (entity with a `UiElementComponent`).
    pub fn elements(&self) -> Vec<ElementInfo> {
        let mut all = Vec::new();
        entities(&self.root, self.bytes, &mut all);
        all.iter()
            .filter_map(|entity| {
                let element = component(entity, &["isEnabled", "ChildEntityIdOrder"])?;
                let enabled = element.child("isEnabled")?.value(self.bytes).first() != Some(&0);
                let children = element
                    .child("ChildEntityIdOrder")?
                    .children
                    .iter()
                    .filter_map(|entry| entry_id(entry, self.bytes))
                    .collect();
                Some(ElementInfo {
                    id: entity.id,
                    name: entity.name.clone(),
                    enabled,
                    offsets: offsets_of(entity, self.bytes).map(|(_, values)| values),
                    children,
                })
            })
            .collect()
    }

    /// Ids of every entity named `name`.
    pub fn ids_named(&self, name: &str) -> Vec<u64> {
        let mut all = Vec::new();
        entities(&self.root, self.bytes, &mut all);
        all.iter()
            .filter(|e| e.name == name)
            .map(|e| e.id)
            .collect()
    }
}

fn element_component<'a>(entity: &'a Entity<'_>) -> Result<&'a Node, CanvasEditError> {
    component(entity, &["isEnabled", "ChildEntityIdOrder"]).ok_or(CanvasEditError::Shape {
        id: entity.id,
        what: "UiElementComponent",
    })
}

fn offsets_of(entity: &Entity<'_>, bytes: &[u8]) -> Option<([usize; 4], [f32; 4])> {
    let offsets = component(entity, &["Offsets"])?.child("Offsets")?;
    let mut starts = [0usize; 4];
    let mut values = [0f32; 4];
    for (index, name) in OFFSET_NAMES.iter().enumerate() {
        let field = offsets.child(name)?;
        let value: [u8; FLOAT_LEN] = field.value(bytes).try_into().ok()?;
        starts[index] = field.value_start;
        values[index] = f32::from_be_bytes(value);
    }
    Some((starts, values))
}

fn entry_id(entry: &Node, bytes: &[u8]) -> Option<u64> {
    entry.children.iter().find_map(|child| id_of(child, bytes))
}

fn sort_index(entry: &Node) -> Option<&Node> {
    entry.child("SortIndex").filter(|n| n.value_len == ID_LEN)
}

/// A replacement of `bytes[start..end]`.
struct Splice {
    start: usize,
    end: usize,
    with: Vec<u8>,
}

fn apply_splices(bytes: &[u8], mut splices: Vec<Splice>) -> Vec<u8> {
    splices.sort_by_key(|s| std::cmp::Reverse(s.start));
    let mut out = bytes.to_vec();
    for splice in splices {
        out.splice(splice.start..splice.end, splice.with);
    }
    out
}

/// Sets the `IsEnabled` flag of an element.
pub fn set_enabled(
    bytes: &[u8],
    id: u64,
    name: &str,
    enabled: bool,
) -> Result<Vec<u8>, CanvasEditError> {
    let canvas = Canvas::parse(bytes)?;
    let entity = canvas.entity(id, name)?;
    let flag = element_component(&entity)?
        .child("isEnabled")
        .filter(|n| n.value_len == BOOL_LEN)
        .ok_or(CanvasEditError::Shape {
            id,
            what: "IsEnabled flag",
        })?;
    let out = apply_splices(
        bytes,
        vec![Splice {
            start: flag.value_start,
            end: flag.value_start + BOOL_LEN,
            with: vec![u8::from(enabled)],
        }],
    );
    check(&out, |info| {
        info.iter()
            .find(|e| e.id == id)
            .is_some_and(|e| e.enabled == enabled)
    })?;
    Ok(out)
}

/// Sets the offsets (left, top, right, bottom) of an element.
pub fn set_offsets(
    bytes: &[u8],
    id: u64,
    name: &str,
    offsets: [f32; 4],
) -> Result<Vec<u8>, CanvasEditError> {
    let canvas = Canvas::parse(bytes)?;
    let entity = canvas.entity(id, name)?;
    let (starts, _) = offsets_of(&entity, bytes).ok_or(CanvasEditError::Shape {
        id,
        what: "2D transform offsets",
    })?;
    let splices = starts
        .iter()
        .zip(offsets)
        .map(|(start, value)| Splice {
            start: *start,
            end: start + FLOAT_LEN,
            with: value.to_be_bytes().to_vec(),
        })
        .collect();
    let out = apply_splices(bytes, splices);
    check(&out, |info| {
        info.iter()
            .find(|e| e.id == id)
            .is_some_and(|e| e.offsets == Some(offsets))
    })?;
    Ok(out)
}

/// Moves element `id` from parent `from` to parent `to`, at `index` among `to`'s children.
/// The sort indexes of both lists are renumbered from 0 in list order.
pub fn reparent(
    bytes: &[u8],
    (id, name): (u64, &str),
    (from_id, from_name): (u64, &str),
    (to_id, to_name): (u64, &str),
    index: u32,
) -> Result<Vec<u8>, CanvasEditError> {
    let canvas = Canvas::parse(bytes)?;
    canvas.entity(id, name)?;
    let from = canvas.entity(from_id, from_name)?;
    let to = canvas.entity(to_id, to_name)?;
    let list_of = |entity: &Entity<'_>| -> Result<Node, CanvasEditError> {
        element_component(entity)?
            .child("ChildEntityIdOrder")
            .cloned()
            .ok_or(CanvasEditError::Shape {
                id: entity.id,
                what: "child list",
            })
    };
    let from_list = list_of(&from)?;
    let to_list = list_of(&to)?;
    let parent_error = |reason: String| CanvasEditError::Parent { id, reason };
    let mut all = Vec::new();
    entities(&canvas.root, bytes, &mut all);
    let parents: Vec<u64> = all
        .iter()
        .filter_map(|entity| {
            let list = element_component(entity)
                .ok()?
                .child("ChildEntityIdOrder")?;
            list.children
                .iter()
                .any(|entry| entry_id(entry, bytes) == Some(id))
                .then_some(entity.id)
        })
        .collect();
    if parents != [from_id] {
        return Err(parent_error(format!("its parents are {parents:x?}")));
    }
    let moved = from_list
        .children
        .iter()
        .position(|entry| entry_id(entry, bytes) == Some(id))
        .ok_or_else(|| parent_error("not in the old parent's list".into()))?;
    let index = usize::try_from(index).unwrap_or(usize::MAX);
    if index > to_list.children.len() {
        return Err(parent_error(format!(
            "index {index} is past the {} children of the new parent",
            to_list.children.len()
        )));
    }
    let mut splices = Vec::new();
    let renumber = |entry: &Node, position: usize, splices: &mut Vec<Splice>| {
        let sort = sort_index(entry).ok_or(CanvasEditError::Shape {
            id,
            what: "SortIndex in a child list",
        })?;
        splices.push(Splice {
            start: sort.value_start,
            end: sort.value_start + ID_LEN,
            with: (position as u64).to_be_bytes().to_vec(),
        });
        Ok::<(), CanvasEditError>(())
    };
    for (position, entry) in from_list
        .children
        .iter()
        .enumerate()
        .filter(|(at, _)| *at != moved)
        .map(|(_, entry)| entry)
        .enumerate()
    {
        renumber(entry, position, &mut splices)?;
    }
    for (at, entry) in to_list.children.iter().enumerate() {
        let position = if at < index { at } else { at + 1 };
        renumber(entry, position, &mut splices)?;
    }
    let entry = &from_list.children[moved];
    let sort = sort_index(entry).ok_or(CanvasEditError::Shape {
        id,
        what: "SortIndex in a child list",
    })?;
    let mut copy = bytes[entry.start..entry.end].to_vec();
    let at = sort.value_start - entry.start;
    copy[at..at + ID_LEN].copy_from_slice(&(index as u64).to_be_bytes());
    splices.push(Splice {
        start: entry.start,
        end: entry.end,
        with: Vec::new(),
    });
    let insert_at = to_list
        .children
        .get(index)
        .map_or(to_list.list_end(), |next| next.start);
    splices.push(Splice {
        start: insert_at,
        end: insert_at,
        with: copy,
    });
    let out = apply_splices(bytes, splices);
    check(&out, |info| {
        let children = |owner: u64| {
            info.iter()
                .find(|e| e.id == owner)
                .map(|e| e.children.clone())
        };
        children(to_id).is_some_and(|list| list.get(index) == Some(&id))
            && children(from_id).is_some_and(|list| !list.contains(&id))
    })?;
    Ok(out)
}

/// Reads `out` back with both readers and checks `holds` on its elements.
fn check(out: &[u8], holds: impl Fn(&[ElementInfo]) -> bool) -> Result<(), CanvasEditError> {
    parse_object_stream(out).map_err(|error| CanvasEditError::ReadBack(error.to_string()))?;
    let canvas = Canvas::parse(out)?;
    if holds(&canvas.elements()) {
        Ok(())
    } else {
        Err(CanvasEditError::ReadBack("the change is not there".into()))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use nw_formats::objectstream::{Element, write_object_stream};

    const ENTITY_TYPE: [u8; UUID_SIZE] = [0x75; UUID_SIZE];
    const ID_TYPE: [u8; UUID_SIZE] = [0x63; UUID_SIZE];
    const U64_TYPE: [u8; UUID_SIZE] = [0xd6; UUID_SIZE];
    const BOOL_TYPE: [u8; UUID_SIZE] = [0xa0; UUID_SIZE];
    const FLOAT_TYPE: [u8; UUID_SIZE] = [0xea; UUID_SIZE];
    const STRING_TYPE: [u8; UUID_SIZE] = [0x03; UUID_SIZE];

    fn named(
        name: &str,
        type_id: [u8; UUID_SIZE],
        value: Vec<u8>,
        children: Vec<Element>,
    ) -> Element {
        Element {
            name_crc: Some(lowercase_crc32(name)),
            version: None,
            type_id,
            value,
            children,
        }
    }

    fn entity_id(name: &str, id: u64) -> Element {
        named(
            name,
            ID_TYPE,
            vec![],
            vec![named("id", U64_TYPE, id.to_be_bytes().to_vec(), vec![])],
        )
    }

    /// A synthetic element entity, shaped like the game's canvases.
    pub(crate) fn element(id: u64, name: &str, children: &[u64], top: f32) -> Element {
        let order = children
            .iter()
            .enumerate()
            .map(|(at, child)| {
                named(
                    "element",
                    [0xd6; UUID_SIZE],
                    vec![],
                    vec![
                        entity_id("ChildEntityId", *child),
                        named(
                            "SortIndex",
                            U64_TYPE,
                            (at as u64).to_be_bytes().to_vec(),
                            vec![],
                        ),
                    ],
                )
            })
            .collect();
        let transform = named(
            "element",
            [0x27; UUID_SIZE],
            vec![],
            vec![named(
                "Offsets",
                [0xf6; UUID_SIZE],
                vec![],
                OFFSET_NAMES
                    .iter()
                    .zip([0.0, top, 308.0, top + 50.0])
                    .map(|(n, v): (&&str, f32)| {
                        named(n, FLOAT_TYPE, v.to_be_bytes().to_vec(), vec![])
                    })
                    .collect(),
            )],
        );
        let ui_element = named(
            "element",
            [0x4a; UUID_SIZE],
            vec![],
            vec![
                named("id", [0x43; UUID_SIZE], 7u32.to_be_bytes().to_vec(), vec![]),
                named("isEnabled", BOOL_TYPE, vec![1], vec![]),
                named("ChildEntityIdOrder", [0x0d; UUID_SIZE], vec![], order),
            ],
        );
        named(
            "element",
            ENTITY_TYPE,
            vec![],
            vec![
                entity_id("id", id),
                named("name", STRING_TYPE, name.as_bytes().to_vec(), vec![]),
                named(
                    "Components",
                    [0xee; UUID_SIZE],
                    vec![],
                    vec![transform, ui_element],
                ),
            ],
        )
    }

    /// Game and support sections with buttons; an empty string value with an explicit size field
    /// shows that unrelated bytes stay as written.
    pub(crate) fn sample() -> Vec<u8> {
        let entities = vec![
            element(1, "GameButtonsContainer", &[11, 12], 0.0),
            element(2, "SupportButtonsContainer", &[21, 22, 23], 270.0),
            element(11, "ButtonSettings", &[], 55.0),
            element(12, "ButtonUnstuck", &[], 105.0),
            element(21, "ButtonFeedback", &[], 55.0),
            element(22, "ButtonHelp", &[], 105.0),
            element(23, "ButtonNewsletter", &[], 155.0),
        ];
        let root = named(
            "root",
            [1; UUID_SIZE],
            vec![],
            vec![named("Entities", [0x56; UUID_SIZE], vec![], entities)],
        );
        let mut bytes = write_object_stream(&root).expect("written");
        // An empty name written with a value flag and a one-byte size field, as the game does.
        let tail = [FLAG_ELEMENT_HEADER | FLAG_HAS_NAME | FLAG_HAS_VALUE | FLAG_SIZE_FIELD | 1];
        let mut odd = tail.to_vec();
        odd.extend_from_slice(&lowercase_crc32("note").to_be_bytes());
        odd.extend_from_slice(&STRING_TYPE);
        odd.extend_from_slice(&[0, END_MARKER]);
        let at = bytes.len() - 2;
        bytes.splice(at..at, odd);
        bytes
    }

    fn info(bytes: &[u8], id: u64) -> ElementInfo {
        Canvas::parse(bytes)
            .expect("parsed")
            .elements()
            .into_iter()
            .find(|e| e.id == id)
            .expect("element")
    }

    #[test]
    fn the_sample_reads_and_lists_its_elements() {
        let bytes = sample();
        let canvas = Canvas::parse(&bytes).expect("parsed");
        assert_eq!(canvas.elements().len(), 7);
        assert_eq!(info(&bytes, 2).children, [21, 22, 23]);
        assert_eq!(info(&bytes, 22).offsets, Some([0.0, 105.0, 308.0, 155.0]));
        assert_eq!(canvas.ids_named("ButtonHelp"), [22]);
    }

    #[test]
    fn disabling_changes_one_byte() {
        let bytes = sample();
        let out = set_enabled(&bytes, 21, "ButtonFeedback", false).expect("set");
        assert_eq!(out.len(), bytes.len());
        assert_eq!(out.iter().zip(&bytes).filter(|(a, b)| a != b).count(), 1);
        assert!(!info(&out, 21).enabled);
        assert!(info(&out, 22).enabled);
    }

    #[test]
    fn offsets_change_in_place() {
        let bytes = sample();
        let out = set_offsets(&bytes, 22, "ButtonHelp", [0.0, 55.0, 308.0, 105.0]).expect("set");
        assert_eq!(out.len(), bytes.len());
        assert_eq!(info(&out, 22).offsets, Some([0.0, 55.0, 308.0, 105.0]));
        assert_eq!(info(&out, 23).offsets, Some([0.0, 155.0, 308.0, 205.0]));
    }

    #[test]
    fn a_move_changes_only_the_two_child_lists() {
        let bytes = sample();
        let out = reparent(
            &bytes,
            (21, "ButtonFeedback"),
            (2, "SupportButtonsContainer"),
            (1, "GameButtonsContainer"),
            1,
        )
        .expect("moved");
        assert_eq!(out.len(), bytes.len(), "one entry moved, none added");
        assert_eq!(info(&out, 1).children, [11, 21, 12]);
        assert_eq!(info(&out, 2).children, [22, 23]);
        // Sort indexes are renumbered in list order.
        let canvas = Canvas::parse(&out).expect("parsed");
        let all = {
            let mut all = Vec::new();
            entities(&canvas.root, &out, &mut all);
            all.into_iter()
                .map(|e| {
                    (
                        e.id,
                        element_component(&e)
                            .expect("c")
                            .child("ChildEntityIdOrder")
                            .cloned()
                            .expect("l"),
                    )
                })
                .collect::<Vec<_>>()
        };
        for (_, list) in all {
            for (at, entry) in list.children.iter().enumerate() {
                let sort = sort_index(entry).expect("sort");
                assert_eq!(sort.value(&out), (at as u64).to_be_bytes());
            }
        }
        // The odd empty value at the end is still written with its size field.
        assert_eq!(out[out.len() - 25..], bytes[bytes.len() - 25..]);
        // Moving to the end works too.
        let end = reparent(
            &bytes,
            (21, "ButtonFeedback"),
            (2, "SupportButtonsContainer"),
            (1, "GameButtonsContainer"),
            2,
        )
        .expect("moved");
        assert_eq!(info(&end, 1).children, [11, 12, 21]);
    }

    #[test]
    fn wrong_names_parents_and_indexes_are_refused() {
        let bytes = sample();
        assert!(matches!(
            set_enabled(&bytes, 21, "ButtonHelp", false),
            Err(CanvasEditError::Name { .. })
        ));
        assert!(matches!(
            set_enabled(&bytes, 99, "X", false),
            Err(CanvasEditError::ElementCount { count: 0, .. })
        ));
        assert!(matches!(
            reparent(
                &bytes,
                (21, "ButtonFeedback"),
                (1, "GameButtonsContainer"),
                (2, "SupportButtonsContainer"),
                0
            ),
            Err(CanvasEditError::Parent { .. })
        ));
        assert!(matches!(
            reparent(
                &bytes,
                (21, "ButtonFeedback"),
                (2, "SupportButtonsContainer"),
                (1, "GameButtonsContainer"),
                3
            ),
            Err(CanvasEditError::Parent { .. })
        ));
        assert!(matches!(
            set_offsets(&bytes, 21, "ButtonFeedback", [0.0; 4])
                .map(|_| ())
                .and(Canvas::parse(b"xyz").map(|_| ())),
            Err(CanvasEditError::NotCanvas(_))
        ));
    }
}
