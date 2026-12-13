// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Items routes. Every panel user reads the catalog and the design files; the builder (save,
//! remove, Apply) needs the admin role. Builder changes go to the panel audit log.
//!
//! - `GET /api/items?q=&type=&tier=&rarity=&offset=&limit=`: items, newest names first by name.
//! - `GET /api/items/{id}`: one item's card and its design file, if any.
//! - `GET /api/items/icons/{key}`: an icon (PNG).
//! - `GET /api/items/perks?q=`: perks for the builder's perk picker.
//! - `GET /api/items/designs`: the item design files.
//! - `POST /api/items/designs` `{id, action, base?, fields, version?}`: writes one.
//! - `POST /api/items/designs/{id}/remove` `{version}`: removes one.
//! - `POST /api/items/apply`: merges the design files into the files the servers read.

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use nw_content::item_icons::{icon_file, icon_key};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::auth::{PanelUser, Role};
use crate::items::catalog::{ItemQuery, RARITIES};
use crate::items::{CatalogState, DesignRefusal, Items};
use crate::server::{AppState, audit_entry, need};

/// The item list.
pub const ITEMS_ROUTE: &str = "/api/items";
/// One item.
pub const ITEM_ROUTE: &str = "/api/items/{id}";
/// One icon.
pub const ICON_ROUTE: &str = "/api/items/icons/{key}";
/// Perks.
pub const PERKS_ROUTE: &str = "/api/items/perks";
/// Design files.
pub const DESIGNS_ROUTE: &str = "/api/items/designs";
/// Removing a design file.
pub const REMOVE_DESIGN_ROUTE: &str = "/api/items/designs/{id}/remove";
/// Apply.
pub const APPLY_ROUTE: &str = "/api/items/apply";
/// Items one list returns when it does not say.
const DEFAULT_LIMIT: usize = 60;
const PERK_HITS: usize = 40;
/// Icons do not change while the panel runs.
const ICON_CACHE: &str = "private, max-age=86400";

type Answer = (StatusCode, String);

/// The Items routes.
pub fn items_routes() -> Router<AppState> {
    Router::new()
        .route(ITEMS_ROUTE, get(list))
        .route(PERKS_ROUTE, get(perks))
        .route(DESIGNS_ROUTE, get(designs).post(save))
        .route(REMOVE_DESIGN_ROUTE, post(remove))
        .route(APPLY_ROUTE, post(apply))
        .route(ICON_ROUTE, get(icon))
        .route(ITEM_ROUTE, get(item))
}

fn items_of(state: &AppState) -> Result<Items, Answer> {
    state.items.clone().ok_or((
        StatusCode::NOT_FOUND,
        "the Items page is off: no [items] in the config".to_owned(),
    ))
}

fn catalog_of(items: &Items) -> Result<std::sync::Arc<crate::items::catalog::Catalog>, Answer> {
    match items.catalog() {
        CatalogState::Ready(catalog) => Ok(catalog),
        CatalogState::Loading => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "the item catalog is still being read".to_owned(),
        )),
        CatalogState::Failed(error) => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            format!("the item catalog cannot be read: {error}"),
        )),
    }
}

