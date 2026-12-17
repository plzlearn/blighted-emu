// SPDX-License-Identifier: AGPL-3.0-or-later
//! The login and panel user routes.
//!
//! - `POST /api/auth/login` `{username, password, code?}`: sets the session cookie, answers the
//!   user. A wrong name, password or authenticator code and a disabled user get the same 401;
//!   a name locked at that address 429. A user without an authenticator (when the panel
//!   requires one) gets `{setup: {token, secret, uri, qr_svg}}` instead, and no session; over
//!   the public address only when it never logged in (or an owner reset it): 403 otherwise.
//! - `POST /api/auth/totp-setup` `{token, code}`: a code of the new authenticator saves it and
//!   opens the session.
//! - `POST /api/auth/logout`, `GET /api/auth/me`, `POST /api/auth/password` `{current, new}`
//!   (ends every session of the user and opens a new one).
//! - Owners: `GET /api/users`, `POST /api/users` `{username, password, role}`,
//!   `PATCH /api/users/{id}` `{role?, disabled?, password?, reset_totp?}`. Nobody changes their
//!   own role or disables themselves, so the panel always keeps an owner.
//! - Admins: `GET /api/audit?user=&action=&q=&result=&before=&limit=`: `{rows, actions}`, newest
//!   first.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, patch, post};
use axum::{Extension, Router};
use nw_db::{NewPanelUser, PanelAuditEntry, PanelAuditFilter, PanelUserChange};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::auth::store::StoreError;
use crate::auth::totp;
use crate::auth::{
    PanelUser, Role, SESSION_IDLE_MS, check_password, check_username, cleared_cookie, new_token,
    session_cookie, session_token, token_hash,
};
use crate::server::{AppState, audit_entry, need};

/// The login route.
pub const LOGIN_ROUTE: &str = "/api/auth/login";
/// The logout route.
pub const LOGOUT_ROUTE: &str = "/api/auth/logout";
/// The user of the session.
pub const ME_ROUTE: &str = "/api/auth/me";
/// Changes the user's own password.
pub const PASSWORD_ROUTE: &str = "/api/auth/password";
/// The panel users.
pub const USERS_ROUTE: &str = "/api/users";
/// One panel user.
pub const USER_ROUTE: &str = "/api/users/{id}";
/// The panel audit log.
pub const AUDIT_ROUTE: &str = "/api/audit";
/// Finishes an authenticator setup started at login.
pub const SETUP_ROUTE: &str = "/api/auth/totp-setup";
/// The header the HTTPS proxy puts the client address in.
pub const REAL_IP_HEADER: &str = "x-real-ip";
/// The answer to every failed login.
const BAD_LOGIN: &str = "wrong username, password or code";
/// The answer to a user with no authenticator who logs in over the public address again.
const NEEDS_RESET: &str = "this account has no authenticator yet: set it up through the SSH tunnel, or ask an owner to reset it and log in again";
const SETUP_EXPIRED: &str = "the setup expired: log in again";
const SETUP_WRONG_CODE: &str =
    "that is not the code: check the clock of your phone and try the next one";
/// How long a setup waits for its first code, and how many wrong codes it takes.
const SETUP_MS: u64 = 10 * 60 * 1000;
const SETUP_TRIES: u32 = 5;
/// Audit rows by default, and at most.
const DEFAULT_AUDIT: i64 = 200;
const MAX_AUDIT: i64 = 2_000;

/// The login route, which needs no session.
pub fn login_routes() -> Router<AppState> {
    Router::new()
        .route(LOGIN_ROUTE, post(login))
        .route(SETUP_ROUTE, post(finish_setup))
}

/// The routes that need a session.
pub fn auth_routes() -> Router<AppState> {
    Router::new()
        .route(LOGOUT_ROUTE, post(logout))
        .route(ME_ROUTE, get(me))
        .route(PASSWORD_ROUTE, post(change_password))
        .route(USERS_ROUTE, get(users).post(create_user))
        .route(USER_ROUTE, patch(change_user))
        .route(AUDIT_ROUTE, get(audit))
}

/// The body of a login.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginRequest {
    /// The login name.
    pub username: String,
    /// The password.
    pub password: String,
    /// The authenticator code; leave it out at the first login (the answer is a setup).
    #[serde(default)]
    pub code: Option<String>,
}

fn now_ms() -> u64 {
    nw_common::time::unix_ms()
}

