// SPDX-License-Identifier: AGPL-3.0-or-later
//! Materials (`.mtl`): XML files that give each sub-material of a mesh its shader, its colors and
//! its textures.
//!
//! Layout Observed in the install of 2026-12
//! (`objects/crafting/architecture/ancient_temple/jav_struc_ruins_pyramid_column_a_mat.mtl`): a
//! root `Material` element holds either its own values, or a `SubMaterials` list of `Material`
//! elements, which a mesh's subsets name by index. A material has a `Shader` (`Nodraw` for
//! physics-only surfaces), a `Diffuse` color, an `Opacity`, an optional `AlphaTest` threshold,
//! and a `Textures` list whose entries name a `Map` (`Diffuse`, `Bumpmap`, ...) and a source
//! `File` (`.tif`; the paks hold it as `.dds`), with an optional `TexMod` that tiles it.

use crate::game_data::game_path;

/// Shaders of surfaces that are not drawn as they are: hidden ones, and fog and light volumes.
const UNDRAWN_SHADERS: [&str; 5] = [
    "nodraw",
    "geometrybeam",
    "lightbeam",
    "volumeobject",
    "waterfogvolume",
];
/// Part of the name of sub-materials whose surfaces only cast shadows.
const SHADOW_PROXY_NAME: &str = "shadow_proxy";
/// The texture map that colors a surface.
const DIFFUSE_MAP: &str = "Diffuse";
/// The extension of a texture in the paks.
const TEXTURE_EXTENSION: &str = "dds";
/// `MtlFlags` bits (the engine's material flags; Observed: the `collision` sub-materials carry
/// the no-draw bit together with the `Nodraw` shader).
const FLAG_TWO_SIDED: u32 = 0x2;
const FLAG_NO_DRAW: u32 = 0x400;
const FLAG_COLLISION_PROXY: u32 = 0x2000;
const FLAG_RAYCAST_PROXY: u32 = 0x10_0000;
/// The shader option of a surface laid over another one.
const DECAL_OPTION: &str = "%DECAL";

/// One sub-material.
#[derive(Debug, Clone, PartialEq)]
pub struct SubMaterial {
    pub name: String,
    /// The shader's name, lowercase.
    pub shader: String,
    /// The diffuse color, linear red, green and blue.
    pub diffuse: [f32; 3],
    /// 1 is solid.
    pub opacity: f32,
    /// Texels with less alpha than this are cut away, when set.
    pub alpha_test: Option<f32>,
    /// The emitted color, when it glows.
    pub emittance: Option<[f32; 3]>,
    /// The diffuse texture's path in the paks.
    pub diffuse_texture: Option<String>,
    /// How often the diffuse texture repeats across one unit of texture coordinates.
    pub tiling: [f32; 2],
    /// The material's `MtlFlags`.
    pub flags: u32,
    /// It is laid over another surface.
    pub decal: bool,
}

impl SubMaterial {
    /// Whether surfaces of this material are drawn.
    pub fn drawn(&self) -> bool {
        !UNDRAWN_SHADERS.contains(&self.shader.as_str())
            && !self.name.to_ascii_lowercase().contains(SHADOW_PROXY_NAME)
            && self.flags & (FLAG_NO_DRAW | FLAG_COLLISION_PROXY | FLAG_RAYCAST_PROXY) == 0
    }

    /// Whether both sides of its surfaces are drawn.
    pub fn two_sided(&self) -> bool {
        self.flags & FLAG_TWO_SIDED != 0
    }
}

impl Default for SubMaterial {
    fn default() -> Self {
        Self {
            name: String::new(),
            shader: String::new(),
            diffuse: [1.0; 3],
            opacity: 1.0,
            alpha_test: None,
            emittance: None,
            diffuse_texture: None,
            tiling: [1.0; 2],
            flags: 0,
            decal: false,
        }
    }
}

/// One XML tag.
#[derive(Debug, PartialEq)]
enum Tag<'a> {
    /// `<name attributes>`; `closed` for `<name ... />`.
    Open {
        name: &'a str,
        attributes: &'a str,
        closed: bool,
    },
    /// `</name>`.
    Close(&'a str),
}

