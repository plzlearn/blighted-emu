// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where panel users, sessions and the audit log are kept: the `np_panel` schema of the global
//! database, or memory in tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use nw_db::{
    DbError, NewPanelUser, PanelAuditEntry, PanelAuditFilter, PanelAuditRow, PanelUserChange,
    PanelUserRow, PgPool,
};
use uuid::Uuid;

use crate::auth::PanelUser;

/// A store failed.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The name is taken.
    #[error("that username is taken")]
    Taken,
    /// A stored row has a role this program does not know.
    #[error("stored role {0:?} is not known")]
    BadRole(String),
    /// The database failed.
    #[error("database: {0}")]
    Db(#[source] DbError),
}

impl From<DbError> for StoreError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::DuplicateUsername => Self::Taken,
            other => Self::Db(other),
        }
    }
}

fn user_of(row: PanelUserRow) -> Result<PanelUser, StoreError> {
    let role = row.role.clone();
    PanelUser::of(row).ok_or(StoreError::BadRole(role))
}

/// The panel store.
#[derive(Debug, Clone)]
pub enum Store {
    /// The global database (its `np_panel` schema).
    Db(PgPool),
    /// Memory (tests).
    Memory(Arc<Mutex<Memory>>),
}

/// The memory store's tables.
#[derive(Debug, Default)]
pub struct Memory {
    users: Vec<(PanelUserRow, String)>,
    /// Authenticator secret and last accepted step per user.
    totp: HashMap<Uuid, (Vec<u8>, i64)>,
    sessions: HashMap<[u8; 32], (Uuid, i64)>,
    audit: Vec<PanelAuditRow>,
}

impl Store {
    /// An empty memory store.
    pub fn memory() -> Self {
        Self::Memory(Arc::default())
    }

    fn mem(memory: &Mutex<Memory>) -> std::sync::MutexGuard<'_, Memory> {
        memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many panel users there are.
    pub async fn user_count(&self) -> Result<i64, StoreError> {
        match self {
            Self::Db(pool) => Ok(nw_db::panel_user_count(pool).await?),
            Self::Memory(memory) => {
                Ok(i64::try_from(Self::mem(memory).users.len()).unwrap_or(i64::MAX))
            }
        }
    }

    /// Adds a user.
    ///
    /// # Errors
    ///
    /// [`StoreError::Taken`] when the name is taken (without regard to case).
    pub async fn create_user(&self, user: NewPanelUser) -> Result<PanelUser, StoreError> {
        match self {
            Self::Db(pool) => user_of(nw_db::insert_panel_user(pool, &user).await?),
            Self::Memory(memory) => {
                let mut memory = Self::mem(memory);
                let taken = memory
                    .users
                    .iter()
                    .any(|(row, _)| row.username.eq_ignore_ascii_case(&user.username));
                if taken {
                    return Err(StoreError::Taken);
                }
                let row = PanelUserRow {
                    id: user.id,
                    username: user.username,
                    role: user.role,
                    disabled: false,
                    created_by: user.created_by,
                    created_ms: user.created_ms,
                    last_login_ms: None,
                    totp_enabled: false,
                };
                memory.users.push((row.clone(), user.password_hash));
                user_of(row)
            }
        }
    }

    /// The user of `username` (without regard to case) and its password hash.
    pub async fn login(&self, username: &str) -> Result<Option<(PanelUser, String)>, StoreError> {
        let found = match self {
            Self::Db(pool) => nw_db::panel_login(pool, username).await?,
            Self::Memory(memory) => Self::mem(memory)
                .users
                .iter()
                .find(|(row, _)| row.username.eq_ignore_ascii_case(username))
                .cloned(),
        };
        found
            .map(|(row, hash)| Ok((user_of(row)?, hash)))
            .transpose()
    }

    /// Every user, by name.
    pub async fn users(&self) -> Result<Vec<PanelUser>, StoreError> {
        let mut rows = match self {
            Self::Db(pool) => nw_db::panel_users(pool).await?,
            Self::Memory(memory) => Self::mem(memory)
                .users
                .iter()
                .map(|(row, _)| row.clone())
                .collect(),
        };
        rows.sort_by_key(|row| row.username.to_lowercase());
        rows.into_iter().map(user_of).collect()
    }

    /// The user `id`.
    pub async fn user(&self, id: Uuid) -> Result<Option<PanelUser>, StoreError> {
        let row = match self {
            Self::Db(pool) => nw_db::panel_user(pool, id).await?,
            Self::Memory(memory) => Self::mem(memory)
                .users
                .iter()
                .find(|(row, _)| row.id == id)
                .map(|(row, _)| row.clone()),
        };
        row.map(user_of).transpose()
    }

