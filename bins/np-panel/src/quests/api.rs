// SPDX-License-Identifier: AGPL-3.0-or-later
//! The quest catalog routes, for every panel user.
//!
//! - `GET /api/quests?q=&type=&min_level=&max_level=&offset=&limit=`: quests by title.
//! - `GET /api/quests/{id}`: one quest's card.

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use serde::Deserialize;
use serde_json::json;

use crate::items::CatalogState;
use crate::quests::catalog::{QuestCatalog, QuestQuery};
use crate::server::AppState;

/// The quest list.
pub const QUESTS_ROUTE: &str = "/api/quests";
/// One quest.
pub const QUEST_ROUTE: &str = "/api/quests/{id}";
const DEFAULT_LIMIT: usize = 100;

/// The quest routes.
pub fn quest_routes() -> Router<AppState> {
    Router::new()
        .route(QUESTS_ROUTE, get(list))
        .route(QUEST_ROUTE, get(quest))
}

/// The quest catalog of `state`, or why there is none.
pub(crate) fn quests_of(
    state: &AppState,
) -> Result<std::sync::Arc<QuestCatalog>, (StatusCode, String)> {
    let Some(items) = state.items.as_ref() else {
        return Err((
            StatusCode::NOT_FOUND,
            "the Quests page is off: no [items] in the config".to_owned(),
        ));
    };
    if let Some(quests) = items.quests() {
        return Ok(quests);
    }
    Err(match items.catalog() {
        CatalogState::Failed(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("the content cannot be read: {error}"),
        ),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            "the quest catalog is still being read".to_owned(),
        ),
    })
}

#[derive(Debug, Default, Deserialize)]
struct ListParams {
    #[serde(default)]
    q: String,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    min_level: Option<i64>,
    #[serde(default)]
    max_level: Option<i64>,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list(State(state): State<AppState>, Query(params): Query<ListParams>) -> Response {
    let quests = match quests_of(&state) {
        Ok(quests) => quests,
        Err(answer) => return answer.into_response(),
    };
    let query = QuestQuery {
        text: params.q,
        kind: params.kind.filter(|kind| !kind.is_empty()),
        min_level: params.min_level,
        max_level: params.max_level,
        offset: params.offset,
        limit: params.limit.unwrap_or(DEFAULT_LIMIT),
    };
    let (hits, total) = quests.search(&query);
    Json(json!({ "quests": hits, "total": total, "types": quests.types() })).into_response()
}

async fn quest(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match quests_of(&state) {
        Ok(quests) => match quests.card(&id) {
            Some(card) => Json(card).into_response(),
            None => (StatusCode::NOT_FOUND, "no such quest").into_response(),
        },
        Err(answer) => answer.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use axum::http::Method;
    use nw_content::Tables;
    use nw_content::table::Table;

    use super::*;
    use crate::auth::Role;
    use crate::items::Items;
    use crate::items::catalog::Catalog;
    use crate::server::tests::{add_user, log_in, request, send, state};

    #[tokio::test]
    async fn viewers_search_quests_and_read_a_card() {
        let dir = tempfile::tempdir().expect("dir");
        let mut tables = Tables::default();
        tables.objectives.push(Table {
            source_path: String::new(),
            unique_id: String::new(),
            rows: vec![
                serde_json::from_value(json!({
                    "objective_id": "Q1", "title": "Wolf Hunt", "type": "Mission", "task": "Q1_root",
                }))
                .expect("objective"),
            ],
        });
        let text = std::collections::BTreeMap::new();
        let quests = QuestCatalog::new(&tables, &text);
        let items = Items::with_catalog(
            Catalog::new(&tables, &text, std::collections::HashSet::new()),
            dir.path().join("design"),
            nw_content::layout::ContentLayout::new(dir.path().join("content"), "1"),
        )
        .with_quests(quests);
        let off = state();
        add_user(&off, "viewer", Role::Viewer).await;
        let token = log_in(&off, "viewer").await;
        let (status, _, _) =
            send(&off, request(Method::GET, QUESTS_ROUTE, None, Some(&token))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let state = state().with_items(items);
        add_user(&state, "viewer", Role::Viewer).await;
        let token = log_in(&state, "viewer").await;
        let (status, _, body) = send(
            &state,
            request(Method::GET, "/api/quests?q=wolf", None, Some(&token)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("\"total\":1"), "{body}");
        let (status, _, body) = send(
            &state,
            request(Method::GET, "/api/quests/Q1", None, Some(&token)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("Q1_root"), "{body}");
        let (missing, _, _) = send(
            &state,
            request(Method::GET, "/api/quests/nope", None, Some(&token)),
        )
        .await;
        assert_eq!(missing, StatusCode::NOT_FOUND);
    }
}
