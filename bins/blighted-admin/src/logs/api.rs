// SPDX-License-Identifier: AGPL-3.0-or-later
//! The log routes of the Server page: `GET /api/logs` (the logs of the folder), `GET
//! /api/logs/{name}?tail=N` (the last lines of one) and `GET /api/logs/{name}/stream?from=`
//! (server-sent events: a `lines` event `{ "reset": bool, "lines": [...] }` whenever the log got
//! whole lines or was made anew, until the server closes). Only the admin role may read them;
//! a name the folder does not list is 404.

use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use axum::{Extension, Router};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::time::MissedTickBehavior;

use crate::access::session::Actor;
use crate::logs::{Follower, LogLine, Logs};
use crate::server::AppState;
use crate::staff::ADMIN;

/// The logs of the folder.
pub const LOGS_ROUTE: &str = "/api/logs";
/// The last lines of one log.
pub const LOG_ROUTE: &str = "/api/logs/{name}";
/// The new lines of one log.
pub const LOG_STREAM_ROUTE: &str = "/api/logs/{name}/stream";
/// The name of each stream event.
pub const LINES_EVENT: &str = "lines";
/// Lines of a tail by default, and at most.
const DEFAULT_TAIL: usize = 500;
const MAX_TAIL: usize = 5_000;
/// Time between two looks at a followed log.
const FOLLOW_INTERVAL: Duration = Duration::from_millis(500);
/// The answer for a name the folder does not list.
const NO_SUCH_LOG: &str = "no such log";

/// The log routes.
pub fn log_routes() -> Router<AppState> {
    Router::new()
        .route(LOGS_ROUTE, get(list))
        .route(LOG_ROUTE, get(tail))
        .route(LOG_STREAM_ROUTE, get(follow))
}

/// Query of the tail route.
#[derive(Debug, Default, Deserialize)]
pub struct TailParams {
    /// Lines to give.
    pub tail: Option<usize>,
}

/// Query of the stream route.
#[derive(Debug, Default, Deserialize)]
pub struct FollowParams {
    /// The byte to start at (the `size` of a tail); the end of the log when absent.
    pub from: Option<u64>,
}

/// One event of the stream.
#[derive(Debug, Serialize)]
struct FollowEvent {
    reset: bool,
    lines: Vec<LogLine>,
}

/// The logs, or the answer when the user may not read them.
fn logs_for(state: &AppState, actor: &Actor) -> Result<Logs, (StatusCode, String)> {
    let Some(logs) = &state.logs else {
        return Err((StatusCode::NOT_FOUND, String::new()));
    };
    if actor.rank < ADMIN {
        return Err((
            StatusCode::FORBIDDEN,
            format!("this needs the {} rank", ADMIN.name()),
        ));
    }
    Ok(logs.clone())
}

async fn list(State(state): State<AppState>, Extension(actor): Extension<Actor>) -> Response {
    match logs_for(&state, &actor) {
        Ok(logs) => Json(logs.list()).into_response(),
        Err(answer) => answer.into_response(),
    }
}

