// SPDX-License-Identifier: AGPL-3.0-or-later
//! The panel's routes and what they share. Pages and assets are open (the page asks
//! `/api/auth/me` and goes to the login page without a session); every `/api` route but the
//! login needs a session. [`guard`] checks the `Host` of every request and the origin of every
//! write.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router};
use nw_db::PanelAuditEntry;
use nw_login::password::PasswordHasher;

use crate::assets::asset;
use crate::auth::api::{PendingSetup, auth_routes, login_routes};
use crate::auth::store::Store;
use crate::auth::{
    Lockout, PanelUser, Role, SESSION_IDLE_MS, session_cookie, session_token, token_hash,
};
use crate::bots::BotPage;
use crate::bots::api::bots_routes;
use crate::chat::Chat;
use crate::chat::api::chat_routes;
use crate::console::Console;
use crate::console::api::console_routes;
use crate::console::planned::planned_routes;
use crate::items::Items;
use crate::items::api::items_routes;
use crate::news::{News, news_routes};
use crate::perf::Perf;
use crate::perf::api::perf_routes;
use crate::players::Players;
use crate::players::api::players_routes;
use crate::players::map::map_routes;
use crate::quests::api::quest_routes;

/// The header every write must carry (with the same-origin `Origin`): a form on another site
/// cannot set it.
pub const WRITE_HEADER: &str = "x-np-panel";
/// The answer without a session.
const NO_SESSION: &str = "log in first";

/// What every route shares.
#[derive(Debug, Clone)]
pub struct AppState {
    pub(crate) store: Store,
    pub(crate) hasher: PasswordHasher,
    pub(crate) lockout: Arc<Mutex<Lockout>>,
    hosts: Arc<Vec<String>>,
    pub(crate) secure_cookie: bool,
    /// Whether a user without an authenticator must set one up at login.
    pub(crate) require_totp: bool,
    /// The `Host` values of the public address (behind the HTTPS proxy); the others are this
    /// computer (an SSH tunnel).
    pub(crate) public_hosts: Arc<Vec<String>>,
    /// Authenticator setups started at login, by their token.
    pub(crate) setups: Arc<Mutex<HashMap<String, PendingSetup>>>,
    pub(crate) console: Option<Console>,
    pub(crate) perf: Option<Perf>,
    pub(crate) players: Option<Players>,
    pub(crate) chat: Option<Chat>,
    pub(crate) items: Option<Items>,
    pub(crate) bots: Option<BotPage>,
    pub(crate) news: Option<News>,
}

impl AppState {
    /// A panel over `store` that answers only to the `Host` values in `hosts`.
    pub fn new(store: Store, hasher: PasswordHasher, hosts: Vec<String>) -> Self {
        Self {
            store,
            hasher,
            lockout: Arc::default(),
            hosts: Arc::new(hosts),
            secure_cookie: false,
            require_totp: false,
            public_hosts: Arc::default(),
            setups: Arc::default(),
            console: None,
            perf: None,
            players: None,
            chat: None,
            items: None,
            bots: None,
            news: None,
        }
    }

    /// The same panel with the server console.
    #[must_use]
    pub fn with_console(self, console: Console) -> Self {
        Self {
            console: Some(console),
            ..self
        }
    }

    /// The same panel with the performance dashboard.
    #[must_use]
    pub fn with_perf(self, perf: Perf) -> Self {
        Self {
            perf: Some(perf),
            ..self
        }
    }

    /// The same panel with the Players page.
    #[must_use]
    pub fn with_players(self, players: Players) -> Self {
        Self {
            players: Some(players),
            ..self
        }
    }

    /// The same panel with the Items page.
    #[must_use]
    pub fn with_items(self, items: Items) -> Self {
        Self {
            items: Some(items),
            ..self
        }
    }

    /// The same panel with the Bots page.
    #[must_use]
    pub fn with_bots(self, bots: BotPage) -> Self {
        Self {
            bots: Some(bots),
            ..self
        }
    }

    /// The same panel with the News page.
    #[must_use]
    pub fn with_news(self, news: News) -> Self {
        Self {
            news: Some(news),
            ..self
        }
    }

    /// The same panel with the world chat log.
    #[must_use]
    pub fn with_chat(self, chat: Chat) -> Self {
        Self {
            chat: Some(chat),
            ..self
        }
    }

    /// The same panel that marks its cookie `Secure` (behind HTTPS).
    #[must_use]
    pub fn with_secure_cookie(self, secure_cookie: bool) -> Self {
        Self {
            secure_cookie,
            ..self
        }
    }

    /// The same panel that makes every user set up an authenticator app (`require_totp`).
    #[must_use]
    pub fn with_require_totp(self, require_totp: bool) -> Self {
        Self {
            require_totp,
            ..self
        }
    }

    /// The same panel whose public address answers to `hosts` (see [`AppState::is_public`]).
    #[must_use]
    pub fn with_public_hosts(self, hosts: Vec<String>) -> Self {
        Self {
            public_hosts: Arc::new(hosts),
            ..self
        }
    }

