// SPDX-License-Identifier: AGPL-3.0-or-later
//! The console routes. Every panel user reads them; commands need the admin role.
//!
//! - `GET /api/console/state`: the servers (pid, running, uptime, CPU, memory), the stack's
//!   state and the newest control log lines.
//! - `POST /api/console/command` `{action, program?}`: `start`, `stop` or `restart-world` for
//!   the stack, `restart` for the stack or one server. Audited, and shown as an event.
//! - `GET /api/console/events?after=N`: `{events, next}`, the events after `N`.
//! - `GET /api/console/logs`, `GET /api/console/logs/{name}?tail=N`,
//!   `GET /api/console/logs/{name}/stream?from=B` (server-sent `lines` events
//!   `{reset, lines}`, as blighted-admin's Server page reads them).

use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use blighted_admin::control::{RESTART_WORLD, StackCommand, program_name};
use blighted_admin::logs::{Follower, LogLine};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::MissedTickBehavior;

use crate::auth::{PanelUser, Role};
use crate::console::{CommandError, Console, EventKind, EventLevel};
use crate::server::{AppState, audit_entry, need};

/// The state of the servers.
pub const STATE_ROUTE: &str = "/api/console/state";
/// Start, stop and restart.
pub const COMMAND_ROUTE: &str = "/api/console/command";
/// The events.
pub const EVENTS_ROUTE: &str = "/api/console/events";
/// The logs.
pub const LOGS_ROUTE: &str = "/api/console/logs";
/// The last lines of one log.
pub const LOG_ROUTE: &str = "/api/console/logs/{name}";
/// The new lines of one log.
pub const LOG_STREAM_ROUTE: &str = "/api/console/logs/{name}/stream";
/// The name of each stream event.
pub const LINES_EVENT: &str = "lines";
/// Events per answer at most.
const MAX_EVENTS: usize = 500;
/// Lines of a tail by default, and at most.
const DEFAULT_TAIL: usize = 500;
const MAX_TAIL: usize = 5_000;
/// Time between two looks at a followed log.
const FOLLOW_INTERVAL: Duration = Duration::from_millis(500);
const NO_SUCH_LOG: &str = "no such log";
/// The audit target of a command for every server.
const EVERY_SERVER: &str = "every server";

/// The console routes.
pub fn console_routes() -> Router<AppState> {
    Router::new()
        .route(STATE_ROUTE, get(stack_state))
        .route(COMMAND_ROUTE, post(command))
        .route(EVENTS_ROUTE, get(events))
        .route(LOGS_ROUTE, get(list))
        .route(LOG_ROUTE, get(tail))
        .route(LOG_STREAM_ROUTE, get(follow))
}

/// The console, or the answer when the config has none.
fn console_of(state: &AppState) -> Result<Console, (StatusCode, &'static str)> {
    state.console.clone().ok_or((
        StatusCode::NOT_FOUND,
        "the console is off: no [console] in the config",
    ))
}

async fn stack_state(State(state): State<AppState>) -> Response {
    let console = match console_of(&state) {
        Ok(console) => console,
        Err(answer) => return answer.into_response(),
    };
    match tokio::task::spawn_blocking(move || console.view(nw_common::time::unix_ms())).await {
        Ok(view) => Json(view).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// A console command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    /// Start every server, or the ones that do not run.
    Start,
    /// Stop every server.
    Stop,
    /// Restart every server, or the one named.
    Restart,
    /// Restart the director, the social service and the sims.
    RestartWorld,
}

impl Action {
    /// The action name of its audit rows.
    pub fn audit_name(self) -> &'static str {
        match self {
            Self::Start => "server_start",
            Self::Stop => "server_stop",
            Self::Restart => "server_restart",
            Self::RestartWorld => "server_restart_world",
        }
    }
}

/// The body of a command.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandRequest {
    /// What to do.
    pub action: Action,
    /// One server (edge, director, social, gateway, sim-tutorial, sim-N); restart only.
    #[serde(default)]
    pub program: Option<String>,
}

/// The control line of a request, or why it is refused.
pub fn control_line(request: &CommandRequest) -> Result<String, &'static str> {
    match (request.action, request.program.as_deref()) {
        (Action::Start, None) => Ok(StackCommand::Start.line()),
        (Action::Stop, None) => Ok(StackCommand::Stop.line()),
        (Action::Restart, None) => Ok(StackCommand::Restart(None).line()),
        (Action::RestartWorld, None) => Ok(RESTART_WORLD.to_owned()),
        (Action::Restart, Some(program)) if program_name(program) => {
            Ok(StackCommand::Restart(Some(program.to_owned())).line())
        }
        (Action::Restart, Some(_)) => Err("no such server"),
        (_, Some(_)) => Err("only restart takes one server"),
    }
}

