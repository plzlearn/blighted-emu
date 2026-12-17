// SPDX-License-Identifier: AGPL-3.0-or-later
//! The seasonal events switch of the console (admins switch; every panel user reads): turns an
//! event of the game data (`EventWinter`, Winter Convergence) on or off in the edge config's
//! `[seasonal_events]` (`nw_login::seasonal_events`). edge-http, the director, the social service
//! and the sims read that config only as they start, so a switch takes effect at the next
//! `restart edge` and `restart-world`, which the console's buttons send.
//!
//! What follows the switch on the server: the event's schedule in the remote config the game
//! reads, the sims' event content (trees, presents, villages, quests), the event's solids in the
//! open world (`seasonal-solids.json`) and the event's world layer (its test values). What does
//! not: the event's client pak, which each player's launcher installs or not.
//!
//! - `GET /api/console/seasonal`: `{configured, events: [{schedule, enabled, start, end,
//!   world_layer}], changed_ms, restart: {edge, world}}`, `restart` telling which servers started
//!   before the edge config last changed.
//! - `POST /api/console/seasonal` `{schedule, enabled}`: writes the event's `enabled` line (adds
//!   its table when the config has none), after checking that edge-http would load the result.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use axum::{Extension, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::{PanelUser, Role};
use crate::console::{EventKind, EventLevel};
use crate::server::{AppState, audit_entry, need};

/// The switch.
pub const SEASONAL_ROUTE: &str = "/api/console/seasonal";
/// The table of the events in the edge config.
const TABLE: &str = "seasonal_events";
/// The servers that read the events as they start, besides edge-http.
const WORLD_SERVERS: [&str; 2] = ["director", "social"];
/// The name prefix of the sims in the stack.
const SIM_PREFIX: &str = "sim-";
/// The edge server's name in the stack.
const EDGE: &str = "edge";

/// The seasonal events routes.
pub fn seasonal_routes() -> Router<AppState> {
    Router::new().route(SEASONAL_ROUTE, get(view).post(switch))
}

/// One event of the edge config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventView {
    /// The schedule id.
    pub schedule: String,
    /// Whether it is on.
    pub enabled: bool,
    /// Its start, if dated.
    pub start: Option<String>,
    /// Its end, if dated.
    pub end: Option<String>,
    /// Its world layer file, if any.
    pub world_layer: Option<String>,
}

/// The events of the edge config at `path`.
fn events_of(path: &Path) -> Result<Vec<EventView>, String> {
    let config = nw_login::config::load_edge_config(path).map_err(|error| error.to_string())?;
    Ok(config
        .seasonal_events
        .events
        .into_iter()
        .map(|(schedule, event)| EventView {
            schedule,
            enabled: event.enabled,
            start: event.start,
            end: event.end,
            world_layer: event.world_layer.map(|path| path.display().to_string()),
        })
        .collect())
}

