// SPDX-License-Identifier: GPL-3.0-or-later
//! ProjectNP's native client extension (`native/README.md`, `crates/nw-native-release`): the
//! library that gives the client mods a direct channel to the sim. Before each start the launcher
//! asks the server's launcher update folder for the signed release (`native.json`); when it is
//! signed by the owner's key in [`NATIVE_PUBLIC_KEY_HEX`] and made for this game build, the
//! launcher puts the library next to the game and the patched copy gets the loader edit
//! ([`crate::patch_client::ensure_patched`]). When the server offers none, the library is taken
//! away and the copy is built without the edit. A failure never stops play: the game starts
//! without the extension, and the mods talk to the sim through hidden chat as before.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use nw_native_release::{
    LIBRARY_NAME, MAX_LIBRARY_BYTES, MAX_RELEASE_BYTES, PUBLIC_KEY_LEN, RELEASE_FILE, Release,
    open_release, parse_public_key,
};

use crate::api::LauncherApi;
use crate::patch_client::EXPECTED_SHA256;

/// The owner's Ed25519 public key for native extension releases, as the 64 hex digits that
/// `projectnp-native-installer keygen` prints. Its key file stays on the owner's PC, never on
/// the server: the library runs as native code in every player's game. Empty: no extension.
pub const NATIVE_PUBLIC_KEY_HEX: &str =
    "ffeaf5ac9851cac4a8e188659f1d711dde02303d6d89aa9cf6fdc1f4a2c18ad8";
/// Time limits of the release and the library downloads.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(8);
const LIBRARY_TIMEOUT: Duration = Duration::from_secs(60);

/// What one pass did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// No key, or the server offers no extension, and none was there.
    Off,
    /// The server no longer offers the extension: the library was taken away.
    Removed,
    /// The library of `version` is in place.
    UpToDate {
        /// Its version.
        version: String,
    },
    /// The library of `version` was installed.
    Installed {
        /// Its version.
        version: String,
    },
    /// The pass failed; the game starts without the extension. The text is short.
    Failed(String),
}

impl Outcome {
    /// Whether the game loads the library at this start.
    #[must_use]
    pub fn loads(&self) -> bool {
        matches!(self, Self::UpToDate { .. } | Self::Installed { .. })
    }

    /// The quiet line the page shows, if any.
    #[must_use]
    pub fn line(&self) -> Option<String> {
        match self {
            Self::Off | Self::UpToDate { .. } => None,
            Self::Removed => Some("Project NP native extension removed.".to_owned()),
            Self::Installed { version } => Some(format!(
                "Project NP native extension {version} is installed."
            )),
            Self::Failed(reason) => Some(format!("Native extension not loaded: {reason}")),
        }
    }
}

/// The built-in public key; `None` while it is empty (or not 64 hex digits).
#[must_use]
pub fn public_key() -> Option<[u8; PUBLIC_KEY_LEN]> {
    parse_public_key(NATIVE_PUBLIC_KEY_HEX)
}

/// One pass before a game start, for the game executable `game_exe` (`<install>/Bin64/<exe>`).
pub fn before_start(api: &LauncherApi, game_exe: &Path) -> Outcome {
    let Some(bin64) = game_exe.parent() else {
        return Outcome::Off;
    };
    let Some(key) = public_key() else {
        return take_away(bin64);
    };
    let fetch = |name: &str, most: usize, limit: Duration| api.update_file(name, most, limit);
    run(bin64, &key, EXPECTED_SHA256, &fetch)
}

/// What `run` downloads from the server's launcher update folder: a file's bytes, `None` when it
/// has none, an error text when the server cannot be asked.
type Fetch<'a> = dyn Fn(&str, usize, Duration) -> Result<Option<Vec<u8>>, String> + 'a;

/// One pass in `bin64` with `key`, for the game build of SHA-256 `game_sha256`.
fn run(bin64: &Path, key: &[u8; PUBLIC_KEY_LEN], game_sha256: &str, fetch: &Fetch) -> Outcome {
    let bytes = match fetch(RELEASE_FILE, MAX_RELEASE_BYTES, RELEASE_TIMEOUT) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return take_away(bin64),
        // The server answers nothing now: keep what is there, but do not load it.
        Err(error) => return Outcome::Failed(error),
    };
    let release = match open_release(&bytes, key) {
        Ok(release) => release,
        Err(error) => return Outcome::Failed(error.to_string()),
    };
    if release.game_sha256 != game_sha256 {
        return Outcome::Failed("it is made for another game build".to_owned());
    }
    let path = bin64.join(LIBRARY_NAME);
    if fs::read(&path).is_ok_and(|library| release.is_library(&library)) {
        return Outcome::UpToDate {
            version: release.version,
        };
    }
    match install(&path, &release, fetch) {
        Ok(()) => Outcome::Installed {
            version: release.version,
        },
        Err(reason) => Outcome::Failed(reason),
    }
}

/// Downloads the library of `release` and writes it to `path` through a temporary file.
fn install(path: &Path, release: &Release, fetch: &Fetch) -> Result<(), String> {
    let library = fetch(&release.file, MAX_LIBRARY_BYTES, LIBRARY_TIMEOUT)?
        .ok_or("the server does not have its library")?;
    if !release.is_library(&library) {
        return Err("the library is not the signed release's".to_owned());
    }
    let temporary = path.with_extension("dll.tmp");
    let write = || -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary)?;
        file.write_all(&library)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    };
    write().map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("cannot write it (is the game still running?): {error}")
    })
}