fn ms(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn store_failed(error: &StoreError) -> Response {
    tracing::warn!(%error, "panel store failed");
    (StatusCode::SERVICE_UNAVAILABLE, "the panel database failed").into_response()
}

/// Opens a session of `user`; the answer with its cookie and the user.
async fn open_session(state: &AppState, user: &PanelUser) -> Response {
    let Ok(token) = new_token() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let now = now_ms();
    let opened = state
        .store
        .open_session(
            token_hash(&token),
            user.id,
            ms(now),
            ms(now.saturating_add(SESSION_IDLE_MS)),
        )
        .await;
    if let Err(error) = opened {
        return store_failed(&error);
    }
    let Ok(cookie) = HeaderValue::from_str(&session_cookie(&token, state.secure_cookie)) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut response = Json(user).into_response();
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    response
}

/// The address a request came from: the `X-Real-IP` the HTTPS proxy sets, or `None` through an
/// SSH tunnel. The panel listens on loopback only, so only the proxy (or someone already on the
/// server) can set it.
fn client_ip(headers: &HeaderMap) -> Option<String> {
    headers
        .get(REAL_IP_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().chars().take(64).collect())
}

async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<LoginRequest>,
) -> Response {
    let now = now_ms();
    let ip = client_ip(&headers);
    // Failed logins count per name and address: a stranger cannot lock out an owner.
    let lock_key = format!(
        "{}|{}",
        request.username,
        ip.as_deref().unwrap_or("this computer")
    );
    let refused = |user: Option<Uuid>, result: &str| PanelAuditEntry {
        user,
        username: request.username.clone(),
        action: "login".to_owned(),
        target: request.username.clone(),
        detail: json!({ "ip": ip }),
        result: result.to_owned(),
    };
    if state.lockout().locked(&lock_key, now) {
        state.audit(refused(None, "refused: locked")).await;
        return (
            StatusCode::TOO_MANY_REQUESTS,
            "too many failed logins; wait 15 minutes",
        )
            .into_response();
    }
    let found = match state.store.login(&request.username).await {
        Ok(found) => found,
        Err(error) => return store_failed(&error),
    };
    let (user, hash) = match found {
        Some((user, hash)) => (Some(user), Some(hash)),
        None => (None, None),
    };
    let matches = state
        .hasher
        .verify(request.password.clone(), hash)
        .await
        .unwrap_or(false);
    let user = match user {
        Some(user) if matches && !user.disabled => user,
        user => {
            state.lockout().failed(&lock_key, now);
            let why = if user.as_ref().is_some_and(|user| user.disabled) && matches {
                "refused: disabled"
            } else {
                "refused: bad login"
            };
            state.audit(refused(user.map(|user| user.id), why)).await;
            return (StatusCode::UNAUTHORIZED, BAD_LOGIN).into_response();
        }
    };
    let secret = match state.store.totp_secret(user.id).await {
        Ok(secret) => secret,
        Err(error) => return store_failed(&error),
    };
    match secret {
        Some(secret) => {
            // A wrong code answers like a wrong password: the form never tells which was right.
            let step = request
                .code
                .as_deref()
                .and_then(|code| totp::check(&secret, code, now / 1000));
            let fresh = match step {
                Some(step) => match state
                    .store
                    .claim_totp_step(user.id, i64::try_from(step).unwrap_or(i64::MAX))
                    .await
                {
                    Ok(fresh) => fresh,
                    Err(error) => return store_failed(&error),
                },
                None => false,
            };
            if !fresh {
                state.lockout().failed(&lock_key, now);
                let why = if step.is_some() {
                    "refused: code used already"
                } else {
                    "refused: bad code"
                };
                state.audit(refused(Some(user.id), why)).await;
                return (StatusCode::UNAUTHORIZED, BAD_LOGIN).into_response();
            }
        }
        None if state.require_totp => {
            // Over the public address only a user who never logged in sets up an authenticator
            // (an owner's reset counts as never): a stolen password alone cannot add one.
            if state.is_public(&headers) && user.last_login_ms.is_some() {
                state
                    .audit(refused(Some(user.id), "refused: needs an authenticator"))
                    .await;
                return (StatusCode::FORBIDDEN, NEEDS_RESET).into_response();
            }
            state.lockout().succeeded(&lock_key);
            return start_setup(&state, &user, now).await;
        }
        None => {}
    }
    state.lockout().succeeded(&lock_key);
    if let Err(error) = state.store.logged_in(user.id, ms(now)).await {
        tracing::warn!(%error, "login time not written");
    }
    state
        .audit(audit_entry(
            &user,
            "login",
            user.username.clone(),
            json!({ "ip": ip }),
            "done",
        ))
        .await;
    open_session(&state, &user).await
}

