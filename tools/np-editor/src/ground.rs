// SPDX-License-Identifier: AGPL-3.0-or-later
//! The game's own picture of a region's ground: the macro color map that the region's terrain
//! material names. It covers the whole region, at about one meter a pixel.

use crate::game_data::{GameData, RegionKey, game_path};
use crate::texture::{TextureData, read_texture};

/// The folder of the terrain materials of every level.
const TERRAIN_MATERIALS: &str = "materials/terrain";
/// The ending of a region's terrain material file, after the region's grid place.
const REGION_MATERIAL_ENDING: &str = ".regionmat";
/// The field of a region material that names the macro color map.
const MACRO_COLOR_FIELD: &str = "field=\"Macro ColorMap\"";
/// The ending of a macro color map's file name, for a region material that cannot be read.
const MACRO_COLOR_ENDING: &str = "macro_diff.dds";
/// The block of a region material that holds the macro map's settings, and what ends it.
const MACRO_PARAMS: (&str, &str) = ("field=\"MacroMaterialParams\"", "</Class>");
/// The fields of that block that scale the color map: a color and a factor.
const MACRO_COLOR: &str = "field=\"MacroColor\"";
const MACRO_COLOR_SCALE: &str = "field=\"MacroColorScale\"";
/// What a field's value starts and ends with.
const VALUE: (&str, char) = ("value=\"", '"');
/// The tint of a region material that names none: the one every stock region has.
pub const DEFAULT_TINT: [f32; 3] = [0.349, 0.349, 0.349];
/// What a path hint starts and ends with in an asset reference.
const HINT: (&str, char) = ("hint={", '}');
/// The largest side of the ground picture that is read, in pixels.
const MAX_SIZE: u32 = 4096;

/// The terrain material file of the region at `key` of `level`, if the game has one.
pub fn region_material_path(game: &GameData, level: &str, key: RegionKey) -> Option<String> {
    let folder = format!("{TERRAIN_MATERIALS}/{level}/");
    let ending = format!("_{}_{}{REGION_MATERIAL_ENDING}", key.0, key.1);
    game.paths(|path| path.starts_with(&folder) && path.ends_with(&ending))
        .first()
        .map(|path| (*path).to_owned())
}

/// The macro color map that the region material `text` names.
pub fn macro_color_path(text: &str) -> Option<String> {
    let line = text.lines().find(|line| line.contains(MACRO_COLOR_FIELD))?;
    let from = line.find(HINT.0)? + HINT.0.len();
    let hint = &line[from..];
    let hint = &hint[..hint.find(HINT.1)?];
    (!hint.is_empty()).then(|| game_path(hint))
}

/// The value of the field on `line`.
fn value_of(line: &str) -> Option<&str> {
    let from = line.find(VALUE.0)? + VALUE.0.len();
    let value = &line[from..];
    Some(&value[..value.find(VALUE.1)?])
}

/// The tint that the region material `text` gives its macro color map: the game multiplies the
/// map by it. The map alone is far too bright, because it is made to be multiplied.
pub fn macro_tint(text: &str) -> Option<[f32; 3]> {
    let mut lines = text
        .lines()
        .skip_while(|line| !line.contains(MACRO_PARAMS.0))
        .skip(1)
        .take_while(|line| !line.contains(MACRO_PARAMS.1));
    let (mut color, mut scale) = (None, 1.0);
    for line in &mut lines {
        if line.contains(MACRO_COLOR) {
            let mut parts = value_of(line)?
                .split_whitespace()
                .map(|part| part.parse::<f32>().ok());
            color = Some([parts.next()??, parts.next()??, parts.next()??]);
        } else if line.contains(MACRO_COLOR_SCALE) {
            scale = value_of(line)?.parse::<f32>().ok()?;
        }
    }
    let tint = color?.map(|part| part * scale);
    tint.iter()
        .all(|part| part.is_finite() && *part >= 0.0)
        .then_some(tint)
}

