// SPDX-License-Identifier: AGPL-3.0-or-later
//! The world chat log (server panel plan, feature 6): the public chat lines players send, read
//! from the sims' social input on the world's bus and kept in the panel schema
//! (`np_panel.panel_chat`) for `retention_days`. Only public channels are read (area, global,
//! faction, war, recruitment, help, trading, lobby, emote: `blighted_admin::chat::public_line`);
//! group, company and raid lines and whispers are dropped unread. A sender whose join the panel
//! did not see (it was online before the panel started) gets its name from the world database.

pub mod api;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use nw_bus::social::{LeaveReason, SocialBatch, SocialInput};
use nw_bus::{Bus, BusError, subject};
use nw_db::{ChatFilter, ChatLineRow, DbError, NewChatLine};
use sqlx::PgPool;
use tokio::sync::watch;
use uuid::Uuid;

use crate::config::ChatConfig;

/// The public channels, in the order the page lists them.
pub const CHANNELS: [&str; 10] = [
    "global",
    "area",
    "area_announce",
    "faction",
    "war",
    "recruitment",
    "help",
    "trading",
    "lobby",
    "emote",
];
/// Most lines one read returns.
pub const MAX_LIMIT: i64 = 500;
/// Wait before the bus is tried again.
const RECONNECT_DELAY: Duration = Duration::from_secs(5);
/// Time between two deletes of old lines.
const PRUNE_EVERY: Duration = Duration::from_secs(60 * 60);
const MS_PER_DAY: u64 = 24 * 60 * 60 * 1000;

/// Where the lines are kept.
#[derive(Debug, Clone)]
pub enum ChatStore {
    /// The panel schema of the global database.
    Db(PgPool),
    /// Memory (tests).
    Memory(Arc<Mutex<Vec<(Uuid, ChatLineRow)>>>),
}

impl ChatStore {
    /// An empty memory store.
    pub fn memory() -> Self {
        Self::Memory(Arc::default())
    }

    /// Keeps `lines`.
    ///
    /// # Errors
    ///
    /// When the database fails.
    pub async fn insert(&self, lines: &[NewChatLine]) -> Result<(), DbError> {
        match self {
            Self::Db(pool) => nw_db::insert_panel_chat(pool, lines).await,
            Self::Memory(rows) => {
                let mut rows = rows.lock().unwrap_or_else(PoisonError::into_inner);
                for line in lines {
                    let id = rows.last().map_or(1, |(_, row)| row.id + 1);
                    rows.push((
                        line.world,
                        ChatLineRow {
                            id,
                            at_ms: line.at_ms,
                            channel: line.channel.clone(),
                            character_id: line.character,
                            name: line.name.clone(),
                            sim: line.sim.clone(),
                            text: line.text.clone(),
                        },
                    ));
                }
                Ok(())
            }
        }
    }

    /// The lines that match `filter`, newest first.
    ///
    /// # Errors
    ///
    /// When the database fails.
    pub async fn lines(&self, filter: &ChatFilter) -> Result<Vec<ChatLineRow>, DbError> {
        match self {
            Self::Db(pool) => nw_db::panel_chat_lines(pool, filter).await,
            Self::Memory(rows) => {
                let rows = rows.lock().unwrap_or_else(PoisonError::into_inner);
                let holds = |text: &str, part: &Option<String>| {
                    part.as_ref()
                        .is_none_or(|part| text.to_lowercase().contains(&part.to_lowercase()))
                };
                Ok(rows
                    .iter()
                    .rev()
                    .filter(|(world, _)| *world == filter.world)
                    .map(|(_, row)| row)
                    .filter(|row| filter.channel.as_ref().is_none_or(|c| *c == row.channel))
                    .filter(|row| filter.character.is_none_or(|c| c == row.character_id))
                    .filter(|row| holds(row.name.as_deref().unwrap_or(""), &filter.name))
                    .filter(|row| holds(&row.text, &filter.text))
                    .filter(|row| filter.before.is_none_or(|before| row.id < before))
                    .filter(|row| filter.after.is_none_or(|after| row.id > after))
                    .take(usize::try_from(filter.limit).unwrap_or(0))
                    .cloned()
                    .collect())
            }
        }
    }

