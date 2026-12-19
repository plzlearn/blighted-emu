// SPDX-License-Identifier: AGPL-3.0-or-later
//! `content-tool station-buildings`: the station buildings file
//! ([`nw_content::station_buildings`]) from the game paks: for every `.dynamicslice` under
//! [`STATION_FOLDER`], the building slice it names (an asset reference whose path hint is a
//! `craftingstation_t<n>_..._complete` slice), with the building's `.dynamicslice` asset id from
//! the asset catalog.

use std::collections::HashMap;
use std::path::PathBuf;

use nw_content::layout::ContentLayout;
use nw_content::station_buildings::{StationBuilding, StationBuildings};
use nw_formats::asset_catalog::{ASSET_CATALOG_ENTRY, slice_assets_in};
use nw_formats::objectstream::Element;

use crate::error::ToolError;
use crate::source::GameSource;
use crate::world::{WorldBuildError, stream_of};

/// The folder of the settlement station slices.
pub const STATION_FOLDER: &str = "slices/structures/settlements/stations/";
/// The folder of the station building slices.
pub const BUILDING_FOLDER: &str = "slices/structures/crafting/";
/// What a building slice's file name starts with.
const BUILDING_PREFIX: &str = "craftingstation_t";
/// What the file name of the `_alt` look has.
const ALT_MARK: &str = "_alt";
/// The bytes of an asset GUID.
const GUID_LEN: usize = 16;

/// What `station-buildings` wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationBuildingsReport {
    /// The file.
    pub path: PathBuf,
    /// The dynamic slices of the station folder in the catalog.
    pub slices: usize,
    /// The station slices with a building.
    pub buildings: usize,
}

/// The building GUIDs that `root` names, each with the lowercase file name of its path hint, in
/// stream order, once each.
fn named_buildings(root: &Element) -> Vec<([u8; GUID_LEN], String)> {
    let mut found = Vec::new();
    let mut stack = vec![root];
    let mut order = Vec::new();
    while let Some(element) = stack.pop() {
        order.push(element);
        stack.extend(element.children.iter().rev());
    }
    for element in order {
        let text = String::from_utf8_lossy(&element.value).to_lowercase();
        let Some(at) = text.find(BUILDING_PREFIX) else {
            continue;
        };
        let Some(guid) = element
            .value
            .get(..GUID_LEN)
            .and_then(|bytes| <[u8; GUID_LEN]>::try_from(bytes).ok())
        else {
            continue;
        };
        if guid == [0; GUID_LEN] {
            continue;
        }
        let name: String = text[at..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.')
            .collect();
        if !found.iter().any(|(seen, _)| *seen == guid) {
            found.push((guid, name));
        }
    }
    found
}

/// The building of the station slice `station_path` among `named` ([`named_buildings`]): the
/// one whose look (`_alt` or not) is the station's, else the first.
fn building_of(station_path: &str, named: &[([u8; GUID_LEN], String)]) -> Option<[u8; GUID_LEN]> {
    let alt = station_path.contains(ALT_MARK);
    named
        .iter()
        .find(|(_, name)| name.contains(ALT_MARK) == alt)
        .or_else(|| named.first())
        .map(|(guid, _)| *guid)
}

/// Writes the station buildings file of `layout` from `source`.
///
/// # Errors
///
/// Returns [`ToolError`] when the paks, the catalog or a slice cannot be read, or the file
/// cannot be written.
pub fn build_station_buildings(
    source: &GameSource,
    layout: &ContentLayout,
) -> Result<StationBuildingsReport, ToolError> {
    let mut catalog = Vec::new();
    source.for_each_entry(
        |path| path == ASSET_CATALOG_ENTRY,
        |_, bytes| {
            catalog = bytes;
            Ok::<(), ToolError>(())
        },
    )?;
    let stations = slice_assets_in(&catalog, STATION_FOLDER).map_err(WorldBuildError::from)?;
    let building_paths: HashMap<[u8; GUID_LEN], String> =
        slice_assets_in(&catalog, BUILDING_FOLDER)
            .map_err(WorldBuildError::from)?
            .into_iter()
            .map(|(path, (guid, _))| (guid, path))
            .collect();
    let mut buildings = Vec::new();
    source.for_each_entry(
        |path| stations.contains_key(path),
        |path, bytes| {
            let root = stream_of(path, &bytes)?;
            let named = named_buildings(&root);
            let building = building_of(path, &named)
                .and_then(|guid| building_paths.get(&guid).map(|found| (guid, found)));
            if let Some((guid, building_slice)) = building {
                buildings.push(StationBuilding {
                    station: stations[path].0,
                    station_slice: path.to_owned(),
                    building: guid,
                    building_slice: building_slice.clone(),
                });
            }
            Ok::<(), ToolError>(())
        },
    )?;
    let table = StationBuildings::of(buildings);
    let path = table.write(layout).map_err(ToolError::from)?;
    Ok(StationBuildingsReport {
        path,
        slices: stations.len(),
        buildings: table.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(names: &[(u8, &str)]) -> Vec<([u8; GUID_LEN], String)> {
        names
            .iter()
            .map(|(guid, name)| ([*guid; GUID_LEN], (*name).to_owned()))
            .collect()
    }

    #[test]
    fn an_alt_station_takes_the_alt_building_and_a_plain_one_the_plain() {
        let both = named(&[
            (1, "craftingstation_t5_carpentry_complete.dynamicslice"),
            (
                2,
                "craftingstation_t5_carpentry_complete_lg_alt.dynamicslice",
            ),
        ]);
        assert_eq!(
            building_of("x/settlement_station_carpentry_t5_alt.dynamicslice", &both),
            Some([2; GUID_LEN])
        );
        assert_eq!(
            building_of("x/settlement_station_carpentry_t5.dynamicslice", &both),
            Some([1; GUID_LEN])
        );
        assert_eq!(
            building_of("x/settlement_station_carpentry_t5.dynamicslice", &[]),
            None
        );
    }

    #[test]
    fn a_reference_names_its_building_by_its_path_hint() {
        let mut hint = vec![7; GUID_LEN];
        hint.extend_from_slice(&[0, 0, 0, 1]);
        hint.extend_from_slice(
            b"Lslices/Structures/Crafting/Alchemy/CraftingStation_T2_Alchemy_Complete.slice",
        );
        let root = Element {
            name_crc: None,
            version: None,
            type_id: [0; 16],
            value: Vec::new(),
            children: vec![Element {
                name_crc: Some(1),
                version: None,
                type_id: [0; 16],
                value: hint,
                children: Vec::new(),
            }],
        };
        assert_eq!(
            named_buildings(&root),
            [(
                [7; GUID_LEN],
                "craftingstation_t2_alchemy_complete.slice".to_owned()
            )]
        );
    }
}
