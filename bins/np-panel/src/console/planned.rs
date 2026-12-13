// SPDX-License-Identifier: AGPL-3.0-or-later
//! The planned restart routes (admins plan and cancel; every panel user reads the plan).
//!
//! - `GET /api/console/restart-plan`: `{plan}` (null without one).
//! - `POST /api/console/restart-plan` `{minutes, message?}`: plans a restart; the players are
//!   warned at once and at 60, 30, 15, 10, 5, 2 and 1 minutes; then `restart-world` is sent.
//! - `POST /api/console/restart-plan/cancel`: drops the plan and tells the players.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use blighted_admin::control::RESTART_WORLD;
use nw_db::PanelAuditEntry;
use serde::Deserialize;
use serde_json::json;
use tokio::time::MissedTickBehavior;

use crate::auth::{PanelUser, Role};
use crate::console::restart::{Step, TICK, check_request};
use crate::console::{Console, EventKind, EventLevel};
use crate::server::{AppState, audit_entry, need};

/// The plan.
pub const PLAN_ROUTE: &str = "/api/console/restart-plan";
/// Cancel the plan.
pub const CANCEL_ROUTE: &str = "/api/console/restart-plan/cancel";
const TARGET: &str = "the world";
const CANCELLED_TEXT: &str = "The planned world restart is called off.";

/// The planned restart routes.
pub fn planned_routes() -> Router<AppState> {
    Router::new()
        .route(PLAN_ROUTE, get(plan).post(start))
        .route(CANCEL_ROUTE, post(cancel))
}

fn console_of(state: &AppState) -> Result<Console, (StatusCode, &'static str)> {
    state.console.clone().ok_or((
        StatusCode::NOT_FOUND,
        "the console is off: no [console] in the config",
    ))
}

