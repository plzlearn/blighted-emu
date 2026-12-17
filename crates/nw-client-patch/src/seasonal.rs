// SPDX-License-Identifier: GPL-3.0-or-later
//! Seasonal content (Winter Convergence): a signed recipe that rebuilds an event's override pak
//! on the player's PC from files they already have, so no game file is ever downloaded from us.
//!
//! An event's pak holds files of an older client build (the last one that shipped the event),
//! files of today's build and our own edits of both. The recipe lists every file of the pak:
//! where its base comes from ([`Origin`]: the older build, which the player downloads through
//! their own Steam, or today's game), the SHA-256 of that base and of the result, and for an
//! edited file a binary patch ([`crate::delta`]). It also lists the catalog rows the pak's
//! catalog takes from the older build's catalog, by path.
//!
//! The launcher keeps what it needs of the older build in a cache ([`fill_cache`]), so that the
//! 76 GB download can go once the cache is filled, then [`build`]s the pak: its catalog is the
//! catalog in force (the interface update's, else the game's) with the older rows added and the
//! sizes of the pak's files set.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use nw_formats::asset_catalog::ASSET_CATALOG_PAK;
use nw_formats::optimized_catalog::{
    OPTIMIZED_CATALOG_ENTRY, add_listed_assets, listed_assets, resize_optimized_assets,
};
use nw_formats::pak::PakArchive;
use nw_oodle::KrakenDecompressor;
use ring::signature::{ED25519, Ed25519KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};

use crate::zip_writer::StoredZipWriter;
use crate::{PATCH_PAK_NAME, PUBLIC_KEY_LEN, delta, sha256_hex};

/// The envelope format name.
pub const RECIPE_FORMAT: &str = "projectnp-seasonal-recipe/1";
/// Signed before the recipe bytes, so a signature cannot be reused for anything else.
const SIGNING_CONTEXT: &[u8] = b"projectnp-seasonal-recipe/1\n";
/// Largest recipe accepted.
pub const MAX_RECIPE_BYTES: usize = 32 << 20;
/// Added to the name of an event's pak while its event is off: the game loads only `.pak`.
pub const OFF_SUFFIX: &str = ".off";
/// The game's data folder under the install root.
const ASSETS_DIR: &str = "assets";
/// Added to the path of an older pak of which only the recipe's byte ranges were downloaded.
pub const PIECES_SUFFIX: &str = ".pieces";
/// Starts a pieces file.
const PIECES_MAGIC: &[u8; 8] = b"NPPIECE1";
/// Most ranges one pak may list.
const MAX_RANGES: usize = 100_000;
/// The older build's catalog in the cache.
const CACHE_CATALOG: &str = "catalog.bin";
/// The older build's files in the cache, by SHA-256.
const CACHE_FILES: &str = "files";
const SIGNATURE_LEN: usize = 64;
const SHA256_HEX_LEN: usize = 64;
const MAX_FILES: usize = 50_000;
const MAX_CATALOG_ROWS: usize = 200_000;
const MAX_PATH_CHARS: usize = 260;
const MAX_TITLE_CHARS: usize = 200;
const MAX_NAME_CHARS: usize = 64;
/// Every event pak's name starts so, and sorts after the interface update's pak.
pub const PAK_PREFIX: &str = "zz-projectnp-";

/// The signed envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeEnvelope {
    /// [`RECIPE_FORMAT`].
    pub format: String,
    /// The recipe JSON, base64.
    pub recipe: String,
    /// Ed25519 signature, base64.
    pub signature: String,
}

/// How to rebuild one event's pak.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    /// The event's schedule id (`EventWinter`).
    pub schedule: String,
    /// Grows with every recipe.
    pub serial: u64,
    /// Short owner note, for logs and the launcher.
    pub title: String,
    /// The pak's file name next to the game's paks ([`PAK_PREFIX`]`â€¦`.pak).
    pub pak: String,
    /// The older build.
    pub source: SteamSource,
    /// Paths whose catalog rows come from the older build's catalog.
    pub catalog: Vec<String>,
    /// Every file of the pak.
    pub files: Vec<RecipeFile>,
}

/// The older build, as the player's Steam downloads it (`download_depot app depot manifest`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteamSource {
    /// Steam app id.
    pub app: u32,
    /// Depot id.
    pub depot: u32,
    /// Manifest id (digits).
    pub manifest: String,
    /// The download's size in bytes, for progress.
    pub bytes: u64,
    /// The paks the recipe reads, relative to the download's root, with their sizes.
    pub paks: Vec<SourcePak>,
    /// SHA-256 of the build's optimized catalog.
    pub catalog_sha256: String,
}

/// One pak of the older build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourcePak {
    /// Relative to the download's root (`assets/DataStrm-part3.pak`).
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// The byte ranges the recipe reads, `[start, end)`, sorted and apart: each needed entry's
    /// local header and data, and the central directory to the end. A download of these alone
    /// (a [`PIECES_SUFFIX`] file) serves as well as the whole pak.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ranges: Vec<[u64; 2]>,
}

/// Where a file's base comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// A pak of the older build.
    Source,
    /// A pak of today's game.
    Game,
    /// No base: the patch is the whole file (our own).
    Ours,
}

/// One file of the pak.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeFile {
    /// Entry path in the pak.
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// SHA-256 of the file, lower-case hex.
    pub sha256: String,
    /// Where its base comes from.
    pub from: Origin,
    /// The pak holding the base, relative to the install root (empty for [`Origin::Ours`]).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pak: String,
    /// The base's entry path in that pak, when it is not [`Self::path`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    /// SHA-256 of the base.
    pub base_sha256: String,
    /// The patch from the base ([`crate::delta`]), base64; none: the base as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
}

