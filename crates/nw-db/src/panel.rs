// SPDX-License-Identifier: AGPL-3.0-or-later
//! Users, sessions and the audit log of the server panel (`np-panel`), in the `np_panel` schema
//! of the global database. The schema has its own migrations ([`PANEL_MIGRATOR`]), applied by
//! the panel at start: a global migration would stop edge-http and blighted-admin, which need
//! the global schema at exactly their version. The panel pool searches `np_panel` first and
//! then `public`, so the panel still reads the game tables. Times are Unix milliseconds.

use serde::Serialize;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::connect::{DatabaseConfig, connect_options};
use crate::error::{DbError, is_unique_violation};
use crate::panel_players::like_pattern;

/// The schema of the panel tables.
pub const PANEL_SCHEMA: &str = "np_panel";
/// Migrations of the panel schema.
pub static PANEL_MIGRATOR: Migrator = sqlx::migrate!("./migrations/panel");
/// The unique index of the usernames (without regard to case).
const USERNAME_KEY: &str = "panel_user_username_key";
/// The columns of a [`PanelUserRow`], in its order.
const USER_COLUMNS: &str = "panel_user.id, panel_user.username, panel_user.role, panel_user.disabled, \
     panel_user.created_by, panel_user.created_ms, panel_user.last_login_ms, \
     (panel_user.totp_secret IS NOT NULL)";

/// A pool for the panel: its connections search `np_panel`, then `public`. Makes the schema when
/// it is not there and applies the panel migrations.
///
/// # Errors
///
/// When the database cannot be reached or a migration fails.
pub async fn connect_panel(database: &DatabaseConfig, password: &str) -> Result<PgPool, DbError> {
    let options = connect_options(database, password)?;
    let setup = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE SCHEMA IF NOT EXISTS {PANEL_SCHEMA}"
    )))
    .execute(&setup)
    .await?;
    setup.close().await;
    let pool = PgPoolOptions::new()
        .max_connections(database.max_connections)
        .after_connect(|connection, _meta| {
            Box::pin(async move {
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "SET search_path TO {PANEL_SCHEMA}, public"
                )))
                .execute(&mut *connection)
                .await?;
                Ok(())
            })
        })
        .connect_with(options)
        .await?;
    PANEL_MIGRATOR.run(&pool).await?;
    Ok(pool)
}

/// A panel user, without the password hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PanelUserRow {
    /// The user.
    pub id: Uuid,
    /// The login name, as written when made.
    pub username: String,
    /// The stored role name.
    pub role: String,
    /// A disabled user cannot log in.
    pub disabled: bool,
    /// The user that made this one; `None` for one made on the command line.
    pub created_by: Option<Uuid>,
    /// When it was made.
    pub created_ms: i64,
    /// The last good login.
    pub last_login_ms: Option<i64>,
    /// Whether the user has set up an authenticator app.
    pub totp_enabled: bool,
}

type UserRecord = (
    Uuid,
    String,
    String,
    bool,
    Option<Uuid>,
    i64,
    Option<i64>,
    bool,
);
/// A [`UserRecord`] with the password hash.
type LoginRecord = (
    Uuid,
    String,
    String,
    bool,
    Option<Uuid>,
    i64,
    Option<i64>,
    bool,
    String,
);

impl PanelUserRow {
    fn of(record: UserRecord) -> Self {
        let (id, username, role, disabled, created_by, created_ms, last_login_ms, totp_enabled) =
            record;
        Self {
            id,
            username,
            role,
            disabled,
            created_by,
            created_ms,
            last_login_ms,
            totp_enabled,
        }
    }
}

/// A new panel user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPanelUser {
    /// The user.
    pub id: Uuid,
    /// The login name.
    pub username: String,
    /// The Argon2id hash of the password.
    pub password_hash: String,
    /// The role name.
    pub role: String,
    /// The user that makes it.
    pub created_by: Option<Uuid>,
    /// Now.
    pub created_ms: i64,
}