/// The filters of a list.
#[derive(Debug, Default, Deserialize)]
pub struct ListParams {
    #[serde(default)]
    q: String,
    #[serde(default, rename = "type")]
    item_type: Option<String>,
    #[serde(default)]
    tier: Option<i64>,
    #[serde(default)]
    rarity: Option<usize>,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list(State(state): State<AppState>, Query(params): Query<ListParams>) -> Response {
    let catalog = match items_of(&state).and_then(|items| catalog_of(&items)) {
        Ok(catalog) => catalog,
        Err(answer) => return answer.into_response(),
    };
    let query = ItemQuery {
        text: params.q,
        item_type: params.item_type.filter(|kind| !kind.is_empty()),
        tier: params.tier,
        rarity: params.rarity,
        offset: params.offset,
        limit: params.limit.unwrap_or(DEFAULT_LIMIT),
    };
    let (hits, total) = catalog.search(&query);
    Json(json!({
        "items": hits,
        "total": total,
        "types": catalog.types(),
        "rarities": RARITIES,
    }))
    .into_response()
}

async fn item(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let items = match items_of(&state) {
        Ok(items) => items,
        Err(answer) => return answer.into_response(),
    };
    let design = items.design(&id);
    let card = match catalog_of(&items) {
        Ok(catalog) => catalog.card(&id),
        Err(answer) => return answer.into_response(),
    };
    match (card, design) {
        (None, None) => (StatusCode::NOT_FOUND, "no such item").into_response(),
        (card, design) => Json(json!({ "card": card, "design": design })).into_response(),
    }
}

async fn icon(State(state): State<AppState>, Path(key): Path<String>) -> Response {
    let items = match items_of(&state) {
        Ok(items) => items,
        Err(answer) => return answer.into_response(),
    };
    // Only a key as icon_key makes it: no folders, no dots at the start.
    let Some(key) = icon_key(&key).filter(|clean| *clean == key) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match tokio::fs::read(icon_file(&items.icons_dir(), &key)).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "image/png"),
                (header::CACHE_CONTROL, ICON_CACHE),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct PerkParams {
    #[serde(default)]
    q: String,
}

async fn perks(State(state): State<AppState>, Query(params): Query<PerkParams>) -> Response {
    match items_of(&state).and_then(|items| catalog_of(&items)) {
        Ok(catalog) => {
            Json(json!({ "perks": catalog.find_perks(&params.q, PERK_HITS) })).into_response()
        }
        Err(answer) => answer.into_response(),
    }
}

async fn designs(State(state): State<AppState>) -> Response {
    match items_of(&state) {
        Ok(items) => {
            let designs = tokio::task::spawn_blocking(move || items.designs())
                .await
                .unwrap_or_default();
            Json(json!({ "designs": designs })).into_response()
        }
        Err(answer) => answer.into_response(),
    }
}

/// A design file to write.
#[derive(Debug, Deserialize)]
pub struct SaveRequest {
    id: String,
    action: String,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    fields: Map<String, Value>,
    #[serde(default)]
    version: Option<String>,
}

fn refusal(refused: DesignRefusal) -> Response {
    match refused {
        DesignRefusal::Bad(reason) => (StatusCode::BAD_REQUEST, reason).into_response(),
        DesignRefusal::Stale => (
            StatusCode::CONFLICT,
            "the design file changed since the page read it: reload it",
        )
            .into_response(),
        DesignRefusal::Problems(problems) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "problems": problems })),
        )
            .into_response(),
        DesignRefusal::Io(error) => {
            tracing::warn!(%error, "design file not written");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "the design file cannot be written",
            )
                .into_response()
        }
    }
}

fn refusal_result(refused: &DesignRefusal) -> String {
    match refused {
        DesignRefusal::Bad(reason) => format!("refused: {reason}"),
        DesignRefusal::Stale => "refused: stale".to_owned(),
        DesignRefusal::Problems(problems) => format!("refused: {} problems", problems.len()),
        DesignRefusal::Io(error) => format!("failed: {error}"),
    }
}

async fn save(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Json(request): Json<SaveRequest>,
) -> Response {
    if let Err(refused) = need(&user, Role::Admin) {
        return refused.into_response();
    }
    let items = match items_of(&state) {
        Ok(items) => items,
        Err(answer) => return answer.into_response(),
    };
    let detail = json!({
        "action": request.action,
        "base": request.base,
        "fields": request.fields,
    });
    let target = request.id.clone();
    let saved = tokio::task::spawn_blocking(move || {
        items.save(
            &request.id,
            &request.action,
            request.base.as_deref(),
            &request.fields,
            request.version.as_deref(),
        )
    })
    .await
    .unwrap_or_else(|error| Err(DesignRefusal::Io(error.to_string())));
    let result = saved
        .as_ref()
        .map_or_else(refusal_result, |_| "done".to_owned());
    state
        .audit(audit_entry(
            &user,
            "item_design_save",
            target,
            detail,
            result,
        ))
        .await;
    match saved {
        Ok(design) => Json(json!({ "design": design })).into_response(),
        Err(refused) => refusal(refused),
    }
}

#[derive(Debug, Deserialize)]
struct RemoveRequest {
    version: String,
}

async fn remove(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Path(id): Path<String>,
    Json(request): Json<RemoveRequest>,
) -> Response {
    if let Err(refused) = need(&user, Role::Admin) {
        return refused.into_response();
    }
    let items = match items_of(&state) {
        Ok(items) => items,
        Err(answer) => return answer.into_response(),
    };
    let target = id.clone();
    let removed = tokio::task::spawn_blocking(move || items.remove(&id, &request.version))
        .await
        .unwrap_or_else(|error| Err(DesignRefusal::Io(error.to_string())));
    let result = removed
        .as_ref()
        .map_or_else(refusal_result, |()| "done".to_owned());
    state
        .audit(audit_entry(
            &user,
            "item_design_remove",
            target,
            json!({}),
            result,
        ))
        .await;
    match removed {
        Ok(()) => Json(json!({ "result": "removed" })).into_response(),
        Err(refused) => refusal(refused),
    }
}

