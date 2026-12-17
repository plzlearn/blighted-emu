// SPDX-License-Identifier: AGPL-3.0-or-later
//! Two region files that place meshes without a capital.
//!
//! `region.slicedata`: for each slice and variant that the region's distribution places, the
//! meshes the client draws for it. It is a binary ObjectStream whose root holds
//! `sliceMetaDataMap`: a list of pairs, each with a key (`Value1`: `SliceName`, `VariantName`)
//! and a value (`Value2`: `meshes`, each with its `meshAssetID`, its `materialOverrideAssetId` and
//! its `rootRelativeTransform`, its place in the slice's root space). The variant names of a
//! distribution (`Bush_WaxMyrtle_a` of `gatherables/master_bush`) are in no variation table of the
//! game; this file is where the client finds their meshes.
//!
//! Chunk lists (`region.chunks`, else the `.chunks` of the region's capitals folders): the baked
//! prop chunks. The root's `chunks` list gives each chunk slice's `assetId` and `worldPosition`.
//!
//! Both follow the readers of `content-tool` (`slice_meta.rs` and `collision.rs`).

use std::collections::HashMap;

use bevy::math::Affine3A;
use nw_formats::azcs::{decode_azcs, is_azcs};
use nw_formats::objectstream::{Element, lowercase_crc32, parse_object_stream};

use crate::catalog::{AssetKey, GUID_LEN};
use crate::slice::transform_of;

/// The file name of a region's slice data.
pub const SLICE_DATA_FILE: &str = "region.slicedata";
/// The file name of the union of a region's chunk lists.
pub const REGION_CHUNKS_FILE: &str = "region.chunks";
/// The extension of a chunk list.
pub const CHUNKS_EXTENSION: &str = ".chunks";

const SLICE_EXTENSION: &str = ".dynamicslice";
const SLICES_PREFIX: &str = "slices/";

/// The lookup key of a slice name: lowercase, forward slashes, without the `slices/` folder and
/// the extension (the distribution writes `gatherables/master_tree`, the slice data
/// `slices/gatherables/master_tree` for the same slice).
pub fn slice_key(slice: &str) -> String {
    let slice = slice.to_lowercase().replace('\\', "/");
    let slice = slice.strip_prefix(SLICES_PREFIX).unwrap_or(&slice);
    slice
        .strip_suffix(SLICE_EXTENSION)
        .unwrap_or(slice)
        .to_owned()
}

/// One mesh of a slice variant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VariantMesh {
    /// The mesh asset.
    pub mesh: AssetKey,
    /// The material asset that replaces the mesh's own, if any.
    pub material: Option<AssetKey>,
    /// Its place in the slice's root space.
    pub place: Affine3A,
}

/// The meshes of each slice variant of a region, by slice key and lowercase variant name.
pub type SliceData = HashMap<(String, String), Vec<VariantMesh>>;

/// The asset of an `AssetId` element (its `guid` and `subId` children); `None` for a null one.
fn asset_id(element: &Element, guid: u32, sub_id: u32) -> Option<AssetKey> {
    let guid: [u8; GUID_LEN] = element.child(guid)?.as_uuid().ok()?;
    let sub_id = element.child(sub_id)?.as_u32().ok()?;
    (guid != [0; GUID_LEN]).then_some((guid, sub_id))
}

/// The root of an ObjectStream file, which may be wrapped.
fn root_of(bytes: &[u8]) -> Result<Element, String> {
    if is_azcs(bytes) {
        let plain = decode_azcs(bytes).map_err(|error| error.to_string())?;
        parse_object_stream(&plain).map_err(|error| error.to_string())
    } else {
        parse_object_stream(bytes).map_err(|error| error.to_string())
    }
}

/// Reads a slice data file. A variant without a value, or a mesh without an asset or a place, is
/// left out.
pub fn parse_slice_data(bytes: &[u8]) -> Result<SliceData, String> {
    let name = lowercase_crc32;
    let (guid, sub_id) = (name("guid"), name("subId"));
    let root = root_of(bytes)?;
    let map = root
        .child(name("sliceMetaDataMap"))
        .ok_or("slice data: no sliceMetaDataMap")?;
    let mut out = SliceData::new();
    for entry in &map.children {
        let key = entry.child(name("Value1"));
        let text = |field: &str| {
            key.and_then(|key| key.child(name(field)))
                .and_then(|element| element.as_string().ok())
        };
        let (Some(slice), Some(variant)) = (text("SliceName"), text("VariantName")) else {
            continue;
        };
        let meshes = entry
            .child(name("Value2"))
            .and_then(|value| value.child(name("meshes")))
            .into_iter()
            .flat_map(|list| &list.children)
            .filter_map(|mesh| {
                Some(VariantMesh {
                    mesh: asset_id(mesh.child(name("meshAssetID"))?, guid, sub_id)?,
                    material: mesh
                        .child(name("materialOverrideAssetId"))
                        .and_then(|element| asset_id(element, guid, sub_id)),
                    place: transform_of(mesh.child(name("rootRelativeTransform"))?)?,
                })
            })
            .collect();
        out.insert((slice_key(slice), variant.to_lowercase()), meshes);
    }
    Ok(out)
}

/// The chunk slices of a chunk list: each slice's asset and world position.
pub fn parse_chunk_list(bytes: &[u8]) -> Result<Vec<(AssetKey, [f32; 3])>, String> {
    let name = lowercase_crc32;
    let (guid, sub_id) = (name("guid"), name("subId"));
    let root = root_of(bytes)?;
    Ok(root
        .child(name("chunks"))
        .into_iter()
        .flat_map(|list| &list.children)
        .filter_map(|chunk| {
            let slice = asset_id(chunk.child(name("assetId"))?, guid, sub_id)?;
            let at = chunk.child(name("worldPosition"))?.as_vec3().ok()?;
            Some((slice, at))
        })
        .collect())
}

/// The chunk lists to read among the files `paths` of one region: its `region.chunks` when it has
/// one (the union of the others), else every other chunk list.
pub fn chunk_lists<'a>(paths: &[&'a str]) -> Vec<&'a str> {
    let lists = paths
        .iter()
        .copied()
        .filter(|path| path.ends_with(CHUNKS_EXTENSION));
    let whole: Vec<&str> = lists
        .clone()
        .filter(|path| path.ends_with(REGION_CHUNKS_FILE))
        .collect();
    if whole.is_empty() {
        lists.collect()
    } else {
        whole
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slice_names_of_both_files_give_one_key() {
        assert_eq!(
            slice_key("Gatherables/Master_Tree"),
            "gatherables/master_tree"
        );
        assert_eq!(
            slice_key("slices\\gatherables\\master_tree.dynamicslice"),
            "gatherables/master_tree"
        );
    }

    #[test]
    fn the_region_list_stands_for_the_capitals_lists() {
        let with_whole = [
            "regions/r_+00_+00/region.chunks",
            "regions/r_+00_+00/capitals/a/a.chunks",
            "regions/r_+00_+00/region.heightmap",
        ];
        assert_eq!(
            chunk_lists(&with_whole),
            ["regions/r_+00_+00/region.chunks"]
        );
        let without = [
            "regions/r_+00_+00/capitals/a/a.chunks",
            "regions/r_+00_+00/capitals/b/b.chunks",
            "regions/r_+00_+00/capitals/b/b.capitals.json",
        ];
        assert_eq!(chunk_lists(&without).len(), 2);
    }

    #[test]
    fn bytes_that_are_no_stream_are_refused() {
        assert!(parse_slice_data(b"not a stream").is_err());
        assert!(parse_chunk_list(b"").is_err());
    }
}