impl RecipeFile {
    /// The base's entry path.
    pub fn base_entry(&self) -> &str {
        self.entry.as_deref().unwrap_or(&self.path)
    }
}

/// Why a recipe cannot be read or a pak cannot be built.
#[derive(Debug, thiserror::Error)]
pub enum SeasonalError {
    /// Larger than [`MAX_RECIPE_BYTES`].
    #[error("recipe is {0} bytes, above the limit")]
    TooLarge(usize),
    /// Not an envelope of this format.
    #[error("recipe is not a {RECIPE_FORMAT} envelope: {0}")]
    Envelope(String),
    /// The signature does not verify.
    #[error("recipe signature does not verify")]
    BadSignature,
    /// Not valid recipe JSON.
    #[error("recipe is invalid: {0}")]
    Recipe(String),
    /// A value breaks a rule.
    #[error("recipe is refused: {0}")]
    Refused(String),
    /// A signing key cannot be read.
    #[error("signing key is invalid")]
    BadKey,
    /// A file cannot be read or written.
    #[error("{path}: {message}")]
    Io {
        /// The file.
        path: PathBuf,
        /// What failed.
        message: String,
    },
    /// The older build's files are not (all) there: download them first.
    #[error("{0}")]
    SourceMissing(String),
    /// A file is not the one the recipe names.
    #[error("{0}")]
    Mismatch(String),
    /// The catalog cannot be read or extended.
    #[error("catalog: {0}")]
    Catalog(String),
}

fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> SeasonalError + '_ {
    move |error| SeasonalError::Io {
        path: path.to_path_buf(),
        message: error.to_string(),
    }
}

/// Checks the envelope `bytes` against `public_key` and returns the recipe.
///
/// # Errors
///
/// Returns [`SeasonalError`] when the envelope is malformed, the signature does not verify or
/// the recipe breaks a rule.
pub fn open_recipe(
    bytes: &[u8],
    public_key: &[u8; PUBLIC_KEY_LEN],
) -> Result<Recipe, SeasonalError> {
    if bytes.len() > MAX_RECIPE_BYTES {
        return Err(SeasonalError::TooLarge(bytes.len()));
    }
    let envelope: RecipeEnvelope = serde_json::from_slice(bytes)
        .map_err(|error| SeasonalError::Envelope(error.to_string()))?;
    if envelope.format != RECIPE_FORMAT {
        return Err(SeasonalError::Envelope(format!(
            "format `{}`",
            envelope.format
        )));
    }
    let recipe_bytes = BASE64
        .decode(envelope.recipe.as_bytes())
        .map_err(|error| SeasonalError::Envelope(error.to_string()))?;
    let signature = BASE64
        .decode(envelope.signature.as_bytes())
        .map_err(|error| SeasonalError::Envelope(error.to_string()))?;
    if signature.len() != SIGNATURE_LEN {
        return Err(SeasonalError::BadSignature);
    }
    let mut signed = SIGNING_CONTEXT.to_vec();
    signed.extend_from_slice(&recipe_bytes);
    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(&signed, &signature)
        .map_err(|_| SeasonalError::BadSignature)?;
    let recipe: Recipe = serde_json::from_slice(&recipe_bytes)
        .map_err(|error| SeasonalError::Recipe(error.to_string()))?;
    recipe.validate()?;
    Ok(recipe)
}

/// Signs `recipe` with an Ed25519 key in PKCS#8 form and returns the envelope JSON.
///
/// # Errors
///
/// Returns [`SeasonalError`] when the recipe breaks a rule or the key cannot be read.
pub fn seal_recipe(recipe: &Recipe, pkcs8: &[u8]) -> Result<Vec<u8>, SeasonalError> {
    recipe.validate()?;
    let key = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| SeasonalError::BadKey)?;
    let recipe_bytes =
        serde_json::to_vec(recipe).map_err(|error| SeasonalError::Recipe(error.to_string()))?;
    let mut signed = SIGNING_CONTEXT.to_vec();
    signed.extend_from_slice(&recipe_bytes);
    let envelope = RecipeEnvelope {
        format: RECIPE_FORMAT.to_owned(),
        recipe: BASE64.encode(&recipe_bytes),
        signature: BASE64.encode(key.sign(&signed).as_ref()),
    };
    let mut out =
        serde_json::to_vec(&envelope).map_err(|error| SeasonalError::Recipe(error.to_string()))?;
    out.push(b'\n');
    if out.len() > MAX_RECIPE_BYTES {
        return Err(SeasonalError::TooLarge(out.len()));
    }
    Ok(out)
}

