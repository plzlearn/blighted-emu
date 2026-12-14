// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Bots page routes. Moderators read them; admins start and stop batches.
//!
//! - `GET /api/bots`: `{sizes, max_bots, prefix, asked, online, batches, events}`: the batch
//!   sizes, the limit, the bots' character name start, the bots of every batch (waiting ones too), this panel's bots now in the world, the
//!   batches, and the newest batch events (logins, exits, errors).
//! - `POST /api/bots` `{size}`: a new batch of `size` bots.
//! - `POST /api/bots/{batch}/stop`: stops one batch.
//! - `POST /api/bots/stop-all`: stops every batch.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use blighted_admin::live::bots::{BATCH_SIZES, BotsError};
use serde::Deserialize;
use serde_json::json;

use crate::auth::{PanelUser, Role};
use crate::bots::BotPage;
use crate::server::{AppState, audit_entry, need};

/// List and start batches.
pub const BOTS_ROUTE: &str = "/api/bots";
/// Stop one batch.
pub const STOP_ROUTE: &str = "/api/bots/{batch}/stop";
/// Stop every batch.
pub const STOP_ALL_ROUTE: &str = "/api/bots/stop-all";
/// The newest batch events the page gets.
const EVENTS_SHOWN: usize = 30;
/// Event texts of the bot batches start with this.
const BATCH_EVENT: &str = "batch ";
const TARGET: &str = "bots";

/// The Bots page routes.
pub fn bots_routes() -> Router<AppState> {
    Router::new()
        .route(BOTS_ROUTE, get(list).post(start))
        .route(STOP_ROUTE, post(stop))
        .route(STOP_ALL_ROUTE, post(stop_all))
}

fn page_of(state: &AppState) -> Result<BotPage, (StatusCode, &'static str)> {
    state.bots.clone().ok_or((
        StatusCode::NOT_FOUND,
        "the Bots page is off: no [bots] (and [players]) in the config",
    ))
}