async fn command(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Json(request): Json<CommandRequest>,
) -> Response {
    if let Err(refused) = need(&user, Role::Admin) {
        return refused.into_response();
    }
    let console = match console_of(&state) {
        Ok(console) => console,
        Err(answer) => return answer.into_response(),
    };
    let target = request
        .program
        .clone()
        .unwrap_or_else(|| EVERY_SERVER.to_owned());
    let action = request.action.audit_name();
    let detail = json!({ "program": request.program });
    let line = match control_line(&request) {
        Ok(line) => line,
        Err(why) => {
            state
                .audit(audit_entry(
                    &user,
                    action,
                    target,
                    detail,
                    format!("refused: {why}"),
                ))
                .await;
            return (StatusCode::BAD_REQUEST, why).into_response();
        }
    };
    let sent = {
        let console = console.clone();
        let line = line.clone();
        tokio::task::spawn_blocking(move || console.send(&line)).await
    };
    let (status, result) = match sent {
        Ok(Ok(())) => (StatusCode::ACCEPTED, "done".to_owned()),
        Ok(Err(CommandError::NoControl)) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("failed: {}", CommandError::NoControl),
        ),
        Ok(Err(error)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed: {error}"),
        ),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed: worker stopped".to_owned(),
        ),
    };
    let level = if status == StatusCode::ACCEPTED {
        EventLevel::Info
    } else {
        EventLevel::Warn
    };
    console.events().push(
        nw_common::time::unix_ms(),
        EventKind::Panel,
        level,
        request.program.as_deref(),
        format!("{} sent `{line}`: {result}", user.username),
    );
    state
        .audit(audit_entry(&user, action, target, detail, result.clone()))
        .await;
    (status, result).into_response()
}

/// Query of the events route.
#[derive(Debug, Default, Deserialize)]
pub struct EventParams {
    /// The last event the page has; 0 or absent for all.
    pub after: Option<u64>,
}

async fn events(State(state): State<AppState>, Query(params): Query<EventParams>) -> Response {
    let console = match console_of(&state) {
        Ok(console) => console,
        Err(answer) => return answer.into_response(),
    };
    let events = console.events();
    Json(json!({
        "events": events.since(params.after.unwrap_or(0), MAX_EVENTS),
        "next": events.next_seq(),
    }))
    .into_response()
}

async fn list(State(state): State<AppState>) -> Response {
    match console_of(&state) {
        Ok(console) => Json(console.logs().list()).into_response(),
        Err(answer) => answer.into_response(),
    }
}

/// Query of the tail route.
#[derive(Debug, Default, Deserialize)]
pub struct TailParams {
    /// Lines to give.
    pub tail: Option<usize>,
}

