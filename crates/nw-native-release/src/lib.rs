// SPDX-License-Identifier: AGPL-3.0-or-later
//! The release of ProjectNP's native client extension (`native/README.md`), as the launcher
//! installs it for players (`docs/launcher.md`, "Native extension"):
//!
//! - [`Release`]: which library, of which version, for which game build, with its SHA-256. The
//!   owner seals it ([`seal_release`]) with a key that never leaves the owner's PC: the library
//!   runs as native code in every player's game, so the internet-facing server must not be able
//!   to sign one. The server only hosts the envelope and the library file.
//! - [`loader_edits`]: the two edits of the game's patched copy that make it load the library
//!   at start: one call at the entry point goes to a small stub in padding, which loads
//!   [`LIBRARY_NAME`] from the game's own folder and then makes the call it replaced.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ring::digest::{SHA256, digest};
use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};

/// The library's file name next to the game.
pub const LIBRARY_NAME: &str = "projectnp_native.dll";
/// The release envelope's file name in the server's launcher update folder.
pub const RELEASE_FILE: &str = "native.json";
/// The envelope format.
pub const RELEASE_FORMAT: &str = "projectnp-native-release/1";
/// What a signature covers, before the release's JSON.
const SIGNING_CONTEXT: &[u8] = b"projectnp-native-release/1\n";
/// The largest envelope taken.
pub const MAX_RELEASE_BYTES: usize = 64 << 10;
/// The largest library taken.
pub const MAX_LIBRARY_BYTES: usize = 32 << 20;
/// An Ed25519 public key's length.
pub const PUBLIC_KEY_LEN: usize = 32;
const SIGNATURE_LEN: usize = 64;
const SHA256_HEX_LEN: usize = 64;
const MAX_VERSION_CHARS: usize = 32;
const MAX_FILE_CHARS: usize = 64;

/// What went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseError {
    /// The envelope is too large or does not read.
    Envelope(String),
    /// The signature is not the key's.
    BadSignature,
    /// The release breaks a rule.
    Release(String),
    /// The signing key does not read.
    BadKey,
    /// The game file is not the one the edit knows.
    Game(String),
}

impl std::fmt::Display for ReleaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Envelope(why) => write!(f, "the release does not read: {why}"),
            Self::BadSignature => f.write_str("the release is not signed by the owner's key"),
            Self::Release(why) => write!(f, "the release breaks a rule: {why}"),
            Self::BadKey => f.write_str("the signing key does not read"),
            Self::Game(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for ReleaseError {}

/// One release of the library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    /// The library's version (`0.2.1`).
    pub version: String,
    /// The SHA-256 (hex) of the official `NewWorld.exe` it was made for; the library refuses
    /// any other build, and the launcher does not install it for one.
    pub game_sha256: String,
    /// The library's file name in the server's launcher update folder.
    pub file: String,
    /// The library's SHA-256 (hex).
    pub sha256: String,
    /// The library's length.
    pub bytes: u64,
}

impl Release {
    /// Checks the rules: a short plain version, a plain `.dll` file name, hex digests, a size
    /// within [`MAX_LIBRARY_BYTES`].
    ///
    /// # Errors
    ///
    /// [`ReleaseError::Release`] naming the broken rule.
    pub fn validate(&self) -> Result<(), ReleaseError> {
        let plain = |text: &str, most: usize| {
            !text.is_empty()
                && text.len() <= most
                && !text.starts_with('.')
                && text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        };
        let hex = |text: &str| {
            text.len() == SHA256_HEX_LEN
                && text
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, 'a'..='f'))
        };
        let broken = if !plain(&self.version, MAX_VERSION_CHARS) {
            "version"
        } else if !plain(&self.file, MAX_FILE_CHARS) || !self.file.ends_with(".dll") {
            "file"
        } else if !hex(&self.sha256) {
            "sha256"
        } else if !hex(&self.game_sha256) {
            "game_sha256"
        } else if self.bytes == 0 || self.bytes > MAX_LIBRARY_BYTES as u64 {
            "bytes"
        } else {
            return Ok(());
        };
        Err(ReleaseError::Release(broken.to_owned()))
    }

    /// Whether `library` is this release's file: its length and SHA-256.
    #[must_use]
    pub fn is_library(&self, library: &[u8]) -> bool {
        library.len() as u64 == self.bytes && sha256_hex(library) == self.sha256
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    format: String,
    release: String,
    signature: String,
}

