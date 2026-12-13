// SPDX-License-Identifier: AGPL-3.0-or-later
//! The server panel's world chat log (`np_panel.panel_chat`): the public chat lines the panel
//! read from the bus, kept for a time the panel sets. Times are Unix milliseconds.

use serde::Serialize;
use sqlx::{PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::error::DbError;
use crate::panel_players::like_pattern;

/// A chat line to keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewChatLine {
    /// When the panel read it.
    pub at_ms: i64,
    /// The world.
    pub world: Uuid,
    /// The channel, for example `global`.
    pub channel: String,
    /// The sender.
    pub character: Uuid,
    /// The sender's name, when known.
    pub name: Option<String>,
    /// The sim that has the sender.
    pub sim: String,
    /// The line.
    pub text: String,
}

/// A kept chat line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChatLineRow {
    /// Row id, rising.
    pub id: i64,
    /// When the panel read it.
    pub at_ms: i64,
    /// The channel.
    pub channel: String,
    /// The sender.
    pub character_id: Uuid,
    /// The sender's name, when known.
    pub name: Option<String>,
    /// The sim that had the sender.
    pub sim: String,
    /// The line.
    pub text: String,
}

/// Which lines to read. Every set field must match.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatFilter {
    /// The world.
    pub world: Uuid,
    /// Only this channel.
    pub channel: Option<String>,
    /// Only this sender.
    pub character: Option<Uuid>,
    /// Senders whose name contains this (without regard to case).
    pub name: Option<String>,
    /// Lines that contain this (without regard to case).
    pub text: Option<String>,
    /// Only lines with a smaller id (older pages).
    pub before: Option<i64>,
    /// Only lines with a larger id (new lines).
    pub after: Option<i64>,
    /// At most this many, the newest.
    pub limit: i64,
}

/// Keeps `lines`.
///
/// # Errors
///
/// [`DbError::Database`] when the insert fails.
pub async fn insert_panel_chat(pool: &PgPool, lines: &[NewChatLine]) -> Result<(), DbError> {
    if lines.is_empty() {
        return Ok(());
    }
    let mut insert: QueryBuilder<Postgres> = QueryBuilder::new(
        "INSERT INTO panel_chat (at_ms, world_id, channel, character_id, name, sim, text) ",
    );
    insert.push_values(lines, |mut row, line| {
        row.push_bind(line.at_ms)
            .push_bind(line.world)
            .push_bind(&line.channel)
            .push_bind(line.character)
            .push_bind(&line.name)
            .push_bind(&line.sim)
            .push_bind(&line.text);
    });
    insert.build().execute(pool).await?;
    Ok(())
}

type ChatRecord = (i64, i64, String, Uuid, Option<String>, String, String);

/// The lines that match `filter`, newest first.
///
/// # Errors
///
/// [`DbError::Database`] when the query fails.
pub async fn panel_chat_lines(
    pool: &PgPool,
    filter: &ChatFilter,
) -> Result<Vec<ChatLineRow>, DbError> {
    let mut query: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT id, at_ms, channel, character_id, name, sim, text FROM panel_chat WHERE world_id = ",
    );
    query.push_bind(filter.world);
    if let Some(channel) = &filter.channel {
        query.push(" AND channel = ").push_bind(channel);
    }
    if let Some(character) = filter.character {
        query.push(" AND character_id = ").push_bind(character);
    }
    if let Some(name) = &filter.name {
        query.push(" AND name ILIKE ").push_bind(like_pattern(name));
    }
    if let Some(text) = &filter.text {
        query.push(" AND text ILIKE ").push_bind(like_pattern(text));
    }
    if let Some(before) = filter.before {
        query.push(" AND id < ").push_bind(before);
    }
    if let Some(after) = filter.after {
        query.push(" AND id > ").push_bind(after);
    }
    query
        .push(" ORDER BY id DESC LIMIT ")
        .push_bind(filter.limit);
    let rows: Vec<ChatRecord> = query.build_query_as().fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, at_ms, channel, character_id, name, sim, text)| ChatLineRow {
                id,
                at_ms,
                channel,
                character_id,
                name,
                sim,
                text,
            },
        )
        .collect())
}

/// Deletes the lines read before `at_ms`; returns how many.
///
/// # Errors
///
/// [`DbError::Database`] when the delete fails.
pub async fn delete_panel_chat_before(pool: &PgPool, at_ms: i64) -> Result<u64, DbError> {
    let done = sqlx::query("DELETE FROM panel_chat WHERE at_ms < $1")
        .bind(at_ms)
        .execute(pool)
        .await?;
    Ok(done.rows_affected())
}

#[cfg(all(test, feature = "infra"))]
mod infra_tests {
    use super::*;
    use crate::PANEL_MIGRATOR;
    use crate::test_db::with_test_schema;

    fn line(at_ms: i64, world: Uuid, channel: &str, name: &str, text: &str) -> NewChatLine {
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
    async fn lines_are_kept_found_and_pruned() {
        with_test_schema(async |pool| {
            PANEL_MIGRATOR.run(pool).await.expect("migrate");
            let world = Uuid::from_u128(1);
            let lines = [
                line(1, world, "global", "Ann", "hello all"),
                line(2, world, "trading", "Bobby", "WTS iron 50% off"),
                line(3, world, "global", "Bobby", "anyone up for a run?"),
                line(4, Uuid::from_u128(2), "global", "Ann", "other world"),
            ];
            insert_panel_chat(pool, &lines).await.expect("insert");
            let all = |filter: ChatFilter| async move {
                panel_chat_lines(pool, &filter)
                    .await
                    .expect("read")
                    .into_iter()
                    .map(|row| row.text)
                    .collect::<Vec<_>>()
            };
            let base = ChatFilter {
                world,
                limit: 10,
                ..ChatFilter::default()
            };
            assert_eq!(all(base.clone()).await.len(), 3);
            let global = ChatFilter {
                channel: Some("global".to_owned()),
                ..base.clone()
            };
            assert_eq!(all(global).await, ["anyone up for a run?", "hello all"]);
            let percent = ChatFilter {
                text: Some("50%".to_owned()),
                ..base.clone()
            };
            assert_eq!(all(percent).await, ["WTS iron 50% off"]);
            let named = ChatFilter {
                name: Some("bob".to_owned()),
                limit: 1,
                ..base.clone()
            };
            assert_eq!(all(named).await, ["anyone up for a run?"]);
            assert_eq!(delete_panel_chat_before(pool, 3).await.expect("prune"), 2);
            assert_eq!(all(base).await, ["anyone up for a run?"]);
        })
        .await;
    }
}