async fn tail(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(params): Query<TailParams>,
) -> Response {
    let console = match console_of(&state) {
        Ok(console) => console,
        Err(answer) => return answer.into_response(),
    };
    let count = params.tail.unwrap_or(DEFAULT_TAIL).clamp(1, MAX_TAIL);
    let logs = console.logs().clone();
    match tokio::task::spawn_blocking(move || logs.tail(&name, count)).await {
        Ok(Some(Ok(tail))) => Json(tail).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, NO_SUCH_LOG).into_response(),
        Ok(Some(Err(error))) => {
            (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Query of the stream route.
#[derive(Debug, Default, Deserialize)]
pub struct FollowParams {
    /// The byte to start at (the `size` of a tail); the end of the log when absent.
    pub from: Option<u64>,
}

#[derive(Debug, Serialize)]
struct FollowEvent {
    reset: bool,
    lines: Vec<LogLine>,
}

async fn follow(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(params): Query<FollowParams>,
) -> Response {
    let console = match console_of(&state) {
        Ok(console) => console,
        Err(answer) => return answer.into_response(),
    };
    let Some(path) = console.logs().path_of(&name) else {
        return (StatusCode::NOT_FOUND, NO_SUCH_LOG).into_response();
    };
    let from = params
        .from
        .unwrap_or_else(|| std::fs::metadata(&path).map_or(0, |metadata| metadata.len()));
    let mut closing = console.logs().closing();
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
            std::future::pending::<()>().await;
        }
    };
    Sse::new(events.take_until(closed))
        .keep_alive(KeepAlive::default())
        .into_response()
}

#[cfg(test)]
mod tests {
    use axum::http::Method;
    use blighted_admin::control::Control;
    use blighted_admin::logs::Logs;
    use serde_json::Value;

    use super::*;
    use crate::server::tests::{add_user, log_in, request, send, state};

    fn console_in(dir: &std::path::Path) -> Console {
        std::fs::write(
            dir.join("state.json"),
            r#"{"running": true, "busy": null, "programs": {"edge": null, "sim-1": null}, "changed_ms": 5}"#,
        )
        .expect("state");
        std::fs::write(
            dir.join("sim-1.log"),
            "2026-12-12T10:00:00Z  INFO sim: up\n2026-12-12T10:00:01Z ERROR sim: oops\n",
        )
        .expect("log");
        Console::new(
            Control::with_proc_dir(dir.to_path_buf(), dir.join("proc")),
            Logs::new(dir.to_path_buf()),
        )
    }

    fn body(action: &str, program: Option<&str>) -> Value {
        json!({ "action": action, "program": program })
    }

    #[test]
    fn requests_become_control_lines_and_bad_ones_are_refused() {
        let line = |action, program: Option<&str>| {
            let request: CommandRequest =
                serde_json::from_value(body(action, program)).expect("request");
            control_line(&request)
        };
        assert_eq!(line("start", None), Ok("start".to_owned()));
        assert_eq!(line("stop", None), Ok("stop".to_owned()));
        assert_eq!(line("restart", None), Ok("restart".to_owned()));
        assert_eq!(line("restart-world", None), Ok("restart-world".to_owned()));
        assert_eq!(
            line("restart", Some("sim-2")),
            Ok("restart sim-2".to_owned())
        );
        assert!(line("restart", Some("sim-9")).is_err());
        assert!(line("restart", Some("rm -rf")).is_err());
        assert!(line("stop", Some("edge")).is_err());
    }

    #[tokio::test]
    async fn every_user_reads_the_state_and_logs() {
        let dir = tempfile::tempdir().expect("dir");
        let state = state().with_console(console_in(dir.path()));
        add_user(&state, "viewer", Role::Viewer).await;
        let token = log_in(&state, "viewer").await;
        let (status, _, text) = send(
            &state,
            request(Method::GET, STATE_ROUTE, None, Some(&token)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let view: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(view["programs"].as_array().map(Vec::len), Some(2));
        let (status, _, text) =
            send(&state, request(Method::GET, LOGS_ROUTE, None, Some(&token))).await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains("sim-1.log"));
        let (status, _, text) = send(
            &state,
            request(
                Method::GET,
                "/api/console/logs/sim-1.log?tail=1",
                None,
                Some(&token),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let tail: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(tail["lines"][0]["level"], "error");
        let (missing, _, _) = send(
            &state,
            request(
                Method::GET,
                "/api/console/logs/..%2Fstate.json",
                None,
                Some(&token),
            ),
        )
        .await;
        assert_eq!(missing, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn commands_need_the_admin_role_and_are_audited_and_shown() {
        let dir = tempfile::tempdir().expect("dir");
        let state = state().with_console(console_in(dir.path()));
        add_user(&state, "mod", Role::Moderator).await;
        add_user(&state, "admin", Role::Admin).await;
        let moderator = log_in(&state, "mod").await;
        let admin = log_in(&state, "admin").await;
        let restart = body("restart", Some("sim-1"));
        let (refused, _, _) = send(
            &state,
            request(
                Method::POST,
                COMMAND_ROUTE,
                Some(&restart),
                Some(&moderator),
            ),
        )
        .await;
        assert_eq!(refused, StatusCode::FORBIDDEN);
        // No FIFO in the folder: the stack does not run under live-stack.sh.
        let (status, _, text) = send(
            &state,
            request(Method::POST, COMMAND_ROUTE, Some(&restart), Some(&admin)),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
        let (status, _, text) = send(
            &state,
            request(Method::GET, EVENTS_ROUTE, None, Some(&admin)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let events: Value = serde_json::from_str(&text).expect("json");
        assert!(
            events["events"][0]["text"]
                .as_str()
                .is_some_and(|text| text.contains("restart sim-1"))
        );
        let rows = state.store.audit_rows(1).await.expect("audit");
        assert_eq!(rows[0].entry.action, "server_restart");
        assert!(rows[0].entry.result.starts_with("failed"));
        let bad = body("restart", Some("sim-0"));
        let (status, _, _) = send(
            &state,
            request(Method::POST, COMMAND_ROUTE, Some(&bad), Some(&admin)),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_command_reaches_the_fifo() {
        let dir = tempfile::tempdir().expect("dir");
        let state = state().with_console(console_in(dir.path()));
        let fifo = dir.path().join("control");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo");
        assert!(status.success());
        let reader = std::thread::spawn(move || std::fs::read_to_string(fifo).expect("read fifo"));
        // The reader must have the FIFO open before the panel writes to it.
        std::thread::sleep(Duration::from_millis(100));
        add_user(&state, "admin", Role::Admin).await;
        let admin = log_in(&state, "admin").await;
        let (status, _, text) = send(
            &state,
            request(
                Method::POST,
                COMMAND_ROUTE,
                Some(&body("restart-world", None)),
                Some(&admin),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{text}");
        assert_eq!(reader.join().expect("reader"), "restart-world\n");
    }
}
