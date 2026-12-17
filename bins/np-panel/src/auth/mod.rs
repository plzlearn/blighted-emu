// SPDX-License-Identifier: AGPL-3.0-or-later
//! Panel users and their sessions (server panel plan section 2): roles, the rules for names and
//! passwords, session tokens and the login lockout. Panel users are not game accounts.

pub mod api;
pub mod store;
pub mod totp;

use std::collections::HashMap;

use axum::http::{HeaderMap, header};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// The session cookie.
pub const SESSION_COOKIE: &str = "np_panel_session";
/// A session lives this long after its last request.
pub const SESSION_IDLE_MS: u64 = 12 * 60 * 60 * 1000;
/// Bytes of a session token.
const TOKEN_BYTES: usize = 32;
/// Failed logins in [`FAIL_WINDOW_MS`] that lock a username.
pub const LOCK_FAILS: usize = 5;
/// Window of the failed logins that count.
pub const FAIL_WINDOW_MS: u64 = 10 * 60 * 1000;
/// How long a username stays locked.
pub const LOCK_MS: u64 = 15 * 60 * 1000;
/// Length of a username.
pub const USERNAME_MIN: usize = 3;
/// Most characters of a username.
pub const USERNAME_MAX: usize = 32;
/// Shortest password.
pub const PASSWORD_MIN: usize = 10;
/// Longest password, in bytes (Argon2 takes any length; this keeps requests small).
pub const PASSWORD_MAX: usize = 256;

/// A panel role, lowest first: a higher role can do all a lower one can.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Reads everything.
    Viewer,
    /// Kicks, teleports, temporary bans, chat tools.
    Moderator,
    /// Server control, permanent bans, game admin ranks, the item builder.
    Admin,
    /// Everything, and the panel users.
    Owner,
}

/// Every role with its stored name, lowest first.
pub const ROLES: [(Role, &str); 4] = [
    (Role::Viewer, "viewer"),
    (Role::Moderator, "moderator"),
    (Role::Admin, "admin"),
    (Role::Owner, "owner"),
];

impl Role {
    /// The stored name.
    pub fn name(self) -> &'static str {
        ROLES
            .iter()
            .find(|(role, _)| *role == self)
            .map_or("", |(_, name)| name)
    }

    /// The role of a stored name.
    pub fn from_name(name: &str) -> Option<Self> {
        ROLES
            .iter()
            .find(|(_, known)| *known == name)
            .map(|(role, _)| *role)
    }
}

/// A panel user as the routes see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PanelUser {
    /// The user.
    pub id: Uuid,
    /// The login name.
    pub username: String,
    /// The role.
    pub role: Role,
    /// A disabled user cannot log in.
    pub disabled: bool,
    /// The user that made this one.
    pub created_by: Option<Uuid>,
    /// When it was made, Unix ms.
    pub created_ms: i64,
    /// The last good login, Unix ms.
    pub last_login_ms: Option<i64>,
    /// Whether the user has set up an authenticator app.
    pub totp_enabled: bool,
}

impl PanelUser {
    /// The user of a stored row; `None` when its role name is unknown.
    pub fn of(row: nw_db::PanelUserRow) -> Option<Self> {
        Some(Self {
            id: row.id,
            username: row.username,
            role: Role::from_name(&row.role)?,
            disabled: row.disabled,
            created_by: row.created_by,
            created_ms: row.created_ms,
            last_login_ms: row.last_login_ms,
            totp_enabled: row.totp_enabled,
        })
    }
}

/// Why a name or a password is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CredentialError {
    /// See [`USERNAME_MIN`], [`USERNAME_MAX`]: letters, digits, `_`, `-` and `.`.
    #[error("a username has 3 to 32 letters, digits, '_', '-' or '.'")]
    Username,
    /// See [`PASSWORD_MIN`] and [`PASSWORD_MAX`].
    #[error("a password has 10 to 256 bytes")]
    Password,
}

/// Checks a new username.
///
/// # Errors
///
/// [`CredentialError::Username`] when it breaks the rules.
pub fn check_username(name: &str) -> Result<(), CredentialError> {
    let length = name.chars().count();
    let allowed = |letter: char| letter.is_ascii_alphanumeric() || "_-.".contains(letter);
    if (USERNAME_MIN..=USERNAME_MAX).contains(&length) && name.chars().all(allowed) {
        Ok(())
    } else {
        Err(CredentialError::Username)
    }
}

/// Checks a new password.
///
/// # Errors
///
/// [`CredentialError::Password`] when it is too short or too long.
pub fn check_password(password: &str) -> Result<(), CredentialError> {
    if password.chars().count() >= PASSWORD_MIN && password.len() <= PASSWORD_MAX {
        Ok(())
    } else {
        Err(CredentialError::Password)
    }
}

/// A new session token, as hex.
///
/// # Errors
///
/// When the system has no randomness.
pub fn new_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0_u8; TOKEN_BYTES];
    getrandom::fill(&mut bytes)?;
    Ok(hex::encode(bytes))
}