/// A relative path of plain parts: no root, no `..`, no backslash or drive.
fn relative_path(path: &str) -> bool {
    !path.is_empty()
        && path.chars().count() <= MAX_PATH_CHARS
        && path
            .chars()
            .all(|c| (c.is_ascii_graphic() || c == ' ') && c != '\\' && c != ':')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn sha_hex(text: &str) -> bool {
    text.len() == SHA256_HEX_LEN
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn pak_path(path: &str) -> bool {
    relative_path(path) && path.to_ascii_lowercase().ends_with(".pak")
}

/// How far before the end of a pak its tail range reaches at least: the zip reader looks for
/// the end record backward in 1 KiB windows, past a comment of up to 64 KiB.
#[cfg(any(test, feature = "builder"))]
const TAIL_SEARCH: u64 = 70 << 10;

/// Where the tail range of a pak of `size` bytes starts: its central directory, the end
/// records, and room for the backward search.
#[cfg(any(test, feature = "builder"))]
pub(crate) fn tail_start(central_directory_start: u64, size: u64) -> u64 {
    central_directory_start.min(size.saturating_sub(TAIL_SEARCH))
}

/// Whether `ranges` are sorted, apart, not empty each and inside a pak of `size` bytes.
fn ranges_fit(ranges: &[[u64; 2]], size: u64) -> bool {
    ranges.len() <= MAX_RANGES
        && ranges
            .iter()
            .all(|[start, end]| start < end && *end <= size)
        && ranges.windows(2).all(|pair| pair[0][1] < pair[1][0])
}

/// Whether `name` is a pak name an event may use.
pub fn event_pak_name(name: &str) -> bool {
    name.len() <= MAX_NAME_CHARS
        && name.strip_prefix(PAK_PREFIX).is_some_and(|rest| {
            rest.strip_suffix(".pak").is_some_and(|stem| {
                !stem.is_empty()
                    && stem
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
        })
}

/// Whether `id` is a schedule id (`EventWinter`).
pub fn schedule_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_NAME_CHARS
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl Recipe {
    /// Checks every rule a recipe must keep.
    ///
    /// # Errors
    ///
    /// Returns [`SeasonalError::Refused`] naming the first rule broken.
    pub fn validate(&self) -> Result<(), SeasonalError> {
        let refuse = |reason: String| Err(SeasonalError::Refused(reason));
        if !schedule_id(&self.schedule) {
            return refuse("schedule id".into());
        }
        if self.serial == 0 {
            return refuse("serial must be 1 or more".into());
        }
        if self.title.chars().count() > MAX_TITLE_CHARS || self.title.chars().any(char::is_control)
        {
            return refuse("title".into());
        }
        if !event_pak_name(&self.pak) {
            return refuse(format!("pak name `{}`", self.pak));
        }
        let source = &self.source;
        if source.app == 0
            || source.depot == 0
            || source.manifest.is_empty()
            || source.manifest.len() > 24
            || !source.manifest.bytes().all(|b| b.is_ascii_digit())
            || !sha_hex(&source.catalog_sha256)
        {
            return refuse("source build".into());
        }
        let source_paks: HashSet<&str> = source.paks.iter().map(|pak| pak.path.as_str()).collect();
        if source.paks.iter().any(|pak| !pak_path(&pak.path)) {
            return refuse("source pak path".into());
        }
        if let Some(bad) = source
            .paks
            .iter()
            .find(|pak| !ranges_fit(&pak.ranges, pak.size))
        {
            return refuse(format!("ranges of {}", bad.path));
        }
        if self.files.is_empty() || self.files.len() > MAX_FILES {
            return refuse("file count".into());
        }
        if self.catalog.len() > MAX_CATALOG_ROWS {
            return refuse("catalog rows".into());
        }
        if let Some(bad) = self.catalog.iter().find(|path| !relative_path(path)) {
            return refuse(format!("catalog row `{bad}`"));
        }
        let empty_sha = sha256_hex(&[]);
        let mut seen = HashSet::new();
        for file in &self.files {
            let name = &file.path;
            if !relative_path(name) || !seen.insert(name.to_ascii_lowercase()) {
                return refuse(format!("file path `{name}`"));
            }
            if name.eq_ignore_ascii_case(OPTIMIZED_CATALOG_ENTRY) {
                return refuse("the catalog is built, never carried".into());
            }
            if !sha_hex(&file.sha256) || !sha_hex(&file.base_sha256) {
                return refuse(format!("{name}: sha256"));
            }
            if file.size > delta::MAX_RESULT {
                return refuse(format!("{name}: size"));
            }
            if file
                .entry
                .as_deref()
                .is_some_and(|entry| !relative_path(entry))
            {
                return refuse(format!("{name}: base entry"));
            }
            let base_ok = match file.from {
                Origin::Source => source_paks.contains(file.pak.as_str()),
                Origin::Game => pak_path(&file.pak),
                Origin::Ours => {
                    file.pak.is_empty() && file.base_sha256 == empty_sha && file.patch.is_some()
                }
            };
            if !base_ok {
                return refuse(format!("{name}: base pak `{}`", file.pak));
            }
            if file.patch.is_none() && file.sha256 != file.base_sha256 {
                return refuse(format!("{name}: a file without a patch is its base"));
            }
        }
        Ok(())
    }

    /// The SHA-256 of every base from the older build.
    fn source_shas(&self) -> BTreeMap<&str, &RecipeFile> {
        self.files
            .iter()
            .filter(|file| file.from == Origin::Source)
            .map(|file| (file.base_sha256.as_str(), file))
            .collect()
    }
}

/// What the cache lacks for `recipe`: the older build's files by SHA-256 and whether its catalog
/// is there. Empty: [`build`] needs no download.
pub fn cache_missing(recipe: &Recipe, cache_dir: &Path) -> (Vec<String>, bool) {
    let files = recipe
        .source_shas()
        .into_keys()
        .filter(|sha| !cache_dir.join(CACHE_FILES).join(sha).is_file())
        .map(str::to_owned)
        .collect();
    let catalog = cached_catalog(recipe, cache_dir).is_none();
    (files, catalog)
}

/// Whether nothing is missing from the cache.
pub fn cache_ready(recipe: &Recipe, cache_dir: &Path) -> bool {
    let (files, catalog) = cache_missing(recipe, cache_dir);
    files.is_empty() && !catalog
}

fn cached_catalog(recipe: &Recipe, cache_dir: &Path) -> Option<Vec<u8>> {
    fs::read(cache_dir.join(CACHE_CATALOG))
        .ok()
        .filter(|bytes| sha256_hex(bytes) == recipe.source.catalog_sha256)
}

/// Whether the older build under `source_root` has every pak the recipe reads at its size.
pub fn source_complete(recipe: &Recipe, source_root: &Path) -> bool {
    recipe.source.paks.iter().all(|pak| {
        let path = source_root.join(&pak.path);
        fs::metadata(&path).is_ok_and(|meta| meta.len() == pak.size)
            || PieceFile::open(&pieces_path(&path)).is_ok_and(|pieces| pieces.size == pak.size)
    })
}

/// The pieces file of the older pak at `pak`: `<pak>.pieces`.
pub fn pieces_path(pak: &Path) -> PathBuf {
    let mut path = pak.as_os_str().to_owned();
    path.push(PIECES_SUFFIX);
    PathBuf::from(path)
}

/// Writes a pieces file: the pak's size, then each `(offset, bytes)` piece. The Steam helper
/// writes the same format (`tools/np-steam-pieces`): magic `NPPIECE1`, u64 size, then records of
/// u64 offset, u32 length and the bytes, all little-endian.
///
/// # Errors
///
/// Returns the I/O error.
pub fn write_pieces<'a>(
    path: &Path,
    size: u64,
    pieces: impl IntoIterator<Item = (u64, &'a [u8])>,
) -> io::Result<()> {
    let mut out = BufWriter::new(fs::File::create(path)?);
    out.write_all(PIECES_MAGIC)?;
    out.write_all(&size.to_le_bytes())?;
    for (offset, bytes) in pieces {
        let len = u32::try_from(bytes.len()).map_err(io::Error::other)?;
        out.write_all(&offset.to_le_bytes())?;
        out.write_all(&len.to_le_bytes())?;
        out.write_all(bytes)?;
    }
    out.into_inner()
        .map_err(io::IntoInnerError::into_error)?
        .sync_all()
}

/// Some byte ranges of a pak, read as the whole pak: reading where no piece is fails.
pub(crate) struct PieceFile {
    file: BufReader<fs::File>,
    size: u64,
    /// `(start, length, position in the file)`, sorted by start, apart.
    pieces: Vec<(u64, u64, u64)>,
    position: u64,
}

impl PieceFile {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
        let mut file = BufReader::new(fs::File::open(path)?);
        let length = file.get_ref().metadata()?.len();
        let mut header = [0; 16];
        file.read_exact(&mut header)?;
        if &header[..8] != PIECES_MAGIC {
            return Err(invalid("not a pieces file"));
        }
        let size = u64::from_le_bytes(header[8..].try_into().map_err(io::Error::other)?);
        let mut pieces = Vec::new();
        let mut at = 16u64;
        while at < length {
            let mut record = [0; 12];
            file.read_exact(&mut record)?;
            let start = u64::from_le_bytes(record[..8].try_into().map_err(io::Error::other)?);
            let len = u64::from(u32::from_le_bytes(
                record[8..].try_into().map_err(io::Error::other)?,
            ));
            at += 12;
            if len == 0 || start.checked_add(len).is_none_or(|end| end > size) || at + len > length
            {
                return Err(invalid("a piece lies outside the pak"));
            }
            pieces.push((start, len, at));
            at += len;
            file.seek(SeekFrom::Start(at))?;
        }
        pieces.sort_unstable();
        if pieces
            .windows(2)
            .any(|pair| pair[0].0 + pair[0].1 > pair[1].0)
        {
            return Err(invalid("pieces overlap"));
        }
        Ok(Self {
            file,
            size,
            pieces,
            position: 0,
        })
    }
}

impl Read for PieceFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let index = self
            .pieces
            .partition_point(|&(start, _, _)| start <= self.position);
        let piece = index
            .checked_sub(1)
            .map(|index| self.pieces[index])
            .filter(|&(start, len, _)| self.position < start + len);
        let Some((start, len, at)) = piece else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("byte {} of the pak was not downloaded", self.position),
            ));
        };
        let skip = self.position - start;
        let want = usize::try_from((len - skip).min(buf.len() as u64)).unwrap_or(buf.len());
        self.file.seek(SeekFrom::Start(at + skip))?;
        let read = self.file.read(&mut buf[..want])?;
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for PieceFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(delta) => self.size.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        };
        self.position = target.ok_or_else(|| io::Error::other("seek before the start"))?;
        Ok(self.position)
    }
}