/// The SHA-256 of `bytes`, in lower-case hex.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The 32 bytes of a public key given as 64 hex digits; `None` for anything else.
#[must_use]
pub fn parse_public_key(text: &str) -> Option<[u8; PUBLIC_KEY_LEN]> {
    let text = text.trim();
    if text.len() != 2 * PUBLIC_KEY_LEN {
        return None;
    }
    let mut key = [0; PUBLIC_KEY_LEN];
    for (index, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(2 * index..2 * index + 2)?, 16).ok()?;
    }
    Some(key)
}

/// Opens envelope `bytes`: checks the signature against `public_key` and the release's rules.
///
/// # Errors
///
/// [`ReleaseError`] when the envelope does not read, the signature is not the key's or the
/// release breaks a rule.
pub fn open_release(
    bytes: &[u8],
    public_key: &[u8; PUBLIC_KEY_LEN],
) -> Result<Release, ReleaseError> {
    if bytes.len() > MAX_RELEASE_BYTES {
        return Err(ReleaseError::Envelope("too large".to_owned()));
    }
    let envelope: Envelope =
        serde_json::from_slice(bytes).map_err(|error| ReleaseError::Envelope(error.to_string()))?;
    if envelope.format != RELEASE_FORMAT {
        return Err(ReleaseError::Envelope(format!(
            "format `{}`",
            envelope.format
        )));
    }
    let decode = |text: &str| {
        BASE64
            .decode(text.as_bytes())
            .map_err(|error| ReleaseError::Envelope(error.to_string()))
    };
    let (release_bytes, signature) = (decode(&envelope.release)?, decode(&envelope.signature)?);
    if signature.len() != SIGNATURE_LEN {
        return Err(ReleaseError::BadSignature);
    }
    let mut signed = SIGNING_CONTEXT.to_vec();
    signed.extend_from_slice(&release_bytes);
    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(&signed, &signature)
        .map_err(|_| ReleaseError::BadSignature)?;
    let release: Release = serde_json::from_slice(&release_bytes)
        .map_err(|error| ReleaseError::Release(error.to_string()))?;
    release.validate()?;
    Ok(release)
}

/// Signs `release` with an Ed25519 key in PKCS#8 form; the envelope JSON.
///
/// # Errors
///
/// [`ReleaseError`] when the release breaks a rule or the key does not read.
pub fn seal_release(release: &Release, pkcs8: &[u8]) -> Result<Vec<u8>, ReleaseError> {
    release.validate()?;
    let key = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| ReleaseError::BadKey)?;
    let release_bytes =
        serde_json::to_vec(release).map_err(|error| ReleaseError::Release(error.to_string()))?;
    let mut signed = SIGNING_CONTEXT.to_vec();
    signed.extend_from_slice(&release_bytes);
    let envelope = Envelope {
        format: RELEASE_FORMAT.to_owned(),
        release: BASE64.encode(&release_bytes),
        signature: BASE64.encode(key.sign(&signed).as_ref()),
    };
    let mut out = serde_json::to_vec_pretty(&envelope)
        .map_err(|error| ReleaseError::Release(error.to_string()))?;
    out.push(b'\n');
    Ok(out)
}

/// A new signing key: its PKCS#8 bytes and its public key.
///
/// # Errors
///
/// [`ReleaseError::BadKey`] when no key can be made.
pub fn new_key() -> Result<(Vec<u8>, [u8; PUBLIC_KEY_LEN]), ReleaseError> {
    let pkcs8 =
        Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| ReleaseError::BadKey)?;
    let public = public_key_of(pkcs8.as_ref())?;
    Ok((pkcs8.as_ref().to_vec(), public))
}

