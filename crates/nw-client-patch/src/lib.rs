// SPDX-License-Identifier: GPL-3.0-or-later
//! Small client interface patches, shipped as a signed bundle of instructions.
//!
//! A bundle never holds game files. It holds our own edits, each against one entry of one of the
//! player's own paks, with the SHA-256 of that entry as the game shipped it:
//! - `loc_text`: the text of one localization key;
//! - `canvas_enabled`, `canvas_offsets`, `canvas_reparent`: one UI canvas element;
//! - `lua_function`: one function of a compiled Lua script, replaced by our own code;
//! - `datasheet_row`: one more row at the end of a game data table ([`datasheet_rows`]).
//!
//! The launcher checks the owner's Ed25519 signature ([`open_bundle`]), then [`apply`] reads each
//! named entry from the player's paks, checks its hash, applies the edits and writes the changed
//! entries to [`PATCH_PAK_NAME`] next to the game's paks. The game's paks are never changed;
//! [`revert`] (or deleting that file) restores stock. An entry whose hash does not match is
//! skipped and reported, never edited blind.

mod apply;
mod bundle;
pub mod canvas;
pub mod datasheet_rows;
pub mod delta;
pub mod loc;
pub mod lua;
pub mod seasonal;
#[cfg(feature = "builder")]
pub mod seasonal_make;
mod zip_writer;

#[cfg(feature = "builder")]
pub mod builder;
#[cfg(feature = "builder")]
pub mod design_part;
#[cfg(feature = "builder")]
pub mod mods;

pub use apply::{
    ApplyError, FileOutcome, FileReport, Plan, Report, STATE_FILE_NAME, apply, plan, revert, update,
};
pub use bundle::{
    BUNDLE_FORMAT, BundleError, Edit, ElementRef, Envelope, FilePatch, MAX_BUNDLE_BYTES, Manifest,
    NewFile, PUBLIC_KEY_LEN, open_bundle, parse_public_key, seal, sha256_hex,
};
pub use zip_writer::{StoredEntry, StoredZipWriter, write_stored_zip};

/// The override pak the launcher writes next to the game's paks.
pub const PATCH_PAK_NAME: &str = "undying-patch.pak";
