// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Bots page routes. Moderators read them; admins start and stop batches.
//!
//! - `GET /api/bots`: `{sizes, max_bots, modes, asked, online, batches, events}`: the batch
//!   sizes, the limit of all kinds together, the kinds (`{id, title, prefix, asked, online}`),
//!   the bots of every batch (waiting ones too), this panel's bots now in the world, the batches
//!   (each with its kind's `mode`), and the newest batch events of every kind (logins, exits,
//!   errors), each led by its kind's title.
//! - `POST /api/bots` `{size, mode?}`: a new batch of `size` bots of kind `mode` (`swarm`,
//!   `hunt` or `gather`; left out: `swarm`).
//! - `POST /api/bots/{mode}/{batch}/stop`: stops one batch.
//! - `POST /api/bots/stop-all`: stops every batch of every kind.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use blighted_admin::live::bots::{BATCH_SIZES, BotsError};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{PanelUser, Role};
use crate::bots::{BotMode, BotPage, SWARM};
use crate::server::{AppState, audit_entry, need};

/// List and start batches.
pub const BOTS_ROUTE: &str = "/api/bots";
/// Stop one batch.
pub const STOP_ROUTE: &str = "/api/bots/{mode}/{batch}/stop";
/// Stop every batch.
pub const STOP_ALL_ROUTE: &str = "/api/bots/stop-all";
/// The newest batch events the page gets.
const EVENTS_SHOWN: usize = 30;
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

