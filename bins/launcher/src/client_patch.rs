// SPDX-License-Identifier: GPL-3.0-or-later
//! The Project NP client interface update (`crates/nw-client-patch`, `docs/client-patch.md`):
//! the server's signed bundle of our own edits (`GET /launcher/client-patch`), applied into the
//! override pak ([`nw_client_patch::PATCH_PAK_NAME`]) next to the game's paks before the game
//! starts. No game file is ever downloaded or shipped, and the game's own paks are never changed.
//! A failure never stops play; it shows one short line.

use std::path::{Path, PathBuf};
use std::time::Duration;

use nw_client_patch::{PUBLIC_KEY_LEN, Report, parse_public_key};

use crate::api::{ApiError, LauncherApi};

/// The owner's Ed25519 public key for interface updates, as the 64 hex digits that the
/// `projectnp-client-patch` tool's `keygen` / `public-key` prints: the key of the server's
/// `local-data/client-patch/test.key`, which signs the bundle edge-http serves. Empty: a release
/// build fetches and applies nothing.
pub const CLIENT_PATCH_PUBLIC_KEY_HEX: &str =
    "a27ca315f46884a835d6681646f74f7c26519e074d22682105aeb1f96ddde997";
/// Time limit of the bundle download.
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
/// The game's data folder, next to `Bin64`.
const ASSETS_DIR: &str = "assets";

/// Debug builds only: a file in the settings folder whose first non-empty line is the public key
/// of a test signing key, for a developer's own test world. Release builds ignore it, so a
/// planted file cannot make players' launchers accept another key.
pub const DEV_KEY_FILE: &str = "dev-client-patch-key.txt";

/// The built-in public key; `None` while it is the placeholder (or not 64 hex digits).
pub fn public_key() -> Option<[u8; PUBLIC_KEY_LEN]> {
    key_from(CLIENT_PATCH_PUBLIC_KEY_HEX)
}

/// The key to check bundles with: in debug builds the [`DEV_KEY_FILE`] of `settings_dir` when it
/// holds a key, else the built-in one. `None`: no key, no update.
pub fn signing_key(settings_dir: &Path) -> Option<[u8; PUBLIC_KEY_LEN]> {
    signing_key_with(settings_dir, cfg!(debug_assertions))
}

/// [`signing_key`] with the build rule given, so the tests cover both builds.
fn signing_key_with(settings_dir: &Path, dev_file: bool) -> Option<[u8; PUBLIC_KEY_LEN]> {
    let from_file = || {
        std::fs::read_to_string(settings_dir.join(DEV_KEY_FILE))
            .ok()
            .and_then(|text| {
                text.lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .and_then(key_from)
            })
    };
    dev_file.then(from_file).flatten().or_else(public_key)
}

fn key_from(text: &str) -> Option<[u8; PUBLIC_KEY_LEN]> {
    parse_public_key(text).filter(|key| key.iter().any(|byte| *byte != 0))
}

/// `<install>/assets` for the game executable `<install>/Bin64/<exe>`, when it exists.
pub fn assets_dir(game_exe: &Path) -> Option<PathBuf> {
    let dir = game_exe.parent()?.parent()?.join(ASSETS_DIR);
    dir.is_dir().then_some(dir)
}

/// What one pass did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing to do: no key, no game folder, or the server has no bundle.
    Nothing,
    /// The applied update is current and intact.
    UpToDate,
    /// Update `serial` applied; `skipped` files stayed as shipped.
    Applied {
        /// The bundle serial.
        serial: u64,
        /// Files that were left as shipped.
        skipped: usize,
    },
    /// The pass failed; play goes on. The text is short and names no address.
    Failed(String),
}

impl Outcome {
    /// The quiet line the page shows, if any.
    pub fn line(&self) -> Option<String> {
        match self {
            Self::Nothing | Self::UpToDate => None,
            Self::Applied { serial, skipped: 0 } => {
                Some(format!("Project NP interface update {serial} is applied."))
            }
            Self::Applied { serial, skipped } => Some(format!(
                "Project NP interface update {serial} is applied ({skipped} part(s) skipped: \
                 the game files differ)."
            )),
            Self::Failed(reason) => Some(format!("Interface update not applied: {reason}")),
        }
    }
}