/// When `path` last changed, Unix ms.
fn changed_ms(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    u64::try_from(modified.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

/// The edge config of the console, or the answer when it has none.
fn edge_config_of(state: &AppState) -> Result<PathBuf, (StatusCode, &'static str)> {
    state
        .console
        .as_ref()
        .and_then(|console| console.edge_config().map(Path::to_path_buf))
        .ok_or((
            StatusCode::NOT_FOUND,
            "no edge config: set [console] edge_config in the panel config",
        ))
}

async fn view(State(state): State<AppState>) -> Response {
    let path = match edge_config_of(&state) {
        Ok(path) => path,
        Err(answer) => return answer.into_response(),
    };
    let console = state.console.clone();
    let answer = tokio::task::spawn_blocking(move || {
        let now = nw_common::time::unix_ms();
        let changed = changed_ms(&path);
        // A server that started before the last change still runs with the old events.
        let mut restart = json!({ "edge": false, "world": false });
        if let (Some(console), Some(changed)) = (console, changed) {
            for program in console.view(now).programs {
                let Some(uptime_s) = program.uptime_s.filter(|_| program.running) else {
                    continue;
                };
                let started = now.saturating_sub(uptime_s.saturating_mul(1000));
                if started >= changed {
                    continue;
                }
                if program.name == EDGE {
                    restart["edge"] = json!(true);
                } else if WORLD_SERVERS.contains(&program.name.as_str())
                    || program.name.starts_with(SIM_PREFIX)
                {
                    restart["world"] = json!(true);
                }
            }
        }
        match events_of(&path) {
            Ok(events) => json!({
                "configured": path.display().to_string(),
                "events": events,
                "changed_ms": changed,
                "restart": restart,
            }),
            Err(error) => json!({
                "configured": path.display().to_string(),
                "error": error,
                "events": [],
                "changed_ms": changed,
                "restart": restart,
            }),
        }
    })
    .await;
    match answer {
        Ok(answer) => Json(answer).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The body of a switch.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwitchRequest {
    /// The schedule id (`EventWinter`).
    pub schedule: String,
    /// On or off.
    pub enabled: bool,
}

async fn switch(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Json(request): Json<SwitchRequest>,
) -> Response {
    if let Err(refused) = need(&user, Role::Admin) {
        return refused.into_response();
    }
    let path = match edge_config_of(&state) {
        Ok(path) => path,
        Err(answer) => return answer.into_response(),
    };
    if !is_schedule_id(&request.schedule) {
        return (StatusCode::BAD_REQUEST, "not a schedule id").into_response();
    }
    let schedule = request.schedule.clone();
    let enabled = request.enabled;
    let written =
        tokio::task::spawn_blocking(move || write_switch(&path, &schedule, enabled)).await;
    let detail = json!({ "schedule": request.schedule, "enabled": request.enabled });
    let target = format!("{TABLE}.{}", request.schedule);
    match written {
        Ok(Ok(())) => {
            if let Some(console) = &state.console {
                console.events().push(
                    nw_common::time::unix_ms(),
                    EventKind::Panel,
                    EventLevel::Info,
                    None,
                    format!(
                        "{} turned {} {}: restart edge and the world to apply",
                        user.username,
                        request.schedule,
                        if request.enabled { "on" } else { "off" }
                    ),
                );
            }
            state
                .audit(audit_entry(
                    &user,
                    "seasonal_event",
                    &target,
                    detail,
                    "done",
                ))
                .await;
            Json(json!({ "ok": true })).into_response()
        }
        Ok(Err(why)) => {
            state
                .audit(audit_entry(
                    &user,
                    "seasonal_event",
                    &target,
                    detail,
                    "failed",
                ))
                .await;
            (StatusCode::CONFLICT, why).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Whether `id` can name a schedule here: letters, digits and `_`.
fn is_schedule_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|letter| letter.is_ascii_alphanumeric() || letter == '_')
}

/// Writes `enabled` for `schedule` into the edge config at `path`, after checking that edge-http
/// and the sims would load the result (its remote config included); the file keeps its
/// permissions.
fn write_switch(path: &Path, schedule: &str, enabled: bool) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    let changed = with_enabled(&text, schedule, enabled);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let next = path.with_file_name(format!(".{file_name}.np-panel"));
    std::fs::write(&next, &changed).map_err(|error| error.to_string())?;
    let checked = std::fs::metadata(path)
        .map_err(|error| error.to_string())
        .and_then(|metadata| {
            std::fs::set_permissions(&next, metadata.permissions())
                .map_err(|error| error.to_string())
        })
        .and_then(|()| {
            let config =
                nw_login::config::load_edge_config(&next).map_err(|error| error.to_string())?;
            let event = config.seasonal_events.events.get(schedule);
            if event.map(|event| event.enabled) != Some(enabled) {
                return Err(format!("the edit did not set {TABLE}.{schedule}.enabled"));
            }
            nw_login::remote_config::RemoteConfigSets::load(&config)
                .map_err(|error| error.to_string())?;
            Ok(())
        })
        .and_then(|()| std::fs::rename(&next, path).map_err(|error| error.to_string()));
    if checked.is_err() {
        let _ = std::fs::remove_file(&next);
    }
    checked
}

/// `text` (a TOML file) with `enabled = <enabled>` in its table `[seasonal_events.<schedule>]`:
/// the table's `enabled` line takes the new value, the line is added below the table's header
/// when it has none, and the table is added at the end when the file has none. Every other line
/// stays as it is.
pub fn with_enabled(text: &str, schedule: &str, enabled: bool) -> String {
    let header = format!("[{TABLE}.{schedule}]");
    let value = format!("enabled = {enabled}");
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<&str> = text.lines().collect();
    let Some(start) = lines.iter().position(|line| line.trim() == header) else {
        let mut out = text.to_owned();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(newline);
        }
        out.push_str(newline);
        out.push_str(&header);
        out.push_str(newline);
        out.push_str(&value);
        out.push_str(newline);
        return out;
    };
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.trim_start().starts_with('['))
        .map_or(lines.len(), |offset| start + 1 + offset);
    let is_enabled = |line: &&str| {
        line.trim_start()
            .strip_prefix("enabled")
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    };
    let mut out: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
    match lines[start + 1..end].iter().position(is_enabled) {
        Some(offset) => out[start + 1 + offset] = value,
        None => out.insert(start + 1, value),
    }
    let mut joined = out.join(newline);
    if text.ends_with('\n') {
        joined.push_str(newline);
    }
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    const WITH_TABLE: &str = "domain = \"x\"\n\n[seasonal_events.EventWinter]\n# on?\nenabled = true\nstart = \"2026-12-13T00:00:00\"\nend = \"2027-01-06T17:00:00\"\n\n[cms]\ndirectory = \"c\"\n";

    #[test]
    fn the_enabled_line_of_the_table_changes() {
        let out = with_enabled(WITH_TABLE, "EventWinter", false);
        assert_eq!(out, WITH_TABLE.replace("enabled = true", "enabled = false"));
        assert_eq!(with_enabled(&out, "EventWinter", true), WITH_TABLE);
    }

    #[test]
    fn a_missing_table_is_added_at_the_end() {
        let text = "domain = \"x\"\n\n[cms]\nenabled = true\n";
        let out = with_enabled(text, "EventWinter", false);
        assert_eq!(
            out,
            "domain = \"x\"\n\n[cms]\nenabled = true\n\n[seasonal_events.EventWinter]\nenabled = false\n"
        );
        let table: toml::Table = toml::from_str(&out).expect("toml");
        assert_eq!(
            table["seasonal_events"]["EventWinter"]["enabled"].as_bool(),
            Some(false)
        );
        assert_eq!(
            table["cms"]["enabled"].as_bool(),
            Some(true),
            "other tables stay"
        );
    }

    #[test]
    fn a_table_without_the_line_gets_it_below_its_header() {
        let text = "[seasonal_events.EventWinter]\nstart = \"a\"\n";
        assert_eq!(
            with_enabled(text, "EventWinter", true),
            "[seasonal_events.EventWinter]\nenabled = true\nstart = \"a\"\n"
        );
    }

    #[test]
    fn crlf_files_keep_their_line_ends() {
        let text = WITH_TABLE.replace('\n', "\r\n");
        let out = with_enabled(&text, "EventWinter", false);
        assert_eq!(out, text.replace("enabled = true", "enabled = false"));
    }

    #[test]
    fn schedule_ids_are_plain_names() {
        assert!(is_schedule_id("EventWinter"));
        assert!(!is_schedule_id("EventWinter]\n[x"));
        assert!(!is_schedule_id(""));
    }
}
