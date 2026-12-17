// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the editor remembers between runs: the game folder, the last region shown, the area
//! folder and the camera's speed.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The folder of the settings file, under the user's configuration folder.
const SETTINGS_FOLDER: &str = "np-editor";
/// The settings file's name.
const SETTINGS_FILE: &str = "settings.json";

/// The remembered choices.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The New World folder.
    pub game_dir: Option<PathBuf>,
    /// The level shown last.
    pub level: Option<String>,
    /// The area folder used last.
    pub area_dir: Option<PathBuf>,
    /// The fly camera's speed, in meters per second.
    pub fly_speed: Option<f32>,
    /// The region shown last.
    pub region: Option<(i32, i32)>,
}

/// The settings file's path: under `%APPDATA%` on Windows, else under `$XDG_CONFIG_HOME` or
/// `$HOME/.config`.
fn settings_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join(SETTINGS_FOLDER).join(SETTINGS_FILE))
}

impl Settings {
    /// Reads the settings file; a missing or unreadable file gives the defaults.
    pub fn load() -> Self {
        settings_path()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Writes the settings file. A failure is returned as text for the status line.
    pub fn save(&self) -> Result<(), String> {
        let path = settings_path().ok_or("no configuration folder")?;
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
        }
        let text = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        std::fs::write(&path, text).map_err(|error| format!("{}: {error}", path.display()))
    }
}
