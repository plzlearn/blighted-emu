// SPDX-License-Identifier: AGPL-3.0-or-later
//! The native extension's owner tool: tests it in one game, and signs releases for the players'
//! launchers (`docs/launcher.md`, "Native extension").
//!
//! - `install|remove|status <Bin64 folder> [projectnp_native.dll]`: puts the library into the
//!   launcher's patched game copy for a test, and takes it out. `install` makes the loader edits
//!   of [`nw_native_release::loader_edits`] in `BlightedNewWorld.exe` and copies the library next
//!   to it. The file keeps its length and modified time, so the launcher's marker still matches
//!   and it does not build the copy again. `remove` puts back the bytes of the official
//!   `NewWorld.exe`, which is only read.
//! - `keygen <key file>`: a new release signing key (never on the server: the library runs as
//!   native code in every player's game). Prints the public key for the launcher.
//! - `public-key <key file>`: prints it again.
//! - `seal <key file> <library> <version> <NewWorld.exe> <out folder>`: writes
//!   `projectnp_native-<version>.dll` and the signed `native.json` into the out folder, ready to
//!   copy into the server's launcher update folder.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use nw_native_release::{
    LIBRARY_NAME, RELEASE_FILE, Release, loader_edits, new_key, public_key_of, seal_release,
    sha256_hex,
};

const OFFICIAL: &str = "NewWorld.exe";
const PATCHED: &str = "BlightedNewWorld.exe";

type Result<T> = std::result::Result<T, String>;

/// Whether the patched copy has every edit (`true`) or the official bytes (`false`).
fn installed(official: &[u8], patched: &[u8], edits: &[(usize, Vec<u8>)]) -> Result<bool> {
    if official.len() != patched.len() {
        return Err(format!("{PATCHED} is not a copy of this {OFFICIAL}"));
    }
    let same = |with: &dyn Fn(usize, &[u8]) -> bool| edits.iter().all(|(at, b)| with(*at, b));
    if same(&|at, bytes| patched[at..at + bytes.len()] == *bytes) {
        Ok(true)
    } else if same(&|at, bytes| patched[at..at + bytes.len()] == official[at..at + bytes.len()]) {
        Ok(false)
    } else {
        Err(format!(
            "{PATCHED} has other bytes where the edits go; start it once from the launcher"
        ))
    }
}

/// Writes `data` to `path` through a temporary file and gives it the modified time it had.
fn replace(path: &Path, data: &[u8]) -> Result<()> {
    let modified = fs::metadata(path)
        .and_then(|m| m.modified())
        .map_err(|e| e.to_string())?;
    let temporary = path.with_extension("native.tmp");
    let write = || -> std::io::Result<()> {
        let mut file = File::create(&temporary)?;
        file.write_all(data)?;
        file.set_modified(modified)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    };
    write().map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!(
            "cannot write {} (is the game running?): {error}",
            path.display()
        )
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The PKCS#8 bytes of key file `path` (base64 text).
fn read_key(path: &Path) -> Result<Vec<u8>> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    BASE64
        .decode(text.trim().as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn keygen(path: &Path) -> Result<String> {
    let (pkcs8, public) = new_key().map_err(|e| e.to_string())?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("{} (it is never overwritten): {e}", path.display()))?;
    writeln!(file, "{}", BASE64.encode(&pkcs8)).map_err(|e| e.to_string())?;
    Ok(format!(
        "key written to {}; keep a copy somewhere safe, never on the server\npublic key {}",
        path.display(),
        hex(&public)
    ))
}

fn seal(arguments: &[String]) -> Result<String> {
    let [key, library, version, game, out] = arguments else {
        return Err("usage: seal <key file> <library> <version> <NewWorld.exe> <out folder>".to_owned());
    };
    let pkcs8 = read_key(Path::new(key))?;
    let bytes = fs::read(library).map_err(|e| format!("{library}: {e}"))?;
    let official = fs::read(game).map_err(|e| format!("{game}: {e}"))?;
    // The edit must fit this build, or no launcher could load the library.
    loader_edits(&official).map_err(|e| e.to_string())?;
    let release = Release {
        version: version.clone(),
        game_sha256: sha256_hex(&official),
        file: format!("projectnp_native-{version}.dll"),
        sha256: sha256_hex(&bytes),
        bytes: bytes.len() as u64,
    };
    let sealed = seal_release(&release, &pkcs8).map_err(|e| e.to_string())?;
    let out = Path::new(out);
    fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    fs::write(out.join(&release.file), &bytes).map_err(|e| e.to_string())?;
    fs::write(out.join(RELEASE_FILE), sealed).map_err(|e| e.to_string())?;
    let public = public_key_of(&pkcs8).map_err(|e| e.to_string())?;
    Ok(format!(
        "sealed {} ({} bytes, sha256 {}) for game {}\nwrote {} and {} in {}\npublic key {}",
        release.version,
        release.bytes,
        release.sha256,
        release.game_sha256,
        release.file,
        RELEASE_FILE,
        out.display(),
        hex(&public)
    ))
}

fn run(arguments: &[String]) -> Result<String> {
    match arguments.first().map(String::as_str) {
        Some("keygen") => {
            let path = arguments.get(1).ok_or("usage: keygen <key file>")?;
            return keygen(Path::new(path));
        }
        Some("public-key") => {
            let path = arguments.get(1).ok_or("usage: public-key <key file>")?;
            let public = public_key_of(&read_key(Path::new(path))?).map_err(|e| e.to_string())?;
            return Ok(hex(&public));
        }
        Some("seal") => return seal(&arguments[1..]),
        _ => {}
    }
    let (command, folder) = match arguments {
        [command, folder, ..] => (command.as_str(), Path::new(folder)),
        _ => {
            return Err(
                "usage: install|remove|status <Bin64 folder> [library] | keygen <key> | \
                 public-key <key> | seal <key> <library> <version> <NewWorld.exe> <out>"
                    .to_owned(),
            );
        }
    };
    let read = |name: &str| fs::read(folder.join(name)).map_err(|e| format!("{name}: {e}"));
    let (official, mut patched) = (read(OFFICIAL)?, read(PATCHED)?);
    let edits = loader_edits(&official).map_err(|e| e.to_string())?;
    let has_it = installed(&official, &patched, &edits)?;
    let (exe, library) = (folder.join(PATCHED), folder.join(LIBRARY_NAME));
    match command {
        "status" => Ok(format!("stub: {has_it}, library: {}", library.is_file())),
        "install" => {
            let from = arguments.get(2).ok_or("which library?")?;
            fs::copy(from, &library).map_err(|e| format!("{LIBRARY_NAME}: {e}"))?;
            if !has_it {
                for (at, bytes) in &edits {
                    patched[*at..*at + bytes.len()].copy_from_slice(bytes);
                }
                replace(&exe, &patched)?;
            }
            Ok("installed".to_owned())
        }
        "remove" => {
            if has_it {
                for (at, bytes) in &edits {
                    let range = *at..*at + bytes.len();
                    patched[range.clone()].copy_from_slice(&official[range]);
                }
                replace(&exe, &patched)?;
            }
            if library.is_file() {
                fs::remove_file(&library).map_err(|e| format!("{LIBRARY_NAME}: {e}"))?;
            }
            Ok("removed".to_owned())
        }
        other => Err(format!("unknown command {other}")),
    }
}

fn main() -> ExitCode {
    match run(&std::env::args().skip(1).collect::<Vec<_>>()) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
