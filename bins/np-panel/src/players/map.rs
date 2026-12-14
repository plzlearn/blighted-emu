// SPDX-License-Identifier: AGPL-3.0-or-later
//! The live map routes (server panel plan, feature 3). Every panel user reads them; the map's
//! actions (teleport, kick) are the Players routes.
//!
//! - `GET /api/map/index`: the tile pyramid of `content-tool map-tiles` (`tiles.json`).
//! - `GET /api/map/tiles/{level}/{row}/{column}`: one tile (PNG).
//! - `GET /api/map/live?mobs=1&cells=1`: the online players and the sims; with `mobs`, the awake
//!   mobs as `[x, y, state]`; with `cells`, the director's newest cell table (which sim owns
//!   which map cell; `null` before the first one comes).
//! - `GET /api/map/ground?x=X&y=Y`: the terrain height there, `{z}` (null off the terrain or
//!   before the world is read).

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use nw_world::map_tiles::{TILES_FILE, tile_file};
use serde::Deserialize;
use serde_json::json;

use crate::players::Players;
use crate::server::AppState;

/// The tile index.
pub const MAP_INDEX_ROUTE: &str = "/api/map/index";
/// One tile.
pub const MAP_TILE_ROUTE: &str = "/api/map/tiles/{level}/{row}/{column}";
/// Players and sims.
pub const MAP_LIVE_ROUTE: &str = "/api/map/live";
/// The terrain height.
pub const MAP_GROUND_ROUTE: &str = "/api/map/ground";
/// Tiles do not change while the panel runs.
const TILE_CACHE: &str = "private, max-age=86400";
const NO_TILES: &str = "no map tiles: run `just map-tiles` (README, \"World map tiles\")";

/// The live map routes.
pub fn map_routes() -> Router<AppState> {
    Router::new()
        .route(MAP_INDEX_ROUTE, get(index))
        .route(MAP_TILE_ROUTE, get(tile))
        .route(MAP_LIVE_ROUTE, get(live))
        .route(MAP_GROUND_ROUTE, get(ground))
}

fn players_of(state: &AppState) -> Result<Players, (StatusCode, &'static str)> {
    state.players.clone().ok_or((
        StatusCode::NOT_FOUND,
        "the live map is off: no [players] in the config",
    ))
}

async fn index(State(state): State<AppState>) -> Response {
    let players = match players_of(&state) {
        Ok(players) => players,
        Err(answer) => return answer.into_response(),
    };
    match tokio::fs::read(players.map_dir().join(TILES_FILE)).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/json")], bytes).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, NO_TILES).into_response(),
    }
}

async fn tile(
    State(state): State<AppState>,
    Path((level, row, column)): Path<(u8, u32, u32)>,
) -> Response {
    let players = match players_of(&state) {
        Ok(players) => players,
        Err(answer) => return answer.into_response(),
    };
    match tokio::fs::read(tile_file(players.map_dir(), level, row, column)).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "image/png"),
                (header::CACHE_CONTROL, TILE_CACHE),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct LiveQuery {
    #[serde(default)]
    mobs: Option<u8>,
    #[serde(default)]
    cells: Option<u8>,
}

async fn live(State(state): State<AppState>, Query(query): Query<LiveQuery>) -> Response {
    let players = match players_of(&state) {
        Ok(players) => players,
        Err(answer) => return answer.into_response(),
    };
    let view = players.live_view();
    let mobs: Option<Vec<[f32; 3]>> = query.mobs.filter(|on| *on != 0).map(|_| {
        view.mobs
            .iter()
            .map(|mob| [mob.x, mob.y, f32::from(mob.state)])
            .collect()
    });
    let cells = query.cells.filter(|on| *on != 0).and(view.table);
    Json(json!({
        "now_ms": nw_common::time::unix_ms(),
        "players": view.players,
        "sims": view.sims,
        "mobs": mobs,
        "cells": cells,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct GroundQuery {
    x: f32,
    y: f32,
}

async fn ground(State(state): State<AppState>, Query(query): Query<GroundQuery>) -> Response {
    let players = match players_of(&state) {
        Ok(players) => players,
        Err(answer) => return answer.into_response(),
    };
    Json(json!({ "z": players.ground_at(query.x, query.y) })).into_response()
}

#[cfg(test)]
mod tests {
    use axum::http::Method;

    use super::*;
    use crate::auth::Role;
    use crate::server::tests::{add_user, log_in, request, send, state};

    #[tokio::test]
    async fn map_routes_need_a_session_and_say_when_the_map_is_off() {
        let state = state();
        let (status, _, _) = send(&state, request(Method::GET, MAP_LIVE_ROUTE, None, None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        add_user(&state, "viewer", Role::Viewer).await;
        let token = log_in(&state, "viewer").await;
        for path in [
            MAP_INDEX_ROUTE,
            MAP_LIVE_ROUTE,
            "/api/map/tiles/1/0/0",
            "/api/map/ground?x=1&y=2",
        ] {
            let (status, _, _) = send(&state, request(Method::GET, path, None, Some(&token))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
    }
}
