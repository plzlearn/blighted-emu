// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Bots page: test bots in the live world, in batches. Each batch is one old-client-bot
//! process run by blighted-admin's batch runner ([`blighted_admin::live::bots`]), with this
//! panel's own account and character prefixes, so its bots never take the names of the admin
//! site's. There are three kinds ([`BotMode`]): bots that walk back and forth at a swarm start
//! (`swarm`), bots that fight the mobs near a hunt start (`hunt`), and bots that gather the nodes
//! near where they enter the world (`gather`). A new character leaves the tutorial first. Within
//! a kind, a batch starts after the one before it has logged all its bots in.
//!
//! Each kind has its own runner, with its own batch numbers, and its own [`LiveState`] for the
//! runner's events and bot total, so that the kinds' "batch 0" lines never mix.
//!
//! The batches belong to the panel's process: stopping the panel stops them.

pub mod api;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use blighted_admin::live::bots::{BotSettings, Bots, STOP_GRACE};
use blighted_admin::live::state::LiveState;
use blighted_admin::live::{SharedState, lock};

use crate::config::BotsConfig;

/// The walking bots' id.
pub const SWARM: &str = "swarm";
/// The bots that fight mobs.
pub const HUNT: &str = "hunt";
/// The bots that gather.
pub const GATHER: &str = "gather";

/// One kind of bot batch.
#[derive(Debug, Clone)]
pub struct BotMode {
    /// [`SWARM`], [`HUNT`] or [`GATHER`].
    pub(crate) id: &'static str,
    /// Its name on the page.
    pub(crate) title: &'static str,
    pub(crate) bots: Bots,
    /// The runner's events (and bot total), for this kind only.
    pub(crate) live: SharedState,
    pub(crate) character_prefix: String,
    /// The most bots of one batch of this kind; `None`: any batch size.
    pub(crate) max_batch: Option<u32>,
}

impl BotMode {
    fn new(
        (id, title): (&'static str, &'static str),
        bin: PathBuf,
        config: &BotsConfig,
        (account_prefix, character_prefix): (&str, &str),
        max_batch: Option<u32>,
    ) -> Self {
        let settings = BotSettings {
            bot_bin: bin,
            bot_config: config.testclient_config.clone(),
            bot_env_file: config.testclient_env_file.clone(),
            account_prefix: account_prefix.to_owned(),
            character_prefix: character_prefix.to_owned(),
            max_bots: config.max_bots,
            stop_grace: STOP_GRACE,
        };
        let live: SharedState = Arc::new(Mutex::new(LiveState::default()));
        Self {
            id,
            title,
            bots: Bots::new(settings, Arc::clone(&live)),
            live,
            character_prefix: character_prefix.to_owned(),
            max_batch,
        }
    }

    /// Whether one batch of `size` bots of this kind is allowed.
    pub fn takes(&self, size: u32) -> bool {
        self.max_batch.is_none_or(|max| size <= max)
    }

    /// Bots of its batches, the waiting ones too.
    pub fn asked(&self) -> u32 {
        self.bots.list().iter().map(|batch| batch.size).sum()
    }

    /// Its runner's events, oldest first.
    pub fn events(&self) -> Vec<blighted_admin::live::state::EventView> {
        lock(&self.live).view().events
    }

    /// True for a character name of this kind's bots.
    pub fn is_ours(&self, name: &str) -> bool {
        name.starts_with(&self.character_prefix)
    }
}

/// The bot batches of every kind and their common limit.
#[derive(Debug, Clone)]
pub struct BotPage {
    /// The kinds the config has, walking bots first.
    pub(crate) modes: Vec<BotMode>,
    /// Most bots of all kinds together.
    pub(crate) max_bots: u32,
}

impl BotPage {
    /// No batch yet.
    pub fn new(config: &BotsConfig) -> Self {
        let mut modes = vec![BotMode::new(
            (SWARM, "Walk"),
            config.testclient_bin.clone(),
            config,
            (&config.account_prefix, &config.character_prefix),
            None,
        )];
        for (id, title, kind) in [
            (HUNT, "Hunt", &config.hunt),
            (GATHER, "Gather", &config.gather),
        ] {
            if let Some(kind) = kind {
                modes.push(BotMode::new(
                    (id, title),
                    kind.bin.clone(),
                    config,
                    (&kind.account_prefix, &kind.character_prefix),
                    kind.max_batch,
                ));
            }
        }
        Self {
            modes,
            max_bots: config.max_bots,
        }
    }

    /// The kind `id`, if the config has it.
    pub fn mode(&self, id: &str) -> Option<&BotMode> {
        self.modes.iter().find(|mode| mode.id == id)
    }

    /// Bots of every batch of every kind, the waiting ones too.
    pub fn asked(&self) -> u32 {
        self.modes.iter().map(BotMode::asked).sum()
    }

    /// True for a character name of this panel's bots, of any kind.
    pub fn is_ours(&self, name: &str) -> bool {
        self.modes.iter().any(|mode| mode.is_ours(name))
    }
}
