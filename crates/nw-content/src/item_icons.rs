// SPDX-License-Identifier: AGPL-3.0-or-later
//! Item and perk icons as PNG files in `<content_dir>/icons/` (server panel plan, feature 4),
//! written by `content-tool item-icons` from the install and read by the panel. A row's
//! `IconPath` names its icon; the file is named by the icon's key, the lower-case file stem of
//! that path, so `LyShineUI/Images/Icons/Items/Weapon/1hSwordT2.dds` and `1hSwordT2` both give
//! `1hswordt2.png`. Icons are game data: they stay in the git-ignored content folder.

use std::path::{Path, PathBuf};

/// The icons folder under the content folder.
pub const ICONS_FOLDER: &str = "icons";
/// The folder of the item icons in the paks.
pub const ITEM_ICONS_PREFIX: &str = "lyshineui/images/icons/items/";
/// The folder of the perk icons in the paks.
pub const PERK_ICONS_PREFIX: &str = "lyshineui/images/icons/perks/";
const ICON_EXTENSIONS: [&str; 2] = [".dds", ".png"];
const LONGEST_KEY: usize = 128;

/// The key of an icon path: its file stem in lower case. `None` for an empty path or one with
/// characters other than ASCII letters, digits, `_`, `-` and `.` in its stem.
pub fn icon_key(icon_path: &str) -> Option<String> {
    let name = icon_path
        .trim()
        .rsplit(['/', '\\'])
        .next()?
        .to_ascii_lowercase();
    let stem = ICON_EXTENSIONS
        .iter()
        .find_map(|extension| name.strip_suffix(extension))
        .unwrap_or(&name);
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.');
    (!stem.is_empty()
        && stem.len() <= LONGEST_KEY
        && !stem.starts_with('.')
        && stem.bytes().all(allowed))
    .then(|| stem.to_owned())
}

/// The PNG file of icon `key` in `icons_dir`.
pub fn icon_file(icons_dir: &Path, key: &str) -> PathBuf {
    icons_dir.join(format!("{key}.png"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_the_lower_case_stem() {
        assert_eq!(
            icon_key("LyShineUI/Images/Icons/Items/Weapon/1hSwordT2.dds").as_deref(),
            Some("1hswordt2")
        );
        assert_eq!(icon_key(" 1hSwordT2 ").as_deref(), Some("1hswordt2"));
        assert_eq!(icon_key("perks\\perk_x.png").as_deref(), Some("perk_x"));
        for bad in ["", "items/", "../..", "a b", "x/.hidden"] {
            assert_eq!(icon_key(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_file_is_the_key_as_png() {
        assert_eq!(
            icon_file(Path::new("icons"), "a_b"),
            Path::new("icons").join("a_b.png")
        );
    }
}