/// An authenticator setup started at login: the user scans the secret, then sends a code.
#[derive(Debug, Clone)]
pub struct PendingSetup {
    user: Uuid,
    secret: Vec<u8>,
    expires_ms: u64,
    tries: u32,
}

/// Starts the authenticator setup of `user` (whose password was right): the setup token, the
/// secret and its QR code. No session yet.
async fn start_setup(state: &AppState, user: &PanelUser, now: u64) -> Response {
    let (Ok(token), Ok(secret)) = (new_token(), totp::new_secret()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let uri = totp::setup_uri(&secret, &user.username);
    let answer = json!({
        "setup": {
            "token": token,
            "secret": totp::secret_text(&secret),
            "uri": uri,
            "qr_svg": totp::qr_svg(&uri),
        }
    });
    {
        let mut setups = state.setups();
        setups.retain(|_, setup| setup.expires_ms > now && setup.user != user.id);
        setups.insert(
            token,
            PendingSetup {
                user: user.id,
                secret,
                expires_ms: now.saturating_add(SETUP_MS),
                tries: 0,
            },
        );
    }
    Json(answer).into_response()
}

/// The body of an authenticator setup.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupRequest {
    /// The token the login answered.
    pub token: String,
    /// A code the authenticator app shows.
    pub code: String,
}

async fn finish_setup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SetupRequest>,
) -> Response {
    let now = now_ms();
    let Some(mut setup) = state
        .setups()
        .remove(&request.token)
        .filter(|setup| setup.expires_ms > now)
    else {
        return (StatusCode::UNAUTHORIZED, SETUP_EXPIRED).into_response();
    };
    let Some(step) = totp::check(&setup.secret, &request.code, now / 1000) else {
        setup.tries += 1;
        if setup.tries < SETUP_TRIES {
            state.setups().insert(request.token, setup);
            return (StatusCode::UNAUTHORIZED, SETUP_WRONG_CODE).into_response();
        }
        return (StatusCode::UNAUTHORIZED, SETUP_EXPIRED).into_response();
    };
    let user = match state.store.user(setup.user).await {
        Ok(Some(user)) if !user.disabled => user,
        Ok(_) => return (StatusCode::UNAUTHORIZED, SETUP_EXPIRED).into_response(),
        Err(error) => return store_failed(&error),
    };
    let step = i64::try_from(step).unwrap_or(i64::MAX);
    match state.store.enable_totp(user.id, &setup.secret, step).await {
        Ok(true) => {}
        Ok(false) => {
            return (
                StatusCode::CONFLICT,
                "this user has an authenticator already: log in with its code",
            )
                .into_response();
        }
        Err(error) => return store_failed(&error),
    }
    if let Err(error) = state.store.logged_in(user.id, ms(now)).await {
        tracing::warn!(%error, "login time not written");
    }
    state
        .audit(audit_entry(
            &user,
            "totp_setup",
            user.username.clone(),
            json!({ "ip": client_ip(&headers) }),
            "done",
        ))
        .await;
    open_session(&state, &user).await
}

async fn logout(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    headers: HeaderMap,
) -> Response {
    if let Some(token) = session_token(&headers)
        && let Err(error) = state.store.close_session(token_hash(&token)).await
    {
        return store_failed(&error);
    }
    state
        .audit(audit_entry(
            &user,
            "logout",
            user.username.clone(),
            json!({}),
            "done",
        ))
        .await;
    let mut response = StatusCode::NO_CONTENT.into_response();
    if let Ok(cookie) = HeaderValue::from_str(&cleared_cookie(state.secure_cookie)) {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    response
}

async fn me(Extension(user): Extension<PanelUser>) -> Response {
    Json(user).into_response()
}

/// The body of a password change.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordRequest {
    /// The password now.
    pub current: String,
    /// The new password.
    pub new: String,
}