async fn apply(State(state): State<AppState>, Extension(user): Extension<PanelUser>) -> Response {
    if let Err(refused) = need(&user, Role::Admin) {
        return refused.into_response();
    }
    let items = match items_of(&state) {
        Ok(items) => items,
        Err(answer) => return answer.into_response(),
    };
    let Some(report) = items.apply(&user.username).await else {
        return (StatusCode::CONFLICT, "an Apply is already running").into_response();
    };
    let (status, result, body) = match report {
        Ok(report) if report.written => (
            StatusCode::OK,
            format!("written ({} design files)", report.files),
            json!({ "report": report }),
        ),
        Ok(report) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("not written: {} problems", report.errors.len()),
            json!({ "report": report }),
        ),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed: {error}"),
            json!({ "error": error }),
        ),
    };
    state
        .audit(audit_entry(
            &user,
            "item_apply",
            "design".to_owned(),
            json!({}),
            result,
        ))
        .await;
    (status, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use axum::http::Method;

    use super::*;
    use crate::server::tests::{add_user, log_in, request, send, state};

    #[tokio::test]
    async fn the_items_page_can_be_off_and_icons_refuse_paths() {
        let state = state();
        add_user(&state, "viewer", Role::Viewer).await;
        let token = log_in(&state, "viewer").await;
        let (off, _, _) = send(
            &state,
            request(Method::GET, ITEMS_ROUTE, None, Some(&token)),
        )
        .await;
        assert_eq!(off, StatusCode::NOT_FOUND);
        let (no_session, _, _) = send(&state, request(Method::GET, ITEMS_ROUTE, None, None)).await;
        assert_eq!(no_session, StatusCode::UNAUTHORIZED);
    }

    fn items_state(dir: &std::path::Path) -> AppState {
        let row: nw_content::generated::MasterItemDefinitions = serde_json::from_value(json!({
            "item_id": "Sword_T2",
            "name": "@sword_name",
            "item_type": "Weapon",
            "tier": 2,
        }))
        .expect("row");
        let mut tables = nw_content::Tables::default();
        tables
            .master_item_definitions
            .push(nw_content::table::Table {
                source_path: String::new(),
                unique_id: String::new(),
                rows: vec![row],
            });
        let text =
            std::collections::BTreeMap::from([("sword_name".to_owned(), "Iron Sword".to_owned())]);
        let catalog =
            crate::items::catalog::Catalog::new(&tables, &text, std::collections::HashSet::new());
        let layout = nw_content::layout::ContentLayout::new(dir.join("content"), "1");
        state().with_items(Items::with_catalog(catalog, dir.join("design"), layout))
    }

    #[tokio::test]
    async fn admins_save_item_designs_and_viewers_read_them() {
        let dir = tempfile::tempdir().expect("dir");
        let state = items_state(dir.path());
        add_user(&state, "viewer", Role::Viewer).await;
        add_user(&state, "admin", Role::Admin).await;
        let viewer = log_in(&state, "viewer").await;
        let admin = log_in(&state, "admin").await;
        let (status, _, body) = send(
            &state,
            request(Method::GET, "/api/items?q=iron", None, Some(&viewer)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("\"total\":1"), "{body}");
        let design = json!({ "id": "Sword_T2", "action": "override", "fields": { "tier": 5 } });
        let (refused, _, _) = send(
            &state,
            request(Method::POST, DESIGNS_ROUTE, Some(&design), Some(&viewer)),
        )
        .await;
        assert_eq!(refused, StatusCode::FORBIDDEN);
        let (saved, _, body) = send(
            &state,
            request(Method::POST, DESIGNS_ROUTE, Some(&design), Some(&admin)),
        )
        .await;
        assert_eq!(saved, StatusCode::OK, "{body}");
        assert!(dir.path().join("design/items/Sword_T2.toml").exists());
        let (again, _, _) = send(
            &state,
            request(Method::POST, DESIGNS_ROUTE, Some(&design), Some(&admin)),
        )
        .await;
        assert_eq!(
            again,
            StatusCode::CONFLICT,
            "a new file must not replace one"
        );
        let bad =
            json!({ "id": "Sword_T2b", "action": "override", "fields": { "no_such_field": 1 } });
        let (problem, _, body) = send(
            &state,
            request(Method::POST, DESIGNS_ROUTE, Some(&bad), Some(&admin)),
        )
        .await;
        assert_eq!(problem, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        let (status, _, body) = send(
            &state,
            request(Method::GET, "/api/items/Sword_T2", None, Some(&viewer)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("\"action\":\"override\""), "{body}");
        let (status, _, _) = send(
            &state,
            request(Method::GET, "/api/items/icons/..%2Fx", None, Some(&viewer)),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
