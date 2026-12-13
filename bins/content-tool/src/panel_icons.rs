// SPDX-License-Identifier: AGPL-3.0-or-later
//! `panel-icons`: decodes the icons that the items and perks of the content bundle name
//! (`IconPath`) out of the install (`lyshineui/images/icons/items/` and `.../perks/`) and writes
//! them as PNG files into the icons folder of the content folder (`<content-dir>/icons/`,
//! [`nw_content::panel_icons`]). Only icons a row names are written; an icon found in more than one
//! place is written once. Icons are game data: they stay in the git-ignored `local-data/`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::sync_channel;

use nw_content::Tables;
use nw_content::item_icons::{ITEM_ICONS_PREFIX, PERK_ICONS_PREFIX, icon_file, icon_key};
use nw_formats::dds::{DdsError, decode_dds};
use nw_formats::png_image::encode_rgba_png;

use crate::error::ToolError;
use crate::source::GameSource;

/// Icons waiting for a worker.
const QUEUE_PER_WORKER: usize = 8;
const DDS_EXTENSION: &str = ".dds";

/// An icon that cannot be written.
#[derive(Debug, thiserror::Error)]
pub enum PanelIconsError {
    /// The PNG cannot be made.
    #[error("{path}: {source}")]
    Png {
        /// Output file.
        path: PathBuf,
        /// Cause.
        source: png::EncodingError,
    },
    /// A file cannot be written.
    #[error("{path}: {source}")]
    Io {
        /// File.
        path: PathBuf,
        /// Cause.
        source: std::io::Error,
    },
}

/// What `panel-icons` did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PanelIconsReport {
    /// Icon keys the items and perks name.
    pub wanted: usize,
    /// Icons written.
    pub written: usize,
    /// Wanted keys with no icon in the install (a few, sorted).
    pub missing: Vec<String>,
    /// Number of wanted keys with no icon.
    pub missing_count: usize,
    /// Icons that do not decode (path and reason); left out.
    pub undecodable: Vec<(String, String)>,
    /// Pak entries that cannot be read (path and reason); left out.
    pub unreadable: Vec<(String, String)>,
    /// Icons per pixel format.
    pub formats: BTreeMap<String, u64>,
}

/// The icon keys that the item and perk rows of `tables` name.
pub fn wanted_keys(tables: &Tables) -> BTreeSet<String> {
    let items = tables
        .master_item_definitions
        .iter()
        .flat_map(|table| &table.rows)
        .filter_map(|row| row.icon_path.as_deref());
    let perks = tables
        .perk_data
        .iter()
        .flat_map(|table| &table.rows)
        .filter_map(|row| row.icon_path.as_deref());
    items.chain(perks).filter_map(icon_key).collect()
}

/// The key of a pak entry when it is an item or perk icon (not a hi-res copy).
pub fn entry_key(path: &str) -> Option<String> {
    let lower = path.to_ascii_lowercase();
    let in_folder = lower.starts_with(ITEM_ICONS_PREFIX) || lower.starts_with(PERK_ICONS_PREFIX);
    (in_folder && lower.ends_with(DDS_EXTENSION))
        .then(|| icon_key(&lower))
        .flatten()
}

/// Decodes one icon and writes `<icons_dir>/<key>.png`; returns its pixel format.
fn write_icon(icons_dir: &Path, key: &str, bytes: &[u8]) -> Result<String, IconOutcome> {
    let (image, rgba) =
        decode_dds(bytes).map_err(|error: DdsError| IconOutcome::Undecodable(error.to_string()))?;
    let path = icon_file(icons_dir, key);
    let png = encode_rgba_png(image.width, image.height, &rgba).map_err(|source| {
        IconOutcome::Failed(PanelIconsError::Png {
            path: path.clone(),
            source,
        })
    })?;
    nw_content::layout::write_atomic(&path, &png)
        .map_err(|source| IconOutcome::Failed(PanelIconsError::Io { path, source }))?;
    Ok(format!("{:?}", image.format))
}

enum IconOutcome {
    Undecodable(String),
    Failed(PanelIconsError),
}

/// Writes the icons the items and perks of `tables` name into `icons_dir`.
///
/// # Errors
///
/// Returns [`ToolError`] when the install cannot be read or an icon cannot be written.
pub fn run_panel_icons(
    source: &GameSource,
    tables: &Tables,
    icons_dir: &Path,
) -> Result<PanelIconsReport, ToolError> {
    let wanted = wanted_keys(tables);
    let report = Mutex::new(PanelIconsReport {
        wanted: wanted.len(),
        ..PanelIconsReport::default()
    });
    let first_error: Mutex<Option<PanelIconsError>> = Mutex::new(None);
    let mut taken: HashSet<String> = HashSet::new();
    let workers = std::thread::available_parallelism().map_or(1, usize::from);
    let (sender, receiver) = sync_channel::<(String, String, Vec<u8>)>(workers * QUEUE_PER_WORKER);
    let receiver = Mutex::new(receiver);
    std::thread::scope(|scope| -> Result<(), ToolError> {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let next = match receiver.lock() {
                        Ok(queue) => queue.recv(),
                        Err(_) => return,
                    };
                    let Ok((path, key, bytes)) = next else {
                        return;
                    };
                    let outcome = write_icon(icons_dir, &key, &bytes);
                    let Ok(mut report) = report.lock() else {
                        return;
                    };
                    match outcome {
                        Ok(format) => {
                            report.written += 1;
                            *report.formats.entry(format).or_default() += 1;
                        }
                        Err(IconOutcome::Undecodable(reason)) => {
                            report.undecodable.push((path, reason));
                        }
                        Err(IconOutcome::Failed(error)) => {
                            if let Ok(mut first) = first_error.lock() {
                                first.get_or_insert(error);
                            }
                        }
                    }
                }
            });
        }
        let sent = source.for_each_entry_read(
            |path| entry_key(path).is_some_and(|key| wanted.contains(&key)),
            |path, bytes| {
                let Some(key) = entry_key(path) else {
                    return Ok(());
                };
                if !taken.insert(key.clone()) {
                    return Ok(());
                }
                match bytes {
                    // A closed queue means every worker stopped; the counts show it.
                    Ok(bytes) => {
                        let _ = sender.send((path.to_owned(), key, bytes));
                    }
                    Err(error) => {
                        if let Ok(mut report) = report.lock() {
                            report.unreadable.push((path.to_owned(), error.to_string()));
                        }
                    }
                }
                Ok::<(), ToolError>(())
            },
        );
        drop(sender);
        sent.map(|_| ())
    })?;
    if let Some(error) = first_error.into_inner().unwrap_or(None) {
        return Err(error.into());
    }
    let mut report = report.into_inner().unwrap_or_default();
    let missing: Vec<String> = wanted
        .iter()
        .filter(|key| !taken.contains(*key))
        .cloned()
        .collect();
    report.missing_count = missing.len();
    report.missing = missing.into_iter().take(20).collect();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_item_and_perk_icons_are_entries() {
        assert_eq!(
            entry_key("LyShineUI/Images/Icons/Items/Weapon/1hSwordT2.dds").as_deref(),
            Some("1hswordt2")
        );
        assert_eq!(
            entry_key("lyshineui/images/icons/perks/perk_a.dds").as_deref(),
            Some("perk_a")
        );
        for other in [
            "lyshineui/images/icons/items_hires/1hswordt2.dds",
            "lyshineui/images/icons/misc/x.dds",
            "lyshineui/images/icons/items/weapon/1hswordt2.png",
        ] {
            assert_eq!(entry_key(other), None, "{other}");
        }
    }
}