async fn tail(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(name): Path<String>,
    Query(params): Query<TailParams>,
) -> Response {
    let logs = match logs_for(&state, &actor) {
        Ok(logs) => logs,
        Err(answer) => return answer.into_response(),
    };
    let count = params.tail.unwrap_or(DEFAULT_TAIL).clamp(1, MAX_TAIL);
    let read = tokio::task::spawn_blocking(move || logs.tail(&name, count)).await;
    match read {
        Ok(Some(Ok(tail))) => Json(tail).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, NO_SUCH_LOG).into_response(),
        Ok(Some(Err(error))) => {
            (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn follow(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Path(name): Path<String>,
    Query(params): Query<FollowParams>,
) -> Response {
    let logs = match logs_for(&state, &actor) {
        Ok(logs) => logs,
        Err(answer) => return answer.into_response(),
    };
    let Some(path) = logs.path_of(&name) else {
        return (StatusCode::NOT_FOUND, NO_SUCH_LOG).into_response();
    };
    let from = match params.from {
        Some(from) => from,
        None => std::fs::metadata(&path).map_or(0, |metadata| metadata.len()),
    };
    let mut closing = logs.closing();
    let mut timer = tokio::time::interval(FOLLOW_INTERVAL);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let events = stream::unfold(
        (timer, Some(Follower::new(path, from))),
        |(mut timer, mut follower)| async move {
            loop {
                timer.tick().await;
                let mut taken = follower.take()?;
                let (taken, step) = tokio::task::spawn_blocking(move || {
                    let step = taken.step();
                    (taken, step)
                })
                .await
                .ok()?;
                follower = Some(taken);
                match step {
                    Ok(step) if step.reset || !step.lines.is_empty() => {
                        let event = Event::default().event(LINES_EVENT).json_data(FollowEvent {
                            reset: step.reset,
                            lines: step.lines,
                        });
                        return Some((event, (timer, follower)));
                    }
                    Ok(_) => {}
                    Err(error) => tracing::debug!(%error, "log not followed"),
                }
            }
        },
    );
    let closed = async move {
        if closing.wait_for(|closing| *closing).await.is_err() {
            // Nobody can close the server any more: the stream runs until the page leaves.
            std::future::pending::<()>().await;
        }
    };
    Sse::new(events.take_until(closed))
        .keep_alive(KeepAlive::default())
        .into_response()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use axum::body::Body;
    use axum::http::{Request, header};
    use http_body_util::BodyExt;
    use nw_db::AdminRank;
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::*;
    use crate::gm::api::tests::{LISTEN, fixture};
    use crate::server::router;

    fn get(uri: &str) -> Request<Body> {
        Request::builder()
            .uri(uri)
            .header(header::HOST, LISTEN)
            .body(Body::empty())
            .expect("request")
    }

    async fn answer(app: Router, uri: &str) -> (StatusCode, String) {
        let response = app.oneshot(get(uri)).await.expect("response");
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    fn folder() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(
            dir.path().join("sim-1.log"),
            "a  INFO first\nb \u{1b}[31mERROR\u{1b}[0m second\n",
        )
        .expect("log");
        dir
    }

    #[tokio::test]
    async fn the_logs_are_listed_and_tailed_and_other_names_are_404() {
        let dir = folder();
        let app = || {
            router(
                fixture()
                    .state
                    .with_logs(Logs::new(dir.path().to_path_buf())),
            )
        };
        let (status, text) = answer(app(), LOGS_ROUTE).await;
        assert_eq!(status, StatusCode::OK);
        let list: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!(list[0]["name"], "sim-1.log");
        let (status, text) = answer(app(), "/api/logs/sim-1.log?tail=1").await;
        assert_eq!(status, StatusCode::OK);
        let tail: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!(tail["lines"][0]["text"], "b ERROR second");
        assert_eq!(tail["lines"][0]["level"], "error");
        for uri in [
            "/api/logs/..%2Fx",
            "/api/logs/%2Fetc%2Fpasswd",
            "/api/logs/edge.log",
            "/api/logs/..%2Fx/stream",
        ] {
            let (status, _) = answer(app(), uri).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        }
    }

    #[tokio::test]
    async fn a_game_master_may_not_read_the_logs() {
        let dir = folder();
        let game_master = Actor {
            account: Some(Uuid::from_u128(9)),
            username: "gm".to_owned(),
            rank: AdminRank::GameMaster,
        };
        let app = log_routes().layer(Extension(game_master)).with_state(
            fixture()
                .state
                .with_logs(Logs::new(dir.path().to_path_buf())),
        );
        let (status, _) = answer(app, LOGS_ROUTE).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn the_stream_sends_the_new_lines() {
        let dir = folder();
        let path = dir.path().join("sim-1.log");
        let response = router(
            fixture()
                .state
                .with_logs(Logs::new(dir.path().to_path_buf())),
        )
        .oneshot(get("/api/logs/sim-1.log/stream"))
        .await
        .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open");
        writeln!(file, "c  WARN third").expect("write");
        let mut body = response.into_body();
        let frame = body
            .frame()
            .await
            .expect("a frame")
            .expect("frame")
            .into_data()
            .expect("data");
        let text = String::from_utf8(frame.to_vec()).expect("text");
        let data = text
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .expect("data line");
        let event: serde_json::Value = serde_json::from_str(data).expect("json");
        assert_eq!(event["reset"], false);
        assert_eq!(event["lines"][0]["text"], "c  WARN third");
        assert_eq!(event["lines"][0]["level"], "warn");
    }
}