    /// Changes the user `id`; `None` when there is no such user.
    pub async fn update_user(
        &self,
        id: Uuid,
        change: PanelUserChange,
    ) -> Result<Option<PanelUser>, StoreError> {
        let row = match self {
            Self::Db(pool) => nw_db::update_panel_user(pool, id, &change).await?,
            Self::Memory(memory) => {
                let mut memory = Self::mem(memory);
                memory
                    .users
                    .iter_mut()
                    .find(|(row, _)| row.id == id)
                    .map(|(row, hash)| {
                        if let Some(role) = change.role {
                            row.role = role;
                        }
                        if let Some(disabled) = change.disabled {
                            row.disabled = disabled;
                        }
                        if let Some(new_hash) = change.password_hash {
                            *hash = new_hash;
                        }
                        row.clone()
                    })
            }
        };
        row.map(user_of).transpose()
    }

    /// Notes a good login.
    pub async fn logged_in(&self, id: Uuid, now_ms: i64) -> Result<(), StoreError> {
        match self {
            Self::Db(pool) => Ok(nw_db::set_panel_login_time(pool, id, now_ms).await?),
            Self::Memory(memory) => {
                if let Some((row, _)) = Self::mem(memory)
                    .users
                    .iter_mut()
                    .find(|(row, _)| row.id == id)
                {
                    row.last_login_ms = Some(now_ms);
                }
                Ok(())
            }
        }
    }

    /// The authenticator secret of `id`, if it has one.
    pub async fn totp_secret(&self, id: Uuid) -> Result<Option<Vec<u8>>, StoreError> {
        match self {
            Self::Db(pool) => Ok(nw_db::panel_totp_secret(pool, id).await?),
            Self::Memory(memory) => Ok(Self::mem(memory)
                .totp
                .get(&id)
                .map(|(secret, _)| secret.clone())),
        }
    }

    /// Notes that a code of `step` was accepted for `id`; `false` for a replayed code (that
    /// step or a later one was accepted already).
    pub async fn claim_totp_step(&self, id: Uuid, step: i64) -> Result<bool, StoreError> {
        match self {
            Self::Db(pool) => Ok(nw_db::claim_panel_totp_step(pool, id, step).await?),
            Self::Memory(memory) => {
                Ok(Self::mem(memory)
                    .totp
                    .get_mut(&id)
                    .is_some_and(|(_, last)| {
                        let fresh = *last < step;
                        if fresh {
                            *last = step;
                        }
                        fresh
                    }))
            }
        }
    }

    /// Sets up the authenticator `secret` of `id` (its code of `step` was accepted); `false`
    /// when it has one already.
    pub async fn enable_totp(
        &self,
        id: Uuid,
        secret: &[u8],
        step: i64,
    ) -> Result<bool, StoreError> {
        match self {
            Self::Db(pool) => Ok(nw_db::enable_panel_totp(pool, id, secret, step).await?),
            Self::Memory(memory) => {
                let mut memory = Self::mem(memory);
                let Some((row, _)) = memory.users.iter_mut().find(|(row, _)| row.id == id) else {
                    return Ok(false);
                };
                if row.totp_enabled {
                    return Ok(false);
                }
                row.totp_enabled = true;
                memory.totp.insert(id, (secret.to_vec(), step));
                Ok(true)
            }
        }
    }

    /// Removes the authenticator of `id` and forgets its last login (it sets up a new one at
    /// the next login); `false` when there is no such user.
    pub async fn reset_totp(&self, id: Uuid) -> Result<bool, StoreError> {
        match self {
            Self::Db(pool) => Ok(nw_db::reset_panel_totp(pool, id).await?),
            Self::Memory(memory) => {
                let mut memory = Self::mem(memory);
                let Some((row, _)) = memory.users.iter_mut().find(|(row, _)| row.id == id) else {
                    return Ok(false);
                };
                row.totp_enabled = false;
                row.last_login_ms = None;
                memory.totp.remove(&id);
                Ok(true)
            }
        }
    }

    /// Opens a session.
    pub async fn open_session(
        &self,
        token_hash: [u8; 32],
        user: Uuid,
        now_ms: i64,
        expires_ms: i64,
    ) -> Result<(), StoreError> {
        match self {
            Self::Db(pool) => {
                Ok(
                    nw_db::insert_panel_session(pool, &token_hash, user, now_ms, expires_ms)
                        .await?,
                )
            }
            Self::Memory(memory) => {
                Self::mem(memory)
                    .sessions
                    .insert(token_hash, (user, expires_ms));
                Ok(())
            }
        }
    }