/// The public key of PKCS#8 key `pkcs8`.
///
/// # Errors
///
/// [`ReleaseError::BadKey`] when the key does not read.
pub fn public_key_of(pkcs8: &[u8]) -> Result<[u8; PUBLIC_KEY_LEN], ReleaseError> {
    let key = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| ReleaseError::BadKey)?;
    let mut public = [0; PUBLIC_KEY_LEN];
    public.copy_from_slice(key.public_key().as_ref());
    Ok(public)
}

/// `LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32`: never the current
/// folder or `PATH`.
const SEARCH_FLAGS: u32 = 0x200 | 0x800;
const LOADER: &[u8] = b"LoadLibraryExW\0";
const INT3: u8 = 0xCC;
/// The stub's code, then its file name in UTF-16 with the closing zero.
const STUB_CODE_LEN: usize = 34;
const STUB_LEN: usize = STUB_CODE_LEN + 2 * (LIBRARY_NAME.len() + 1);
/// The entry point: `sub rsp,28h; call <cookie>; add rsp,28h; jmp <start>`.
const ENTRY_HEAD: [u8; 5] = [0x48, 0x83, 0xEC, 0x28, 0xE8];
const ENTRY_TAIL: [u8; 5] = [0x48, 0x83, 0xC4, 0x28, 0xE9];
const ENTRY_CALL: usize = 4;
const CALL_LEN: usize = 5;

fn u32_at(data: &[u8], at: usize) -> Result<usize, ReleaseError> {
    let bytes = data
        .get(at..at + 4)
        .ok_or_else(|| ReleaseError::Game("the game file ends early".to_owned()))?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize)
}

fn u16_at(data: &[u8], at: usize) -> Result<usize, ReleaseError> {
    let bytes = data
        .get(at..at + 2)
        .ok_or_else(|| ReleaseError::Game("the game file ends early".to_owned()))?;
    Ok(usize::from(u16::from_le_bytes([bytes[0], bytes[1]])))
}

struct Section {
    address: usize,
    memory: usize,
    start: usize,
    size: usize,
    code: bool,
}

struct Image {
    entry: usize,
    imports: usize,
    sections: Vec<Section>,
}

impl Image {
    fn read(data: &[u8]) -> Result<Self, ReleaseError> {
        let header = u32_at(data, 0x3C)?;
        if data.get(header..header + 4) != Some(b"PE\0\0") {
            return Err(ReleaseError::Game("not a Windows program".to_owned()));
        }
        let count = u16_at(data, header + 6)?;
        let optional_len = u16_at(data, header + 20)?;
        let optional = header + 24;
        let entry = u32_at(data, optional + 16)?;
        let imports = u32_at(data, optional + 120)?;
        let mut sections = Vec::with_capacity(count);
        for index in 0..count {
            let at = optional + optional_len + 40 * index;
            sections.push(Section {
                memory: u32_at(data, at + 8)?,
                address: u32_at(data, at + 12)?,
                size: u32_at(data, at + 16)?,
                start: u32_at(data, at + 20)?,
                code: u32_at(data, at + 36)? & 0x2000_0000 != 0,
            });
        }
        Ok(Self {
            entry,
            imports,
            sections,
        })
    }

    fn offset(&self, address: usize) -> Result<usize, ReleaseError> {
        self.sections
            .iter()
            .find(|s| (s.address..s.address + s.size).contains(&address))
            .map(|s| address - s.address + s.start)
            .ok_or_else(|| ReleaseError::Game(format!("address {address:#x} is not in the file")))
    }

    /// Where the program keeps the address of the imported `name`.
    fn import(&self, data: &[u8], name: &[u8]) -> Result<usize, ReleaseError> {
        let mut descriptor = self.offset(self.imports)?;
        loop {
            let (names, library) = (u32_at(data, descriptor)?, u32_at(data, descriptor + 12)?);
            if library == 0 {
                return Err(ReleaseError::Game(
                    "the game does not import the library loader".to_owned(),
                ));
            }
            let first = u32_at(data, descriptor + 16)?;
            let names = self.offset(names)?;
            for index in 0.. {
                let (low, high) = (
                    u32_at(data, names + 8 * index)?,
                    u32_at(data, names + 8 * index + 4)?,
                );
                if low == 0 && high == 0 {
                    break;
                }
                if high == 0 {
                    let at = self.offset(low)? + 2;
                    if data.get(at..at + name.len()) == Some(name) {
                        return Ok(first + 8 * index);
                    }
                }
            }
            descriptor += 20;
        }
    }

