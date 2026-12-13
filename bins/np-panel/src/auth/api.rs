// SPDX-License-Identifier: AGPL-3.0-or-later
//! The login and panel user routes.
//!
//! - `POST /api/auth/login` `{username, password}`: sets the session cookie, answers the user.
//!   A wrong name, a wrong password and a disabled user get the same 401; a locked name 429.
//! - `POST /api/auth/logout`, `GET /api/auth/me`, `POST /api/auth/password` `{current, new}`
//!   (ends every session of the user and opens a new one).
//! - Owners: `GET /api/users`, `POST /api/users` `{username, password, role}`,
//!   `PATCH /api/users/{id}` `{role?, disabled?, password?}`. Nobody changes their own role or
//!   disables themselves, so the panel always keeps an owner.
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
/// The answer to every failed login.
const BAD_LOGIN: &str = "wrong username or password";
/// Audit rows by default, and at most.
const DEFAULT_AUDIT: i64 = 200;
const MAX_AUDIT: i64 = 2_000;

/// The login route, which needs no session.
pub fn login_routes() -> Router<AppState> {
    Router::new().route(LOGIN_ROUTE, post(login))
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

async fn login(State(state): State<AppState>, Json(request): Json<LoginRequest>) -> Response {
    let now = now_ms();
    let refused = |user: Option<Uuid>, result: &str| PanelAuditEntry {
        user,
        username: request.username.clone(),
        action: "login".to_owned(),
        target: request.username.clone(),
        detail: json!({}),
        result: result.to_owned(),
    };
    if state.lockout().locked(&request.username, now) {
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
            state.lockout().failed(&request.username, now);
            let why = if user.as_ref().is_some_and(|user| user.disabled) && matches {
                "refused: disabled"
            } else {
                "refused: bad login"
            };
            state.audit(refused(user.map(|user| user.id), why)).await;
            return (StatusCode::UNAUTHORIZED, BAD_LOGIN).into_response();
        }
    };
    state.lockout().succeeded(&request.username);
    if let Err(error) = state.store.logged_in(user.id, ms(now)).await {
        tracing::warn!(%error, "login time not written");
    }
    state
        .audit(audit_entry(
            &user,
            "login",
            user.username.clone(),
            json!({}),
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
    let ends_sessions = password_hash.is_some() || request.disabled == Some(true);
    let detail = json!({
        "role": request.role.map(Role::name),
        "disabled": request.disabled,
        "password_reset": password_hash.is_some(),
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
