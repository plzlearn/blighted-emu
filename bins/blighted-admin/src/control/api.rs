// SPDX-License-Identifier: AGPL-3.0-or-later
//! The server control routes of the Server page: the state of the stack, and start, stop and
//! restart (of every server, or of one with `{ "program": "sim-2" }`). Only the admin role may
//! use them; each command writes an audit row. Without the stack's control FIFO a command gets
//! 409.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use nw_common::time::unix_ms;
use serde::{Deserialize, Serialize};

use crate::access::session::Actor;
use crate::control::{ControlError, StackCommand, program_name};
use crate::gm::api::gm;
use crate::server::AppState;
use crate::staff::ADMIN;

/// `GET`: the state of the stack and of each server.
pub const STATE_ROUTE: &str = "/api/control/state";
/// `POST`: starts every server, or the ones that do not run.
pub const START_ROUTE: &str = "/api/control/start";
/// `POST`: stops every server.
pub const STOP_ROUTE: &str = "/api/control/stop";
/// `POST`: restarts every server, or the one named.
pub const RESTART_ROUTE: &str = "/api/control/restart";
/// The audit target of a command for every server.
const EVERY_SERVER: &str = "every server";

/// The server control routes.
pub fn control_routes() -> Router<AppState> {
    Router::new()
        .route(STATE_ROUTE, get(stack_state))
        .route(START_ROUTE, post(start))
        .route(STOP_ROUTE, post(stop))
        .route(RESTART_ROUTE, post(restart))
}

/// The body of a command; an empty body is every server.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlRequest {
    /// One server (edge, director, social, sim-tutorial, sim-N, gateway); restart only.
    #[serde(default)]
    pub program: Option<String>,
}

#[derive(Debug, Clone, Copy)]
enum Action {
    Start,
    Stop,
    Restart,
}

impl Action {
    fn audit_name(self) -> &'static str {
        match self {
            Self::Start => "server_start",
            Self::Stop => "server_stop",
            Self::Restart => "server_restart",
        }
    }
}

