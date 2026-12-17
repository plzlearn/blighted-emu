// SPDX-License-Identifier: AGPL-3.0-or-later
//! Textures (`.dds`) as the paks hold them: split by size.
//!
//! Layout Observed in the install of 2026-12
//! (`objects/crafting/architecture/ancient_temple/textures/pyramid/pyramd_blocks_clean_diff.dds`,
//! 1024 x 1024, nine sizes): the `.dds` file holds the header and only the smallest sizes (here
//! 16, 8 and 4 pixels); each larger size is a file of its own, `.dds.1` for the next larger one
//! up to the highest number for the full size. The pixel data stays in its block-compressed
//! form, which the graphics card reads as it is.

/// Bytes of the magic and the main header.
const HEADER_LEN: usize = 128;
/// Bytes of the extended header that follows when the format code is `DX10`.
const DX10_HEADER_LEN: usize = 20;
const HEIGHT_AT: usize = 12;
const WIDTH_AT: usize = 16;
const MIP_COUNT_AT: usize = 28;
const PIXEL_FLAGS_AT: usize = 80;
const FOURCC_AT: usize = 84;
const BIT_COUNT_AT: usize = 88;
const CAPS2_AT: usize = 112;
const DXGI_FORMAT_AT: usize = 128;
const ARRAY_SIZE_AT: usize = 140;
/// The pixel format flag of a format code.
const PIXEL_FLAG_FOURCC: u32 = 0x4;
/// The capability flag of a cube map.
const CAPS2_CUBEMAP: u32 = 0x200;
/// The most split files looked for.
const MAX_SPLIT_FILES: u32 = 16;
/// The side of a compression block, in pixels.
const BLOCK: u32 = 4;

/// How the pixels of a texture are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TexelFormat {
    Bc1 { srgb: bool },
    Bc2 { srgb: bool },
    Bc3 { srgb: bool },
    Bc4,
    Bc5,
    Bc7 { srgb: bool },
    Rgba8 { srgb: bool },
    Bgra8 { srgb: bool },
}

impl TexelFormat {
    /// Bytes of one 4 x 4 block, for the block-compressed formats.
    fn block_bytes(self) -> Option<usize> {
        match self {
            Self::Bc1 { .. } | Self::Bc4 => Some(8),
            Self::Bc2 { .. } | Self::Bc3 { .. } | Self::Bc5 | Self::Bc7 { .. } => Some(16),
            Self::Rgba8 { .. } | Self::Bgra8 { .. } => None,
        }
    }

    /// Bytes of an image of this format.
    pub fn image_bytes(self, width: u32, height: u32) -> usize {
        match self.block_bytes() {
            Some(block) => {
                width.div_ceil(BLOCK).max(1) as usize
                    * height.div_ceil(BLOCK).max(1) as usize
                    * block
            }
            None => width as usize * height as usize * 4,
        }
    }
}

/// What a `.dds` file's header says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DdsHeader {
    pub width: u32,
    pub height: u32,
    /// How many sizes the texture has, the full one included.
    pub mips: u32,
    pub format: TexelFormat,
    /// Where the pixel data starts in the file.
    pub data_at: usize,
}

fn word(bytes: &[u8], at: usize) -> Result<u32, String> {
    bytes
        .get(at..at + 4)
        .and_then(|slice| slice.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| "the texture header is cut short".to_owned())
}