    /// The address of padding for the stub: the last long run of `INT3` in code. The launcher's
    /// own caves use the first one.
    fn padding(&self, data: &[u8]) -> Result<usize, ReleaseError> {
        let mut found = None;
        for section in self.sections.iter().filter(|s| s.code) {
            let end = section.start + section.size.min(section.memory);
            let code = data
                .get(section.start..end)
                .ok_or_else(|| ReleaseError::Game("the game file ends early".to_owned()))?;
            let mut at = 0;
            while at < code.len() {
                if code[at] != INT3 {
                    at += 1;
                    continue;
                }
                let length = code[at..].iter().take_while(|b| **b == INT3).count();
                let start = (section.address + at).next_multiple_of(16);
                if section.address + at + length >= start + STUB_LEN {
                    found = Some(start);
                }
                at += length;
            }
        }
        found.ok_or_else(|| ReleaseError::Game("no padding for the loader".to_owned()))
    }
}

fn relative(next: usize, to: usize) -> [u8; 4] {
    // Both are addresses of one image, well within ±2 GiB of each other.
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    let offset = (to as i64 - next as i64) as i32;
    offset.to_le_bytes()
}

/// The stub at address `at`: loads the library, then goes on to `then`.
fn stub(at: usize, loader: usize, then: usize) -> Vec<u8> {
    let name_at = at + STUB_CODE_LEN;
    let mut code = vec![0x48, 0x83, 0xEC, 0x28]; // sub rsp, 28h
    code.extend([0x48, 0x8D, 0x0D]); // lea rcx, [name]
    code.extend(relative(at + 11, name_at));
    code.extend([0x31, 0xD2]); // xor edx, edx
    code.extend([0x41, 0xB8]); // mov r8d, flags
    code.extend(SEARCH_FLAGS.to_le_bytes());
    code.extend([0xFF, 0x15]); // call [loader]
    code.extend(relative(at + 25, loader));
    code.extend([0x48, 0x83, 0xC4, 0x28]); // add rsp, 28h
    code.push(0xE9); // jmp then
    code.extend(relative(at + STUB_CODE_LEN, then));
    for unit in LIBRARY_NAME.encode_utf16().chain([0]) {
        code.extend(unit.to_le_bytes());
    }
    code
}