async fn plan(State(state): State<AppState>) -> Response {
    match console_of(&state) {
        Ok(console) => Json(json!({ "plan": console.restarts().plan() })).into_response(),
        Err(answer) => answer.into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct PlanRequest {
    minutes: u64,
    #[serde(default)]
    message: Option<String>,
}

async fn start(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Json(request): Json<PlanRequest>,
) -> Response {
    if let Err(refused) = need(&user, Role::Admin) {
        return refused.into_response();
    }
    let console = match console_of(&state) {
        Ok(console) => console,
        Err(answer) => return answer.into_response(),
    };
    let message = match check_request(request.minutes, request.message) {
        Ok(message) => message,
        Err(why) => return (StatusCode::BAD_REQUEST, why).into_response(),
    };
    let now = nw_common::time::unix_ms();
    let detail = json!({ "minutes": request.minutes, "message": message });
    let Some(plan) = console
        .restarts()
        .start(request.minutes, message, &user.username, now)
    else {
        return (
            StatusCode::CONFLICT,
            "a restart is planned already: cancel it first",
        )
            .into_response();
    };
    console.events().push(
        now,
        EventKind::Panel,
        EventLevel::Info,
        None,
        format!(
            "{} planned a world restart in {} minutes",
            user.username, request.minutes
        ),
    );
    state
        .audit(audit_entry(&user, "restart_plan", TARGET, detail, "done"))
        .await;
    tokio::spawn(countdown(state.clone(), console, plan.id));
    Json(json!({ "plan": plan })).into_response()
}

async fn cancel(State(state): State<AppState>, Extension(user): Extension<PanelUser>) -> Response {
    if let Err(refused) = need(&user, Role::Admin) {
        return refused.into_response();
    }
    let console = match console_of(&state) {
        Ok(console) => console,
        Err(answer) => return answer.into_response(),
    };
    let Some(plan) = console.restarts().cancel() else {
        return (StatusCode::NOT_FOUND, "no restart is planned").into_response();
    };
    let told = warn(&state, CANCELLED_TEXT).await;
    console.events().push(
        nw_common::time::unix_ms(),
        EventKind::Panel,
        EventLevel::Info,
        None,
        format!(
            "{} called off the planned world restart ({told})",
            user.username
        ),
    );
    let detail = json!({ "at_ms": plan.at_ms, "planned_by": plan.by });
    state
        .audit(audit_entry(
            &user,
            "restart_cancel",
            TARGET,
            detail,
            format!("done; {told}"),
        ))
        .await;
    Json(json!({ "result": "cancelled" })).into_response()
}

/// Announces `text` to the players; how it went, for the events and the audit log.
async fn warn(state: &AppState, text: &str) -> String {
    let Some(players) = state.players.as_ref() else {
        return "no announcement: no [players] in the config".to_owned();
    };
    let outcome = players.announce(text).await;
    let reached = outcome.kicked_on.len();
    let sims = if reached == 1 { "sim" } else { "sims" };
    if outcome.failed.is_empty() {
        format!("announced on {reached} {sims}")
    } else {
        format!("announced on {reached} {sims}, {}", outcome.result())
    }
}

/// The countdown of plan `id`: warns at the marks, restarts at the end, stops when cancelled.
async fn countdown(state: AppState, console: Console, id: u64) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        match console.restarts().step(id, nw_common::time::unix_ms()) {
            Step::Wait => {}
            Step::Stop => return,
            Step::Warn(text) => {
                let told = warn(&state, &text).await;
                console.events().push(
                    nw_common::time::unix_ms(),
                    EventKind::Panel,
                    EventLevel::Info,
                    None,
                    format!("restart warning, {told}: {text}"),
                );
            }
            Step::Restart(plan) => {
                let sender = console.clone();
                let sent = tokio::task::spawn_blocking(move || sender.send(RESTART_WORLD)).await;
                let (level, result) = match sent {
                    Ok(Ok(())) => (EventLevel::Info, "done".to_owned()),
                    Ok(Err(error)) => (EventLevel::Warn, format!("failed: {error}")),
                    Err(_) => (EventLevel::Warn, "failed: worker stopped".to_owned()),
                };
                console.events().push(
                    nw_common::time::unix_ms(),
                    EventKind::Panel,
                    level,
                    None,
                    format!(
                        "planned restart (by {}) sent `{RESTART_WORLD}`: {result}",
                        plan.by
                    ),
                );
                state
                    .audit(PanelAuditEntry {
                        user: None,
                        username: plan.by.clone(),
                        action: "restart_planned_run".to_owned(),
                        target: TARGET.to_owned(),
                        detail: json!({ "at_ms": plan.at_ms }),
                        result,
                    })
                    .await;
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::http::Method;
    use serde_json::Value;

    use super::*;
    use crate::server::tests::{add_user, log_in, request, send, state};

    #[tokio::test]
    async fn admins_plan_and_cancel_and_viewers_read() {
        let dir = tempfile::tempdir().expect("dir");
        let console = Console::new(
            blighted_admin::control::Control::with_proc_dir(
                dir.path().to_path_buf(),
                dir.path().join("proc"),
            ),
            blighted_admin::logs::Logs::new(dir.path().to_path_buf()),
        );
        let state = state().with_console(console);
        add_user(&state, "viewer", Role::Viewer).await;
        add_user(&state, "admin", Role::Admin).await;
        let viewer = log_in(&state, "viewer").await;
        let admin = log_in(&state, "admin").await;
        let body = json!({ "minutes": 30, "message": "Patch day." });
        let (refused, _, _) = send(
            &state,
            request(Method::POST, PLAN_ROUTE, Some(&body), Some(&viewer)),
        )
        .await;
        assert_eq!(refused, StatusCode::FORBIDDEN);
        let (bad, _, _) = send(
            &state,
            request(
                Method::POST,
                PLAN_ROUTE,
                Some(&json!({ "minutes": 0 })),
                Some(&admin),
            ),
        )
        .await;
        assert_eq!(bad, StatusCode::BAD_REQUEST);
        let (planned, _, _) = send(
            &state,
            request(Method::POST, PLAN_ROUTE, Some(&body), Some(&admin)),
        )
        .await;
        assert_eq!(planned, StatusCode::OK);
        let (again, _, _) = send(
            &state,
            request(Method::POST, PLAN_ROUTE, Some(&body), Some(&admin)),
        )
        .await;
        assert_eq!(again, StatusCode::CONFLICT);
        let (_, _, read) = send(
            &state,
            request(Method::GET, PLAN_ROUTE, None, Some(&viewer)),
        )
        .await;
        let read: Value = serde_json::from_str(&read).expect("json");
        assert_eq!(read["plan"]["by"], "admin");
        assert_eq!(read["plan"]["message"], "Patch day.");
        let (cancelled, _, _) = send(
            &state,
            request(Method::POST, CANCEL_ROUTE, None, Some(&admin)),
        )
        .await;
        assert_eq!(cancelled, StatusCode::OK);
        let (none, _, _) = send(
            &state,
            request(Method::POST, CANCEL_ROUTE, None, Some(&admin)),
        )
        .await;
        assert_eq!(none, StatusCode::NOT_FOUND);
        let rows = state.store.audit_rows(10).await.expect("audit");
        let actions: Vec<&str> = rows.iter().map(|row| row.entry.action.as_str()).collect();
        assert!(
            actions.contains(&"restart_plan") && actions.contains(&"restart_cancel"),
            "{actions:?}"
        );
    }
}