/// Reads the header of the `.dds` file `bytes`.
pub fn dds_header(bytes: &[u8]) -> Result<DdsHeader, String> {
    if bytes.get(..4) != Some(b"DDS ") || bytes.len() < HEADER_LEN {
        return Err("not a DDS file".to_owned());
    }
    if word(bytes, CAPS2_AT)? & CAPS2_CUBEMAP != 0 {
        return Err("cube maps are not supported".to_owned());
    }
    let fourcc = &bytes[FOURCC_AT..FOURCC_AT + 4];
    let has_fourcc = word(bytes, PIXEL_FLAGS_AT)? & PIXEL_FLAG_FOURCC != 0;
    let (format, data_at) = if has_fourcc && fourcc == b"DX10" {
        if word(bytes, ARRAY_SIZE_AT)? > 1 {
            return Err("texture arrays are not supported".to_owned());
        }
        let format = match word(bytes, DXGI_FORMAT_AT)? {
            28 => TexelFormat::Rgba8 { srgb: false },
            29 => TexelFormat::Rgba8 { srgb: true },
            71 => TexelFormat::Bc1 { srgb: false },
            72 => TexelFormat::Bc1 { srgb: true },
            74 => TexelFormat::Bc2 { srgb: false },
            75 => TexelFormat::Bc2 { srgb: true },
            77 => TexelFormat::Bc3 { srgb: false },
            78 => TexelFormat::Bc3 { srgb: true },
            80 => TexelFormat::Bc4,
            83 => TexelFormat::Bc5,
            87 => TexelFormat::Bgra8 { srgb: false },
            91 => TexelFormat::Bgra8 { srgb: true },
            98 => TexelFormat::Bc7 { srgb: false },
            99 => TexelFormat::Bc7 { srgb: true },
            other => return Err(format!("texture format {other} is not supported")),
        };
        (format, HEADER_LEN + DX10_HEADER_LEN)
    } else if has_fourcc {
        // The older format codes do not say whether the colors are sRGB; color textures are.
        let format = match fourcc {
            b"DXT1" => TexelFormat::Bc1 { srgb: true },
            b"DXT3" => TexelFormat::Bc2 { srgb: true },
            b"DXT5" => TexelFormat::Bc3 { srgb: true },
            b"ATI1" | b"BC4U" => TexelFormat::Bc4,
            b"ATI2" | b"BC5U" => TexelFormat::Bc5,
            other => {
                return Err(format!(
                    "texture format {} is not supported",
                    String::from_utf8_lossy(other)
                ));
            }
        };
        (format, HEADER_LEN)
    } else if word(bytes, BIT_COUNT_AT)? == 32 {
        (TexelFormat::Bgra8 { srgb: true }, HEADER_LEN)
    } else {
        return Err("texture pixel layout is not supported".to_owned());
    };
    Ok(DdsHeader {
        width: word(bytes, WIDTH_AT)?,
        height: word(bytes, HEIGHT_AT)?,
        mips: word(bytes, MIP_COUNT_AT)?.max(1),
        format,
        data_at,
    })
}

/// A texture ready for the graphics card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextureData {
    pub width: u32,
    pub height: u32,
    pub format: TexelFormat,
    /// How many sizes `data` holds.
    pub mips: u32,
    /// The sizes one after the other, the largest first.
    pub data: Vec<u8>,
}

/// The path of split file `number` of the texture `path`.
fn split_path(path: &str, number: u32) -> String {
    format!("{path}.{number}")
}