/// The stored form of a token: its SHA-256.
pub fn token_hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// The session token of a request's cookies.
pub fn session_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == SESSION_COOKIE)
        .map(|(_, value)| value.to_owned())
}

/// The `Set-Cookie` value of a session token; `secure` adds `Secure` (HTTPS only). Its `Max-Age`
/// is the idle time of a session; every request with the session sends it again, so the cookie
/// ends when the session does, not a fixed time after the login.
pub fn session_cookie(token: &str, secure: bool) -> String {
    let max_age_s = SESSION_IDLE_MS / 1000;
    let secure = if secure { "; Secure" } else { "" };
    format!(
        "{SESSION_COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age_s}{secure}"
    )
}

/// The `Set-Cookie` value that removes the session cookie.
pub fn cleared_cookie(secure: bool) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!("{SESSION_COOKIE}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0{secure}")
}

/// Recent failed logins per username (lower case) and the locked names.
#[derive(Debug, Default)]
pub struct Lockout {
    fails: HashMap<String, Vec<u64>>,
    locked_until: HashMap<String, u64>,
}

impl Lockout {
    /// Whether `username` is locked at `now_ms`.
    pub fn locked(&self, username: &str, now_ms: u64) -> bool {
        self.locked_until
            .get(&username.to_lowercase())
            .is_some_and(|until| now_ms < *until)
    }

    /// Counts a failed login; the [`LOCK_FAILS`]th in the window locks the name.
    pub fn failed(&mut self, username: &str, now_ms: u64) {
        let key = username.to_lowercase();
        let fails = self.fails.entry(key.clone()).or_default();
        fails.retain(|at| now_ms.saturating_sub(*at) < FAIL_WINDOW_MS);
        fails.push(now_ms);
        if fails.len() >= LOCK_FAILS {
            fails.clear();
            self.locked_until
                .insert(key, now_ms.saturating_add(LOCK_MS));
        }
        self.locked_until.retain(|_, until| now_ms < *until);
    }

    /// Forgets the failed logins of `username` after a good one.
    pub fn succeeded(&mut self, username: &str) {
        self.fails.remove(&username.to_lowercase());
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn roles_are_ordered_and_named_both_ways() {
        assert!(Role::Owner > Role::Admin && Role::Admin > Role::Moderator);
        assert!(Role::Moderator > Role::Viewer);
        for (role, name) in ROLES {
            assert_eq!((role.name(), Role::from_name(name)), (name, Some(role)));
        }
        assert_eq!(Role::from_name("head_admin"), None);
    }

    #[test]
    fn usernames_and_passwords_follow_the_rules() {
        assert!(check_username("jake.p-1_x").is_ok());
        assert!(check_username("ab").is_err());
        assert!(check_username("has space").is_err());
        assert!(check_username(&"a".repeat(USERNAME_MAX + 1)).is_err());
        assert!(check_password("ten chars!").is_ok());
        assert!(check_password("short").is_err());
        assert!(check_password(&"a".repeat(PASSWORD_MAX + 1)).is_err());
    }

    #[test]
    fn tokens_are_random_hex_and_hash_the_same_each_time() {
        let first = new_token().expect("token");
        let second = new_token().expect("token");
        assert_eq!(first.len(), TOKEN_BYTES * 2);
        assert_ne!(first, second);
        assert_eq!(token_hash(&first), token_hash(&first));
        assert_ne!(token_hash(&first), token_hash(&second));
    }

    #[test]
    fn the_session_cookie_is_found_among_others() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("theme=dark; np_panel_session=abc; other=1"),
        );
        assert_eq!(session_token(&headers).as_deref(), Some("abc"));
        assert!(session_cookie("abc", false).contains("HttpOnly; SameSite=Strict"));
        assert!(session_cookie("abc", true).ends_with("; Secure"));
        assert!(session_cookie("abc", false).contains("Max-Age=43200"));
        assert!(cleared_cookie(false).contains("Max-Age=0"));
    }

    #[test]
    fn five_fails_in_the_window_lock_the_name_whatever_its_case() {
        let mut lockout = Lockout::default();
        for at in 0..4 {
            lockout.failed("Jake", at);
        }
        assert!(!lockout.locked("jake", 10));
        lockout.failed("JAKE", 10);
        assert!(lockout.locked("jake", 11));
        assert!(!lockout.locked("jake", 10 + LOCK_MS));
    }

    #[test]
    fn old_fails_and_a_good_login_do_not_count() {
        let mut lockout = Lockout::default();
        for at in 0..4 {
            lockout.failed("jake", at);
        }
        lockout.failed("jake", FAIL_WINDOW_MS + 10);
        assert!(!lockout.locked("jake", FAIL_WINDOW_MS + 11));
        for at in 0..4 {
            lockout.failed("ann", at);
        }
        lockout.succeeded("ann");
        lockout.failed("ann", 5);
        assert!(!lockout.locked("ann", 6));
    }
}