/// The two edits that make a copy of the official program `official` load [`LIBRARY_NAME`]
/// at start, as file offset and bytes: the stub in padding, and the entry point's call to it.
///
/// # Errors
///
/// [`ReleaseError::Game`] when the program is not the build the edit knows.
pub fn loader_edits(official: &[u8]) -> Result<Vec<(usize, Vec<u8>)>, ReleaseError> {
    let image = Image::read(official)?;
    let entry = image.offset(image.entry)?;
    let code = official
        .get(entry..entry + 14)
        .ok_or_else(|| ReleaseError::Game("the game file ends early".to_owned()))?;
    if code[..5] != ENTRY_HEAD || code[9..] != ENTRY_TAIL {
        return Err(ReleaseError::Game(
            "the entry point is not the expected one: another game build?".to_owned(),
        ));
    }
    let next = image.entry + ENTRY_CALL + CALL_LEN;
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    let call = u32_at(official, entry + 5)? as u32 as i32;
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_wrap)]
    let cookie = (next as i64 + i64::from(call)) as usize;
    let at = image.padding(official)?;
    let loader = image.import(official, LOADER)?;
    Ok(vec![
        (image.offset(at)?, stub(at, loader, cookie)),
        (entry + 5, relative(next, at).to_vec()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release() -> Release {
        Release {
            version: "0.2.1".to_owned(),
            game_sha256: "a".repeat(64),
            file: "projectnp_native-0.2.1.dll".to_owned(),
            sha256: sha256_hex(b"library"),
            bytes: 7,
        }
    }

    #[test]
    fn a_sealed_release_opens_with_its_key_only() {
        let (pkcs8, public) = new_key().expect("key");
        let sealed = seal_release(&release(), &pkcs8).expect("sealed");
        assert_eq!(open_release(&sealed, &public), Ok(release()));
        assert!(release().is_library(b"library"));
        assert!(!release().is_library(b"librarx"));
        let (_, other) = new_key().expect("key");
        assert_eq!(
            open_release(&sealed, &other),
            Err(ReleaseError::BadSignature)
        );
        let mut text = String::from_utf8(sealed).expect("text");
        text = text.replace(RELEASE_FORMAT, "projectnp-native-release/9");
        assert!(matches!(
            open_release(text.as_bytes(), &public),
            Err(ReleaseError::Envelope(_))
        ));
    }

    #[test]
    fn a_changed_release_does_not_open() {
        let (pkcs8, public) = new_key().expect("key");
        let sealed = seal_release(&release(), &pkcs8).expect("sealed");
        let envelope: Envelope = serde_json::from_slice(&sealed).expect("envelope");
        let mut changed = release();
        changed.sha256 = sha256_hex(b"other");
        let forged = Envelope {
            release: BASE64.encode(serde_json::to_vec(&changed).expect("json")),
            ..envelope
        };
        let bytes = serde_json::to_vec(&forged).expect("json");
        assert_eq!(
            open_release(&bytes, &public),
            Err(ReleaseError::BadSignature)
        );
    }

    #[test]
    fn releases_keep_the_rules() {
        let (pkcs8, _) = new_key().expect("key");
        for (field, broken) in [
            (
                "version",
                Release {
                    version: "../x".to_owned(),
                    ..release()
                },
            ),
            (
                "file",
                Release {
                    file: "lib.exe".to_owned(),
                    ..release()
                },
            ),
            (
                "file",
                Release {
                    file: "a/b.dll".to_owned(),
                    ..release()
                },
            ),
            (
                "file",
                Release {
                    file: ".hidden.dll".to_owned(),
                    ..release()
                },
            ),
            (
                "sha256",
                Release {
                    sha256: "A".repeat(64),
                    ..release()
                },
            ),
            (
                "game_sha256",
                Release {
                    game_sha256: "a".repeat(63),
                    ..release()
                },
            ),
            (
                "bytes",
                Release {
                    bytes: 0,
                    ..release()
                },
            ),
            (
                "bytes",
                Release {
                    bytes: MAX_LIBRARY_BYTES as u64 + 1,
                    ..release()
                },
            ),
        ] {
            assert_eq!(
                seal_release(&broken, &pkcs8),
                Err(ReleaseError::Release(field.to_owned())),
                "{broken:?}"
            );
        }
    }

    #[test]
    fn public_keys_read_from_hex() {
        let (pkcs8, public) = new_key().expect("key");
        assert_eq!(public_key_of(&pkcs8), Ok(public));
        let hex: String = public.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(parse_public_key(&format!(" {hex}\n")), Some(public));
        assert_eq!(parse_public_key("12"), None);
        assert_eq!(parse_public_key(&"zz".repeat(32)), None);
    }

    #[test]
    fn the_stub_loads_the_library_and_goes_on() {
        let code = stub(0x1000, 0x5000, 0x3000);
        assert_eq!(code.len(), STUB_LEN);
        assert_eq!(&code[..4], &[0x48, 0x83, 0xEC, 0x28]);
        // lea rcx, [name]: the name follows the code.
        assert_eq!(&code[7..11], &relative(0x1000 + 11, 0x1000 + STUB_CODE_LEN));
        assert_eq!(&code[19..21], &[0xFF, 0x15]);
        assert_eq!(&code[21..25], &relative(0x1000 + 25, 0x5000));
        assert_eq!(code[29], 0xE9);
        assert_eq!(&code[30..34], &relative(0x1000 + 34, 0x3000));
        let name: Vec<u16> = code[STUB_CODE_LEN..]
            .chunks(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(String::from_utf16_lossy(&name), format!("{LIBRARY_NAME}\0"));
    }
}
