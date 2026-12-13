// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the server panel's Players page reads (docs/server-panel-plan.md, feature 7): accounts
//! from the global database (login names, ban, holds, admin rank) and characters from a world
//! database (level, last saved place). The two databases are separate, so a search reads the
//! accounts first and the characters of those accounts and of matching names second.
//!
//! Only reads: rank, ban and hold changes go through [`crate::set_admin_rank`],
//! [`crate::set_banned`], [`crate::ban_account_until`] and [`crate::set_account_hold`].

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::DbError;

/// One account as the Players page shows it. Times are Unix ms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlayerAccountRow {
    /// The account.
    pub account_id: Uuid,
    /// The name the game shows.
    pub display_name: String,
    /// The password login name, for a password account.
    pub username: Option<String>,
    /// The Discord name, for a Discord account.
    pub discord_username: Option<String>,
    /// The Discord email, for a Discord account.
    pub email: Option<String>,
    /// When the account was made.
    pub created_ms: i64,
    /// The last Discord login (password logins are not recorded).
    pub last_login_ms: Option<i64>,
    /// Banned for good.
    pub banned: bool,
    /// Banned until this time.
    pub banned_until_ms: Option<i64>,
    /// Chat muted until this time.
    pub chat_muted_until_ms: Option<i64>,
    /// Jailed until this time.
    pub jailed_until_ms: Option<i64>,
    /// The admin rank (`csr`, `game_master`, `head_admin`), if any.
    pub rank: Option<String>,
}

/// One character as the Players page shows it. Times are Unix ms; coordinates are metres.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlayerCharacterRow {
    /// The character.
    pub character_id: Uuid,
    /// Its account.
    pub account_id: Uuid,
    /// Its name.
    pub name: String,
    /// When it was made.
    pub created_ms: i64,
    /// Its level when it was last online (0 before its first save).
    pub level: i64,
    /// The level (map) of its last saved place.
    pub level_name: Option<String>,
    /// Its last saved place.
    pub position: Option<[f64; 3]>,
    /// When the place was saved.
    pub position_saved_ms: Option<i64>,
}

const MS: &str = "CAST(EXTRACT(EPOCH FROM {}) * 1000 AS BIGINT)";

fn ms(column: &str) -> String {
    MS.replace("{}", column)
}

fn account_select() -> String {
    format!(
        "SELECT a.account_id, a.display_name, p.username, d.discord_username, d.email, {created}, \
         {last_login}, a.banned, {banned_until}, {muted}, {jailed}, r.rank \
         FROM account a \
         LEFT JOIN password_login p ON p.account_id = a.account_id \
         LEFT JOIN discord_login d ON d.account_id = a.account_id \
         LEFT JOIN admin_rank r ON r.account_id = a.account_id",
        created = ms("a.created_at"),
        last_login = ms("d.last_login_at"),
        banned_until = ms("a.banned_until"),
        muted = ms("a.chat_muted_until"),
        jailed = ms("a.jailed_until"),
    )
}

fn character_select() -> String {
    format!(
        "SELECT c.character_id, c.account_id, c.name, {created}, \
         COALESCE((SELECT s.level FROM character_social s WHERE s.character_id = c.character_id), 0), \
         c.level_name, c.pos_x, c.pos_y, c.pos_z, {saved} \
         FROM player_character c",
        created = ms("c.created_at"),
        saved = ms("c.position_saved_at"),
    )
}

type AccountTuple = (
    Uuid,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    Option<i64>,
    bool,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<String>,
);

fn account_of(row: AccountTuple) -> PlayerAccountRow {
    let (
        account_id,
        display_name,
        username,
        discord_username,
        email,
        created_ms,
        last_login_ms,
        banned,
        banned_until_ms,
        chat_muted_until_ms,
        jailed_until_ms,
        rank,
    ) = row;
    PlayerAccountRow {
        account_id,
        display_name,
        username,
        discord_username,
        email,
        created_ms,
        last_login_ms,
        banned,
        banned_until_ms,
        chat_muted_until_ms,
        jailed_until_ms,
        rank,
    }
}

type CharacterTuple = (
    Uuid,
    Uuid,
    String,
    i64,
    i64,
    Option<String>,
    Option<f64>,
    Option<f64>,
    Option<f64>,
    Option<i64>,
);

fn character_of(row: CharacterTuple) -> PlayerCharacterRow {
    let (character_id, account_id, name, created_ms, level, level_name, x, y, z, saved) = row;
    let position = match (x, y, z) {
        (Some(x), Some(y), Some(z)) => Some([x, y, z]),
        _ => None,
    };
    PlayerCharacterRow {
        character_id,
        account_id,
        name,
        created_ms,
        level,
        level_name,
        position,
        position_saved_ms: saved,
    }
}