/// One pass before a game start: with a key ([`signing_key`] of `settings_dir`) and the game's
/// `assets` folder next to `Bin64` of `game_exe`, fetch the bundle from `api`, check it and apply
/// it when it is new or the game files changed.
pub fn before_start(api: &LauncherApi, game_exe: &Path, settings_dir: &Path) -> Outcome {
    let Some(key) = signing_key(settings_dir) else {
        return Outcome::Nothing;
    };
    let Some(assets) = assets_dir(game_exe) else {
        return Outcome::Nothing;
    };
    run(api, &assets, &key)
}

/// One pass: fetch the bundle from `api`, check it against `key` and apply it to `assets` when
/// it is new or the game files changed.
pub fn run(api: &LauncherApi, assets: &Path, key: &[u8; PUBLIC_KEY_LEN]) -> Outcome {
    let bytes = match api.client_patch(FETCH_TIMEOUT) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Outcome::Nothing,
        Err(ApiError::TooLarge) => return Outcome::Failed("the update is too large.".to_owned()),
        Err(_) => return Outcome::Failed("the server did not send it.".to_owned()),
    };
    apply_bundle(assets, &bytes, key)
}

/// Checks and applies bundle `bytes` (the part of [`run`] after the download).
pub fn apply_bundle(assets: &Path, bytes: &[u8], key: &[u8; PUBLIC_KEY_LEN]) -> Outcome {
    match nw_client_patch::update(assets, bytes, key, |_| ()) {
        Ok(None) => Outcome::UpToDate,
        Ok(Some(report)) => applied(&report),
        Err(nw_client_patch::ApplyError::Bundle(_)) => {
            Outcome::Failed("the update is not signed by Project NP.".to_owned())
        }
        // An older bundle than the one applied: keep the newer one, say nothing.
        Err(nw_client_patch::ApplyError::Older { .. }) => Outcome::UpToDate,
        Err(nw_client_patch::ApplyError::Io { .. }) => Outcome::Failed(
            "the game files could not be written (is the game running?).".to_owned(),
        ),
        Err(error) => Outcome::Failed(format!("{error}.")),
    }
}

