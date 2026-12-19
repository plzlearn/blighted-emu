// SPDX-License-Identifier: GPL-3.0-or-later
//! The signed bundle: an envelope with the manifest JSON (base64) and an Ed25519 signature over
//! [`SIGNING_CONTEXT`] followed by those exact bytes.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ring::signature::{ED25519, Ed25519KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};

use crate::PATCH_PAK_NAME;

/// The envelope format name.
pub const BUNDLE_FORMAT: &str = "projectnp-client-patch/1";
/// Signed before the manifest bytes, so the signature cannot be reused for anything else.
const SIGNING_CONTEXT: &[u8] = b"projectnp-client-patch/1\n";
/// Largest bundle accepted. A texture is about 1.8 times its size in a bundle (base64 in the
/// manifest, which is base64 again in the envelope).
pub const MAX_BUNDLE_BYTES: usize = 8 << 20;
/// Size of an Ed25519 public key.
pub const PUBLIC_KEY_LEN: usize = 32;
const SIGNATURE_LEN: usize = 64;
const MAX_FILES: usize = 64;
const MAX_EDITS: usize = 256;
const MAX_TITLE_CHARS: usize = 200;
const MAX_BUILD_CHARS: usize = 64;
const MAX_KEY_CHARS: usize = 200;
const MAX_TEXT_CHARS: usize = 2000;
const MAX_NAME_CHARS: usize = 200;
const MAX_ENTRY_CHARS: usize = 260;
/// Largest source entry an edit may name.
pub(crate) const MAX_SOURCE_BYTES: u64 = 64 << 20;
const MAX_CODE_LINES: usize = 2000;
const MAX_CODE_LINE_CHARS: usize = 200;
const MIN_STACK: u8 = 2;
const MAX_STACK: u8 = 250;
const SHA256_HEX_LEN: usize = 64;
const MAX_ID_HEX: usize = 16;

/// Entry endings each edit kind may touch.
const LOC_ENDINGS: [&str; 1] = [".loc.xml"];
const CANVAS_ENDINGS: [&str; 2] = [".dynamicuicanvas", ".uicanvas"];
const LUA_ENDINGS: [&str; 1] = [".luac"];
const DATASHEET_ENDINGS: [&str; 1] = [nw_formats::datasheet::DATASHEET_EXTENSION];
/// Most cells one datasheet row edit sets (the widest retail sheets have a few hundred columns).
const MAX_ROW_CELLS: usize = 512;

/// What the server serves and the launcher reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    /// [`BUNDLE_FORMAT`].
    pub format: String,
    /// The manifest JSON, base64.
    pub manifest: String,
    /// Ed25519 signature, base64.
    pub signature: String,
}

/// The instructions of one bundle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Grows with every bundle; an older bundle is never applied over a newer one.
    pub serial: u64,
    /// Short owner note, for logs.
    pub title: String,
    /// The client build the hashes were taken from, for logs.
    pub client_build: String,
    /// One entry per changed pak entry; empty (with no [`Self::new_files`]) removes the override
    /// pak.
    pub files: Vec<FilePatch>,
    /// ProjectNP: our own files, carried in the bundle (compiled Lua of our own, our own text).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub new_files: Vec<NewFile>,
}

/// One file of our own, written to the override pak as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewFile {
    /// The entry path in the override pak.
    pub path: String,
    /// The bytes, base64.
    pub data: String,
    /// SHA-256 of the bytes, lower-case hex.
    pub sha256: String,
}

/// File types a [`NewFile`] may have: compiled Lua 5.1 in the client's layout (checked by
/// [`crate::lua::parse`]), localization text and DDS textures (checked by [`check_dds`]).
const NEW_FILE_ENDINGS: [&str; 3] = [".luac", ".loc.xml", ".dds"];

/// `DDS ` and the size of the header after it.
const DDS_MAGIC: &[u8; 4] = b"DDS ";
const DDS_HEADER_LEN: usize = 124;
/// The largest side of a texture.
const MAX_DDS_SIDE: u32 = 16384;