/// An older pak, whole or as pieces.
pub(crate) enum SourceFile {
    Whole(fs::File),
    Pieces(PieceFile),
}

impl Read for SourceFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Whole(file) => file.read(buf),
            Self::Pieces(pieces) => pieces.read(buf),
        }
    }
}

impl Seek for SourceFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Whole(file) => file.seek(to),
            Self::Pieces(pieces) => pieces.seek(to),
        }
    }
}

/// Copies what `recipe` needs of the older build under `source_root` into `cache_dir`, checking
/// each file's SHA-256; `progress` gets (done, total) files. Returns how many files it copied.
///
/// # Errors
///
/// Returns [`SeasonalError`] when a pak cannot be read or a file is not the one named.
pub fn fill_cache(
    recipe: &Recipe,
    source_root: &Path,
    cache_dir: &Path,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<usize, SeasonalError> {
    let files_dir = cache_dir.join(CACHE_FILES);
    fs::create_dir_all(&files_dir).map_err(io_error(&files_dir))?;
    if cached_catalog(recipe, cache_dir).is_none() {
        let catalog = read_catalog(&source_root.join(ASSETS_DIR).join(ASSET_CATALOG_PAK))?;
        if sha256_hex(&catalog) != recipe.source.catalog_sha256 {
            return Err(SeasonalError::Mismatch(
                "the downloaded build's catalog is not the one named".into(),
            ));
        }
        write_atomically(&cache_dir.join(CACHE_CATALOG), &catalog)?;
    }
    let (missing, _) = cache_missing(recipe, cache_dir);
    let missing: HashSet<String> = missing.into_iter().collect();
    let mut by_pak: BTreeMap<&str, Vec<&RecipeFile>> = BTreeMap::new();
    for (sha, file) in recipe.source_shas() {
        if missing.contains(sha) {
            by_pak.entry(file.pak.as_str()).or_default().push(file);
        }
    }
    let total = missing.len();
    let mut done = 0;
    progress(done, total);
    for (pak, files) in by_pak {
        let pak_path = source_root.join(pak);
        let mut reader = PakReader::open(&pak_path)?;
        for file in files {
            let bytes = reader.read(file.base_entry())?;
            if sha256_hex(&bytes) != file.base_sha256 {
                return Err(SeasonalError::Mismatch(format!(
                    "{} in {pak} is not the one named",
                    file.base_entry()
                )));
            }
            write_atomically(&files_dir.join(&file.base_sha256), &bytes)?;
            done += 1;
            progress(done, total);
        }
    }
    Ok(done)
}

/// What [`build`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    /// Files written.
    pub files: usize,
    /// Catalog rows added from the older build.
    pub catalog_rows: usize,
    /// SHA-256 of the catalog the pak's catalog was built on (the one in force without it).
    pub base_catalog_sha256: String,
    /// Size of the pak.
    pub bytes: u64,
}