/// What to change of a panel user; `None` keeps a value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PanelUserChange {
    /// A new role name.
    pub role: Option<String>,
    /// Disable or enable.
    pub disabled: Option<bool>,
    /// A new password hash.
    pub password_hash: Option<String>,
}

/// How many panel users there are.
pub async fn panel_user_count(pool: &PgPool) -> Result<i64, DbError> {
    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM panel_user")
        .fetch_one(pool)
        .await?;
    Ok(count)
}

/// Adds a panel user.
///
/// # Errors
///
/// [`DbError::DuplicateUsername`] when the name is taken (without regard to case).
pub async fn insert_panel_user(
    pool: &PgPool,
    user: &NewPanelUser,
) -> Result<PanelUserRow, DbError> {
    let inserted = sqlx::query_as::<_, UserRecord>(sqlx::AssertSqlSafe(format!(
        "INSERT INTO panel_user (id, username, password_hash, role, created_by, created_ms) \
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING {USER_COLUMNS}"
    )))
    .bind(user.id)
    .bind(&user.username)
    .bind(&user.password_hash)
    .bind(&user.role)
    .bind(user.created_by)
    .bind(user.created_ms)
    .fetch_one(pool)
    .await;
    match inserted {
        Ok(record) => Ok(PanelUserRow::of(record)),
        Err(error) if is_unique_violation(&error, USERNAME_KEY) => Err(DbError::DuplicateUsername),
        Err(error) => Err(error.into()),
    }
}

/// The user of `username` (without regard to case) and its password hash.
pub async fn panel_login(
    pool: &PgPool,
    username: &str,
) -> Result<Option<(PanelUserRow, String)>, DbError> {
    let row: Option<LoginRecord> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {USER_COLUMNS}, panel_user.password_hash FROM panel_user \
             WHERE lower(username) = lower($1)"
    )))
    .bind(username)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(
        |(id, name, role, disabled, by, created, last, totp, hash)| {
            (
                PanelUserRow::of((id, name, role, disabled, by, created, last, totp)),
                hash,
            )
        },
    ))
}

/// The panel user `id`.
pub async fn panel_user(pool: &PgPool, id: Uuid) -> Result<Option<PanelUserRow>, DbError> {
    let row: Option<UserRecord> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {USER_COLUMNS} FROM panel_user WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(PanelUserRow::of))
}

/// Every panel user, by name.
pub async fn panel_users(pool: &PgPool) -> Result<Vec<PanelUserRow>, DbError> {
    let rows: Vec<UserRecord> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {USER_COLUMNS} FROM panel_user ORDER BY lower(username)"
    )))
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(PanelUserRow::of).collect())
}

/// Changes the panel user `id`; `None` when there is no such user.
pub async fn update_panel_user(
    pool: &PgPool,
    id: Uuid,
    change: &PanelUserChange,
) -> Result<Option<PanelUserRow>, DbError> {
    let row: Option<UserRecord> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE panel_user SET role = COALESCE($2, role), disabled = COALESCE($3, disabled), \
         password_hash = COALESCE($4, password_hash) WHERE id = $1 RETURNING {USER_COLUMNS}"
    )))
    .bind(id)
    .bind(change.role.as_deref())
    .bind(change.disabled)
    .bind(change.password_hash.as_deref())
    .fetch_optional(pool)
    .await?;
    Ok(row.map(PanelUserRow::of))
}

/// Notes a good login of `id` at `now_ms`.
pub async fn set_panel_login_time(pool: &PgPool, id: Uuid, now_ms: i64) -> Result<(), DbError> {
    sqlx::query("UPDATE panel_user SET last_login_ms = $2 WHERE id = $1")
        .bind(id)
        .bind(now_ms)
        .execute(pool)
        .await?;
    Ok(())
}