/// Whether `bytes` start as a DDS texture: the magic, the header size, a width and a height,
/// and more bytes than the header. A new file has its own path, so it never stands in for one of
/// the game's split textures (`.dds.1` and so on are not allowed).
fn check_dds(bytes: &[u8]) -> Result<(), String> {
    let word = |at: usize| {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    if bytes.get(..4) != Some(DDS_MAGIC.as_slice()) {
        return Err("no DDS magic".into());
    }
    if word(4) != Some(DDS_HEADER_LEN as u32) {
        return Err("not a DDS header".into());
    }
    let (Some(height), Some(width)) = (word(12), word(16)) else {
        return Err("DDS header cut off".into());
    };
    if !(1..=MAX_DDS_SIDE).contains(&width) || !(1..=MAX_DDS_SIDE).contains(&height) {
        return Err(format!("texture size {width} x {height} is not allowed"));
    }
    if bytes.len() <= DDS_MAGIC.len() + DDS_HEADER_LEN {
        return Err("no texture data".into());
    }
    Ok(())
}

impl NewFile {
    /// A new file of `bytes` at `path`.
    pub fn new(path: &str, bytes: &[u8]) -> Self {
        Self {
            path: path.to_owned(),
            data: BASE64.encode(bytes),
            sha256: sha256_hex(bytes),
        }
    }

    /// The bytes, checked against [`Self::sha256`].
    pub fn bytes(&self) -> Result<Vec<u8>, String> {
        let bytes = BASE64
            .decode(self.data.as_bytes())
            .map_err(|_| "data is not base64".to_owned())?;
        if sha256_hex(&bytes) != self.sha256 {
            return Err("data does not match its sha256".into());
        }
        Ok(bytes)
    }

    fn validate(&self) -> Result<(), BundleError> {
        let refuse = |reason: String| Err(BundleError::Refused(format!("{}: {reason}", self.path)));
        if !valid_entry(&self.path) {
            return refuse("path is not allowed".into());
        }
        let lower = self.path.to_ascii_lowercase();
        if !NEW_FILE_ENDINGS
            .iter()
            .any(|ending| lower.ends_with(ending))
        {
            return refuse("this file type may not be a new file".into());
        }
        let bytes = match self.bytes() {
            Ok(bytes) => bytes,
            Err(reason) => return refuse(reason),
        };
        if bytes.is_empty() {
            return refuse("empty file".into());
        }
        if lower.ends_with(".luac")
            && let Err(error) = crate::lua::parse(&bytes)
        {
            return refuse(format!("not a script: {error}"));
        }
        if lower.ends_with(".loc.xml") && nw_formats::loc::parse_loc_xml(&bytes).is_err() {
            return refuse("not a localization file".into());
        }
        if lower.ends_with(".dds")
            && let Err(error) = check_dds(&bytes)
        {
            return refuse(format!("not a texture: {error}"));
        }
        Ok(())
    }
}

/// The edits of one pak entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilePatch {
    /// The game's pak, a file name in the assets folder, for example `DataStrm-part3.pak`.
    pub pak: String,
    /// The entry path inside that pak.
    pub entry: String,
    /// SHA-256 of the entry as shipped (decoded), lower-case hex.
    pub sha256: String,
    /// Size of the entry as shipped (decoded).
    pub size: u64,
    /// Applied in order. May be empty only for a copy ([`Self::copy_to`]).
    #[serde(default)]
    pub edits: Vec<Edit>,
    /// ProjectNP: a new file. The edited entry is written to the override pak under this path
    /// instead of [`Self::entry`], which stays as shipped. The new file is made on the player's
    /// machine from their own copy of `entry`; no game file is in the bundle. Same file type as
    /// `entry`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_to: Option<String>,
}

impl FilePatch {
    /// The path the result is written to in the override pak: [`Self::copy_to`], else
    /// [`Self::entry`].
    pub fn output_path(&self) -> &str {
        self.copy_to.as_deref().unwrap_or(&self.entry)
    }
}