/// The catalog in force without an event pak: the interface update's pak's when it has one,
/// else the game's.
///
/// # Errors
///
/// Returns [`SeasonalError`] when neither can be read.
pub fn base_catalog(assets_dir: &Path) -> Result<Vec<u8>, SeasonalError> {
    let patch = assets_dir.join(PATCH_PAK_NAME);
    if patch.is_file() {
        let mut reader = PakReader::open(&patch)?;
        if reader.has(OPTIMIZED_CATALOG_ENTRY) {
            return reader.read(OPTIMIZED_CATALOG_ENTRY);
        }
    }
    read_catalog(&assets_dir.join(ASSET_CATALOG_PAK))
}

fn read_catalog(pak: &Path) -> Result<Vec<u8>, SeasonalError> {
    PakReader::open(pak)?.read(OPTIMIZED_CATALOG_ENTRY)
}

/// Builds the event pak of `recipe` at `out` (written next to it, then renamed) from the
/// install under `install_root` and the cache filled by [`fill_cache`]; `progress` gets (done,
/// total) files.
///
/// # Errors
///
/// Returns [`SeasonalError`] when a base is missing or differs, a patch fails or a file cannot
/// be written. Nothing is left at `out` then.
pub fn build(
    recipe: &Recipe,
    install_root: &Path,
    cache_dir: &Path,
    out: &Path,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Built, SeasonalError> {
    let assets_dir = install_root.join(ASSETS_DIR);
    let source_catalog = cached_catalog(recipe, cache_dir).ok_or_else(|| {
        SeasonalError::SourceMissing("the older build's catalog is not in the cache".into())
    })?;
    let base = base_catalog(&assets_dir)?;
    let base_catalog_sha256 = sha256_hex(&base);
    let rows: Vec<&str> = recipe.catalog.iter().map(String::as_str).collect();
    let listed = listed_assets(&source_catalog, &rows)
        .map_err(|error| SeasonalError::Catalog(error.to_string()))?;
    let extended = add_listed_assets(&base, &listed)
        .map_err(|error| SeasonalError::Catalog(error.to_string()))?;
    let sizes: Vec<(&str, u64)> = recipe
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.size))
        .collect();
    let (catalog, _) = resize_optimized_assets(&extended.bytes, &sizes)
        .map_err(|error| SeasonalError::Catalog(error.to_string()))?;

    let mut temp = out.as_os_str().to_owned();
    temp.push(".building");
    let temp = PathBuf::from(temp);
    let result = write_pak(recipe, install_root, cache_dir, &catalog, &temp, progress);
    if let Err(error) = result {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    let bytes = fs::metadata(&temp).map_err(io_error(&temp))?.len();
    fs::rename(&temp, out).map_err(|error| {
        let _ = fs::remove_file(&temp);
        io_error(out)(error)
    })?;
    Ok(Built {
        files: recipe.files.len(),
        catalog_rows: extended.added.len(),
        base_catalog_sha256,
        bytes,
    })
}

