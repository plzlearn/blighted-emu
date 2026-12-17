// SPDX-License-Identifier: AGPL-3.0-or-later
//! The station buildings file ([`STATION_BUILDINGS`]): the building of each settlement station
//! slice (`slices/structures/settlements/stations/settlement_station_<craft>_t<n>`), which
//! `content-tool station-buildings` reads from the game paks. Each station slice names the
//! building slice of its own tier (`slices/structures/crafting/<craft>/craftingstation_t<m>_
//! <craft>_complete`): a crafting station's `_t<n>` the building `t<n>`, a refining station's
//! `_t3` the building `t4`, an `_alt` station the `_lg_alt` building (game paks, 2026-12-17).
//!
//! The retail server sent a station's building as a card of its own at the station's place
//! (the town props of the captures, [`crate::town_props`], hold one at every station slot, of
//! the tier the station showed when it was captured); the sim shows each slot's building as
//! the one its shown station slice names, so a building changes with its station's tier.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::layout::{ContentLayout, STATION_BUILDINGS, write_atomic};
use crate::town_props::ASSET_ID_LEN;

/// The building of one station slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationBuilding {
    /// The station slice's asset id.
    pub station: [u8; ASSET_ID_LEN],
    /// The station slice's pak path.
    pub station_slice: String,
    /// The building slice's asset id (its `.dynamicslice`).
    pub building: [u8; ASSET_ID_LEN],
    /// The building slice's pak path.
    pub building_slice: String,
}

/// Why the file cannot be read or written.
#[derive(Debug, thiserror::Error)]
pub enum StationBuildingsError {
    /// A file cannot be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The file is not the table's JSON.
    #[error("station buildings: {0}")]
    Json(#[from] serde_json::Error),
    /// An asset id is not the hex of 16 bytes.
    #[error("station buildings: row {index}: asset id {text:?}")]
    Asset {
        /// The row's place in the file.
        index: usize,
        /// The text.
        text: String,
    },
}

#[derive(Serialize, Deserialize)]
struct TableFile {
    buildings: Vec<Row>,
}

#[derive(Serialize, Deserialize)]
struct Row {
    station: String,
    station_slice: String,
    building: String,
    building_slice: String,
}

/// The building of every station slice.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StationBuildings {
    buildings: Vec<StationBuilding>,
}

impl StationBuildings {
    /// The table of `buildings`, ordered by station slice path.
    pub fn of(mut buildings: Vec<StationBuilding>) -> Self {
        buildings.sort_by(|a, b| a.station_slice.cmp(&b.station_slice));
        Self { buildings }
    }

    /// The table in `text`.
    ///
    /// # Errors
    ///
    /// Returns [`StationBuildingsError`] when the text is not the table.
    pub fn parse(text: &str) -> Result<Self, StationBuildingsError> {
        let file: TableFile = serde_json::from_str(text)?;
        let asset = |index: usize, text: &str| {
            hex::decode(text)
                .ok()
                .and_then(|bytes| <[u8; ASSET_ID_LEN]>::try_from(bytes.as_slice()).ok())
                .ok_or_else(|| StationBuildingsError::Asset {
                    index,
                    text: text.to_owned(),
                })
        };
        let buildings = file
            .buildings
            .into_iter()
            .enumerate()
            .map(|(index, row)| {
                Ok(StationBuilding {
                    station: asset(index, &row.station)?,
                    building: asset(index, &row.building)?,
                    station_slice: row.station_slice,
                    building_slice: row.building_slice,
                })
            })
            .collect::<Result<_, StationBuildingsError>>()?;
        Ok(Self { buildings })
    }

    /// The table of `layout`; an empty table when there is no file.
    ///
    /// # Errors
    ///
    /// Returns [`StationBuildingsError`] when the file is there but cannot be read.
    pub fn load(layout: &ContentLayout) -> Result<Self, StationBuildingsError> {
        let path = layout.file(STATION_BUILDINGS);
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(StationBuildingsError::Io { path, source }),
        }
    }

    /// Writes the table as the file of `layout`; its path.
    ///
    /// # Errors
    ///
    /// Returns [`StationBuildingsError`] when the file cannot be written.
    pub fn write(&self, layout: &ContentLayout) -> Result<PathBuf, StationBuildingsError> {
        let path = layout.file(STATION_BUILDINGS);
        let file = TableFile {
            buildings: self
                .buildings
                .iter()
                .map(|building| Row {
                    station: hex::encode(building.station),
                    station_slice: building.station_slice.clone(),
                    building: hex::encode(building.building),
                    building_slice: building.building_slice.clone(),
                })
                .collect(),
        };
        write_atomic(&path, &serde_json::to_vec_pretty(&file)?).map_err(|source| {
            StationBuildingsError::Io {
                path: path.clone(),
                source,
            }
        })?;
        Ok(path)
    }

    /// The building of the station slice `station`; `None` when the table has none.
    pub fn building_of(&self, station: [u8; ASSET_ID_LEN]) -> Option<[u8; ASSET_ID_LEN]> {
        self.buildings
            .iter()
            .find(|building| building.station == station)
            .map(|building| building.building)
    }

    /// The rows.
    pub fn iter(&self) -> impl Iterator<Item = &StationBuilding> {
        self.buildings.iter()
    }

    /// How many station slices it holds.
    pub const fn len(&self) -> usize {
        self.buildings.len()
    }

    /// Whether it holds none.
    pub const fn is_empty(&self) -> bool {
        self.buildings.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILD: &str = "12345";

    fn table() -> StationBuildings {
        StationBuildings::of(vec![StationBuilding {
            station: [1; ASSET_ID_LEN],
            station_slice: "slices/structures/settlements/stations/settlement_station_carpentry_t3.dynamicslice".to_owned(),
            building: [2; ASSET_ID_LEN],
            building_slice: "slices/structures/crafting/carpentry/craftingstation_t4_carpentry_complete.dynamicslice".to_owned(),
        }])
    }

    #[test]
    fn reads_a_written_table() {
        let dir = tempfile::tempdir().unwrap();
        let layout = ContentLayout::new(dir.path(), BUILD);
        table().write(&layout).unwrap();
        let read = StationBuildings::load(&layout).unwrap();
        assert_eq!(read, table());
        assert_eq!(read.building_of([1; ASSET_ID_LEN]), Some([2; ASSET_ID_LEN]));
        assert_eq!(read.building_of([3; ASSET_ID_LEN]), None);
    }

    #[test]
    fn no_file_is_an_empty_table() {
        let dir = tempfile::tempdir().unwrap();
        let layout = ContentLayout::new(dir.path(), BUILD);
        assert!(StationBuildings::load(&layout).unwrap().is_empty());
    }
}