fn applied(report: &Report) -> Outcome {
    let skipped = report
        .files
        .iter()
        .filter(|file| !matches!(file.outcome, nw_client_patch::FileOutcome::Applied))
        .count();
    Outcome::Applied {
        serial: report.serial,
        skipped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_key_is_a_key_and_placeholders_are_not() {
        assert!(public_key().is_some(), "the shipped key");
        assert_eq!(key_from(""), None, "an empty placeholder");
        assert_eq!(key_from(&"00".repeat(PUBLIC_KEY_LEN)), None);
        assert_eq!(key_from("abc"), None);
        assert!(key_from(&"1f".repeat(PUBLIC_KEY_LEN)).is_some());
    }

    #[test]
    fn only_debug_builds_take_the_dev_key_file() {
        let dir = tempfile::tempdir().expect("dir");
        assert_eq!(
            signing_key_with(dir.path(), true),
            public_key(),
            "no file: the built-in key"
        );
        let key = "1f".repeat(PUBLIC_KEY_LEN);
        std::fs::write(dir.path().join(DEV_KEY_FILE), format!("\n{key}\n")).expect("write");
        assert_eq!(signing_key_with(dir.path(), true), key_from(&key));
        assert_eq!(
            signing_key_with(dir.path(), false),
            public_key(),
            "release build: the built-in key"
        );
        std::fs::write(dir.path().join(DEV_KEY_FILE), "not a key").expect("write");
        assert_eq!(signing_key_with(dir.path(), true), public_key());
    }

    #[test]
    fn the_assets_folder_is_next_to_bin64() {
        let dir = tempfile::tempdir().expect("dir");
        let exe = dir.path().join("Bin64").join("BlightedNewWorld.exe");
        assert_eq!(assets_dir(&exe), None);
        std::fs::create_dir_all(dir.path().join("assets")).expect("assets");
        assert_eq!(assets_dir(&exe), Some(dir.path().join("assets")));
    }

    #[test]
    fn a_bundle_with_a_wrong_signature_writes_nothing() {
        let dir = tempfile::tempdir().expect("dir");
        let key = [7_u8; PUBLIC_KEY_LEN];
        let outcome = apply_bundle(dir.path(), b"{\"format\":\"x\"}", &key);
        assert!(matches!(outcome, Outcome::Failed(_)));
        assert_eq!(std::fs::read_dir(dir.path()).expect("dir").count(), 0);
    }

    /// A bundle signed with a fresh test key, that key's public half and the key itself.
    fn signed(serial: u64) -> (Vec<u8>, [u8; PUBLIC_KEY_LEN], Vec<u8>) {
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).expect("key");
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("pair");
        let public: [u8; PUBLIC_KEY_LEN] = pair.public_key().as_ref().try_into().expect("32");
        let bundle = seal_for(serial, pkcs8.as_ref());
        (bundle, public, pkcs8.as_ref().to_vec())
    }

    fn seal_for(serial: u64, pkcs8: &[u8]) -> Vec<u8> {
        let manifest = nw_client_patch::Manifest {
            serial,
            title: "test".to_owned(),
            client_build: "test".to_owned(),
            files: Vec::new(),
            new_files: Vec::new(),
        };
        nw_client_patch::seal(&manifest, pkcs8).expect("seal")
    }

    #[test]
    fn a_signed_bundle_applies_once_and_an_older_one_is_ignored() {
        let dir = tempfile::tempdir().expect("dir");
        let (bundle, key, pkcs8) = signed(2);
        assert_eq!(
            apply_bundle(dir.path(), &bundle, &key),
            Outcome::Applied {
                serial: 2,
                skipped: 0
            }
        );
        assert_eq!(apply_bundle(dir.path(), &bundle, &key), Outcome::UpToDate);
        let older = seal_for(1, &pkcs8);
        assert_eq!(apply_bundle(dir.path(), &older, &key), Outcome::UpToDate);
        let (_, other_key, _) = signed(3);
        assert!(matches!(
            apply_bundle(dir.path(), &bundle, &other_key),
            Outcome::Failed(_)
        ));
    }

    #[test]
    fn a_pass_fetches_from_the_server_and_skips_when_there_is_none() {
        use axum::Router;
        use axum::routing::get;
        crate::install_crypto_provider();
        let dir = tempfile::tempdir().expect("dir");
        let (bundle, key, _) = signed(4);
        let none = LauncherApi::new(crate::test_server::serve(Router::new())).expect("api");
        assert_eq!(run(&none, dir.path(), &key), Outcome::Nothing);
        let served = LauncherApi::new(crate::test_server::serve(Router::new().route(
            nw_protocol::launcher_api::CLIENT_PATCH_PATH,
            get(move || async move { bundle }),
        )))
        .expect("api");
        assert_eq!(
            run(&served, dir.path(), &key),
            Outcome::Applied {
                serial: 4,
                skipped: 0
            }
        );
    }

    #[test]
    fn a_pass_without_a_key_or_game_folder_does_nothing() {
        crate::install_crypto_provider();
        let settings = tempfile::tempdir().expect("settings");
        let api = LauncherApi::new(crate::test_server::serve(axum::Router::new())).expect("api");
        let exe = settings.path().join("Bin64").join("BlightedNewWorld.exe");
        // No key in a release build (the placeholder) nor a key file here.
        assert_eq!(before_start(&api, &exe, settings.path()), Outcome::Nothing);
    }

    #[test]
    fn lines_are_short_and_quiet() {
        assert_eq!(Outcome::UpToDate.line(), None);
        assert_eq!(Outcome::Nothing.line(), None);
        assert!(
            Outcome::Applied {
                serial: 3,
                skipped: 0
            }
            .line()
            .expect("line")
            .contains('3')
        );
        assert!(
            Outcome::Failed("x.".to_owned())
                .line()
                .expect("line")
                .starts_with("Interface update not applied")
        );
    }
}