fn write_pak(
    recipe: &Recipe,
    install_root: &Path,
    cache_dir: &Path,
    catalog: &[u8],
    temp: &Path,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<(), SeasonalError> {
    let file = fs::File::create(temp).map_err(io_error(temp))?;
    let mut zip = StoredZipWriter::new(BufWriter::with_capacity(1 << 20, file));
    zip.add(OPTIMIZED_CATALOG_ENTRY, catalog)
        .map_err(io_error(temp))?;
    let mut game: HashMap<&str, PakReader> = HashMap::new();
    let total = recipe.files.len();
    progress(0, total);
    for (index, file) in recipe.files.iter().enumerate() {
        let base = match file.from {
            Origin::Ours => Vec::new(),
            Origin::Source => {
                let path = cache_dir.join(CACHE_FILES).join(&file.base_sha256);
                fs::read(&path).map_err(|_| {
                    SeasonalError::SourceMissing(format!(
                        "{} of the older build is not in the cache",
                        file.path
                    ))
                })?
            }
            Origin::Game => {
                let reader = match game.entry(file.pak.as_str()) {
                    std::collections::hash_map::Entry::Occupied(found) => found.into_mut(),
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(PakReader::open(&install_root.join(&file.pak))?)
                    }
                };
                reader.read(file.base_entry())?
            }
        };
        if sha256_hex(&base) != file.base_sha256 {
            return Err(SeasonalError::Mismatch(format!(
                "{}: its base in {} is not the one named (did the game update?)",
                file.path,
                if file.pak.is_empty() {
                    "the recipe"
                } else {
                    &file.pak
                }
            )));
        }
        let bytes = match &file.patch {
            None => base,
            Some(patch) => {
                let patch = BASE64.decode(patch.as_bytes()).map_err(|_| {
                    SeasonalError::Recipe(format!("{}: patch is not base64", file.path))
                })?;
                delta::apply(&base, &patch)
                    .map_err(|error| SeasonalError::Mismatch(format!("{}: {error}", file.path)))?
            }
        };
        if sha256_hex(&bytes) != file.sha256 {
            return Err(SeasonalError::Mismatch(format!(
                "{}: the patched file is not the one named",
                file.path
            )));
        }
        zip.add(&file.path, &bytes).map_err(io_error(temp))?;
        progress(index + 1, total);
    }
    zip.finish().map_err(io_error(temp))?;
    Ok(())
}

/// One pak open for reading (whole, or its [`PIECES_SUFFIX`] file), its entries by lower-case
/// path. Only the central directory is read on opening, so a pieces file serves.
pub(crate) struct PakReader {
    path: PathBuf,
    archive: PakArchive<SourceFile>,
    /// Entry paths as the pak spells them (the recipe maker lists them).
    #[cfg_attr(not(feature = "builder"), allow(dead_code))]
    names: Vec<String>,
    index: HashMap<String, usize>,
}