/// The game's picture of a region's ground.
#[derive(Debug, Clone, PartialEq)]
pub struct GroundPicture {
    pub texture: TextureData,
    /// What the picture's colors are multiplied by, linear RGB.
    pub tint: [f32; 3],
}

/// The ground picture of the region at `key` of `level`. `Ok(None)` when the game has none for
/// it.
pub fn ground_texture(
    game: &GameData,
    level: &str,
    key: RegionKey,
) -> Result<Option<GroundPicture>, String> {
    let Some(material) = region_material_path(game, level, key) else {
        return Ok(None);
    };
    let text = game
        .read(&material)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    let tint = text.as_deref().and_then(macro_tint).unwrap_or(DEFAULT_TINT);
    let named = text
        .as_deref()
        .and_then(macro_color_path)
        .filter(|path| game.has(path));
    // A region material that does not name its map: the map lies beside it.
    let path = named.or_else(|| {
        let folder = &material[..material.rfind('/')? + 1];
        game.paths(|path| path.starts_with(folder) && path.ends_with(MACRO_COLOR_ENDING))
            .first()
            .map(|path| (*path).to_owned())
    });
    let Some(path) = path else {
        return Ok(None);
    };
    read_texture(
        &|file| game.read(file).ok(),
        &|file| game.has(file),
        &path,
        MAX_SIZE,
    )
    .map(|texture| Some(GroundPicture { texture, tint }))
    .map_err(|error| format!("{path}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_macro_color_map_is_read_from_its_field() {
        let text = "<ObjectStream version=\"3\">\n\
            \t<Class name=\"Asset\" field=\"SplatMap\" value=\"id={A}:0,hint={a/b.roads_splat.dds}\"/>\n\
            \t<Class name=\"Asset\" field=\"Macro ColorMap\" value=\"id={CC5C}:100000,type={59D5},hint={Materials/Terrain/Lvl/R_4_1/R_4.1.macro_diff.dds}\" version=\"1\"/>\n\
            \t<Class name=\"Asset\" field=\"Macro GlossMap\" value=\"id={59}:0,hint={x/y.macro_gloss.dds}\"/>\n\
            </ObjectStream>";
        assert_eq!(
            macro_color_path(text).as_deref(),
            Some("materials/terrain/lvl/r_4_1/r_4.1.macro_diff.dds")
        );
    }

    #[test]
    fn the_tint_is_the_macro_color_times_its_scale() {
        let text = "<Class name=\"X\" field=\"MacroMaterialParams\" version=\"1\">\n\
            \t<Class name=\"float\" field=\"MacroColorScale\" value=\"2.0000000\" type=\"{EA}\"/>\n\
            \t<Class name=\"Color\" field=\"MacroColor\" value=\"0.25 0.5 0.125 1.0\" type=\"{78}\"/>\n\
            </Class>\n\
            <Class name=\"X\" field=\"CustomMacroMaterialCompositingParams\" version=\"1\">\n\
            \t<Class name=\"Color\" field=\"MacroColor\" value=\"0.9 0.9 0.9 1.0\" type=\"{78}\"/>\n\
            </Class>";
        assert_eq!(macro_tint(text), Some([0.5, 1.0, 0.25]));
        assert_eq!(macro_tint("<ObjectStream version=\"3\"/>"), None);
        let broken = text.replace("0.25 0.5 0.125 1.0", "0.25 x");
        assert_eq!(macro_tint(&broken), None);
    }

    #[test]
    fn a_material_without_the_field_or_the_hint_names_no_map() {
        assert_eq!(macro_color_path("<ObjectStream version=\"3\"/>"), None);
        let empty = "<Class name=\"Asset\" field=\"Macro ColorMap\" value=\"id={0}:0,hint={}\"/>";
        assert_eq!(macro_color_path(empty), None);
        let no_hint = "<Class name=\"Asset\" field=\"Macro ColorMap\" value=\"id={0}:0\"/>";
        assert_eq!(macro_color_path(no_hint), None);
    }
}