/// The tags of `text` in order; comments, declarations and text between tags are skipped.
fn tags(text: &str) -> impl Iterator<Item = Tag<'_>> {
    let mut rest = text;
    std::iter::from_fn(move || {
        loop {
            let start = rest.find('<')?;
            rest = &rest[start + 1..];
            if let Some(comment) = rest.strip_prefix("!--") {
                rest = comment.find("-->").map_or("", |end| &comment[end + 3..]);
                continue;
            }
            // A `>` inside a quoted value does not end the tag.
            let mut quote = None;
            let end = rest.char_indices().find_map(|(at, c)| match (quote, c) {
                (None, '>') => Some(at),
                (None, '"' | '\'') => {
                    quote = Some(c);
                    None
                }
                (Some(open), _) if open == c => {
                    quote = None;
                    None
                }
                _ => None,
            })?;
            let body = &rest[..end];
            rest = &rest[end + 1..];
            if body.starts_with(['?', '!']) {
                continue;
            }
            if let Some(name) = body.strip_prefix('/') {
                return Some(Tag::Close(name.trim()));
            }
            let (body, closed) = match body.strip_suffix('/') {
                Some(body) => (body, true),
                None => (body, false),
            };
            let name_end = body.find(char::is_whitespace).unwrap_or(body.len());
            return Some(Tag::Open {
                name: &body[..name_end],
                attributes: &body[name_end..],
                closed,
            });
        }
    })
}

/// The value of attribute `name` in a tag's attribute text.
fn attribute(attributes: &str, name: &str) -> Option<String> {
    let mut rest = attributes;
    loop {
        rest = rest.trim_start();
        let equals = rest.find('=')?;
        let found = rest[..equals].trim();
        let after = rest[equals + 1..].trim_start();
        let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let value_end = after[1..].find(quote)?;
        let value = &after[1..1 + value_end];
        if found == name {
            return Some(
                value
                    .replace("&quot;", "\"")
                    .replace("&apos;", "'")
                    .replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&amp;", "&"),
            );
        }
        rest = &after[value_end + 2..];
    }
}

/// The first three numbers of a comma-separated list.
fn color(text: &str) -> Option<[f32; 3]> {
    let mut parts = text.split(',').map(|part| part.trim().parse::<f32>());
    Some([
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    ])
}

/// The path in the paks of a material's texture source file.
pub fn texture_path(file: &str) -> Option<String> {
    let path = game_path(file.trim());
    let path = path.trim_start_matches("./").trim_start_matches('/');
    if path.is_empty() {
        return None;
    }
    let stem = match path.rsplit_once('.') {
        Some((stem, extension)) if !extension.contains('/') => stem,
        _ => path,
    };
    Some(format!("{stem}.{TEXTURE_EXTENSION}"))
}

fn sub_material(attributes: &str) -> SubMaterial {
    let number =
        |name: &str| attribute(attributes, name).and_then(|value| value.trim().parse::<f32>().ok());
    SubMaterial {
        name: attribute(attributes, "Name").unwrap_or_default(),
        shader: attribute(attributes, "Shader")
            .unwrap_or_default()
            .to_ascii_lowercase(),
        diffuse: attribute(attributes, "Diffuse")
            .and_then(|value| color(&value))
            .unwrap_or([1.0; 3]),
        opacity: number("Opacity").unwrap_or(1.0),
        alpha_test: number("AlphaTest").filter(|threshold| *threshold > 0.0),
        emittance: attribute(attributes, "Emittance")
            .and_then(|value| color(&value))
            .filter(|color| color.iter().any(|part| *part > 0.0)),
        flags: attribute(attributes, "MtlFlags")
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(0),
        decal: attribute(attributes, "StringGenMask").is_some_and(|options| {
            options
                .split('%')
                .any(|option| option == DECAL_OPTION.trim_start_matches('%'))
        }),
        ..SubMaterial::default()
    }
}

