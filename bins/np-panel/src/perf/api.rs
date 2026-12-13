// SPDX-License-Identifier: AGPL-3.0-or-later
//! The performance route. Every panel user reads it.
//!
//! - `GET /api/perf?after=T`: the samples taken after Unix ms `T` (all of the history without
//!   it), with the scrape interval, the history span and a sim's tick budget. The page asks for
//!   the whole history once and then only for what is newer than its last point.

use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use serde::Deserialize;

use crate::server::AppState;

/// The samples.
pub const PERF_ROUTE: &str = "/api/perf";

/// The performance routes.
pub fn perf_routes() -> Router<AppState> {
    Router::new().route(PERF_ROUTE, get(perf_view))
}

#[derive(Debug, Deserialize)]
struct After {
    #[serde(default)]
    after: u64,
}

async fn perf_view(State(state): State<AppState>, Query(query): Query<After>) -> Response {
    match &state.perf {
        Some(perf) => Json(perf.view(query.after)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "the performance dashboard is off: no [performance] in the config",
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use axum::http::Method;
    use serde_json::Value;

    use super::*;
    use crate::auth::Role;
    use crate::perf::{Perf, Point, ServerKind};
    use crate::server::tests::{add_user, log_in, request, send, state};

    fn point(t: u64, players: f64) -> Point {
        Point {
            t,
            up: Some(true),
            players: Some(players),
            ..Point::default()
        }
    }

    #[tokio::test]
    async fn every_user_reads_the_samples_after_a_time() {
        let perf = Perf::new(2_000, 60_000);
        perf.add(
            10_000,
            vec![("sim-1".to_owned(), ServerKind::Sim, point(10_000, 1.0))],
        );
        perf.add(
            12_000,
            vec![("sim-1".to_owned(), ServerKind::Sim, point(12_000, 2.0))],
        );
        let state = state().with_perf(perf);
        add_user(&state, "viewer", Role::Viewer).await;
        let token = log_in(&state, "viewer").await;
        let (status, _, text) =
            send(&state, request(Method::GET, PERF_ROUTE, None, Some(&token))).await;
        assert_eq!(status, StatusCode::OK);
        let view: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(view["now_ms"], 12_000);
        assert_eq!(view["servers"][0]["kind"], "sim");
        assert_eq!(
            view["servers"][0]["points"].as_array().map(Vec::len),
            Some(2)
        );
        let (_, _, text) = send(
            &state,
            request(Method::GET, "/api/perf?after=10000", None, Some(&token)),
        )
        .await;
        let view: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(view["servers"][0]["points"][0]["players"], 2.0);
        assert_eq!(
            view["servers"][0]["points"].as_array().map(Vec::len),
            Some(1)
        );
    }

    #[tokio::test]
    async fn the_route_needs_a_session_and_says_when_it_is_off() {
        let state = state();
        let (status, _, _) = send(&state, request(Method::GET, PERF_ROUTE, None, None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        add_user(&state, "viewer", Role::Viewer).await;
        let token = log_in(&state, "viewer").await;
        let (status, _, _) =
            send(&state, request(Method::GET, PERF_ROUTE, None, Some(&token))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