    /// The user of a live session at `now_ms` whose user is not disabled; the session then
    /// lives until `expires_ms`.
    pub async fn session_user(
        &self,
        token_hash: [u8; 32],
        now_ms: i64,
        expires_ms: i64,
    ) -> Result<Option<PanelUser>, StoreError> {
        let row = match self {
            Self::Db(pool) => {
                nw_db::panel_session_user(pool, &token_hash, now_ms, expires_ms).await?
            }
            Self::Memory(memory) => {
                let mut memory = Self::mem(memory);
                let Some((user, expires)) = memory.sessions.get(&token_hash).copied() else {
                    return Ok(None);
                };
                let row = memory
                    .users
                    .iter()
                    .find(|(row, _)| row.id == user && !row.disabled)
                    .map(|(row, _)| row.clone());
                if expires <= now_ms || row.is_none() {
                    return Ok(None);
                }
                memory.sessions.insert(token_hash, (user, expires_ms));
                row
            }
        };
        row.map(user_of).transpose()
    }

    /// Ends one session.
    pub async fn close_session(&self, token_hash: [u8; 32]) -> Result<(), StoreError> {
        match self {
            Self::Db(pool) => Ok(nw_db::delete_panel_session(pool, &token_hash).await?),
            Self::Memory(memory) => {
                Self::mem(memory).sessions.remove(&token_hash);
                Ok(())
            }
        }
    }

    /// Ends every session of `user`.
    pub async fn close_sessions_of(&self, user: Uuid) -> Result<(), StoreError> {
        match self {
            Self::Db(pool) => Ok(nw_db::delete_panel_sessions_of(pool, user).await?),
            Self::Memory(memory) => {
                Self::mem(memory)
                    .sessions
                    .retain(|_, (owner, _)| *owner != user);
                Ok(())
            }
        }
    }

    /// Removes the sessions that expired at `now_ms`.
    pub async fn sweep_sessions(&self, now_ms: i64) -> Result<u64, StoreError> {
        match self {
            Self::Db(pool) => Ok(nw_db::delete_expired_panel_sessions(pool, now_ms).await?),
            Self::Memory(memory) => {
                let mut memory = Self::mem(memory);
                let before = memory.sessions.len();
                memory.sessions.retain(|_, (_, expires)| *expires > now_ms);
                Ok(u64::try_from(before - memory.sessions.len()).unwrap_or(0))
            }
        }
    }

    /// Adds an audit row.
    pub async fn audit(&self, at_ms: i64, entry: PanelAuditEntry) -> Result<(), StoreError> {
        match self {
            Self::Db(pool) => {
                nw_db::insert_panel_audit(pool, at_ms, &entry).await?;
                Ok(())
            }
            Self::Memory(memory) => {
                let mut memory = Self::mem(memory);
                let id = i64::try_from(memory.audit.len()).unwrap_or(i64::MAX) + 1;
                memory.audit.push(PanelAuditRow { id, at_ms, entry });
                Ok(())
            }
        }
    }

    /// The newest `limit` audit rows, newest first.
    pub async fn audit_rows(&self, limit: i64) -> Result<Vec<PanelAuditRow>, StoreError> {
        match self {
            Self::Db(pool) => Ok(nw_db::panel_audit_rows(pool, limit).await?),
            Self::Memory(memory) => Ok(Self::mem(memory)
                .audit
                .iter()
                .rev()
                .take(usize::try_from(limit).unwrap_or(0))
                .cloned()
                .collect()),
        }
    }

    /// The audit rows `filter` asks for, newest first.
    pub async fn audit_find(
        &self,
        filter: &PanelAuditFilter,
    ) -> Result<Vec<PanelAuditRow>, StoreError> {
        match self {
            Self::Db(pool) => Ok(nw_db::panel_audit_find(pool, filter).await?),
            Self::Memory(memory) => {
                let holds = |field: &str, part: &Option<String>| {
                    part.as_ref()
                        .is_none_or(|part| field.to_lowercase().contains(&part.to_lowercase()))
                };
                Ok(Self::mem(memory)
                    .audit
                    .iter()
                    .rev()
                    .filter(|row| holds(&row.entry.username, &filter.username))
                    .filter(|row| {
                        filter
                            .action
                            .as_ref()
                            .is_none_or(|action| *action == row.entry.action)
                    })
                    .filter(|row| {
                        holds(&row.entry.target, &filter.text)
                            || holds(&row.entry.detail.to_string(), &filter.text)
                    })
                    .filter(|row| {
                        filter
                            .result
                            .as_ref()
                            .is_none_or(|result| row.entry.result.starts_with(result.as_str()))
                    })
                    .filter(|row| filter.before.is_none_or(|before| row.id < before))
                    .take(usize::try_from(filter.limit).unwrap_or(0))
                    .cloned()
                    .collect())
            }
        }
    }

    /// The actions in the audit log, in name order.
    pub async fn audit_actions(&self) -> Result<Vec<String>, StoreError> {
        match self {
            Self::Db(pool) => Ok(nw_db::panel_audit_actions(pool).await?),
            Self::Memory(memory) => {
                let actions: std::collections::BTreeSet<String> = Self::mem(memory)
                    .audit
                    .iter()
                    .map(|row| row.entry.action.clone())
                    .collect();
                Ok(actions.into_iter().collect())
            }
        }
    }
}