impl PakReader {
    pub(crate) fn open(path: &Path) -> Result<Self, SeasonalError> {
        let pieces = pieces_path(path);
        let file = if path.exists() || !pieces.exists() {
            fs::File::open(path).map(SourceFile::Whole)
        } else {
            PieceFile::open(&pieces).map(SourceFile::Pieces)
        }
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                SeasonalError::SourceMissing(format!("{} is missing", path.display()))
            } else {
                io_error(path)(error)
            }
        })?;
        let pak_error = |error: nw_formats::pak::PakError| SeasonalError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        };
        let archive = PakArchive::from_reader(file, path).map_err(pak_error)?;
        let names = archive.names().map_err(pak_error)?;
        let index = names
            .iter()
            .enumerate()
            .map(|(index, name)| (name.to_ascii_lowercase(), index))
            .collect();
        Ok(Self {
            path: path.to_path_buf(),
            archive,
            names,
            index,
        })
    }

    pub(crate) fn has(&self, entry: &str) -> bool {
        self.index.contains_key(&entry.to_ascii_lowercase())
    }

    #[cfg(feature = "builder")]
    pub(crate) fn paths(&self) -> impl Iterator<Item = &str> {
        self.names.iter().map(String::as_str)
    }

    fn position(&self, entry: &str) -> Result<usize, SeasonalError> {
        self.index
            .get(&entry.to_ascii_lowercase())
            .copied()
            .ok_or_else(|| {
                SeasonalError::Mismatch(format!("{entry} is not in {}", self.path.display()))
            })
    }

    pub(crate) fn read(&mut self, entry: &str) -> Result<Vec<u8>, SeasonalError> {
        let position = self.position(entry)?;
        let path = self.path.clone();
        let pak_error = |error: nw_formats::pak::PakError| SeasonalError::Io {
            path: path.clone(),
            message: error.to_string(),
        };
        let found = self.archive.entry(position).map_err(pak_error)?;
        self.archive
            .read(&found, &KrakenDecompressor)
            .map_err(pak_error)
    }

    /// The bytes of the pak that `entry` takes: its local header and data.
    #[cfg(feature = "builder")]
    pub(crate) fn span(&mut self, entry: &str) -> Result<std::ops::Range<u64>, SeasonalError> {
        let position = self.position(entry)?;
        let path = self.path.clone();
        self.archive
            .entry_span(position)
            .map_err(|error| SeasonalError::Io {
                path,
                message: error.to_string(),
            })
    }

    /// Where the pak's central directory starts.
    #[cfg(feature = "builder")]
    pub(crate) fn central_directory_start(&self) -> u64 {
        self.archive.central_directory_start()
    }
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), SeasonalError> {
    let mut temp = path.as_os_str().to_owned();
    temp.push(".part");
    let temp = PathBuf::from(temp);
    fs::write(&temp, bytes).map_err(io_error(&temp))?;
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        io_error(path)(error)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::write_stored_zip;
    use crate::zip_writer::StoredEntry;
    use nw_formats::optimized_catalog::{find_optimized_asset, optimized_catalog_of};

    const OLD_SLICE: &str = "slices/winter/tree.dynamicslice";
    const OLD_SCRIPT: &str = "lyshineui/eventshop/eventshop.luac";
    const REGION: &str = "sharedassets/region.slicedata";

    #[test]
    fn a_pieces_file_serves_the_entries_it_holds() {
        let dir = tempfile::tempdir().expect("dir");
        let entries: Vec<StoredEntry> = (0..6)
            .map(|index| StoredEntry {
                path: format!("data/file{index}.bin"),
                data: vec![index as u8; 40_000 + index * 7],
            })
            .collect();
        let bytes = write_stored_zip(&entries).expect("zip");
        let whole = dir.path().join("whole.pak");
        fs::write(&whole, &bytes).expect("write");
        let mut archive = PakArchive::open(&whole).expect("open");
        let names = archive.names().expect("names");
        let wanted = names
            .iter()
            .position(|name| name == "data/file3.bin")
            .expect("entry");
        let span = archive.entry_span(wanted).expect("span");
        let tail =
            tail_start(archive.central_directory_start(), bytes.len() as u64)..bytes.len() as u64;
        let slice = |range: &std::ops::Range<u64>| &bytes[range.start as usize..range.end as usize];

        let pak = dir.path().join("assets/old.pak");
        fs::create_dir_all(pak.parent().expect("dir")).expect("dir");
        write_pieces(
            &pieces_path(&pak),
            bytes.len() as u64,
            [(tail.start, slice(&tail)), (span.start, slice(&span))],
        )
        .expect("pieces");
        let mut reader = PakReader::open(&pak).expect("open the pieces");
        assert!(reader.has("DATA/file1.bin"), "every name is listed");
        assert_eq!(
            reader.read("data/file3.bin").expect("held"),
            entries[3].data
        );
        assert!(reader.read("data/file1.bin").is_err(), "not downloaded");

        let ranges = vec![[span.start, span.end], [tail.start, tail.end]];
        assert!(ranges_fit(&ranges, bytes.len() as u64));
        assert!(
            !ranges_fit(&[[0, 10], [10, 20]], 30),
            "touching ranges are joined"
        );
        assert!(!ranges_fit(&[[0, 40]], 30), "past the end");
    }
    const OURS: &str = "lyshineui/projectnp/winter.luac";
    const TYPES: [&str; 3] = ["dynamicslice", "luac", "slicedata"];

    fn pkcs8() -> Vec<u8> {
        let rng = ring::rand::SystemRandom::new();
        Ed25519KeyPair::generate_pkcs8(&rng)
            .expect("key")
            .as_ref()
            .to_vec()
    }

    fn public(pkcs8: &[u8]) -> [u8; PUBLIC_KEY_LEN] {
        use ring::signature::KeyPair;
        let key = Ed25519KeyPair::from_pkcs8(pkcs8).expect("key");
        key.public_key().as_ref().try_into().expect("32 bytes")
    }

    fn pak(dir: &Path, rel: &str, entries: &[(&str, &[u8])]) {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        let entries: Vec<StoredEntry> = entries
            .iter()
            .map(|(path, data)| StoredEntry {
                path: (*path).to_owned(),
                data: data.to_vec(),
            })
            .collect();
        fs::write(path, write_stored_zip(&entries).expect("zip")).expect("write");
    }

    /// An older build, today's game and a recipe that takes from both.
    struct Setup {
        _dir: tempfile::TempDir,
        source: PathBuf,
        game: PathBuf,
        cache: PathBuf,
        recipe: Recipe,
        wanted: Vec<(String, Vec<u8>)>,
    }

    fn setup() -> Setup {
        let dir = tempfile::tempdir().expect("dir");
        let source = dir.path().join("source");
        let game = dir.path().join("game");
        let cache = dir.path().join("cache");
        let old_slice = b"old slice bytes, as shipped in 2023".repeat(20);
        let old_script = b"\x1bLuaQ old event shop".to_vec();
        let region_today = b"today's region with a floor at 10".repeat(30);
        let mut region_ours = region_today.clone();
        region_ours.splice(40..42, *b"14");
        let mut script_ours = old_script.clone();
        script_ours.extend_from_slice(b" with our fix");
        let ours = b"\x1bLuaQ our own".to_vec();

        let old_catalog = optimized_catalog_of(
            &[
                (OLD_SLICE, 0, 0, old_slice.len() as u64),
                (OLD_SCRIPT, 1, 0, old_script.len() as u64),
            ],
            &TYPES,
        )
        .expect("catalog");
        let game_catalog =
            optimized_catalog_of(&[(REGION, 2, 0, region_today.len() as u64)], &TYPES)
                .expect("catalog");
        pak(
            &source,
            "assets/DataStrm-part3.pak",
            &[(OLD_SLICE, &old_slice), (OLD_SCRIPT, &old_script)],
        );
        pak(
            &source,
            "assets/Engine.pak",
            &[(OPTIMIZED_CATALOG_ENTRY, &old_catalog)],
        );
        pak(&game, "assets/levels/world.pak", &[(REGION, &region_today)]);
        pak(
            &game,
            "assets/Engine.pak",
            &[(OPTIMIZED_CATALOG_ENTRY, &game_catalog)],
        );
        let file = |path: &str, from: Origin, pak: &str, base: &[u8], result: &[u8]| RecipeFile {
            path: path.to_owned(),
            size: result.len() as u64,
            sha256: sha256_hex(result),
            from,
            pak: pak.to_owned(),
            entry: None,
            base_sha256: sha256_hex(base),
            patch: (base != result).then(|| BASE64.encode(delta::diff(base, result))),
        };
        let source_pak = |rel: &str| SourcePak {
            path: rel.to_owned(),
            size: fs::metadata(source.join(rel)).expect("pak").len(),
            ranges: Vec::new(),
        };
        let recipe = Recipe {
            schedule: "EventWinter".into(),
            serial: 7,
            title: "Winter Convergence".into(),
            pak: "zz-projectnp-eventwinter.pak".into(),
            source: SteamSource {
                app: 1_063_730,
                depot: 1_063_731,
                manifest: "7466883100325656157".into(),
                bytes: 1000,
                paks: vec![
                    source_pak("assets/DataStrm-part3.pak"),
                    source_pak("assets/Engine.pak"),
                ],
                catalog_sha256: sha256_hex(&old_catalog),
            },
            catalog: vec![OLD_SLICE.into(), OLD_SCRIPT.into()],
            files: vec![
                file(
                    OLD_SLICE,
                    Origin::Source,
                    "assets/DataStrm-part3.pak",
                    &old_slice,
                    &old_slice,
                ),
                file(
                    OLD_SCRIPT,
                    Origin::Source,
                    "assets/DataStrm-part3.pak",
                    &old_script,
                    &script_ours,
                ),
                file(
                    REGION,
                    Origin::Game,
                    "assets/levels/world.pak",
                    &region_today,
                    &region_ours,
                ),
                file(OURS, Origin::Ours, "", &[], &ours),
            ],
        };
        let wanted = vec![
            (OLD_SLICE.to_owned(), old_slice),
            (OLD_SCRIPT.to_owned(), script_ours),
            (REGION.to_owned(), region_ours),
            (OURS.to_owned(), ours),
        ];
        Setup {
            _dir: dir,
            source,
            game,
            cache,
            recipe,
            wanted,
        }
    }

    #[test]
    fn a_sealed_recipe_opens_only_with_its_key() {
        let setup = setup();
        let key = pkcs8();
        let sealed = seal_recipe(&setup.recipe, &key).expect("sealed");
        assert_eq!(
            open_recipe(&sealed, &public(&key)).expect("opens"),
            setup.recipe
        );
        assert!(matches!(
            open_recipe(&sealed, &public(&pkcs8())),
            Err(SeasonalError::BadSignature)
        ));
        let mut bad = setup.recipe.clone();
        bad.pak = "../evil.pak".into();
        assert!(matches!(
            seal_recipe(&bad, &key),
            Err(SeasonalError::Refused(_))
        ));
        let mut bad = setup.recipe.clone();
        bad.files[2].pak = "C:/Windows/x.pak".into();
        assert!(seal_recipe(&bad, &key).is_err());
        let mut bad = setup.recipe;
        bad.files[0].pak = "assets/other.pak".into();
        assert!(seal_recipe(&bad, &key).is_err(), "a source pak not listed");
    }

    #[test]
    fn the_pak_is_built_from_the_cache_and_the_game() {
        let setup = setup();
        let recipe = &setup.recipe;
        assert!(!cache_ready(recipe, &setup.cache));
        assert!(source_complete(recipe, &setup.source));
        let out = setup.game.join("assets").join(&recipe.pak);
        assert!(matches!(
            build(recipe, &setup.game, &setup.cache, &out, &mut |_, _| ()),
            Err(SeasonalError::SourceMissing(_))
        ));
        assert!(!out.exists());

        let copied = fill_cache(recipe, &setup.source, &setup.cache, &mut |_, _| ()).expect("fill");
        assert_eq!(copied, 2);
        assert!(cache_ready(recipe, &setup.cache));
        // The download can go now.
        fs::remove_dir_all(&setup.source).expect("remove");
        let built = build(recipe, &setup.game, &setup.cache, &out, &mut |_, _| ()).expect("built");
        assert_eq!((built.files, built.catalog_rows), (4, 2));

        let mut reader = PakReader::open(&out).expect("pak");
        for (path, bytes) in &setup.wanted {
            assert_eq!(&reader.read(path).expect("entry"), bytes, "{path}");
        }
        let catalog = reader.read(OPTIMIZED_CATALOG_ENTRY).expect("catalog");
        let script = find_optimized_asset(&catalog, OLD_SCRIPT)
            .expect("catalog")
            .expect("listed");
        assert_eq!(script.size, setup.wanted[1].1.len() as u64, "resized");
        let region = find_optimized_asset(&catalog, REGION)
            .expect("catalog")
            .expect("listed");
        assert_eq!(region.size, setup.wanted[2].1.len() as u64);
    }

    #[test]
    fn a_changed_game_file_stops_the_build() {
        let setup = setup();
        fill_cache(&setup.recipe, &setup.source, &setup.cache, &mut |_, _| ()).expect("fill");
        pak(
            &setup.game,
            "assets/levels/world.pak",
            &[(REGION, b"a newer region")],
        );
        let out = setup.game.join("assets").join(&setup.recipe.pak);
        let error = build(
            &setup.recipe,
            &setup.game,
            &setup.cache,
            &out,
            &mut |_, _| (),
        )
        .expect_err("refused");
        assert!(matches!(error, SeasonalError::Mismatch(_)), "{error}");
        assert!(!out.exists());
    }

    #[test]
    fn names_are_checked() {
        assert!(event_pak_name("zz-projectnp-eventwinter.pak"));
        assert!(!event_pak_name("zz-projectnp-.pak"));
        assert!(!event_pak_name("undying-patch.pak"));
        assert!(!event_pak_name("zz-projectnp-../x.pak"));
        assert!(schedule_id("EventWinter"));
        assert!(!schedule_id("Event Winter"));
        assert!(relative_path("assets/levels/a.pak"));
        assert!(!relative_path("/assets/a.pak"));
        assert!(!relative_path("assets/../a.pak"));
        assert!(!relative_path("assets\\a.pak"));
    }
}