    /// Deletes the lines read before `at_ms`; how many.
    ///
    /// # Errors
    ///
    /// When the database fails.
    pub async fn prune(&self, at_ms: i64) -> Result<u64, DbError> {
        match self {
            Self::Db(pool) => nw_db::delete_panel_chat_before(pool, at_ms).await,
            Self::Memory(rows) => {
                let mut rows = rows.lock().unwrap_or_else(PoisonError::into_inner);
                let before = rows.len();
                rows.retain(|(_, row)| row.at_ms >= at_ms);
                Ok(u64::try_from(before - rows.len()).unwrap_or(0))
            }
        }
    }
}

/// The chat log of one world.
#[derive(Debug, Clone)]
pub struct Chat {
    store: ChatStore,
    world: Uuid,
    retention_days: u64,
}

impl Chat {
    /// The log of `world` in `store`, without a reader (tests, and the base of [`Chat::start`]).
    pub fn new(store: ChatStore, world: Uuid, retention_days: u64) -> Self {
        Self {
            store,
            world,
            retention_days,
        }
    }

    /// Starts reading the chat of `world` at `nats_url` into `store`, names from the world
    /// database `characters`, and deleting old lines, until `closing`.
    pub fn start(
        config: &ChatConfig,
        store: ChatStore,
        nats_url: String,
        world: Uuid,
        characters: PgPool,
        closing: watch::Receiver<bool>,
    ) -> Self {
        let chat = Self::new(store, world, config.retention_days);
        let reader = tokio::spawn(read_bus(nats_url, chat.clone(), characters));
        tokio::spawn(prune(chat.clone(), reader, closing));
        chat
    }

    /// The store.
    pub fn store(&self) -> &ChatStore {
        &self.store
    }

    /// The world.
    pub fn world(&self) -> Uuid {
        self.world
    }

    /// Days a line is kept.
    pub fn retention_days(&self) -> u64 {
        self.retention_days
    }
}

/// The names of the characters the reader saw join, and those it looked up.
#[derive(Debug, Default)]
pub struct Names {
    known: HashMap<Uuid, String>,
}

impl Names {
    /// Takes in the joins, changes and logouts of `batch`; its public chat lines, the senders'
    /// names filled in where known, at `now_ms`.
    pub fn read(&mut self, world: Uuid, batch: SocialBatch, now_ms: i64) -> Vec<NewChatLine> {
        let mut lines = Vec::new();
        for input in batch.inputs {
            match input {
                SocialInput::Joined(player) | SocialInput::Updated(player) => {
                    self.known.insert(player.character, player.name);
                }
                SocialInput::Left {
                    character,
                    reason: LeaveReason::Logout,
                } => {
                    self.known.remove(&character);
                }
                SocialInput::Call {
                    character,
                    type_index,
                    body,
                } => {
                    if let Some((channel, text)) =
                        blighted_admin::chat::public_line(type_index, &body)
                    {
                        lines.push(NewChatLine {
                            at_ms: now_ms,
                            world,
                            channel: channel.to_owned(),
                            character,
                            name: self.known.get(&character).cloned(),
                            sim: batch.sim.to_string(),
                            text,
                        });
                    }
                }
                _ => {}
            }
        }
        lines
    }

    /// Remembers `name` for `character`.
    pub fn learn(&mut self, character: Uuid, name: String) {
        self.known.insert(character, name);
    }
}

/// Reads the social input of the chat's world into its store; tries again after a failure.
async fn read_bus(nats_url: String, chat: Chat, characters: PgPool) {
    let mut names = Names::default();
    let mut failures: u32 = 0;
    loop {
        match read(&nats_url, &chat, &characters, &mut names).await {
            Ok(()) => tracing::warn!("chat subscription ended"),
            Err(error) if failures == 0 => tracing::warn!(%error, "chat not read; trying again"),
            Err(error) => tracing::debug!(%error, "chat still not read"),
        }
        failures = failures.saturating_add(1);
        tokio::time::sleep(RECONNECT_DELAY).await;
    }
}