    /// Whether `headers` came through the public address, not through this computer.
    pub(crate) fn is_public(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|host| {
                self.public_hosts
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(host))
            })
    }

    /// The authenticator setups started at login.
    pub(crate) fn setups(&self) -> std::sync::MutexGuard<'_, HashMap<String, PendingSetup>> {
        self.setups.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The login lockout.
    pub(crate) fn lockout(&self) -> std::sync::MutexGuard<'_, Lockout> {
        self.lockout.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes an audit row; a failed write is logged, never shown.
    pub(crate) async fn audit(&self, entry: PanelAuditEntry) {
        let now = i64::try_from(nw_common::time::unix_ms()).unwrap_or(i64::MAX);
        tracing::info!(
            user = %entry.username,
            action = %entry.action,
            target = %entry.target,
            result = %entry.result,
            "panel action"
        );
        if let Err(error) = self.store.audit(now, entry).await {
            tracing::warn!(%error, "audit row not written");
        }
    }
}

/// An audit entry of `user`.
pub(crate) fn audit_entry(
    user: &PanelUser,
    action: &str,
    target: impl Into<String>,
    detail: serde_json::Value,
    result: impl Into<String>,
) -> PanelAuditEntry {
    PanelAuditEntry {
        user: Some(user.id),
        username: user.username.clone(),
        action: action.to_owned(),
        target: target.into(),
        detail,
        result: result.into(),
    }
}

/// `Err` with a 403 answer unless `user` has `role` or a higher one.
pub(crate) fn need(user: &PanelUser, role: Role) -> Result<(), (StatusCode, String)> {
    if user.role >= role {
        Ok(())
    } else {
        Err((
            StatusCode::FORBIDDEN,
            format!("this needs the {} role", role.name()),
        ))
    }
}

/// The panel's routes.
pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .merge(auth_routes())
        .merge(console_routes())
        .merge(planned_routes())
        .merge(crate::console::seasonal::seasonal_routes())
        .merge(perf_routes())
        .merge(players_routes())
        .merge(map_routes())
        .merge(chat_routes())
        .merge(items_routes())
        .merge(quest_routes())
        .merge(bots_routes())
        .merge(news_routes())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ));
    Router::new()
        .route("/", get(|| page("index.html")))
        .route("/login", get(|| page("login.html")))
        .route("/assets/{name}", get(asset_route))
        .merge(login_routes())
        .merge(api)
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

async fn page(name: &'static str) -> Response {
    asset_response(name)
}

async fn asset_route(Path(name): Path<String>) -> Response {
    asset_response(&name)
}