/// The authenticator secret of the panel user `id`, if it has one.
pub async fn panel_totp_secret(pool: &PgPool, id: Uuid) -> Result<Option<Vec<u8>>, DbError> {
    let row: Option<(Option<Vec<u8>>,)> =
        sqlx::query_as("SELECT totp_secret FROM panel_user WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    Ok(row.and_then(|(secret,)| secret))
}

/// Notes that a code of `step` was accepted for `id`; `false` when a code of that step or a
/// later one was accepted already (a replayed code).
pub async fn claim_panel_totp_step(pool: &PgPool, id: Uuid, step: i64) -> Result<bool, DbError> {
    let done = sqlx::query(
        "UPDATE panel_user SET totp_last_step = $2 WHERE id = $1 \
         AND totp_secret IS NOT NULL AND (totp_last_step IS NULL OR totp_last_step < $2)",
    )
    .bind(id)
    .bind(step)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Sets up the authenticator `secret` of `id`, whose code of `step` was just accepted; `false`
/// when the user has one already (or is gone).
pub async fn enable_panel_totp(
    pool: &PgPool,
    id: Uuid,
    secret: &[u8],
    step: i64,
) -> Result<bool, DbError> {
    let done = sqlx::query(
        "UPDATE panel_user SET totp_secret = $2, totp_last_step = $3 \
         WHERE id = $1 AND totp_secret IS NULL",
    )
    .bind(id)
    .bind(secret)
    .bind(step)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Removes the authenticator of `id` and forgets its last login, so the user sets up a new one
/// at the next login, like a new user; `false` when there is no such user.
pub async fn reset_panel_totp(pool: &PgPool, id: Uuid) -> Result<bool, DbError> {
    let done = sqlx::query(
        "UPDATE panel_user SET totp_secret = NULL, totp_last_step = NULL, last_login_ms = NULL \
         WHERE id = $1",
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Opens a session of `user` whose token hashes to `token_hash`.
pub async fn insert_panel_session(
    pool: &PgPool,
    token_hash: &[u8],
    user: Uuid,
    now_ms: i64,
    expires_ms: i64,
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO panel_session (token_hash, user_id, created_ms, expires_ms) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(token_hash)
    .bind(user)
    .bind(now_ms)
    .bind(expires_ms)
    .execute(pool)
    .await?;
    Ok(())
}

/// The user of a session that has not expired at `now_ms` and whose user is not disabled; the
/// session then lives until `expires_ms`.
pub async fn panel_session_user(
    pool: &PgPool,
    token_hash: &[u8],
    now_ms: i64,
    expires_ms: i64,
) -> Result<Option<PanelUserRow>, DbError> {
    let row: Option<UserRecord> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE panel_session SET expires_ms = $3 FROM panel_user \
         WHERE panel_session.token_hash = $1 AND panel_session.expires_ms > $2 \
         AND panel_user.id = panel_session.user_id AND NOT panel_user.disabled \
         RETURNING {USER_COLUMNS}"
    )))
    .bind(token_hash)
    .bind(now_ms)
    .bind(expires_ms)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(PanelUserRow::of))
}

/// Ends the session whose token hashes to `token_hash`.
pub async fn delete_panel_session(pool: &PgPool, token_hash: &[u8]) -> Result<(), DbError> {
    sqlx::query("DELETE FROM panel_session WHERE token_hash = $1")
        .bind(token_hash)
        .execute(pool)
        .await?;
    Ok(())
}

/// Ends every session of `user`.
pub async fn delete_panel_sessions_of(pool: &PgPool, user: Uuid) -> Result<(), DbError> {
    sqlx::query("DELETE FROM panel_session WHERE user_id = $1")
        .bind(user)
        .execute(pool)
        .await?;
    Ok(())
}

/// Removes the sessions that expired at `now_ms`; returns how many.
pub async fn delete_expired_panel_sessions(pool: &PgPool, now_ms: i64) -> Result<u64, DbError> {
    let done = sqlx::query("DELETE FROM panel_session WHERE expires_ms <= $1")
        .bind(now_ms)
        .execute(pool)
        .await?;
    Ok(done.rows_affected())
}

/// A new panel audit row.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PanelAuditEntry {
    /// The panel user; `None` for a failed login of an unknown name.
    pub user: Option<Uuid>,
    /// Its name at the time (or the name tried).
    pub username: String,
    /// The action, for example `login` or `server_restart`.
    pub action: String,
    /// What it acted on.
    pub target: String,
    /// The action's values.
    pub detail: serde_json::Value,
    /// `done`, `refused: <why>`, `failed: <why>`.
    pub result: String,
}