/// `%text%` for ILIKE, with its own `%`, `_` and `\` taken literally.
pub fn like_pattern(text: &str) -> String {
    let mut pattern = String::with_capacity(text.len() + 2);
    pattern.push('%');
    for character in text.chars() {
        if matches!(character, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(character);
    }
    pattern.push('%');
    pattern
}

/// Accounts whose display name, login name, Discord name or email holds `text` (any case), or
/// whose id is `text`; at most `limit`, newest first.
///
/// # Errors
///
/// [`DbError`] when the database fails.
pub async fn panel_find_accounts(
    global: &PgPool,
    text: &str,
    limit: i64,
) -> Result<Vec<PlayerAccountRow>, DbError> {
    let id = Uuid::parse_str(text.trim()).ok();
    let rows: Vec<AccountTuple> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} WHERE a.display_name ILIKE $1 OR p.username ILIKE $1 OR d.discord_username ILIKE $1 \
         OR d.email ILIKE $1 OR a.account_id = $2 ORDER BY a.created_at DESC LIMIT $3",
        account_select()
    )))
    .bind(like_pattern(text.trim()))
    .bind(id)
    .bind(limit)
    .fetch_all(global)
    .await?;
    Ok(rows.into_iter().map(account_of).collect())
}

/// The accounts of `ids` (those that exist).
///
/// # Errors
///
/// [`DbError`] when the database fails.
pub async fn panel_accounts(
    global: &PgPool,
    ids: &[Uuid],
) -> Result<Vec<PlayerAccountRow>, DbError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<AccountTuple> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} WHERE a.account_id = ANY($1)",
        account_select()
    )))
    .bind(ids)
    .fetch_all(global)
    .await?;
    Ok(rows.into_iter().map(account_of).collect())
}

/// Characters whose name holds `text` (any case), whose id is `text`, or that belong to
/// `accounts`; at most `limit`, by name.
///
/// # Errors
///
/// [`DbError`] when the database fails.
pub async fn panel_find_characters(
    world: &PgPool,
    text: &str,
    accounts: &[Uuid],
    limit: i64,
) -> Result<Vec<PlayerCharacterRow>, DbError> {
    let id = Uuid::parse_str(text.trim()).ok();
    let rows: Vec<CharacterTuple> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} WHERE c.name ILIKE $1 OR c.character_id = $2 OR c.account_id = ANY($3) \
         ORDER BY lower(c.name) LIMIT $4",
        character_select()
    )))
    .bind(like_pattern(text.trim()))
    .bind(id)
    .bind(accounts)
    .bind(limit)
    .fetch_all(world)
    .await?;
    Ok(rows.into_iter().map(character_of).collect())
}

/// The characters named `names` (any case).
///
/// # Errors
///
/// [`DbError`] when the database fails.
pub async fn panel_characters_named(
    world: &PgPool,
    names: &[String],
) -> Result<Vec<PlayerCharacterRow>, DbError> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let keys: Vec<String> = names.iter().map(|name| name.to_lowercase()).collect();
    let rows: Vec<CharacterTuple> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} WHERE lower(c.name) = ANY($1)",
        character_select()
    )))
    .bind(&keys)
    .fetch_all(world)
    .await?;
    Ok(rows.into_iter().map(character_of).collect())
}

/// One character.
///
/// # Errors
///
/// [`DbError`] when the database fails.
pub async fn panel_character(
    world: &PgPool,
    character: Uuid,
) -> Result<Option<PlayerCharacterRow>, DbError> {
    let row: Option<CharacterTuple> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} WHERE c.character_id = $1",
        character_select()
    )))
    .bind(character)
    .fetch_optional(world)
    .await?;
    Ok(row.map(character_of))
}

/// The characters of `account`, by name.
///
/// # Errors
///
/// [`DbError`] when the database fails.
pub async fn panel_characters_of(
    world: &PgPool,
    account: Uuid,
) -> Result<Vec<PlayerCharacterRow>, DbError> {
    let rows: Vec<CharacterTuple> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} WHERE c.account_id = $1 ORDER BY lower(c.name)",
        character_select()
    )))
    .bind(account)
    .fetch_all(world)
    .await?;
    Ok(rows.into_iter().map(character_of).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_patterns_take_wildcards_literally() {
        assert_eq!(like_pattern("Ann"), "%Ann%");
        assert_eq!(like_pattern("a_b%c\\"), "%a\\_b\\%c\\\\%");
    }
}