async fn change_password(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Json(request): Json<PasswordRequest>,
) -> Response {
    if let Err(error) = check_password(&request.new) {
        return (StatusCode::BAD_REQUEST, error.to_string()).into_response();
    }
    let stored = match state.store.login(&user.username).await {
        Ok(found) => found.map(|(_, hash)| hash),
        Err(error) => return store_failed(&error),
    };
    if !state
        .hasher
        .verify(request.current, stored)
        .await
        .unwrap_or(false)
    {
        state
            .audit(audit_entry(
                &user,
                "password",
                user.username.clone(),
                json!({}),
                "refused: wrong password",
            ))
            .await;
        return (StatusCode::FORBIDDEN, "the current password is wrong").into_response();
    }
    let Ok(hash) = state.hasher.hash(request.new).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let change = PanelUserChange {
        password_hash: Some(hash),
        ..PanelUserChange::default()
    };
    if let Err(error) = state.store.update_user(user.id, change).await {
        return store_failed(&error);
    }
    if let Err(error) = state.store.close_sessions_of(user.id).await {
        return store_failed(&error);
    }
    state
        .audit(audit_entry(
            &user,
            "password",
            user.username.clone(),
            json!({}),
            "done",
        ))
        .await;
    open_session(&state, &user).await
}

async fn users(State(state): State<AppState>, Extension(user): Extension<PanelUser>) -> Response {
    if let Err(refused) = need(&user, Role::Owner) {
        return refused.into_response();
    }
    match state.store.users().await {
        Ok(users) => Json(users).into_response(),
        Err(error) => store_failed(&error),
    }
}

/// The body of a new panel user.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewUserRequest {
    /// The login name.
    pub username: String,
    /// The first password.
    pub password: String,
    /// The role.
    pub role: Role,
}

async fn create_user(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Json(request): Json<NewUserRequest>,
) -> Response {
    if let Err(refused) = need(&user, Role::Owner) {
        return refused.into_response();
    }
    if let Err(error) = check_username(&request.username).and(check_password(&request.password)) {
        return (StatusCode::BAD_REQUEST, error.to_string()).into_response();
    }
    let Ok(hash) = state.hasher.hash(request.password).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let new = NewPanelUser {
        id: Uuid::new_v4(),
        username: request.username.clone(),
        password_hash: hash,
        role: request.role.name().to_owned(),
        created_by: Some(user.id),
        created_ms: ms(now_ms()),
    };
    let detail = json!({ "role": request.role.name() });
    match state.store.create_user(new).await {
        Ok(made) => {
            state
                .audit(audit_entry(
                    &user,
                    "user_create",
                    made.username.clone(),
                    detail,
                    "done",
                ))
                .await;
            (StatusCode::CREATED, Json(made)).into_response()
        }
        Err(StoreError::Taken) => {
            state
                .audit(audit_entry(
                    &user,
                    "user_create",
                    request.username,
                    detail,
                    "refused: taken",
                ))
                .await;
            (StatusCode::CONFLICT, "that username is taken").into_response()
        }
        Err(error) => store_failed(&error),
    }
}

/// The body of a user change; absent fields stay.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeUserRequest {
    /// A new role.
    #[serde(default)]
    pub role: Option<Role>,
    /// Disable or enable.
    #[serde(default)]
    pub disabled: Option<bool>,
    /// A new password.
    #[serde(default)]
    pub password: Option<String>,
    /// Removes the authenticator: the user sets up a new one at the next login.
    #[serde(default)]
    pub reset_totp: bool,
}