/// A stored panel audit row.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PanelAuditRow {
    /// Row id, rising.
    pub id: i64,
    /// When.
    pub at_ms: i64,
    /// The entry.
    #[serde(flatten)]
    pub entry: PanelAuditEntry,
}

/// Adds a panel audit row; returns its id.
pub async fn insert_panel_audit(
    pool: &PgPool,
    at_ms: i64,
    entry: &PanelAuditEntry,
) -> Result<i64, DbError> {
    let (id,): (i64,) = sqlx::query_as(
        "INSERT INTO panel_audit (at_ms, user_id, username, action, target, detail, result) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(at_ms)
    .bind(entry.user)
    .bind(&entry.username)
    .bind(&entry.action)
    .bind(&entry.target)
    .bind(&entry.detail)
    .bind(&entry.result)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

type AuditRecord = (
    i64,
    i64,
    Option<Uuid>,
    String,
    String,
    String,
    serde_json::Value,
    String,
);

/// What an audit search asks for; every filter is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PanelAuditFilter {
    /// Part of the user name, any case.
    pub username: Option<String>,
    /// This action exactly.
    pub action: Option<String>,
    /// Part of the target or the values, any case.
    pub text: Option<String>,
    /// Results that start with this (`done`, `refused`, `failed`).
    pub result: Option<String>,
    /// Only rows older than this id (the next page).
    pub before: Option<i64>,
    /// Most rows.
    pub limit: i64,
}

/// The audit rows `filter` asks for, newest first.
///
/// # Errors
///
/// [`DbError::Database`] when the query fails.
pub async fn panel_audit_find(
    pool: &PgPool,
    filter: &PanelAuditFilter,
) -> Result<Vec<PanelAuditRow>, DbError> {
    let mut query: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT id, at_ms, user_id, username, action, target, detail, result FROM panel_audit \
         WHERE TRUE",
    );
    if let Some(username) = &filter.username {
        query
            .push(" AND username ILIKE ")
            .push_bind(like_pattern(username));
    }
    if let Some(action) = &filter.action {
        query.push(" AND action = ").push_bind(action);
    }
    if let Some(text) = &filter.text {
        let pattern = like_pattern(text);
        query
            .push(" AND (target ILIKE ")
            .push_bind(pattern.clone())
            .push(" OR detail::text ILIKE ")
            .push_bind(pattern)
            .push(")");
    }
    if let Some(result) = &filter.result {
        query
            .push(" AND result LIKE ")
            .push_bind(format!("{}%", result.replace(['%', '_', '\\'], "")));
    }
    if let Some(before) = filter.before {
        query.push(" AND id < ").push_bind(before);
    }
    query
        .push(" ORDER BY id DESC LIMIT ")
        .push_bind(filter.limit);
    let rows: Vec<AuditRecord> = query.build_query_as().fetch_all(pool).await?;
    Ok(rows.into_iter().map(audit_row).collect())
}

/// The actions in the audit log, in name order.
///
/// # Errors
///
/// [`DbError::Database`] when the query fails.
pub async fn panel_audit_actions(pool: &PgPool) -> Result<Vec<String>, DbError> {
    let rows: Vec<(String,)> =
        sqlx::query_as("SELECT DISTINCT action FROM panel_audit ORDER BY action")
            .fetch_all(pool)
            .await?;
    Ok(rows.into_iter().map(|(action,)| action).collect())
}