/// The file type of an entry path for [`FilePatch::copy_to`]: everything after the first `.`
/// of its last part, lower-case (`.loc.xml`, `.dynamicuicanvas`).
fn file_type(path: &str) -> Option<String> {
    let name = path.rsplit('/').next()?;
    name.find('.').map(|at| name[at..].to_ascii_lowercase())
}

/// One canvas element: its entity id and name; both must match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElementRef {
    /// Entity id, `0x` and hex.
    pub id: String,
    /// Entity name.
    pub name: String,
}

impl ElementRef {
    /// The entity id as a number.
    pub fn id_value(&self) -> Option<u64> {
        let digits = self.id.strip_prefix("0x")?;
        if digits.is_empty() || digits.len() > MAX_ID_HEX {
            return None;
        }
        u64::from_str_radix(digits, 16).ok()
    }
}

/// The allowed instruction kinds. Anything else fails to parse, so the bundle is refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Edit {
    /// Sets the text of one key of a `.loc.xml` file.
    LocText {
        /// The key.
        key: String,
        /// The text as shipped.
        original: String,
        /// Our text.
        text: String,
    },
    /// Sets the enabled flag of one canvas element.
    CanvasEnabled {
        /// The element.
        element: ElementRef,
        /// Enabled when the canvas loads.
        enabled: bool,
    },
    /// Sets the four offsets (left, top, right, bottom) of one canvas element.
    CanvasOffsets {
        /// The element.
        element: ElementRef,
        /// Left, top, right, bottom.
        offsets: [f32; 4],
    },
    /// Moves one canvas element from its parent to another parent.
    CanvasReparent {
        /// The element.
        element: ElementRef,
        /// Its parent as shipped.
        from: ElementRef,
        /// The new parent.
        to: ElementRef,
        /// Position among the new parent's children.
        index: u32,
    },
    /// Replaces one function of a compiled Lua script with our own code.
    LuaFunction {
        /// `main`, `main/20`, `main/20/3`: the function's place in the script.
        function: String,
        /// SHA-256 of the function as shipped (serialized, with its nested functions).
        sha256: String,
        /// Registers the new code uses.
        max_stack: u8,
        /// Our code, one instruction per line ([`crate::lua::assemble`]).
        code: Vec<String>,
    },
    /// Appends one row to a `.datasheet` ([`crate::datasheet_rows`]). Rows of one file are
    /// appended in edit order, so a row's number (which an NPC variant's state carries) is the
    /// same wherever the same edits are applied.
    DatasheetRow {
        /// The column that names rows (`VariantID`, `NPCId`, `ShopId`).
        key_column: String,
        /// The new row's name in that column; no row of the sheet may have it yet.
        key: String,
        /// The row whose cells the new row starts from (by its name in `key_column`); none
        /// starts from empty cells.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
        /// Cells set on the new row, by column name.
        cells: std::collections::BTreeMap<String, String>,
    },
}

impl Edit {
    fn endings(&self) -> &'static [&'static str] {
        match self {
            Edit::LocText { .. } => &LOC_ENDINGS,
            Edit::CanvasEnabled { .. }
            | Edit::CanvasOffsets { .. }
            | Edit::CanvasReparent { .. } => &CANVAS_ENDINGS,
            Edit::LuaFunction { .. } => &LUA_ENDINGS,
            Edit::DatasheetRow { .. } => &DATASHEET_ENDINGS,
        }
    }
}

/// Why a bundle is refused.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    /// Larger than [`MAX_BUNDLE_BYTES`].
    #[error("bundle is {0} bytes, above the limit")]
    TooLarge(usize),
    /// Not an envelope of this format.
    #[error("bundle is not a {BUNDLE_FORMAT} envelope: {0}")]
    Envelope(String),
    /// The signature does not verify with the built-in key.
    #[error("bundle signature does not verify")]
    BadSignature,
    /// The manifest is not valid JSON of the allowed kinds.
    #[error("bundle manifest is invalid: {0}")]
    Manifest(String),
    /// A value breaks a rule.
    #[error("bundle manifest is refused: {0}")]
    Refused(String),
    /// A signing key cannot be read.
    #[error("signing key is invalid")]
    BadKey,
}