/// Takes the library in `bin64` away, if there is one.
fn take_away(bin64: &Path) -> Outcome {
    let path = bin64.join(LIBRARY_NAME);
    if !path.is_file() {
        return Outcome::Off;
    }
    match fs::remove_file(&path) {
        Ok(()) => Outcome::Removed,
        // The copy is built without the loader anyway, so the file does nothing.
        Err(_) => Outcome::Off,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use nw_native_release::{new_key, seal_release, sha256_hex};

    use super::*;

    const GAME: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    struct Server {
        files: RefCell<HashMap<String, Vec<u8>>>,
        asked: RefCell<Vec<String>>,
    }

    impl Server {
        fn new(files: &[(&str, &[u8])]) -> Self {
            Self {
                files: RefCell::new(
                    files
                        .iter()
                        .map(|(name, bytes)| ((*name).to_owned(), bytes.to_vec()))
                        .collect(),
                ),
                asked: RefCell::new(Vec::new()),
            }
        }

        fn fetch(&self, name: &str, most: usize, _: Duration) -> Result<Option<Vec<u8>>, String> {
            self.asked.borrow_mut().push(name.to_owned());
            Ok(self
                .files
                .borrow()
                .get(name)
                .filter(|bytes| bytes.len() <= most)
                .cloned())
        }
    }

    fn sealed(library: &[u8], game: &str) -> (Vec<u8>, [u8; PUBLIC_KEY_LEN]) {
        let (pkcs8, public) = new_key().expect("key");
        let release = Release {
            version: "0.2.1".to_owned(),
            game_sha256: game.to_owned(),
            file: "projectnp_native-0.2.1.dll".to_owned(),
            sha256: sha256_hex(library),
            bytes: library.len() as u64,
        };
        (seal_release(&release, &pkcs8).expect("seal"), public)
    }

    fn pass(dir: &Path, key: &[u8; PUBLIC_KEY_LEN], server: &Server) -> Outcome {
        run(dir, key, GAME, &|name, most, limit| {
            server.fetch(name, most, limit)
        })
    }

    #[test]
    fn a_signed_release_is_installed_once_and_then_kept() {
        let dir = tempfile::tempdir().expect("dir");
        let (release, key) = sealed(b"library", GAME);
        let server = Server::new(&[
            (RELEASE_FILE, &release),
            ("projectnp_native-0.2.1.dll", b"library"),
        ]);
        let installed = pass(dir.path(), &key, &server);
        assert_eq!(
            installed,
            Outcome::Installed {
                version: "0.2.1".to_owned()
            }
        );
        assert!(installed.loads());
        assert_eq!(
            fs::read(dir.path().join(LIBRARY_NAME)).expect("file"),
            b"library"
        );
        server.asked.borrow_mut().clear();
        assert_eq!(
            pass(dir.path(), &key, &server),
            Outcome::UpToDate {
                version: "0.2.1".to_owned()
            }
        );
        assert_eq!(
            *server.asked.borrow(),
            [RELEASE_FILE],
            "the library is not fetched again"
        );
    }

    #[test]
    fn without_a_release_the_library_is_taken_away() {
        let dir = tempfile::tempdir().expect("dir");
        let (_, key) = sealed(b"library", GAME);
        fs::write(dir.path().join(LIBRARY_NAME), b"old").expect("write");
        let empty = Server::new(&[]);
        let removed = pass(dir.path(), &key, &empty);
        assert_eq!(removed, Outcome::Removed);
        assert!(!removed.loads());
        assert!(!dir.path().join(LIBRARY_NAME).exists());
        assert_eq!(pass(dir.path(), &key, &empty), Outcome::Off);
    }

    #[test]
    fn a_wrong_key_build_or_library_loads_nothing() {
        let dir = tempfile::tempdir().expect("dir");
        let (release, _) = sealed(b"library", GAME);
        let (_, other_key) = sealed(b"library", GAME);
        let server = Server::new(&[
            (RELEASE_FILE, &release),
            ("projectnp_native-0.2.1.dll", b"library"),
        ]);
        let wrong_key = pass(dir.path(), &other_key, &server);
        assert!(matches!(wrong_key, Outcome::Failed(_)), "{wrong_key:?}");

        let (other_build, key) = sealed(b"library", &"b".repeat(64));
        let server = Server::new(&[
            (RELEASE_FILE, &other_build),
            ("projectnp_native-0.2.1.dll", b"library"),
        ]);
        assert!(matches!(
            pass(dir.path(), &key, &server),
            Outcome::Failed(_)
        ));

        let (release, key) = sealed(b"library", GAME);
        let swapped = Server::new(&[
            (RELEASE_FILE, &release),
            ("projectnp_native-0.2.1.dll", b"evil!!!"),
        ]);
        let outcome = pass(dir.path(), &key, &swapped);
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        assert!(!outcome.loads());
        assert!(!dir.path().join(LIBRARY_NAME).exists(), "nothing written");
    }
}