fn mode_of<'a>(page: &'a BotPage, id: &str) -> Result<&'a BotMode, (StatusCode, String)> {
    page.mode(id).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!("no bot kind {id:?} here (the config's [bots] decides)"),
        )
    })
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
    let names: Vec<String> = state
        .players
        .as_ref()
        .map(|players| {
            players
                .live_view()
                .players
                .into_iter()
                .map(|player| player.name)
                .collect()
        })
        .unwrap_or_default();
    let mut modes = Vec::new();
    let mut batches = Vec::new();
    let mut events = Vec::new();
    for mode in &page.modes {
        let online = names.iter().filter(|name| mode.is_ours(name)).count();
        modes.push(json!({
            "id": mode.id,
            "title": mode.title,
            "prefix": mode.character_prefix,
            "max_batch": mode.max_batch,
            "asked": mode.asked(),
            "online": online,
        }));
        for batch in mode.bots.list() {
            let mut view = serde_json::to_value(&batch).unwrap_or(Value::Null);
            if let Value::Object(fields) = &mut view {
                fields.insert("mode".to_owned(), json!(mode.id));
            }
            batches.push(view);
        }
        events.extend(mode.events().into_iter().map(|event| {
            json!({ "time_ms": event.time_ms, "text": format!("{}: {}", mode.title, event.text) })
        }));
    }
    events.sort_by_key(|event| event["time_ms"].as_u64().unwrap_or(0));
    let skip = events.len().saturating_sub(EVENTS_SHOWN);
    let events: Vec<Value> = events.into_iter().skip(skip).collect();
    let online = names.iter().filter(|name| page.is_ours(name)).count();
    Json(json!({
        "sizes": BATCH_SIZES,
        "max_bots": page.max_bots,
        "modes": modes,
        "asked": page.asked(),
        "online": online,
        "batches": batches,
        "events": events,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct StartRequest {
    size: u32,
    #[serde(default)]
    mode: Option<String>,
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
    let id = request.mode.as_deref().unwrap_or(SWARM);
    let mode = match mode_of(&page, id) {
        Ok(mode) => mode,
        Err(answer) => return answer.into_response(),
    };
    let detail = json!({ "size": request.size, "mode": mode.id });
    if BATCH_SIZES.contains(&request.size) && !mode.takes(request.size) {
        let refusal = format!(
            "a {} batch holds at most {} bots ([bots.{}] max_batch)",
            mode.title,
            mode.max_batch.unwrap_or_default(),
            mode.id
        );
        let result = format!("refused: {refusal}");
        state
            .audit(audit_entry(&user, "bots_start", TARGET, detail, result))
            .await;
        return (StatusCode::BAD_REQUEST, refusal).into_response();
    }
    // The limit is of every kind together; each runner only knows its own batches.
    let asked = page.asked();
    let result = if BATCH_SIZES.contains(&request.size)
        && asked.saturating_add(request.size) > page.max_bots
    {
        Err(BotsError::Limit {
            running: asked,
            max: page.max_bots,
        })
    } else {
        mode.bots.start(request.size)
    };
    match result {
        Ok(batch) => {
            let detail = json!({ "size": request.size, "mode": mode.id, "batch": batch.batch });
            state
                .audit(audit_entry(&user, "bots_start", TARGET, detail, "done"))
                .await;
            Json(json!({ "batch": batch, "mode": mode.id })).into_response()
        }
        Err(error) => {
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
    Path((id, batch)): Path<(String, u32)>,
) -> Response {
    if let Err(refused) = need(&user, Role::Admin) {
        return refused.into_response();
    }
    let page = match page_of(&state) {
        Ok(page) => page,
        Err(answer) => return answer.into_response(),
    };
    let mode = match mode_of(&page, &id) {
        Ok(mode) => mode,
        Err(answer) => return answer.into_response(),
    };
    let detail = json!({ "mode": mode.id, "batch": batch });
    match mode.bots.stop(batch) {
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
    let mut batches = 0;
    for mode in &page.modes {
        batches += mode.bots.list().len();
        mode.bots.stop_all();
    }
    let detail = json!({ "batches": batches });
    state
        .audit(audit_entry(&user, "bots_stop_all", TARGET, detail, "done"))
        .await;
    Json(json!({ "result": "stopping", "batches": batches })).into_response()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use axum::http::Method;

    use super::*;
    use crate::config::{BotModeConfig, BotsConfig};
    use crate::server::tests::{add_user, log_in, request, send, state};

    fn page(env_file: PathBuf) -> BotPage {
        let config = BotsConfig {
            testclient_bin: PathBuf::from("/nonexistent/client-bot"),
            testclient_config: PathBuf::from("local-data/client-bot.toml"),
            testclient_env_file: env_file,
            account_prefix: "npbot".to_owned(),
            character_prefix: "Npbot".to_owned(),
            max_bots: 100,
            hunt: Some(BotModeConfig {
                bin: PathBuf::from("/nonexistent/hunt"),
                account_prefix: "nphunt".to_owned(),
                character_prefix: "Nphunt".to_owned(),
                max_batch: Some(10),
            }),
            gather: None,
        };
        BotPage::new(&config)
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
        let kinds: Vec<&str> = body["modes"]
            .as_array()
            .expect("modes")
            .iter()
            .map(|mode| mode["id"].as_str().expect("id"))
            .collect();
        assert_eq!(kinds, ["swarm", "hunt"], "no [bots.gather]: no gather kind");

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
        let hunt = json!({ "size": 10, "mode": "hunt" });
        let (status, _, _) = send(
            &state,
            request(Method::POST, BOTS_ROUTE, Some(&hunt), Some(&admin)),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "no hunt program either"
        );
        let big_hunt = json!({ "size": 100, "mode": "hunt" });
        let (status, _, _) = send(
            &state,
            request(Method::POST, BOTS_ROUTE, Some(&big_hunt), Some(&admin)),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "past the hunt's max_batch");
        let gather = json!({ "size": 10, "mode": "gather" });
        let (status, _, _) = send(
            &state,
            request(Method::POST, BOTS_ROUTE, Some(&gather), Some(&admin)),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "not in the config");
        let (status, _, _) = send(
            &state,
            request(Method::POST, "/api/bots/swarm/9/stop", None, Some(&admin)),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "no such batch");
        let (status, _, _) = send(
            &state,
            request(Method::POST, "/api/bots/fish/0/stop", None, Some(&admin)),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "no such kind");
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