fn audit_row(
    (id, at_ms, user, username, action, target, detail, result): AuditRecord,
) -> PanelAuditRow {
    PanelAuditRow {
        id,
        at_ms,
        entry: PanelAuditEntry {
            user,
            username,
            action,
            target,
            detail,
            result,
        },
    }
}

/// The newest `limit` panel audit rows, newest first.
pub async fn panel_audit_rows(pool: &PgPool, limit: i64) -> Result<Vec<PanelAuditRow>, DbError> {
    let rows: Vec<AuditRecord> = sqlx::query_as(
        "SELECT id, at_ms, user_id, username, action, target, detail, result FROM panel_audit \
         ORDER BY id DESC LIMIT $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, at_ms, user, username, action, target, detail, result)| PanelAuditRow {
                id,
                at_ms,
                entry: PanelAuditEntry {
                    user,
                    username,
                    action,
                    target,
                    detail,
                    result,
                },
            },
        )
        .collect())
}

#[cfg(all(test, feature = "infra"))]
mod infra_tests {
    use super::*;
    use crate::test_db::with_test_schema;

    const NOW: i64 = 1_000;
    const LATER: i64 = 5_000;
    const HASH: &[u8] = &[7; 32];

    fn new_user(name: &str) -> NewPanelUser {
        NewPanelUser {
            id: Uuid::new_v4(),
            username: name.to_owned(),
            password_hash: "$argon2id$x".to_owned(),
            role: "owner".to_owned(),
            created_by: None,
            created_ms: NOW,
        }
    }

    #[tokio::test]
    async fn users_are_unique_without_case_and_change() {
        with_test_schema(async |pool| {
            PANEL_MIGRATOR.run(pool).await.expect("migrate");
            let made = insert_panel_user(pool, &new_user("Jake"))
                .await
                .expect("insert");
            let duplicate = insert_panel_user(pool, &new_user("jake")).await;
            assert!(matches!(duplicate, Err(DbError::DuplicateUsername)));
            let (found, hash) = panel_login(pool, "JAKE")
                .await
                .expect("login")
                .expect("user");
            assert_eq!((found.id, hash.as_str()), (made.id, "$argon2id$x"));
            let change = PanelUserChange {
                role: Some("viewer".to_owned()),
                disabled: Some(true),
                password_hash: None,
            };
            let changed = update_panel_user(pool, made.id, &change)
                .await
                .expect("update")
                .expect("user");
            assert_eq!((changed.role.as_str(), changed.disabled), ("viewer", true));
            assert_eq!(panel_user_count(pool).await.expect("count"), 1);
        })
        .await;
    }

    #[tokio::test]
    async fn a_session_lives_until_it_expires_or_its_user_is_disabled() {
        with_test_schema(async |pool| {
            PANEL_MIGRATOR.run(pool).await.expect("migrate");
            let user = insert_panel_user(pool, &new_user("jake"))
                .await
                .expect("insert");
            insert_panel_session(pool, HASH, user.id, NOW, LATER)
                .await
                .expect("session");
            let seen = panel_session_user(pool, HASH, NOW + 1, LATER + 1)
                .await
                .expect("read");
            assert_eq!(seen.map(|row| row.id), Some(user.id));
            let expired = panel_session_user(pool, HASH, LATER + 2, LATER + 3)
                .await
                .expect("read");
            assert!(expired.is_none());
            assert_eq!(
                delete_expired_panel_sessions(pool, LATER + 2)
                    .await
                    .expect("delete"),
                1
            );
            insert_panel_session(pool, HASH, user.id, NOW, LATER)
                .await
                .expect("again");
            let off = PanelUserChange {
                disabled: Some(true),
                ..PanelUserChange::default()
            };
            update_panel_user(pool, user.id, &off)
                .await
                .expect("disable");
            assert!(
                panel_session_user(pool, HASH, NOW, LATER)
                    .await
                    .expect("read")
                    .is_none()
            );
        })
        .await;
    }