async fn read(
    nats_url: &str,
    chat: &Chat,
    characters: &PgPool,
    names: &mut Names,
) -> Result<(), BusError> {
    let bus = Bus::connect(nats_url).await?;
    let mut batches = bus
        .subscribe::<SocialBatch>(subject::social_input(chat.world))
        .await?;
    bus.flush().await?;
    tracing::info!("reading the world chat");
    while let Some(next) = batches.next().await {
        let batch = match next {
            Ok(batch) => batch.message,
            Err(error) => {
                tracing::warn!(%error, "bad social input message");
                continue;
            }
        };
        let now = i64::try_from(nw_common::time::unix_ms()).unwrap_or(i64::MAX);
        let mut lines = names.read(chat.world, batch, now);
        for line in lines.iter_mut().filter(|line| line.name.is_none()) {
            if let Ok(Some(row)) = nw_db::panel_character(characters, line.character).await {
                names.learn(line.character, row.name.clone());
                line.name = Some(row.name);
            }
        }
        if let Err(error) = chat.store.insert(&lines).await {
            tracing::warn!(%error, lines = lines.len(), "chat lines not kept");
        }
    }
    Ok(())
}

/// Deletes lines past the retention every hour until `closing`; stops the reader then.
async fn prune(
    chat: Chat,
    reader: tokio::task::JoinHandle<()>,
    mut closing: watch::Receiver<bool>,
) {
    let mut timer = tokio::time::interval(PRUNE_EVERY);
    loop {
        tokio::select! {
            _ = timer.tick() => {
                let keep_ms = chat.retention_days.saturating_mul(MS_PER_DAY);
                let cut = nw_common::time::unix_ms().saturating_sub(keep_ms);
                match chat.store.prune(i64::try_from(cut).unwrap_or(i64::MAX)).await {
                    Ok(0) => {}
                    Ok(deleted) => tracing::info!(deleted, "old chat lines deleted"),
                    Err(error) => tracing::warn!(%error, "old chat lines not deleted"),
                }
            }
            changed = closing.changed() => {
                if changed.is_err() || *closing.borrow() {
                    reader.abort();
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(world: Uuid, at_ms: i64, channel: &str, name: &str, text: &str) -> NewChatLine {
        NewChatLine {
            at_ms,
            world,
            channel: channel.to_owned(),
            character: Uuid::from_u128(u128::from(name.len() as u32)),
            name: Some(name.to_owned()),
            sim: "sim-1".to_owned(),
            text: text.to_owned(),
        }
    }

    #[tokio::test]
    async fn the_memory_store_filters_like_the_database() {
        let store = ChatStore::memory();
        let world = Uuid::from_u128(1);
        store
            .insert(&[
                line(world, 1, "global", "Ann", "hello all"),
                line(world, 2, "trading", "Bobby", "WTS iron"),
                line(world, 3, "global", "Bobby", "a run?"),
                line(Uuid::from_u128(2), 4, "global", "Ann", "other world"),
            ])
            .await
            .expect("insert");
        let texts = |filter: ChatFilter| {
            let store = store.clone();
            async move {
                store
                    .lines(&filter)
                    .await
                    .expect("read")
                    .into_iter()
                    .map(|row| row.text)
                    .collect::<Vec<_>>()
            }
        };
        let base = ChatFilter {
            world,
            limit: 10,
            ..ChatFilter::default()
        };
        assert_eq!(
            texts(base.clone()).await,
            ["a run?", "WTS iron", "hello all"]
        );
        let bob = ChatFilter {
            name: Some("BOB".to_owned()),
            before: Some(3),
            ..base.clone()
        };
        assert_eq!(texts(bob).await, ["WTS iron"]);
        assert_eq!(store.prune(2).await.expect("prune"), 1);
        let newer = ChatFilter {
            after: Some(2),
            ..base
        };
        assert_eq!(texts(newer).await, ["a run?"]);
    }
}