/// Lower-case hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

/// Reads a public key written as 64 hex digits.
pub fn parse_public_key(text: &str) -> Option<[u8; PUBLIC_KEY_LEN]> {
    let bytes = hex::decode(text.trim()).ok()?;
    bytes.try_into().ok()
}

/// Checks the envelope, the signature and every rule, and returns the manifest.
pub fn open_bundle(
    bytes: &[u8],
    public_key: &[u8; PUBLIC_KEY_LEN],
) -> Result<Manifest, BundleError> {
    if bytes.len() > MAX_BUNDLE_BYTES {
        return Err(BundleError::TooLarge(bytes.len()));
    }
    let envelope: Envelope =
        serde_json::from_slice(bytes).map_err(|error| BundleError::Envelope(error.to_string()))?;
    if envelope.format != BUNDLE_FORMAT {
        return Err(BundleError::Envelope(format!(
            "format `{}`",
            envelope.format
        )));
    }
    let manifest_bytes = BASE64
        .decode(envelope.manifest.as_bytes())
        .map_err(|error| BundleError::Envelope(error.to_string()))?;
    let signature = BASE64
        .decode(envelope.signature.as_bytes())
        .map_err(|error| BundleError::Envelope(error.to_string()))?;
    if signature.len() != SIGNATURE_LEN {
        return Err(BundleError::BadSignature);
    }
    let mut signed = SIGNING_CONTEXT.to_vec();
    signed.extend_from_slice(&manifest_bytes);
    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(&signed, &signature)
        .map_err(|_| BundleError::BadSignature)?;
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|error| BundleError::Manifest(error.to_string()))?;
    manifest.validate()?;
    Ok(manifest)
}

/// Signs `manifest` with an Ed25519 key in PKCS#8 form and returns the envelope JSON.
pub fn seal(manifest: &Manifest, pkcs8: &[u8]) -> Result<Vec<u8>, BundleError> {
    manifest.validate()?;
    let key = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| BundleError::BadKey)?;
    let manifest_bytes =
        serde_json::to_vec(manifest).map_err(|error| BundleError::Manifest(error.to_string()))?;
    let mut signed = SIGNING_CONTEXT.to_vec();
    signed.extend_from_slice(&manifest_bytes);
    let envelope = Envelope {
        format: BUNDLE_FORMAT.to_owned(),
        manifest: BASE64.encode(&manifest_bytes),
        signature: BASE64.encode(key.sign(&signed).as_ref()),
    };
    let mut out = serde_json::to_vec_pretty(&envelope)
        .map_err(|error| BundleError::Manifest(error.to_string()))?;
    out.push(b'\n');
    Ok(out)
}

impl Manifest {
    /// Checks every rule a bundle must keep.
    pub fn validate(&self) -> Result<(), BundleError> {
        let refuse = |reason: String| Err(BundleError::Refused(reason));
        if self.serial == 0 {
            return refuse("serial must be 1 or more".into());
        }
        if !plain_text(&self.title, MAX_TITLE_CHARS, false)
            || !plain_text(&self.client_build, MAX_BUILD_CHARS, false)
        {
            return refuse("title or client_build is too long or has control characters".into());
        }
        if self.files.len() + self.new_files.len() > MAX_FILES {
            return refuse(format!(
                "{} files, above {MAX_FILES}",
                self.files.len() + self.new_files.len()
            ));
        }
        // The launcher writes the catalogs itself (for the new paths), never from a bundle.
        let catalogs = [
            nw_formats::asset_catalog::ASSET_CATALOG_ENTRY,
            nw_formats::optimized_catalog::OPTIMIZED_CATALOG_ENTRY,
        ];
        let outputs = self.files.iter().map(FilePatch::output_path);
        if outputs
            .chain(self.new_files.iter().map(|file| file.path.as_str()))
            .any(|path| catalogs.iter().any(|c| path.eq_ignore_ascii_case(c)))
        {
            return refuse("the launcher writes the asset catalog itself".into());
        }
        let mut entries = std::collections::BTreeSet::new();
        for file in &self.files {
            if !entries.insert(file.output_path().to_ascii_lowercase()) {
                return refuse(format!("entry `{}` appears twice", file.output_path()));
            }
            file.validate()?;
        }
        for file in &self.new_files {
            if !entries.insert(file.path.to_ascii_lowercase()) {
                return refuse(format!("entry `{}` appears twice", file.path));
            }
            file.validate()?;
        }
        Ok(())
    }
}