    #[tokio::test]
    async fn an_authenticator_is_set_up_once_and_each_step_counts_once() {
        with_test_schema(async |pool| {
            PANEL_MIGRATOR.run(pool).await.expect("migrate");
            let user = insert_panel_user(pool, &new_user("jake"))
                .await
                .expect("insert");
            assert!(!user.totp_enabled);
            assert_eq!(panel_totp_secret(pool, user.id).await.expect("read"), None);
            assert!(
                !claim_panel_totp_step(pool, user.id, 1)
                    .await
                    .expect("claim")
            );
            assert!(
                enable_panel_totp(pool, user.id, b"secret", 10)
                    .await
                    .expect("on")
            );
            assert!(
                !enable_panel_totp(pool, user.id, b"other", 11)
                    .await
                    .expect("again")
            );
            assert_eq!(
                panel_totp_secret(pool, user.id).await.expect("read"),
                Some(b"secret".to_vec())
            );
            assert!(
                !claim_panel_totp_step(pool, user.id, 10)
                    .await
                    .expect("replay")
            );
            assert!(
                claim_panel_totp_step(pool, user.id, 11)
                    .await
                    .expect("next")
            );
            assert!(
                !claim_panel_totp_step(pool, user.id, 11)
                    .await
                    .expect("replay")
            );
            set_panel_login_time(pool, user.id, NOW)
                .await
                .expect("login");
            let (found, _) = panel_login(pool, "jake")
                .await
                .expect("login")
                .expect("user");
            assert!(found.totp_enabled);
            assert!(reset_panel_totp(pool, user.id).await.expect("reset"));
            let row = panel_user(pool, user.id)
                .await
                .expect("read")
                .expect("user");
            assert_eq!((row.totp_enabled, row.last_login_ms), (false, None));
        })
        .await;
    }

    #[tokio::test]
    async fn audit_rows_come_newest_first() {
        with_test_schema(async |pool| {
            PANEL_MIGRATOR.run(pool).await.expect("migrate");
            for action in ["login", "server_restart"] {
                let entry = PanelAuditEntry {
                    user: None,
                    username: "jake".to_owned(),
                    action: action.to_owned(),
                    target: "every server".to_owned(),
                    detail: serde_json::json!({}),
                    result: "done".to_owned(),
                };
                insert_panel_audit(pool, NOW, &entry).await.expect("audit");
            }
            let rows = panel_audit_rows(pool, 10).await.expect("rows");
            let actions: Vec<&str> = rows.iter().map(|row| row.entry.action.as_str()).collect();
            assert_eq!(actions, ["server_restart", "login"]);
            let filter =
                |action: Option<&str>, text: Option<&str>, before: Option<i64>| PanelAuditFilter {
                    action: action.map(str::to_owned),
                    text: text.map(str::to_owned),
                    before,
                    limit: 10,
                    ..PanelAuditFilter::default()
                };
            let found = panel_audit_find(pool, &filter(Some("login"), None, None))
                .await
                .expect("find");
            assert_eq!(found.len(), 1);
            let none = panel_audit_find(pool, &filter(None, Some("nobody"), None))
                .await
                .expect("find");
            assert!(none.is_empty());
            let older = panel_audit_find(pool, &filter(None, Some("EVERY"), Some(rows[0].id)))
                .await
                .expect("find");
            assert_eq!(older.len(), 1);
            assert_eq!(older[0].entry.action, "login");
            let actions = panel_audit_actions(pool).await.expect("actions");
            assert_eq!(actions, ["login", "server_restart"]);
        })
        .await;
    }
}