/// The sub-materials of the material file `text`, in index order. A material without a
/// `SubMaterials` list is its own single sub-material.
pub fn parse_material(text: &str) -> Result<Vec<SubMaterial>, String> {
    let mut root: Option<SubMaterial> = None;
    let mut subs: Vec<SubMaterial> = Vec::new();
    let mut has_list = false;
    // How deep the `Material` elements are nested: 1 is the root, 2 a sub-material.
    let mut depth = 0usize;
    // Whether the last `Texture` element, still open, is the diffuse map.
    let mut in_diffuse = false;
    for tag in tags(text) {
        match tag {
            Tag::Open {
                name: "Material",
                attributes,
                closed,
            } => {
                match depth {
                    0 => root = Some(sub_material(attributes)),
                    1 => subs.push(sub_material(attributes)),
                    // A sub-material's own sub-materials are not used by meshes.
                    _ => {}
                }
                if !closed {
                    depth += 1;
                }
            }
            Tag::Close("Material") => depth = depth.saturating_sub(1),
            Tag::Open {
                name: "SubMaterials",
                ..
            } if depth == 1 => has_list = true,
            Tag::Open {
                name: "Texture",
                attributes,
                closed,
            } => {
                let diffuse = attribute(attributes, "Map").as_deref() == Some(DIFFUSE_MAP);
                in_diffuse = diffuse && !closed;
                let current = match depth {
                    1 => root.as_mut(),
                    2 => subs.last_mut(),
                    _ => None,
                };
                if let (true, Some(current)) = (diffuse, current) {
                    current.diffuse_texture =
                        attribute(attributes, "File").and_then(|file| texture_path(&file));
                }
            }
            Tag::Close("Texture") => in_diffuse = false,
            Tag::Open {
                name: "TexMod",
                attributes,
                ..
            } if in_diffuse => {
                let current = match depth {
                    1 => root.as_mut(),
                    2 => subs.last_mut(),
                    _ => None,
                };
                if let Some(current) = current {
                    let tile = |name: &str| {
                        attribute(attributes, name)
                            .and_then(|value| value.trim().parse::<f32>().ok())
                            .filter(|value| value.is_finite() && *value != 0.0)
                            .unwrap_or(1.0)
                    };
                    current.tiling = [tile("TileU"), tile("TileV")];
                }
            }
            _ => {}
        }
    }
    let root = root.ok_or("no Material element")?;
    Ok(if has_list { subs } else { vec![root] })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEMPLE: &str = r#"<Material MtlFlags="557312" vertModifType="0">
	<SubMaterials>
		<Material Name="collision" MtlFlags="558208" Shader="Nodraw" Diffuse="0.5,0,0,1" Opacity="1">
			<Textures/>
		</Material>
		<!-- the stone -->
		<Material Name="Temple" Shader="Illum" StringGenMask="%NORMAL_MAP" Diffuse="0.5,0.25,0.125,1" Opacity="1" AlphaTest="0.3">
			<Textures>
				<Texture Map="Bumpmap" File="objects/a/stone_ddna.tif">
					<TexMod TileU="9" TileV="9"/>
				</Texture>
				<Texture Map="Diffuse" File="Objects\A\Stone_Diff.tif" AssetId="{9F9E38DF}:100000">
					<TexMod TexMod_RotateType="0" TileU="4" TileV="2"/>
				</Texture>
				<Texture Map="Specular" File="objects/a/stone_spec.tif"/>
			</Textures>
			<PublicParams SSSIndex="0" BlendFactor="0.81"/>
		</Material>
		<Material Name="Glow" Shader="Illum" Diffuse="1,1,1,1" Emittance="0.05,0.8,1,0" Opacity="0.5">
			<Textures>
				<Texture Map="Diffuse" File="objects/a/gold_diff.tif"/>
			</Textures>
		</Material>
	</SubMaterials>
</Material>"#;

    #[test]
    fn fog_volumes_and_proxies_are_not_drawn() {
        let sub = |shader: &str, name: &str, flags: u32| SubMaterial {
            shader: shader.to_owned(),
            name: name.to_owned(),
            flags,
            ..SubMaterial::default()
        };
        assert!(sub("illum", "Stone", 0x80080).drawn());
        assert!(!sub("nodraw", "COL", 0x88480).drawn());
        assert!(!sub("geometrybeam", "", 0x80024).drawn());
        assert!(!sub("illum", "Shadow_Proxy_Bridge", 0x88080).drawn());
        assert!(!sub("illum", "Proxy", 0x2000).drawn());
        assert!(sub("illum", "Leaves", 0x80082).two_sided());
    }

    #[test]
    fn sub_materials_read_in_order() {
        let subs = parse_material(TEMPLE).expect("material");
        assert_eq!(subs.len(), 3);
        assert_eq!(subs[0].name, "collision");
        assert!(!subs[0].drawn());
        assert_eq!(subs[0].flags, 558_208);
        assert!(!subs[1].two_sided() && !subs[1].decal);
        assert_eq!(subs[0].diffuse_texture, None);

        let stone = &subs[1];
        assert!(stone.drawn());
        assert_eq!(stone.shader, "illum");
        assert_eq!(stone.diffuse, [0.5, 0.25, 0.125]);
        assert_eq!(stone.alpha_test, Some(0.3));
        assert_eq!(
            stone.diffuse_texture.as_deref(),
            Some("objects/a/stone_diff.dds")
        );
        // The bump map's tiling is not the diffuse map's.
        assert_eq!(stone.tiling, [4.0, 2.0]);
        assert_eq!(stone.emittance, None);

        let glow = &subs[2];
        assert_eq!(glow.opacity, 0.5);
        assert_eq!(glow.emittance, Some([0.05, 0.8, 1.0]));
        assert_eq!(glow.tiling, [1.0, 1.0]);
        assert_eq!(
            glow.diffuse_texture.as_deref(),
            Some("objects/a/gold_diff.dds")
        );
    }

    #[test]
    fn a_material_without_a_list_is_its_own_sub_material() {
        let text = r#"<?xml version="1.0"?>
<Material Shader="Vegetation" Diffuse="0.2,0.4,0.1" AlphaTest="0.5">
 <Textures>
  <Texture Map="Diffuse" File="textures/leaf_diff.png"/>
 </Textures>
</Material>"#;
        let subs = parse_material(text).expect("material");
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].shader, "vegetation");
        assert_eq!(
            subs[0].diffuse_texture.as_deref(),
            Some("textures/leaf_diff.dds")
        );
        assert_eq!(
            parse_material("<Other/>"),
            Err("no Material element".to_owned())
        );
        // A hidden surface by its flags alone, a two-sided one, and a decal.
        let flagged = parse_material(
            r#"<Material><SubMaterials>
            <Material Shader="Illum" MtlFlags="1024"/>
            <Material Shader="Illum" MtlFlags="2" StringGenMask="%NORMAL_MAP%DECAL%X"/>
            <Material Shader="Illum" StringGenMask="%DECAL_ALPHAGLOW"/>
            </SubMaterials></Material>"#,
        )
        .expect("material");
        assert_eq!(flagged.len(), 3);
        assert!(!flagged[0].drawn());
        assert!(flagged[1].drawn() && flagged[1].two_sided() && flagged[1].decal);
        assert!(!flagged[2].decal);
    }

    #[test]
    fn attributes_and_texture_paths_parse() {
        let attributes = r#" Name="a &amp; b" Map="[1] Custom" Odd='x>y' File="q.tif""#;
        assert_eq!(attribute(attributes, "Name").as_deref(), Some("a & b"));
        assert_eq!(attribute(attributes, "Map").as_deref(), Some("[1] Custom"));
        assert_eq!(attribute(attributes, "Odd").as_deref(), Some("x>y"));
        assert_eq!(attribute(attributes, "File").as_deref(), Some("q.tif"));
        assert_eq!(attribute(attributes, "ile"), None);
        assert_eq!(
            texture_path("./Textures/Wall.TIF").as_deref(),
            Some("textures/wall.dds")
        );
        assert_eq!(
            texture_path("textures/wall").as_deref(),
            Some("textures/wall.dds")
        );
        assert_eq!(texture_path("  "), None);
        let found: Vec<_> = tags(r#"<a x="1>2"><b/></a>"#).collect();
        assert_eq!(found.len(), 3);
        assert_eq!(found[2], Tag::Close("a"));
    }
}