impl FilePatch {
    fn validate(&self) -> Result<(), BundleError> {
        let refuse =
            |reason: String| Err(BundleError::Refused(format!("{}: {reason}", self.entry)));
        if !valid_pak_name(&self.pak) {
            return refuse(format!("pak name `{}` is not allowed", self.pak));
        }
        if !valid_entry(&self.entry) {
            return refuse("entry path is not allowed".into());
        }
        if !is_sha256_hex(&self.sha256) || self.size == 0 || self.size > MAX_SOURCE_BYTES {
            return refuse("bad sha256 or size".into());
        }
        if let Some(copy_to) = &self.copy_to {
            if !valid_entry(copy_to) {
                return refuse(format!("copy_to `{copy_to}` is not allowed"));
            }
            if copy_to.eq_ignore_ascii_case(&self.entry) {
                return refuse("copy_to is the entry itself".into());
            }
            if file_type(copy_to).is_none() || file_type(copy_to) != file_type(&self.entry) {
                return refuse(format!("copy_to `{copy_to}` is not the entry's file type"));
            }
        }
        let min_edits = usize::from(self.copy_to.is_none());
        if self.edits.len() < min_edits || self.edits.len() > MAX_EDITS {
            return refuse(format!(
                "{} edits; {min_edits} to {MAX_EDITS} allowed",
                self.edits.len()
            ));
        }
        let lower = self.entry.to_ascii_lowercase();
        for edit in &self.edits {
            if !edit.endings().iter().any(|ending| lower.ends_with(ending)) {
                return refuse("an edit kind does not fit this file type".into());
            }
            if let Err(reason) = validate_edit(edit) {
                return refuse(reason);
            }
        }
        Ok(())
    }
}

fn validate_edit(edit: &Edit) -> Result<(), String> {
    match edit {
        Edit::LocText {
            key,
            original,
            text,
        } => {
            let key_ok = !key.is_empty()
                && key.len() <= MAX_KEY_CHARS
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
            if !key_ok {
                return Err(format!("loc key `{key}` is not allowed"));
            }
            if !plain_text(text, MAX_TEXT_CHARS, true)
                || !plain_text(original, MAX_TEXT_CHARS, true)
            {
                return Err(format!(
                    "text of `{key}` is too long or has control characters"
                ));
            }
        }
        Edit::CanvasEnabled { element, .. } => element_ok(element)?,
        Edit::CanvasOffsets { element, offsets } => {
            element_ok(element)?;
            if offsets.iter().any(|value| !value.is_finite()) {
                return Err("offsets must be finite".into());
            }
        }
        Edit::CanvasReparent {
            element, from, to, ..
        } => {
            element_ok(element)?;
            element_ok(from)?;
            element_ok(to)?;
            if element.id == to.id || from.id == to.id || element.id == from.id {
                return Err("reparent names the same element twice".into());
            }
        }
        Edit::LuaFunction {
            function,
            sha256,
            max_stack,
            code,
        } => {
            if crate::lua::function_path(function).is_none() {
                return Err(format!("function `{function}` is not a function path"));
            }
            if !is_sha256_hex(sha256) {
                return Err("bad function sha256".into());
            }
            if !(MIN_STACK..=MAX_STACK).contains(max_stack) {
                return Err("max_stack out of range".into());
            }
            if code.is_empty()
                || code.len() > MAX_CODE_LINES
                || code
                    .iter()
                    .any(|line| !plain_text(line, MAX_CODE_LINE_CHARS, false))
            {
                return Err("code is empty, too long or has control characters".into());
            }
        }
        Edit::DatasheetRow {
            key_column,
            key,
            base,
            cells,
        } => {
            let name_ok = |name: &str| !name.is_empty() && plain_text(name, MAX_NAME_CHARS, false);
            if !name_ok(key_column)
                || !name_ok(key)
                || base.as_deref().is_some_and(|base| !name_ok(base))
            {
                return Err("datasheet row: key column, key or base is not allowed".into());
            }
            if cells.len() > MAX_ROW_CELLS {
                return Err(format!(
                    "datasheet row `{key}`: more than {MAX_ROW_CELLS} cells"
                ));
            }
            if cells
                .iter()
                .any(|(column, text)| !name_ok(column) || !plain_text(text, MAX_TEXT_CHARS, false))
            {
                return Err(format!(
                    "datasheet row `{key}`: a cell's column or text is not allowed"
                ));
            }
        }
    }
    Ok(())
}