/// The status of a refused batch request.
fn error_status(error: &BotsError) -> StatusCode {
    match error {
        BotsError::Size(_) | BotsError::Limit { .. } => StatusCode::BAD_REQUEST,
        BotsError::UnknownBatch => StatusCode::NOT_FOUND,
        BotsError::Spawn(_) | BotsError::EnvFile(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn list(State(state): State<AppState>, Extension(user): Extension<PanelUser>) -> Response {
    if let Err(refused) = need(&user, Role::Moderator) {
        return refused.into_response();
    }
    let page = match page_of(&state) {
        Ok(page) => page,
        Err(answer) => return answer.into_response(),
    };
    let batches = page.bots.list();
    let asked: u32 = batches.iter().map(|batch| batch.size).sum();
    let (online, events) = match &state.players {
        Some(players) => {
            let view = players.live_view();
            let online = view
                .players
                .iter()
                .filter(|player| page.is_ours(&player.name))
                .count();
            let events: Vec<_> = view
                .events
                .into_iter()
                .filter(|event| event.text.starts_with(BATCH_EVENT))
                .collect();
            let skip = events.len().saturating_sub(EVENTS_SHOWN);
            (online, events.into_iter().skip(skip).collect())
        }
        None => (0, Vec::new()),
    };
    Json(json!({
        "sizes": BATCH_SIZES,
        "max_bots": page.max_bots,
        "prefix": page.character_prefix,
        "asked": asked,
        "online": online,
        "batches": batches,
        "events": events,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct StartRequest {
    size: u32,
}

async fn start(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Json(request): Json<StartRequest>,
) -> Response {
    if let Err(refused) = need(&user, Role::Admin) {
        return refused.into_response();
    }
    let page = match page_of(&state) {
        Ok(page) => page,
        Err(answer) => return answer.into_response(),
    };
    match page.bots.start(request.size) {
        Ok(batch) => {
            let detail = json!({ "size": request.size, "batch": batch.batch });
            state
                .audit(audit_entry(&user, "bots_start", TARGET, detail, "done"))
                .await;
            Json(json!({ "batch": batch })).into_response()
        }
        Err(error) => {
            let detail = json!({ "size": request.size });
            let result = format!("refused: {error}");
            state
                .audit(audit_entry(&user, "bots_start", TARGET, detail, result))
                .await;
            (error_status(&error), error.to_string()).into_response()
        }
    }
}

async fn stop(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Path(batch): Path<u32>,
) -> Response {
    if let Err(refused) = need(&user, Role::Admin) {
        return refused.into_response();
    }
    let page = match page_of(&state) {
        Ok(page) => page,
        Err(answer) => return answer.into_response(),
    };
    let detail = json!({ "batch": batch });
    match page.bots.stop(batch) {
        Ok(()) => {
            state
                .audit(audit_entry(&user, "bots_stop", TARGET, detail, "done"))
                .await;
            Json(json!({ "result": "stopping" })).into_response()
        }
        Err(error) => (error_status(&error), error.to_string()).into_response(),
    }
}

async fn stop_all(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
) -> Response {
    if let Err(refused) = need(&user, Role::Admin) {
        return refused.into_response();
    }
    let page = match page_of(&state) {
        Ok(page) => page,
        Err(answer) => return answer.into_response(),
    };
    let batches = page.bots.list().len();
    page.bots.stop_all();
    let detail = json!({ "batches": batches });
    state
        .audit(audit_entry(&user, "bots_stop_all", TARGET, detail, "done"))
        .await;
    Json(json!({ "result": "stopping", "batches": batches })).into_response()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use axum::http::Method;
    use blighted_admin::live::state::LiveState;
    use serde_json::Value;

    use super::*;
    use crate::config::BotsConfig;
    use crate::server::tests::{add_user, log_in, request, send, state};

    fn page(env_file: PathBuf) -> BotPage {
        let config = BotsConfig {
            testclient_bin: PathBuf::from("/nonexistent/nw-testclient"),
            testclient_config: PathBuf::from("local-data/nw-testclient.toml"),
            testclient_env_file: env_file,
            account_prefix: "npbot".to_owned(),
            character_prefix: "Npbot".to_owned(),
            max_bots: 100,
        };
        let live = Arc::new(Mutex::new(LiveState::default()));
        BotPage::new(&config, live)
    }

    #[tokio::test]
    async fn bots_are_for_moderators_to_see_and_admins_to_start() {
        let state = state();
        add_user(&state, "viewer", Role::Viewer).await;
        let viewer = log_in(&state, "viewer").await;
        let (status, _, _) = send(
            &state,
            request(Method::GET, BOTS_ROUTE, None, Some(&viewer)),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        add_user(&state, "moderator", Role::Moderator).await;
        let moderator = log_in(&state, "moderator").await;
        let (status, _, _) = send(
            &state,
            request(Method::GET, BOTS_ROUTE, None, Some(&moderator)),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "no [bots]: the page is off");

        let dir = tempfile::tempdir().expect("dir");
        let env_file = dir.path().join("test.env");
        std::fs::write(&env_file, "NW_SECRET_X=1\n").expect("env");
        let state = state.with_bots(page(env_file));
        let (status, _, body) = send(
            &state,
            request(Method::GET, BOTS_ROUTE, None, Some(&moderator)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body: Value = serde_json::from_str(&body).expect("json");
        assert_eq!(body["max_bots"], 100);
        assert_eq!(body["asked"], 0);
        assert_eq!(body["sizes"], json!(BATCH_SIZES));

        let ask = json!({ "size": 10 });
        let (status, _, _) = send(
            &state,
            request(Method::POST, BOTS_ROUTE, Some(&ask), Some(&moderator)),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        add_user(&state, "admin", Role::Admin).await;
        let admin = log_in(&state, "admin").await;
        let odd = json!({ "size": 7 });
        let (status, _, _) = send(
            &state,
            request(Method::POST, BOTS_ROUTE, Some(&odd), Some(&admin)),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "not a batch size");
        let big = json!({ "size": 1000 });
        let (status, _, _) = send(
            &state,
            request(Method::POST, BOTS_ROUTE, Some(&big), Some(&admin)),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "past max_bots");
        // The test client program does not exist: the batch cannot start.
        let (status, _, _) = send(
            &state,
            request(Method::POST, BOTS_ROUTE, Some(&ask), Some(&admin)),
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        let (status, _, _) = send(
            &state,
            request(Method::POST, "/api/bots/9/stop", None, Some(&admin)),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "no such batch");
        let (status, _, body) = send(
            &state,
            request(Method::POST, STOP_ALL_ROUTE, None, Some(&admin)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body: Value = serde_json::from_str(&body).expect("json");
        assert_eq!(body["batches"], 0);
    }
}