async fn change_user(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Path(id): Path<Uuid>,
    Json(request): Json<ChangeUserRequest>,
) -> Response {
    if let Err(refused) = need(&user, Role::Owner) {
        return refused.into_response();
    }
    if id == user.id && (request.role.is_some() || request.disabled.is_some()) {
        return (
            StatusCode::BAD_REQUEST,
            "you cannot change your own role or disable yourself; another owner can",
        )
            .into_response();
    }
    if let Some(password) = &request.password
        && let Err(error) = check_password(password)
    {
        return (StatusCode::BAD_REQUEST, error.to_string()).into_response();
    }
    let password_hash = match request.password {
        Some(password) => match state.hasher.hash(password).await {
            Ok(hash) => Some(hash),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        None => None,
    };
    let ends_sessions =
        password_hash.is_some() || request.disabled == Some(true) || request.reset_totp;
    let detail = json!({
        "role": request.role.map(Role::name),
        "disabled": request.disabled,
        "password_reset": password_hash.is_some(),
        "totp_reset": request.reset_totp,
    });
    let change = PanelUserChange {
        role: request.role.map(|role| role.name().to_owned()),
        disabled: request.disabled,
        password_hash,
    };
    let changed = match state.store.update_user(id, change).await {
        Ok(Some(changed)) => changed,
        Ok(None) => return (StatusCode::NOT_FOUND, "no such panel user").into_response(),
        Err(error) => return store_failed(&error),
    };
    let changed = if request.reset_totp {
        match state.store.reset_totp(id).await {
            Ok(_) => match state.store.user(id).await {
                Ok(Some(user)) => user,
                Ok(None) => return (StatusCode::NOT_FOUND, "no such panel user").into_response(),
                Err(error) => return store_failed(&error),
            },
            Err(error) => return store_failed(&error),
        }
    } else {
        changed
    };
    if ends_sessions && let Err(error) = state.store.close_sessions_of(id).await {
        return store_failed(&error);
    }
    state
        .audit(audit_entry(
            &user,
            "user_change",
            changed.username.clone(),
            detail,
            "done",
        ))
        .await;
    Json(changed).into_response()
}

/// Query of the audit route; empty values are no filter.
#[derive(Debug, Default, Deserialize)]
pub struct AuditParams {
    /// Rows to give.
    pub limit: Option<i64>,
    /// Part of the user name.
    #[serde(default)]
    pub user: String,
    /// This action.
    #[serde(default)]
    pub action: String,
    /// Part of the target or the values.
    #[serde(default)]
    pub q: String,
    /// `done`, `refused` or `failed`.
    #[serde(default)]
    pub result: String,
    /// Rows older than this id.
    pub before: Option<i64>,
}

fn filled(value: String) -> Option<String> {
    let value = value.trim().to_owned();
    (!value.is_empty()).then_some(value)
}

async fn audit(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Query(params): Query<AuditParams>,
) -> Response {
    if let Err(refused) = need(&user, Role::Admin) {
        return refused.into_response();
    }
    let filter = PanelAuditFilter {
        username: filled(params.user),
        action: filled(params.action),
        text: filled(params.q),
        result: filled(params.result),
        before: params.before,
        limit: params.limit.unwrap_or(DEFAULT_AUDIT).clamp(1, MAX_AUDIT),
    };
    let found = state.store.audit_find(&filter).await;
    let actions = state.store.audit_actions().await;
    match (found, actions) {
        (Ok(rows), Ok(actions)) => {
            Json(serde_json::json!({ "rows": rows, "actions": actions })).into_response()
        }
        (Err(error), _) | (_, Err(error)) => store_failed(&error),
    }
}

#[cfg(test)]
mod tests {
    use axum::http::Method;
    use serde_json::Value;

    use super::*;
    use crate::server::tests::{PASSWORD, add_user, log_in, request, send, state};

    #[tokio::test]
    async fn a_good_login_opens_a_session_and_logout_ends_it() {
        let state = state();
        add_user(&state, "Jake", Role::Owner).await;
        let token = log_in(&state, "jake").await;
        let (status, _, body) =
            send(&state, request(Method::GET, ME_ROUTE, None, Some(&token))).await;
        assert_eq!(status, StatusCode::OK);
        let me: Value = serde_json::from_str(&body).expect("json");
        assert_eq!(
            (me["username"].as_str(), me["role"].as_str()),
            (Some("Jake"), Some("owner"))
        );
        let (out, _, _) = send(
            &state,
            request(Method::POST, LOGOUT_ROUTE, None, Some(&token)),
        )
        .await;
        assert_eq!(out, StatusCode::NO_CONTENT);
        let (after, _, _) = send(&state, request(Method::GET, ME_ROUTE, None, Some(&token))).await;
        assert_eq!(after, StatusCode::UNAUTHORIZED);
        let rows = state.store.audit_rows(10).await.expect("audit");
        let actions: Vec<&str> = rows.iter().map(|row| row.entry.action.as_str()).collect();
        assert_eq!(actions, ["logout", "login"]);
    }

    #[tokio::test]
    async fn bad_logins_look_the_same_and_five_lock_the_name() {
        let state = state();
        add_user(&state, "jake", Role::Owner).await;
        let wrong = serde_json::json!({ "username": "jake", "password": "not the password" });
        let unknown = serde_json::json!({ "username": "nobody", "password": PASSWORD });
        let (first, _, first_text) = send(
            &state,
            request(Method::POST, LOGIN_ROUTE, Some(&wrong), None),
        )
        .await;
        let (second, _, second_text) = send(
            &state,
            request(Method::POST, LOGIN_ROUTE, Some(&unknown), None),
        )
        .await;
        assert_eq!(
            (first, second),
            (StatusCode::UNAUTHORIZED, StatusCode::UNAUTHORIZED)
        );
        assert_eq!(first_text, second_text);
        for _ in 0..4 {
            send(
                &state,
                request(Method::POST, LOGIN_ROUTE, Some(&wrong), None),
            )
            .await;
        }
        let good = serde_json::json!({ "username": "jake", "password": PASSWORD });
        let (locked, token, _) = send(
            &state,
            request(Method::POST, LOGIN_ROUTE, Some(&good), None),
        )
        .await;
        assert_eq!(locked, StatusCode::TOO_MANY_REQUESTS);
        assert!(token.is_none());
    }

    #[tokio::test]
    async fn owners_make_users_who_can_log_in_and_others_cannot() {
        let state = state();
        add_user(&state, "owner", Role::Owner).await;
        add_user(&state, "mod", Role::Moderator).await;
        let owner = log_in(&state, "owner").await;
        let moderator = log_in(&state, "mod").await;
        let new =
            serde_json::json!({ "username": "viewer1", "password": PASSWORD, "role": "viewer" });
        let (refused, _, _) = send(
            &state,
            request(Method::POST, USERS_ROUTE, Some(&new), Some(&moderator)),
        )
        .await;
        assert_eq!(refused, StatusCode::FORBIDDEN);
        let (made, _, _) = send(
            &state,
            request(Method::POST, USERS_ROUTE, Some(&new), Some(&owner)),
        )
        .await;
        assert_eq!(made, StatusCode::CREATED);
        let (taken, _, _) = send(
            &state,
            request(Method::POST, USERS_ROUTE, Some(&new), Some(&owner)),
        )
        .await;
        assert_eq!(taken, StatusCode::CONFLICT);
        let short = serde_json::json!({ "username": "x2y", "password": "short", "role": "viewer" });
        let (weak, _, _) = send(
            &state,
            request(Method::POST, USERS_ROUTE, Some(&short), Some(&owner)),
        )
        .await;
        assert_eq!(weak, StatusCode::BAD_REQUEST);
        log_in(&state, "viewer1").await;
        let (list, _, body) = send(
            &state,
            request(Method::GET, USERS_ROUTE, None, Some(&owner)),
        )
        .await;
        assert_eq!(list, StatusCode::OK);
        let users: Vec<Value> = serde_json::from_str(&body).expect("json");
        assert_eq!(users.len(), 3);
        assert!(!body.contains("argon2"));
    }

    #[tokio::test]
    async fn disabling_a_user_ends_its_sessions_and_nobody_demotes_themselves() {
        let state = state();
        let owner_user = add_user(&state, "owner", Role::Owner).await;
        let admin_user = add_user(&state, "admin", Role::Admin).await;
        let owner = log_in(&state, "owner").await;
        let admin = log_in(&state, "admin").await;
        let off = serde_json::json!({ "disabled": true });
        let uri = format!("/api/users/{}", admin_user.id);
        let (done, _, _) = send(
            &state,
            request(Method::PATCH, &uri, Some(&off), Some(&owner)),
        )
        .await;
        assert_eq!(done, StatusCode::OK);
        let (gone, _, _) = send(&state, request(Method::GET, ME_ROUTE, None, Some(&admin))).await;
        assert_eq!(gone, StatusCode::UNAUTHORIZED);
        let good = serde_json::json!({ "username": "admin", "password": PASSWORD });
        let (refused, _, _) = send(
            &state,
            request(Method::POST, LOGIN_ROUTE, Some(&good), None),
        )
        .await;
        assert_eq!(refused, StatusCode::UNAUTHORIZED);
        let demote = serde_json::json!({ "role": "viewer" });
        let own = format!("/api/users/{}", owner_user.id);
        let (selfish, _, _) = send(
            &state,
            request(Method::PATCH, &own, Some(&demote), Some(&owner)),
        )
        .await;
        assert_eq!(selfish, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_password_change_needs_the_current_one_and_renews_the_session() {
        let state = state();
        add_user(&state, "jake", Role::Viewer).await;
        let token = log_in(&state, "jake").await;
        let wrong =
            serde_json::json!({ "current": "not it at all", "new": "a brand new password" });
        let (refused, _, _) = send(
            &state,
            request(Method::POST, PASSWORD_ROUTE, Some(&wrong), Some(&token)),
        )
        .await;
        assert_eq!(refused, StatusCode::FORBIDDEN);
        let right = serde_json::json!({ "current": PASSWORD, "new": "a brand new password" });
        let (done, renewed, _) = send(
            &state,
            request(Method::POST, PASSWORD_ROUTE, Some(&right), Some(&token)),
        )
        .await;
        assert_eq!(done, StatusCode::OK);
        let (old, _, _) = send(&state, request(Method::GET, ME_ROUTE, None, Some(&token))).await;
        assert_eq!(old, StatusCode::UNAUTHORIZED);
        let renewed = renewed.expect("new cookie");
        let (new, _, _) = send(&state, request(Method::GET, ME_ROUTE, None, Some(&renewed))).await;
        assert_eq!(new, StatusCode::OK);
    }

    /// The secret of a setup answer.
    fn setup_secret(body: &str) -> (String, Vec<u8>) {
        let answer: Value = serde_json::from_str(body).expect("json");
        let setup = &answer["setup"];
        assert!(
            setup["qr_svg"]
                .as_str()
                .is_some_and(|svg| svg.starts_with("<svg"))
        );
        let secret = data_encoding::BASE32_NOPAD
            .decode(setup["secret"].as_str().expect("secret").as_bytes())
            .expect("base32");
        (setup["token"].as_str().expect("token").to_owned(), secret)
    }

    fn code_at(secret: &[u8], step: u64) -> String {
        format!("{:06}", totp::code(secret, step))
    }

    #[tokio::test]
    async fn the_first_login_sets_up_an_authenticator_and_later_ones_need_its_codes() {
        let state = state().with_require_totp(true);
        add_user(&state, "jake", Role::Owner).await;
        let login = serde_json::json!({ "username": "jake", "password": PASSWORD });
        let (status, token, body) = send(
            &state,
            request(Method::POST, LOGIN_ROUTE, Some(&login), None),
        )
        .await;
        assert_eq!(
            (status, token),
            (StatusCode::OK, None),
            "a setup, no session"
        );
        let (setup_token, secret) = setup_secret(&body);
        let step = now_ms() / 1000 / totp::STEP_S;
        let wrong = serde_json::json!({ "token": setup_token, "code": "000000" });
        let wrong = if code_at(&secret, step) == "000000" {
            serde_json::json!({ "token": setup_token, "code": "111111" })
        } else {
            wrong
        };
        let (refused, _, _) = send(
            &state,
            request(Method::POST, SETUP_ROUTE, Some(&wrong), None),
        )
        .await;
        assert_eq!(refused, StatusCode::UNAUTHORIZED);
        let good = serde_json::json!({ "token": setup_token, "code": code_at(&secret, step) });
        let (done, session, _) = send(
            &state,
            request(Method::POST, SETUP_ROUTE, Some(&good), None),
        )
        .await;
        assert_eq!(done, StatusCode::OK);
        assert!(session.is_some());
        let (again, _, _) = send(
            &state,
            request(Method::POST, SETUP_ROUTE, Some(&good), None),
        )
        .await;
        assert_eq!(again, StatusCode::UNAUTHORIZED, "a setup token works once");
        // Now the password alone, and the code of the step the setup used, are not enough.
        for code in [None, Some(code_at(&secret, step))] {
            let body =
                serde_json::json!({ "username": "jake", "password": PASSWORD, "code": code });
            let (status, token, text) = send(
                &state,
                request(Method::POST, LOGIN_ROUTE, Some(&body), None),
            )
            .await;
            assert_eq!(
                (status, token, text.as_str()),
                (StatusCode::UNAUTHORIZED, None, BAD_LOGIN)
            );
        }
        let next = serde_json::json!({
            "username": "jake", "password": PASSWORD, "code": code_at(&secret, step + 1),
        });
        let (status, token, _) = send(
            &state,
            request(Method::POST, LOGIN_ROUTE, Some(&next), None),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(token.is_some());
        let rows = state.store.audit_rows(10).await.expect("audit");
        assert!(rows.iter().any(|row| row.entry.action == "totp_setup"));
    }

    #[tokio::test]
    async fn over_the_public_address_only_new_or_reset_users_set_up_an_authenticator() {
        let state = state()
            .with_require_totp(true)
            .with_public_hosts(vec![crate::server::tests::HOST.to_owned()]);
        add_user(&state, "owner", Role::Owner).await;
        let old = add_user(&state, "old", Role::Moderator).await;
        state.store.logged_in(old.id, 5).await.expect("login time");
        let login = serde_json::json!({ "username": "old", "password": PASSWORD });
        let (status, token, _) = send(
            &state,
            request(Method::POST, LOGIN_ROUTE, Some(&login), None),
        )
        .await;
        assert_eq!((status, token), (StatusCode::FORBIDDEN, None));
        // The owner (a new user) sets up theirs and resets the old user's.
        let owner_login = serde_json::json!({ "username": "owner", "password": PASSWORD });
        let (_, _, body) = send(
            &state,
            request(Method::POST, LOGIN_ROUTE, Some(&owner_login), None),
        )
        .await;
        let (setup_token, secret) = setup_secret(&body);
        let step = now_ms() / 1000 / totp::STEP_S;
        let good = serde_json::json!({ "token": setup_token, "code": code_at(&secret, step) });
        let (_, owner, _) = send(
            &state,
            request(Method::POST, SETUP_ROUTE, Some(&good), None),
        )
        .await;
        let owner = owner.expect("owner session");
        let reset = serde_json::json!({ "reset_totp": true });
        let (status, _, body) = send(
            &state,
            request(
                Method::PATCH,
                &format!("{USERS_ROUTE}/{}", old.id),
                Some(&reset),
                Some(&owner),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, _, body) = send(
            &state,
            request(Method::POST, LOGIN_ROUTE, Some(&login), None),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        setup_secret(&body);
    }

    #[tokio::test]
    async fn failed_logins_lock_a_name_only_at_their_address() {
        let state = state();
        add_user(&state, "jake", Role::Owner).await;
        let from = |ip: &'static str, password: &str| {
            let body = serde_json::json!({ "username": "jake", "password": password });
            let mut built = request(Method::POST, LOGIN_ROUTE, Some(&body), None);
            built
                .headers_mut()
                .insert(REAL_IP_HEADER, HeaderValue::from_static(ip));
            built
        };
        for _ in 0..5 {
            send(&state, from("203.0.113.9", "not the password")).await;
        }
        let (locked, _, _) = send(&state, from("203.0.113.9", PASSWORD)).await;
        assert_eq!(locked, StatusCode::TOO_MANY_REQUESTS);
        let (elsewhere, token, _) = send(&state, from("198.51.100.4", PASSWORD)).await;
        assert_eq!(elsewhere, StatusCode::OK);
        assert!(token.is_some());
        let rows = state.store.audit_rows(1).await.expect("audit");
        assert_eq!(rows[0].entry.detail["ip"], "198.51.100.4");
    }

    #[tokio::test]
    async fn the_audit_log_is_for_admins() {
        let state = state();
        add_user(&state, "viewer", Role::Viewer).await;
        add_user(&state, "admin", Role::Admin).await;
        let viewer = log_in(&state, "viewer").await;
        let admin = log_in(&state, "admin").await;
        let (refused, _, _) = send(
            &state,
            request(Method::GET, AUDIT_ROUTE, None, Some(&viewer)),
        )
        .await;
        assert_eq!(refused, StatusCode::FORBIDDEN);
        let (done, _, body) = send(
            &state,
            request(Method::GET, AUDIT_ROUTE, None, Some(&admin)),
        )
        .await;
        assert_eq!(done, StatusCode::OK);
        assert!(body.contains("\"action\":\"login\""));
        assert!(body.contains("\"actions\":[\"login\"]"), "{body}");
        let (_, _, body) = send(
            &state,
            request(
                Method::GET,
                "/api/audit?user=VIEW&result=done",
                None,
                Some(&admin),
            ),
        )
        .await;
        let found: Value = serde_json::from_str(&body).expect("json");
        let rows = found["rows"].as_array().expect("rows");
        assert_eq!(rows.len(), 1, "{body}");
        assert_eq!(rows[0]["username"], "viewer");
        let (_, _, body) = send(
            &state,
            request(Method::GET, "/api/audit?action=kick", None, Some(&admin)),
        )
        .await;
        assert!(body.contains("\"rows\":[]"), "{body}");
    }
}
