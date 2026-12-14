// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Bots page: test bots in the live world, in batches. Each batch is one
//! `nw-testclient swarm` process (blighted-admin's bot batches, [`blighted_admin::live::bots`]),
//! with this panel's own account and character prefixes, so its bots never take the names of
//! the admin site's. The bots log in at the swarm's start position (`[swarm] starts_m` of the
//! test client config) and walk back and forth there until their batch is stopped. A batch
//! starts after the one before it has logged all its bots in.
//!
//! The batches belong to the panel's process: stopping the panel stops them.

pub mod api;

use blighted_admin::live::SharedState;
use blighted_admin::live::bots::{BotSettings, Bots, STOP_GRACE};

use crate::config::BotsConfig;

/// The bot batches and their limits.
#[derive(Debug, Clone)]
pub struct BotPage {
    pub(crate) bots: Bots,
    pub(crate) max_bots: u32,
    pub(crate) character_prefix: String,
}

impl BotPage {
    /// No batch yet; batch events and the bot total go to `live` (the Players page's state).
    pub fn new(config: &BotsConfig, live: SharedState) -> Self {
        let settings = BotSettings {
            testclient_bin: config.testclient_bin.clone(),
            testclient_config: config.testclient_config.clone(),
            testclient_env_file: config.testclient_env_file.clone(),
            account_prefix: config.account_prefix.clone(),
            character_prefix: config.character_prefix.clone(),
            max_bots: config.max_bots,
            stop_grace: STOP_GRACE,
        };
        Self {
            bots: Bots::new(settings, live),
            max_bots: config.max_bots,
            character_prefix: config.character_prefix.clone(),
        }
    }

    /// True for a character name of this panel's bots.
    pub fn is_ours(&self, name: &str) -> bool {
        name.starts_with(&self.character_prefix)
    }
}