/// Reads the texture `path` through `read` (which gives a file's bytes, or `None` when there is
/// no such file), leaving out the sizes above `max_size` pixels.
pub fn read_texture(
    read: &dyn Fn(&str) -> Option<Vec<u8>>,
    has: &dyn Fn(&str) -> bool,
    path: &str,
    max_size: u32,
) -> Result<TextureData, String> {
    let base = read(path).ok_or_else(|| "no such file".to_owned())?;
    let header = dds_header(&base)?;
    if header.width == 0 || header.height == 0 || header.width > 1 << 15 || header.height > 1 << 15
    {
        return Err("texture size is out of range".to_owned());
    }
    let split = (1..=MAX_SPLIT_FILES)
        .take_while(|number| has(&split_path(path, *number)))
        .count() as u32;
    let split = split.min(header.mips.saturating_sub(1));
    let size_of = |level: u32| {
        (
            (header.width >> level).max(1),
            (header.height >> level).max(1),
        )
    };
    // The first size that is small enough; a block-compressed texture cannot start below one
    // block.
    let compressed = header.format.block_bytes().is_some();
    let fits = |level: u32| {
        let (width, height) = size_of(level);
        width.max(height) <= max_size
    };
    let whole_blocks = |level: u32| {
        let (width, height) = size_of(level);
        !compressed || (width % BLOCK == 0 && height % BLOCK == 0)
    };
    let mut first = (0..header.mips)
        .find(|level| fits(*level))
        .unwrap_or(header.mips - 1);
    while first > 0 && !whole_blocks(first) {
        first -= 1;
    }
    if !whole_blocks(first) {
        return Err("texture size is not a multiple of its block size".to_owned());
    }
    let mut data = Vec::new();
    let mut mips = 0;
    // Sizes in split files: level 0 is the file with the highest number.
    for level in first..split {
        let (width, height) = size_of(level);
        let expected = header.format.image_bytes(width, height);
        let file = split_path(path, split - level);
        let bytes = read(&file).ok_or_else(|| format!("no such texture file: {file}"))?;
        if bytes.len() < expected {
            return Err(format!("{file} is cut short"));
        }
        data.extend_from_slice(&bytes[..expected]);
        mips += 1;
    }
    // The sizes in the base file, from level `split` down.
    let mut at = header.data_at;
    for level in split..header.mips {
        let (width, height) = size_of(level);
        let expected = header.format.image_bytes(width, height);
        if level >= first {
            let Some(bytes) = base.get(at..at + expected) else {
                // The file ends before its last sizes: keep those that are whole.
                break;
            };
            data.extend_from_slice(bytes);
            mips += 1;
        }
        at += expected;
    }
    if mips == 0 {
        return Err("the texture holds no pixels".to_owned());
    }
    let (width, height) = size_of(first);
    Ok(TextureData {
        width,
        height,
        format: header.format,
        mips,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A DX10 header of a BC1 sRGB texture.
    fn header(width: u32, height: u32, mips: u32) -> Vec<u8> {
        let mut bytes = vec![0; HEADER_LEN + DX10_HEADER_LEN];
        bytes[..4].copy_from_slice(b"DDS ");
        bytes[HEIGHT_AT..HEIGHT_AT + 4].copy_from_slice(&height.to_le_bytes());
        bytes[WIDTH_AT..WIDTH_AT + 4].copy_from_slice(&width.to_le_bytes());
        bytes[MIP_COUNT_AT..MIP_COUNT_AT + 4].copy_from_slice(&mips.to_le_bytes());
        bytes[PIXEL_FLAGS_AT..PIXEL_FLAGS_AT + 4].copy_from_slice(&PIXEL_FLAG_FOURCC.to_le_bytes());
        bytes[FOURCC_AT..FOURCC_AT + 4].copy_from_slice(b"DX10");
        bytes[DXGI_FORMAT_AT..DXGI_FORMAT_AT + 4].copy_from_slice(&72u32.to_le_bytes());
        bytes[ARRAY_SIZE_AT..ARRAY_SIZE_AT + 4].copy_from_slice(&1u32.to_le_bytes());
        bytes
    }

    /// A 64 x 64 texture with five sizes: 64 and 32 in split files, 16, 8 and 4 in the base
    /// file. Each size is filled with its own byte.
    fn files() -> HashMap<String, Vec<u8>> {
        let mut base = header(64, 64, 5);
        base.extend(vec![16; 128]);
        base.extend(vec![8; 32]);
        base.extend(vec![4; 8]);
        HashMap::from([
            ("t.dds".to_owned(), base),
            ("t.dds.1".to_owned(), vec![32; 512]),
            ("t.dds.2".to_owned(), vec![64; 2048]),
        ])
    }

    fn read(files: &HashMap<String, Vec<u8>>, max_size: u32) -> Result<TextureData, String> {
        read_texture(
            &|path| files.get(path).cloned(),
            &|path| files.contains_key(path),
            "t.dds",
            max_size,
        )
    }

    #[test]
    fn the_header_reads() {
        let header = dds_header(&files()["t.dds"]).expect("header");
        assert_eq!((header.width, header.height, header.mips), (64, 64, 5));
        assert_eq!(header.format, TexelFormat::Bc1 { srgb: true });
        assert_eq!(header.data_at, 148);
        assert!(dds_header(b"DDS").is_err());
    }

    #[test]
    fn split_files_join_largest_first() {
        let whole = read(&files(), 4096).expect("texture");
        assert_eq!((whole.width, whole.height, whole.mips), (64, 64, 5));
        assert_eq!(whole.data.len(), 2048 + 512 + 128 + 32 + 8);
        assert_eq!(whole.data[0], 64);
        assert_eq!(whole.data[2048], 32);
        assert_eq!(whole.data[2048 + 512], 16);
        assert_eq!(*whole.data.last().expect("data"), 4);
    }

    #[test]
    fn sizes_above_the_limit_are_left_out() {
        let half = read(&files(), 32).expect("texture");
        assert_eq!((half.width, half.height, half.mips), (32, 32, 4));
        assert_eq!(half.data[0], 32);
        let small = read(&files(), 8).expect("texture");
        assert_eq!((small.width, small.height, small.mips), (8, 8, 2));
        assert_eq!(small.data, [vec![8; 32], vec![4; 8]].concat());
        // Nothing fits: the smallest size is used.
        let tiny = read(&files(), 1).expect("texture");
        assert_eq!((tiny.width, tiny.mips), (4, 1));
    }

    #[test]
    fn a_missing_split_file_is_an_error() {
        let mut files = files();
        files.insert("t.dds.2".to_owned(), vec![64; 100]);
        assert!(read(&files, 4096).is_err());
        assert!(read(&files, 32).is_ok());
        assert!(read(&HashMap::new(), 32).is_err());
    }

    #[test]
    fn image_sizes_round_up_to_blocks() {
        assert_eq!(
            TexelFormat::Bc1 { srgb: true }.image_bytes(1024, 1024),
            524_288
        );
        assert_eq!(TexelFormat::Bc7 { srgb: true }.image_bytes(2, 1), 16);
        assert_eq!(TexelFormat::Rgba8 { srgb: false }.image_bytes(3, 2), 24);
    }
}