async fn stack_state(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
) -> Response {
    let Some(control) = &state.control else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if actor.rank < ADMIN {
        return (
            StatusCode::FORBIDDEN,
            format!("this needs the {} rank", ADMIN.name()),
        )
            .into_response();
    }
    let control = control.clone();
    match tokio::task::spawn_blocking(move || control.view(unix_ms())).await {
        Ok(view) => Json(view).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn start(state: State<AppState>, actor: Extension<Actor>, body: Bytes) -> Response {
    act(state, actor, Action::Start, &body).await
}

async fn stop(state: State<AppState>, actor: Extension<Actor>, body: Bytes) -> Response {
    act(state, actor, Action::Stop, &body).await
}

async fn restart(state: State<AppState>, actor: Extension<Actor>, body: Bytes) -> Response {
    act(state, actor, Action::Restart, &body).await
}

/// Checks the rank and the request, sends the command, audits and answers.
async fn act(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    action: Action,
    body: &[u8],
) -> Response {
    let Some(control) = state.control.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let request: ControlRequest = if body.iter().all(u8::is_ascii_whitespace) {
        ControlRequest::default()
    } else {
        match serde_json::from_slice(body) {
            Ok(request) => request,
            Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
        }
    };
    let target = request
        .program
        .clone()
        .unwrap_or_else(|| EVERY_SERVER.to_owned());
    let gm = gm(&state, &actor, action.audit_name(), target, &request);
    if let Some(refused) = gm.refused(ADMIN).await {
        return refused;
    }
    let command = match (action, request.program) {
        (Action::Start, None) => StackCommand::Start,
        (Action::Stop, None) => StackCommand::Stop,
        (Action::Restart, None) => StackCommand::Restart(None),
        (Action::Restart, Some(program)) if program_name(&program) => {
            StackCommand::Restart(Some(program))
        }
        (Action::Restart, Some(_)) => {
            let result = "refused: no such server";
            gm.audit(result).await;
            return (StatusCode::BAD_REQUEST, result).into_response();
        }
        (Action::Start | Action::Stop, Some(_)) => {
            let result = "refused: start and stop are for every server";
            gm.audit(result).await;
            return (StatusCode::BAD_REQUEST, result).into_response();
        }
    };
    let line = command.line();
    let sent = tokio::task::spawn_blocking(move || control.send(&command)).await;
    let (status, result) = match sent {
        Ok(Ok(())) => (StatusCode::ACCEPTED, format!("sent: {line}")),
        Ok(Err(error @ ControlError::NoControl)) => (StatusCode::CONFLICT, error.to_string()),
        Ok(Err(error)) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    gm.audit(&result).await;
    (status, result).into_response()
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request, header};
    use http_body_util::BodyExt;
    use nw_db::AdminRank;
    use serde_json::json;
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::*;
    use crate::control::Control;
    use crate::control::tests::{make_fifo, open_reader, read_all};
    use crate::gm::api::tests::{LISTEN, fixture, post, results};
    use crate::server::router;

    async fn send(app: Router, request: Request<Body>) -> (StatusCode, String) {
        let response = app.oneshot(request).await.expect("response");
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn a_command_goes_to_the_fifo_and_is_audited() {
        let dir = tempfile::tempdir().expect("dir");
        let control = Control::new(dir.path().to_path_buf());
        make_fifo(&control.fifo());
        let mut reader = open_reader(&control.fifo());
        let fixture = fixture();
        let app = || router(fixture.state.clone().with_control(control.clone()));
        let (status, text) = send(app(), post(STOP_ROUTE, &json!({}))).await;
        assert_eq!(
            (status, text.as_str()),
            (StatusCode::ACCEPTED, "sent: stop")
        );
        let (status, _) = send(app(), post(RESTART_ROUTE, &json!({ "program": "sim-2" }))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let empty = Request::builder()
            .method(Method::POST)
            .uri(START_ROUTE)
            .header(header::HOST, LISTEN)
            .header(crate::guard::ADMIN_HEADER, crate::guard::ADMIN_HEADER_VALUE)
            .body(Body::empty())
            .expect("request");
        let (status, _) = send(app(), empty).await;
        assert_eq!(
            status,
            StatusCode::ACCEPTED,
            "an empty body is every server"
        );
        assert_eq!(read_all(&mut reader), "stop\nrestart sim-2\nstart\n");
        let (status, _) = send(
            app(),
            post(RESTART_ROUTE, &json!({ "program": "sim-2\nstop" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = send(app(), post(STOP_ROUTE, &json!({ "program": "edge" }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            results(&fixture),
            [
                "sent: stop",
                "sent: restart sim-2",
                "sent: start",
                "refused: no such server",
                "refused: start and stop are for every server"
            ]
        );
    }

    #[tokio::test]
    async fn without_the_fifo_a_command_is_409() {
        let dir = tempfile::tempdir().expect("dir");
        let fixture = fixture();
        let app = router(
            fixture
                .state
                .clone()
                .with_control(Control::new(dir.path().to_path_buf())),
        );
        let (status, text) = send(app, post(RESTART_ROUTE, &json!({}))).await;
        assert_eq!(
            (status, text.as_str()),
            (StatusCode::CONFLICT, "no live stack control")
        );
        assert_eq!(results(&fixture), ["no live stack control"]);
    }

    #[tokio::test]
    async fn a_game_master_may_not_start_stop_or_see_the_state() {
        let dir = tempfile::tempdir().expect("dir");
        let control = Control::new(dir.path().to_path_buf());
        make_fifo(&control.fifo());
        let mut reader = open_reader(&control.fifo());
        write_command_marker(&control);
        let fixture = fixture();
        let game_master = Actor {
            account: Some(Uuid::from_u128(9)),
            username: "gm".to_owned(),
            rank: AdminRank::GameMaster,
        };
        let app = || {
            control_routes()
                .layer(Extension(game_master.clone()))
                .with_state(fixture.state.clone().with_control(control.clone()))
        };
        let (status, _) = send(app(), post(STOP_ROUTE, &json!({}))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let state = Request::builder()
            .uri(STATE_ROUTE)
            .body(Body::empty())
            .expect("request");
        let (status, _) = send(app(), state).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(read_all(&mut reader), "marker\n", "nothing was sent");
        assert_eq!(results(&fixture), ["refused: rank"]);
    }

    /// Writes a line, so the reader has something to read when no command came.
    fn write_command_marker(control: &Control) {
        crate::control::write_command(&control.fifo(), "marker").expect("write");
    }

    #[tokio::test]
    async fn the_state_route_gives_the_state_file_and_404_without_control() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(
            dir.path().join(crate::control::STATE_FILE),
            r#"{"running": false, "busy": null, "programs": {"edge": null}, "changed_ms": 5}"#,
        )
        .expect("state");
        let fixture = fixture();
        let get = || {
            Request::builder()
                .uri(STATE_ROUTE)
                .header(header::HOST, LISTEN)
                .body(Body::empty())
                .expect("request")
        };
        let app = router(
            fixture
                .state
                .clone()
                .with_control(Control::new(dir.path().to_path_buf())),
        );
        let (status, text) = send(app, get()).await;
        assert_eq!(status, StatusCode::OK);
        let view: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!(view["running"], false);
        assert_eq!(view["control"], false);
        assert_eq!(view["programs"][0]["name"], "edge");
        let (status, _) = send(router(fixture.state.clone()), get()).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