fn asset_response(name: &str) -> Response {
    match asset(name) {
        Some(asset) => (
            [
                (header::CONTENT_TYPE, asset.content_type),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            asset.body,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Whether a request with `headers` and `method` may go on: its `Host` is one the panel
/// serves (no DNS rebinding), and a write comes from the panel's own page (its `Origin` names
/// that host, and it carries [`WRITE_HEADER`]).
pub fn allowed(hosts: &[String], method: &Method, headers: &HeaderMap) -> Result<(), &'static str> {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .ok_or("no Host header")?;
    if !hosts.iter().any(|known| known.eq_ignore_ascii_case(host)) {
        return Err("this panel does not answer for that host");
    }
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return Ok(());
    }
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .ok_or("a write needs an Origin header")?;
    let same = ["http://", "https://"].iter().any(|scheme| {
        origin
            .strip_prefix(scheme)
            .is_some_and(|rest| rest.eq_ignore_ascii_case(host))
    });
    if !same {
        return Err("a write must come from the panel's own page");
    }
    if !headers.contains_key(WRITE_HEADER) {
        return Err("a write needs the x-np-panel header");
    }
    Ok(())
}

async fn guard(State(state): State<AppState>, request: Request, next: Next) -> Response {
    match allowed(&state.hosts, request.method(), request.headers()) {
        Ok(()) => next.run(request).await,
        Err(why) => (StatusCode::FORBIDDEN, why).into_response(),
    }
}

async fn require_session(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(token) = session_token(request.headers()) else {
        return (StatusCode::UNAUTHORIZED, NO_SESSION).into_response();
    };
    let now = nw_common::time::unix_ms();
    let expires = now.saturating_add(SESSION_IDLE_MS);
    let found = state
        .store
        .session_user(
            token_hash(&token),
            i64::try_from(now).unwrap_or(i64::MAX),
            i64::try_from(expires).unwrap_or(i64::MAX),
        )
        .await;
    match found {
        Ok(Some(user)) => {
            request.extensions_mut().insert(user);
            let mut response = next.run(request).await;
            // The cookie lives as long as the session: each use renews both. A route that sets
            // its own cookie (logout, a password change) keeps it.
            if !response.headers().contains_key(header::SET_COOKIE)
                && let Ok(cookie) =
                    header::HeaderValue::from_str(&session_cookie(&token, state.secure_cookie))
            {
                response.headers_mut().insert(header::SET_COOKIE, cookie);
            }
            response
        }
        Ok(None) => (StatusCode::UNAUTHORIZED, NO_SESSION).into_response(),
        Err(error) => {
            tracing::warn!(%error, "session not read");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

/// Lets a route read the user [`require_session`] found.
pub type User = Extension<PanelUser>;

#[cfg(test)]
pub(crate) mod tests {
    use axum::body::Body;
    use axum::http::HeaderValue;
    use http_body_util::BodyExt;
    use nw_db::NewPanelUser;
    use serde_json::Value;
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::*;

    /// The host of the test requests.
    pub(crate) const HOST: &str = "127.0.0.1:9200";
    /// The password of every test user.
    pub(crate) const PASSWORD: &str = "correct horse battery";

    /// A panel over a memory store, with no console.
    pub(crate) fn state() -> AppState {
        AppState::new(
            Store::memory(),
            PasswordHasher::new(1).expect("hasher"),
            vec![HOST.to_owned()],
        )
    }

    /// Adds a user of `role` named `name` with [`PASSWORD`].
    pub(crate) async fn add_user(state: &AppState, name: &str, role: Role) -> PanelUser {
        let hash = state.hasher.hash(PASSWORD.to_owned()).await.expect("hash");
        state
            .store
            .create_user(NewPanelUser {
                id: Uuid::new_v4(),
                username: name.to_owned(),
                password_hash: hash,
                role: role.name().to_owned(),
                created_by: None,
                created_ms: 0,
            })
            .await
            .expect("user")
    }

    /// A request from the panel's page; `cookie` is a session token.
    pub(crate) fn request(
        method: Method,
        uri: &str,
        body: Option<&Value>,
        cookie: Option<&str>,
    ) -> Request<Body> {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, format!("http://{HOST}"))
            .header(WRITE_HEADER, "1");
        if let Some(token) = cookie {
            builder = builder.header(
                header::COOKIE,
                format!("{}={token}", crate::auth::SESSION_COOKIE),
            );
        }
        match body {
            Some(body) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string())),
            None => builder.body(Body::empty()),
        }
        .expect("request")
    }

    /// Sends `request`; the status, the session token it set, and the body text.
    pub(crate) async fn send(
        state: &AppState,
        request: Request<Body>,
    ) -> (StatusCode, Option<String>, String) {
        let response = router(state.clone())
            .oneshot(request)
            .await
            .expect("response");
        let status = response.status();
        let token = response
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .and_then(|cookie| cookie.split(';').next())
            .and_then(|pair| pair.split_once('='))
            .map(|(_, token)| token.to_owned())
            .filter(|token| !token.is_empty());
        let body = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        (status, token, String::from_utf8_lossy(&body).into_owned())
    }

    /// Logs in `name` with [`PASSWORD`]; its session token.
    pub(crate) async fn log_in(state: &AppState, name: &str) -> String {
        let body = serde_json::json!({ "username": name, "password": PASSWORD });
        let (status, token, text) = send(
            state,
            request(Method::POST, "/api/auth/login", Some(&body), None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        token.expect("session cookie")
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn reads_need_a_known_host_and_writes_need_the_panel_origin_and_header() {
        let hosts = vec![HOST.to_owned()];
        let read = headers(&[("host", HOST)]);
        assert!(allowed(&hosts, &Method::GET, &read).is_ok());
        let rebound = headers(&[("host", "evil.example:9200")]);
        assert!(allowed(&hosts, &Method::GET, &rebound).is_err());
        assert!(allowed(&hosts, &Method::POST, &read).is_err());
        let foreign = headers(&[
            ("host", HOST),
            ("origin", "http://evil.example"),
            (WRITE_HEADER, "1"),
        ]);
        assert!(allowed(&hosts, &Method::POST, &foreign).is_err());
        let no_header = headers(&[("host", HOST), ("origin", "http://127.0.0.1:9200")]);
        assert!(allowed(&hosts, &Method::POST, &no_header).is_err());
        let good = headers(&[
            ("host", HOST),
            ("origin", "http://127.0.0.1:9200"),
            (WRITE_HEADER, "1"),
        ]);
        assert!(allowed(&hosts, &Method::POST, &good).is_ok());
    }

    #[tokio::test]
    async fn pages_are_open_and_the_api_needs_a_session() {
        let state = state();
        let (page, _, html) = send(&state, request(Method::GET, "/", None, None)).await;
        assert_eq!(page, StatusCode::OK);
        assert!(html.contains("<html"));
        let (me, _, _) = send(&state, request(Method::GET, "/api/auth/me", None, None)).await;
        assert_eq!(me, StatusCode::UNAUTHORIZED);
        let (bad, _, _) = send(
            &state,
            request(Method::GET, "/api/auth/me", None, Some("nope")),
        )
        .await;
        assert_eq!(bad, StatusCode::UNAUTHORIZED);
        let (missing, _, _) =
            send(&state, request(Method::GET, "/assets/nope.js", None, None)).await;
        assert_eq!(missing, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn each_request_with_a_session_renews_its_cookie() {
        let state = state();
        add_user(&state, "viewer", Role::Viewer).await;
        let token = log_in(&state, "viewer").await;
        let (status, renewed, _) = send(
            &state,
            request(Method::GET, "/api/auth/me", None, Some(&token)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(renewed.as_deref(), Some(token.as_str()));
    }
}