fn element_ok(element: &ElementRef) -> Result<(), String> {
    if element.id_value().is_none() || !plain_text(&element.name, MAX_NAME_CHARS, false) {
        return Err(format!(
            "element `{}` / `{}` is not allowed",
            element.id, element.name
        ));
    }
    Ok(())
}

/// Text of at most `max` characters with no control characters (new lines and tabs allowed
/// when `multi_line`).
fn plain_text(text: &str, max: usize, multi_line: bool) -> bool {
    text.chars().count() <= max
        && text
            .chars()
            .all(|c| !c.is_control() || (multi_line && (c == '\n' || c == '\t')))
}

fn is_sha256_hex(text: &str) -> bool {
    text.len() == SHA256_HEX_LEN
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A plain file name ending in `.pak`, not our own override pak.
pub(crate) fn valid_pak_name(name: &str) -> bool {
    name.len() <= MAX_NAME_CHARS
        && name.to_ascii_lowercase().ends_with(".pak")
        && !name.eq_ignore_ascii_case(PATCH_PAK_NAME)
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// A relative entry path: `/`-separated, no empty, `.` or `..` part, plain characters.
pub(crate) fn valid_entry(entry: &str) -> bool {
    entry.len() <= MAX_ENTRY_CHARS
        && !entry.starts_with('/')
        && entry.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.starts_with(' ')
                && !part.ends_with(' ')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._- ".contains(&b))
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::KeyPair;

    /// A fresh throw-away key pair: PKCS#8 and public key.
    pub(crate) fn test_key() -> (Vec<u8>, [u8; PUBLIC_KEY_LEN]) {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).expect("key");
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("pair");
        let public: [u8; PUBLIC_KEY_LEN] = pair.public_key().as_ref().try_into().expect("32 bytes");
        (pkcs8.as_ref().to_vec(), public)
    }

    pub(crate) fn loc_manifest(serial: u64) -> Manifest {
        Manifest {
            serial,
            title: "test".into(),
            client_build: "test".into(),
            files: vec![FilePatch {
                pak: "Data.pak".into(),
                entry: "localization/en-us/text.loc.xml".into(),
                sha256: "0".repeat(64),
                size: 10,
                edits: vec![Edit::LocText {
                    key: "ui_a".into(),
                    original: "A".into(),
                    text: "Layers".into(),
                }],
                copy_to: None,
            }],
            new_files: Vec::new(),
        }
    }

    #[test]
    fn a_sealed_bundle_opens_with_its_key_only() {
        let (pkcs8, public) = test_key();
        let (_, other) = test_key();
        let bundle = seal(&loc_manifest(3), &pkcs8).expect("sealed");
        assert_eq!(
            open_bundle(&bundle, &public).expect("opens"),
            loc_manifest(3)
        );
        assert!(matches!(
            open_bundle(&bundle, &other),
            Err(BundleError::BadSignature)
        ));
    }

    #[test]
    fn a_changed_manifest_or_signature_is_refused() {
        let (pkcs8, public) = test_key();
        let bundle = seal(&loc_manifest(3), &pkcs8).expect("sealed");
        let mut envelope: Envelope = serde_json::from_slice(&bundle).expect("json");
        let mut forged = loc_manifest(4);
        forged.files.clear();
        envelope.manifest = BASE64.encode(serde_json::to_vec(&forged).expect("json"));
        let forged_bytes = serde_json::to_vec(&envelope).expect("json");
        assert!(matches!(
            open_bundle(&forged_bytes, &public),
            Err(BundleError::BadSignature)
        ));
        let mut cut: Envelope = serde_json::from_slice(&bundle).expect("json");
        cut.signature = BASE64.encode([0u8; 10]);
        assert!(matches!(
            open_bundle(&serde_json::to_vec(&cut).expect("json"), &public),
            Err(BundleError::BadSignature)
        ));
        let unsigned = br#"{"format":"projectnp-client-patch/1","manifest":"e30=","signature":""}"#;
        assert!(open_bundle(unsigned, &public).is_err());
        assert!(open_bundle(b"not json", &public).is_err());
        assert!(matches!(
            open_bundle(&vec![b' '; MAX_BUNDLE_BYTES + 1], &public),
            Err(BundleError::TooLarge(_))
        ));
    }

    /// A DDS header of `width` x `height` and `data` bytes of texture.
    fn dds(width: u32, height: u32, data: usize) -> Vec<u8> {
        let mut bytes = DDS_MAGIC.to_vec();
        bytes.extend_from_slice(&(DDS_HEADER_LEN as u32).to_le_bytes());
        bytes.extend_from_slice(&0x1007u32.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.resize(DDS_MAGIC.len() + DDS_HEADER_LEN + data, 0);
        bytes
    }

    #[test]
    fn a_new_texture_must_be_a_dds() {
        let manifest = |path: &str, bytes: &[u8]| Manifest {
            serial: 1,
            title: "test".into(),
            client_build: "test".into(),
            files: Vec::new(),
            new_files: vec![NewFile::new(path, bytes)],
        };
        let texture = dds(8, 4, 32);
        assert!(
            manifest("lyshineui/projectnp/logo.dds", &texture)
                .validate()
                .is_ok()
        );
        assert!(
            manifest("lyshineui/projectnp/Logo.DDS", &texture)
                .validate()
                .is_ok()
        );
        for bad in [
            b"PNG!".to_vec(),
            dds(8, 4, 0),
            dds(0, 4, 32),
            dds(MAX_DDS_SIDE + 1, 4, 32),
            texture[..12].to_vec(),
        ] {
            assert!(
                manifest("lyshineui/projectnp/logo.dds", &bad)
                    .validate()
                    .is_err(),
                "{bad:?}"
            );
        }
        assert!(
            manifest("lyshineui/projectnp/logo.dds.1", &texture)
                .validate()
                .is_err()
        );
        assert!(
            manifest("lyshineui/projectnp/logo.png", &texture)
                .validate()
                .is_err()
        );
    }

    /// A signed manifest with an unknown kind or field is still refused.
    #[test]
    fn unknown_kinds_and_fields_are_refused_even_when_signed() {
        let (pkcs8, public) = test_key();
        let sign = |json: &str| {
            let pair = Ed25519KeyPair::from_pkcs8(&pkcs8).expect("pair");
            let mut signed = SIGNING_CONTEXT.to_vec();
            signed.extend_from_slice(json.as_bytes());
            serde_json::to_vec(&Envelope {
                format: BUNDLE_FORMAT.into(),
                manifest: BASE64.encode(json),
                signature: BASE64.encode(pair.sign(&signed).as_ref()),
            })
            .expect("json")
        };
        let file = |edit: &str| {
            format!(
                r#"{{"serial":1,"title":"t","client_build":"b","files":[{{"pak":"Data.pak","entry":"a/b.luac","sha256":"{}","size":1,"edits":[{edit}]}}]}}"#,
                "0".repeat(64)
            )
        };
        let write_file = file(r#"{"kind":"write_file","path":"x.exe","bytes":"AA=="}"#);
        assert!(matches!(
            open_bundle(&sign(&write_file), &public),
            Err(BundleError::Manifest(_))
        ));
        let extra = file(
            r#"{"kind":"canvas_enabled","element":{"id":"0x1","name":"a"},"enabled":true,"path":"x"}"#,
        );
        assert!(matches!(
            open_bundle(&sign(&extra), &public),
            Err(BundleError::Manifest(_))
        ));
        // A canvas edit on a Lua file: the kind does not fit the file type.
        let wrong_type =
            file(r#"{"kind":"canvas_enabled","element":{"id":"0x1","name":"a"},"enabled":true}"#);
        assert!(matches!(
            open_bundle(&sign(&wrong_type), &public),
            Err(BundleError::Refused(_))
        ));
    }

    #[test]
    fn paths_outside_the_assets_folder_are_refused() {
        for pak in [
            "../x.pak",
            "a/b.pak",
            "x.exe",
            "undying-patch.pak",
            ".pak",
            "C:x.pak",
        ] {
            assert!(!valid_pak_name(pak), "{pak}");
        }
        assert!(valid_pak_name("DataStrm-part3.pak"));
        for entry in [
            "../a.luac",
            "/a.luac",
            "a//b.luac",
            "a\\b.luac",
            "a/./b.luac",
            "a/:b",
        ] {
            assert!(!valid_entry(entry), "{entry}");
        }
        assert!(valid_entry("lyshineui/main menu/landingscreenv2.luac"));
        let mut manifest = loc_manifest(1);
        manifest.files[0].pak = "../../evil.pak".into();
        assert!(manifest.validate().is_err());
        let mut twice = loc_manifest(1);
        twice.files.push(twice.files[0].clone());
        assert!(twice.validate().is_err());
        assert!(loc_manifest(0).validate().is_err(), "serial 0");
    }

    #[test]
    fn datasheet_rows_fit_datasheets_only_and_keep_plain_names() {
        let row = |key: &str, cells: &[(&str, &str)]| Edit::DatasheetRow {
            key_column: "ShopId".into(),
            key: key.into(),
            base: Some("CatacombsShop".into()),
            cells: cells
                .iter()
                .map(|(column, text)| ((*column).to_owned(), (*text).to_owned()))
                .collect(),
        };
        let with = |entry: &str, edit: Edit| {
            let mut manifest = loc_manifest(1);
            manifest.files[0].entry = entry.into();
            manifest.files[0].edits = vec![edit];
            manifest.validate()
        };
        let sheet = "sharedassets/springboardentitites/datatables/javelindata_shopdata.datasheet";
        assert!(
            with(
                sheet,
                row("ProjectNP_Curios", &[("ShopName", "Curiosities")])
            )
            .is_ok()
        );
        assert!(
            with("lyshineui/shop/shop.luac", row("A", &[])).is_err(),
            "a script"
        );
        assert!(with(sheet, row("", &[])).is_err(), "an empty key");
        assert!(with(sheet, row("A", &[("ShopName", "two\nlines")])).is_err());
        let wide: Vec<(String, String)> = (0..=MAX_ROW_CELLS)
            .map(|n| (format!("C{n}"), String::new()))
            .collect();
        let wide: Vec<(&str, &str)> = wide.iter().map(|(c, t)| (c.as_str(), t.as_str())).collect();
        assert!(with(sheet, row("A", &wide)).is_err(), "too many cells");
    }

    #[test]
    fn public_keys_and_element_ids_parse() {
        assert_eq!(parse_public_key(&"ab".repeat(32)), Some([0xab; 32]));
        assert_eq!(parse_public_key("abcd"), None);
        let element = |id: &str| ElementRef {
            id: id.into(),
            name: "x".into(),
        };
        assert_eq!(
            element("0x2c4d49782723ba25").id_value(),
            Some(0x2c4d_4978_2723_ba25)
        );
        assert_eq!(element("2c4d").id_value(), None);
        assert_eq!(element("0x").id_value(), None);
        assert_eq!(element("0x11112222333344445").id_value(), None);
    }
}
