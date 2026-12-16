// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Players routes. Every panel user reads them; kick, ban, unban, mute and teleport need the
//! moderator role, rank changes the admin role (owner for head admin). Every change is written to
//! the panel audit log and to the game's `admin_audit` (command `panel_<action>`, the panel user
//! in its detail).
//!
//! - `GET /api/players?q=TEXT`: characters whose name, account name, login name or Discord name
//!   holds `TEXT` (or whose id is it); without `q`, everyone online.
//! - `GET /api/players/{character}`: the character, its account and the account's characters.
//! - `GET /api/places`: the teleport places (towns, shrines, outposts, ...).
//! - `POST /api/players/{character}/kick` `{reason}`
//! - `POST /api/players/{character}/ban` `{hours?, reason}`: for good without `hours`. Kicks.
//! - `POST /api/players/{character}/unban`
//! - `POST /api/players/{character}/mute` `{minutes, reason}`: the account's chat goes to nobody
//!   for `minutes` (0 lifts the mute); the sims that have it are told at once.
//! - `POST /api/players/{character}/jail` `{minutes, reason}`: the account's players stay in the
//!   jail (a point of the open sea) for `minutes` (0 lifts it; the player stays where it is).
//! - `POST /api/players/{character}/rank` `{rank}`: `csr`, `game_master`, `head_admin` or null.
//! - `POST /api/players/{character}/teleport` `{x, y, z?, place?}`: the player must be online;
//!   without `z`, the terrain height there.
//! - `POST /api/players/{character}/give` `{item, quantity}`: admins; the player must be online.
//! - `POST /api/players/{character}/quest` `{action, objective}`: start or reset (moderators) or
//!   finish (admins, with its rewards) a quest; the player must be online.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use nw_bus::{AdminAction, StaffHolds};
use nw_db::{AccountHold, AdminRank, AuditEntry, DbError, PlayerAccountRow, PlayerCharacterRow};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth::{PanelUser, Role};
use crate::items::{CatalogState, Items};
use crate::players::{
    Places, PlayerSummary, Players, SEARCH_LIMIT, ban_until, mute_until, point_of, reply_answer,
    role_for_rank, summaries,
};
use crate::quests::api::quests_of;
use crate::server::{AppState, audit_entry, need};

/// The players list and search.
pub const PLAYERS_ROUTE: &str = "/api/players";
/// One player.
pub const PLAYER_ROUTE: &str = "/api/players/{character}";
/// The teleport places.
pub const PLACES_ROUTE: &str = "/api/places";
/// Kick.
pub const KICK_ROUTE: &str = "/api/players/{character}/kick";
/// Ban.
pub const BAN_ROUTE: &str = "/api/players/{character}/ban";
/// Unban.
pub const UNBAN_ROUTE: &str = "/api/players/{character}/unban";
/// Admin rank.
pub const RANK_ROUTE: &str = "/api/players/{character}/rank";
/// Chat mute.
pub const MUTE_ROUTE: &str = "/api/players/{character}/mute";
/// Jail.
pub const JAIL_ROUTE: &str = "/api/players/{character}/jail";
/// Start, reset or finish a quest.
pub const QUEST_ROUTE: &str = "/api/players/{character}/quest";
/// Give an item.
pub const GIVE_ROUTE: &str = "/api/players/{character}/give";
/// Most of one item given at once.
const MAX_GIVE: u32 = 10_000;
/// Teleport.
pub const TELEPORT_ROUTE: &str = "/api/players/{character}/teleport";
/// How far above the terrain height a teleport without z aims. The sim puts the player on a floor
/// from 1 m above to 2 m below the point, and the height grid reads up to a few meters under the
/// real ground (shrines: 0-4 m), so 2 m finds floors from the grid height to 3 m above it.
const GROUND_LIFT_M: f64 = 2.0;
/// Longest reason kept.
const MAX_REASON: usize = 500;

type Answer = (StatusCode, String);

/// The Players routes.
pub fn players_routes() -> Router<AppState> {
    Router::new()
        .route(PLAYERS_ROUTE, get(list))
        .route(PLAYER_ROUTE, get(detail))
        .route(PLACES_ROUTE, get(places))
        .route(KICK_ROUTE, post(kick))
        .route(BAN_ROUTE, post(ban))
        .route(UNBAN_ROUTE, post(unban))
        .route(MUTE_ROUTE, post(mute))
        .route(JAIL_ROUTE, post(jail))
        .route(RANK_ROUTE, post(rank))
        .route(TELEPORT_ROUTE, post(teleport))
        .route(GIVE_ROUTE, post(give))
        .route(QUEST_ROUTE, post(quest))
}

fn players_of(state: &AppState) -> Result<Players, Answer> {
    state.players.clone().ok_or((
        StatusCode::NOT_FOUND,
        "the Players page is off: no [players] in the config".to_owned(),
    ))
}

fn db_failed(error: &DbError) -> Answer {
    // The debug form keeps the database's own message (a missing column after a migration).
    tracing::warn!(?error, "players query failed");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "database error".to_owned(),
    )
}

fn reason_of(reason: Option<String>) -> Result<String, Answer> {
    let reason = reason.unwrap_or_default().trim().to_owned();
    if reason.chars().count() > MAX_REASON {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("a reason has at most {MAX_REASON} characters"),
        ));
    }
    Ok(reason)
}

fn target_of(character: &PlayerCharacterRow) -> String {
    format!("{} ({})", character.name, character.character_id)
}

/// Writes the panel audit row and the game's `admin_audit` row of a change.
async fn record(
    state: &AppState,
    players: &Players,
    user: &PanelUser,
    action: &str,
    target: &str,
    detail: Value,
    result: &str,
) {
    let mut game_detail = detail.clone();
    if let Value::Object(map) = &mut game_detail {
        map.insert("panel_user".to_owned(), json!(user.username));
    }
    let entry = AuditEntry {
        account: None,
        rank: None,
        command: format!("panel_{action}"),
        target: target.to_owned(),
        detail: game_detail,
        result: result.to_owned(),
    };
    if let Err(error) = nw_db::insert_audit(&players.global, &entry).await {
        tracing::warn!(%error, "admin_audit row not written");
    }
    state
        .audit(audit_entry(user, action, target, detail, result))
        .await;
}

/// The character and its account, for a change.
async fn subject(
    players: &Players,
    character: Uuid,
) -> Result<(PlayerCharacterRow, Option<PlayerAccountRow>), Answer> {
    let row = nw_db::panel_character(&players.world, character)
        .await
        .map_err(|error| db_failed(&error))?
        .ok_or((StatusCode::NOT_FOUND, "no such character".to_owned()))?;
    let account = nw_db::panel_accounts(&players.global, &[row.account_id])
        .await
        .map_err(|error| db_failed(&error))?
        .into_iter()
        .next();
    Ok((row, account))
}

fn result_answer(status: StatusCode, result: String, more: Value) -> Response {
    let mut body = json!({ "result": result });
    if let (Value::Object(body), Value::Object(more)) = (&mut body, more) {
        body.extend(more);
    }
    (status, Json(body)).into_response()
}

#[derive(Debug, Deserialize)]
struct Search {
    #[serde(default)]
    q: String,
}

async fn list(State(state): State<AppState>, Query(search): Query<Search>) -> Response {
    let players = match players_of(&state) {
        Ok(players) => players,
        Err(answer) => return answer.into_response(),
    };
    match find(&players, search.q.trim()).await {
        Ok(rows) => {
            Json(json!({ "players": rows, "online": players.online().len() })).into_response()
        }
        Err(answer) => answer.into_response(),
    }
}

async fn find(players: &Players, text: &str) -> Result<Vec<PlayerSummary>, Answer> {
    let online = players.online();
    let characters = if text.is_empty() {
        let names: Vec<String> = online.iter().map(|player| player.name.clone()).collect();
        nw_db::panel_characters_named(&players.world, &names)
            .await
            .map_err(|error| db_failed(&error))?
    } else {
        let accounts = nw_db::panel_find_accounts(&players.global, text, SEARCH_LIMIT)
            .await
            .map_err(|error| db_failed(&error))?;
        let ids: Vec<Uuid> = accounts.iter().map(|account| account.account_id).collect();
        nw_db::panel_find_characters(&players.world, text, &ids, SEARCH_LIMIT)
            .await
            .map_err(|error| db_failed(&error))?
    };
    let mut ids: Vec<Uuid> = characters.iter().map(|row| row.account_id).collect();
    ids.sort_unstable();
    ids.dedup();
    let accounts = nw_db::panel_accounts(&players.global, &ids)
        .await
        .map_err(|error| db_failed(&error))?;
    Ok(summaries(characters, &accounts, &online))
}

async fn detail(State(state): State<AppState>, Path(character): Path<Uuid>) -> Response {
    let players = match players_of(&state) {
        Ok(players) => players,
        Err(answer) => return answer.into_response(),
    };
    let (row, account) = match subject(&players, character).await {
        Ok(found) => found,
        Err(answer) => return answer.into_response(),
    };
    let characters = match nw_db::panel_characters_of(&players.world, row.account_id).await {
        Ok(characters) => characters,
        Err(error) => return db_failed(&error).into_response(),
    };
    let online = players.online();
    let mut all = summaries(characters, account.as_slice(), &online);
    let this = all
        .iter()
        .position(|summary| summary.character.character_id == row.character_id)
        .map(|index| all.remove(index));
    Json(json!({
        "player": this,
        "characters": all,
        "world_id": players.world_id(),
    }))
    .into_response()
}

async fn places(State(state): State<AppState>) -> Response {
    let players = match players_of(&state) {
        Ok(players) => players,
        Err(answer) => return answer.into_response(),
    };
    match players.places() {
        Places::Ready(places) => Json(json!({ "places": places })).into_response(),
        Places::Loading => (
            StatusCode::SERVICE_UNAVAILABLE,
            "the places are still being read",
        )
            .into_response(),
        Places::Failed(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("the places could not be read: {error}"),
        )
            .into_response(),
    }
}

#[derive(Debug, Default, Deserialize)]
struct ReasonRequest {
    #[serde(default)]
    reason: Option<String>,
}

/// The role check, then the page, then the character: the common start of every change.
async fn start_change(
    state: &AppState,
    user: &PanelUser,
    role: Role,
    character: Uuid,
) -> Result<(Players, PlayerCharacterRow, Option<PlayerAccountRow>), Answer> {
    need(user, role)?;
    let players = players_of(state)?;
    let (row, account) = subject(&players, character).await?;
    Ok((players, row, account))
}

async fn kick(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Path(character): Path<Uuid>,
    body: Option<Json<ReasonRequest>>,
) -> Response {
    let (players, row, _) = match start_change(&state, &user, Role::Moderator, character).await {
        Ok(found) => found,
        Err(answer) => return answer.into_response(),
    };
    let reason = match reason_of(body.and_then(|Json(body)| body.reason)) {
        Ok(reason) => reason,
        Err(answer) => return answer.into_response(),
    };
    let outcome = players.kick_account(row.account_id).await;
    let result = outcome.result();
    record(
        &state,
        &players,
        &user,
        "kick",
        &target_of(&row),
        json!({ "account": row.account_id, "reason": reason, "kicked_on": outcome.kicked_on }),
        &result,
    )
    .await;
    let status = if outcome.failed.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    result_answer(status, result, json!({ "kicked_on": outcome.kicked_on }))
}

#[derive(Debug, Deserialize)]
struct BanRequest {
    #[serde(default)]
    hours: Option<u32>,
    #[serde(default)]
    reason: Option<String>,
}

async fn ban(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Path(character): Path<Uuid>,
    Json(request): Json<BanRequest>,
) -> Response {
    let (players, row, _) = match start_change(&state, &user, Role::Moderator, character).await {
        Ok(found) => found,
        Err(answer) => return answer.into_response(),
    };
    let reason = match reason_of(request.reason) {
        Ok(reason) => reason,
        Err(answer) => return answer.into_response(),
    };
    let until = match ban_until(request.hours, nw_common::time::unix_ms()) {
        Ok(until) => until,
        Err(why) => return (StatusCode::BAD_REQUEST, why).into_response(),
    };
    let stored = match until {
        Some(until) => nw_db::ban_account_until(&players.global, row.account_id, until).await,
        None => nw_db::set_banned(&players.global, row.account_id, true).await,
    };
    let target = target_of(&row);
    let detail = json!({
        "account": row.account_id,
        "hours": request.hours,
        "until_ms": until,
        "reason": reason,
    });
    match stored {
        Ok(true) => {}
        Ok(false) => {
            record(
                &state,
                &players,
                &user,
                "ban",
                &target,
                detail,
                "no account",
            )
            .await;
            return (StatusCode::NOT_FOUND, "the character has no account").into_response();
        }
        Err(error) => {
            record(
                &state,
                &players,
                &user,
                "ban",
                &target,
                detail,
                "failed: database",
            )
            .await;
            return db_failed(&error).into_response();
        }
    }
    let outcome = players.kick_account(row.account_id).await;
    let result = format!("banned; kick: {}", outcome.result());
    record(&state, &players, &user, "ban", &target, detail, &result).await;
    result_answer(
        StatusCode::OK,
        result,
        json!({ "until_ms": until, "kicked_on": outcome.kicked_on }),
    )
}

#[derive(Debug, Deserialize)]
struct HoldRequest {
    minutes: u32,
    #[serde(default)]
    reason: Option<String>,
}

async fn mute(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Path(character): Path<Uuid>,
    Json(request): Json<HoldRequest>,
) -> Response {
    change_hold(&state, &user, character, request, AccountHold::ChatMute).await
}

async fn jail(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Path(character): Path<Uuid>,
    Json(request): Json<HoldRequest>,
) -> Response {
    change_hold(&state, &user, character, request, AccountHold::Jail).await
}

/// Sets or lifts hold `kind` of the account of `character`, then tells the sims that have it
/// (both holds, as stored, so one never clears the other).
async fn change_hold(
    state: &AppState,
    user: &PanelUser,
    character: Uuid,
    request: HoldRequest,
    kind: AccountHold,
) -> Response {
    let (players, row, _) = match start_change(state, user, Role::Moderator, character).await {
        Ok(found) => found,
        Err(answer) => return answer.into_response(),
    };
    let reason = match reason_of(request.reason) {
        Ok(reason) => reason,
        Err(answer) => return answer.into_response(),
    };
    let until = match mute_until(request.minutes, nw_common::time::unix_ms()) {
        Ok(until) => until,
        Err(why) => return (StatusCode::BAD_REQUEST, why).into_response(),
    };
    let action = match (kind, until.is_some()) {
        (AccountHold::ChatMute, true) => "mute",
        (AccountHold::ChatMute, false) => "unmute",
        (AccountHold::Jail, true) => "jail",
        (AccountHold::Jail, false) => "unjail",
    };
    let target = target_of(&row);
    let detail = json!({
        "account": row.account_id,
        "minutes": request.minutes,
        "until_ms": until,
        "reason": reason,
    });
    let stored = nw_db::set_account_hold(&players.global, row.account_id, kind, until).await;
    let holds = match stored {
        Ok(true) => nw_db::account_holds(&players.global, row.account_id).await,
        Ok(false) => {
            record(state, &players, user, action, &target, detail, "no account").await;
            return (StatusCode::NOT_FOUND, "the character has no account").into_response();
        }
        Err(error) => Err(error),
    };
    let holds = match holds {
        Ok(holds) => holds,
        Err(error) => {
            let result = "failed: database";
            record(state, &players, user, action, &target, detail, result).await;
            return db_failed(&error).into_response();
        }
    };
    let outcome = players
        .set_holds(
            row.account_id,
            StaffHolds {
                chat_muted_until_ms: holds.chat_muted_until_unix_ms,
                jailed_until_ms: holds.jailed_until_unix_ms,
            },
        )
        .await;
    let result = match outcome.result().as_str() {
        "not online" => "stored; not online: it holds from the next join".to_owned(),
        sims => format!("stored; sims: {sims}"),
    };
    record(state, &players, user, action, &target, detail, &result).await;
    result_answer(StatusCode::OK, result, json!({ "until_ms": until }))
}

async fn unban(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Path(character): Path<Uuid>,
) -> Response {
    let (players, row, _) = match start_change(&state, &user, Role::Moderator, character).await {
        Ok(found) => found,
        Err(answer) => return answer.into_response(),
    };
    let target = target_of(&row);
    let detail = json!({ "account": row.account_id });
    match nw_db::set_banned(&players.global, row.account_id, false).await {
        Ok(true) => {
            record(&state, &players, &user, "unban", &target, detail, "done").await;
            result_answer(StatusCode::OK, "done".to_owned(), json!({}))
        }
        Ok(false) => (StatusCode::NOT_FOUND, "the character has no account").into_response(),
        Err(error) => {
            record(
                &state,
                &players,
                &user,
                "unban",
                &target,
                detail,
                "failed: database",
            )
            .await;
            db_failed(&error).into_response()
        }
    }
}

#[derive(Debug, Deserialize)]
struct RankRequest {
    rank: Option<String>,
}

async fn rank(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Path(character): Path<Uuid>,
    Json(request): Json<RankRequest>,
) -> Response {
    let wanted = match request.rank.as_deref() {
        None => None,
        Some(name) => match AdminRank::from_name(name) {
            Some(rank) => Some(rank),
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    "rank is csr, game_master, head_admin or null",
                )
                    .into_response();
            }
        },
    };
    let (players, row, account) = match start_change(&state, &user, Role::Admin, character).await {
        Ok(found) => found,
        Err(answer) => return answer.into_response(),
    };
    let Some(account) = account else {
        return (StatusCode::NOT_FOUND, "the character has no account").into_response();
    };
    let current = account.rank.as_deref().and_then(AdminRank::from_name);
    if let Err(refused) = need(&user, role_for_rank(current, wanted)) {
        return refused.into_response();
    }
    let changed = match wanted {
        Some(rank) => nw_db::set_admin_rank(&players.global, account.account_id, rank, None)
            .await
            .map(|()| true),
        None => nw_db::remove_admin_rank(&players.global, account.account_id).await,
    };
    let target = target_of(&row);
    let detail = json!({
        "account": account.account_id,
        "from": current.map(AdminRank::name),
        "to": wanted.map(AdminRank::name),
    });
    match changed {
        Ok(_) => {
            record(&state, &players, &user, "rank", &target, detail, "done").await;
            result_answer(
                StatusCode::OK,
                "done".to_owned(),
                json!({ "rank": wanted.map(AdminRank::name) }),
            )
        }
        Err(error) => {
            record(
                &state,
                &players,
                &user,
                "rank",
                &target,
                detail,
                "failed: database",
            )
            .await;
            db_failed(&error).into_response()
        }
    }
}

#[derive(Debug, Deserialize)]
struct TeleportRequest {
    x: f64,
    y: f64,
    /// Left out (a click on the map): the terrain height there, plus [`GROUND_LIFT_M`].
    #[serde(default)]
    z: Option<f64>,
    #[serde(default)]
    place: Option<String>,
}

async fn teleport(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Path(character): Path<Uuid>,
    Json(request): Json<TeleportRequest>,
) -> Response {
    let (players, row, _) = match start_change(&state, &user, Role::Moderator, character).await {
        Ok(found) => found,
        Err(answer) => return answer.into_response(),
    };
    #[allow(clippy::cast_possible_truncation)]
    let z = match request.z {
        Some(z) => z,
        None => match players.ground_at(request.x as f32, request.y as f32) {
            Some(ground) => f64::from(ground) + GROUND_LIFT_M,
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    "no terrain height there yet: give z",
                )
                    .into_response();
            }
        },
    };
    let to = match point_of(request.x, request.y, z) {
        Ok(to) => to,
        Err(why) => return (StatusCode::BAD_REQUEST, why).into_response(),
    };
    let Some(online) = players.online_named(&row.name) else {
        return (StatusCode::CONFLICT, "the player is not online").into_response();
    };
    let target = target_of(&row);
    let detail = json!({
        "entity": online.entity,
        "sim": online.sim,
        "from": [online.x, online.y, online.z],
        "to": [to.x, to.y, to.z],
        "place": request.place,
    });
    let reply = players
        .send_to_owner(
            online.entity,
            AdminAction::TeleportPlayer {
                entity: online.entity,
                to,
            },
        )
        .await;
    let (status, result) = reply_answer(&reply);
    record(
        &state, &players, &user, "teleport", &target, detail, &result,
    )
    .await;
    result_answer(status, result, json!({}))
}

#[derive(Debug, Deserialize)]
struct GiveRequest {
    item: String,
    #[serde(default = "one")]
    quantity: u32,
}

fn one() -> u32 {
    1
}

async fn give(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Path(character): Path<Uuid>,
    Json(request): Json<GiveRequest>,
) -> Response {
    let (players, row, _) = match start_change(&state, &user, Role::Admin, character).await {
        Ok(found) => found,
        Err(answer) => return answer.into_response(),
    };
    if !(1..=MAX_GIVE).contains(&request.quantity) {
        return (
            StatusCode::BAD_REQUEST,
            format!("quantity must be 1 to {MAX_GIVE}"),
        )
            .into_response();
    }
    if let Some(CatalogState::Ready(catalog)) = state.items.as_ref().map(Items::catalog)
        && catalog.summary(&request.item).is_none()
    {
        return (StatusCode::BAD_REQUEST, "no such item").into_response();
    }
    let Some(online) = players.online_named(&row.name) else {
        return (StatusCode::CONFLICT, "the player is not online").into_response();
    };
    let target = target_of(&row);
    let detail = json!({
        "entity": online.entity,
        "sim": online.sim,
        "item": request.item,
        "quantity": request.quantity,
    });
    let reply = players
        .send_to_owner(
            online.entity,
            AdminAction::GiveItem {
                entity: online.entity,
                item: request.item.clone(),
                quantity: request.quantity,
            },
        )
        .await;
    let (status, result) = reply_answer(&reply);
    record(
        &state,
        &players,
        &user,
        "give_item",
        &target,
        detail,
        &result,
    )
    .await;
    result_answer(status, result, json!({}))
}

#[derive(Debug, Deserialize)]
struct QuestRequest {
    action: String,
    objective: String,
}

async fn quest(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Path(character): Path<Uuid>,
    Json(request): Json<QuestRequest>,
) -> Response {
    // Finishing hands out the quest's rewards: admins only.
    let role = match request.action.as_str() {
        "start" | "reset" => Role::Moderator,
        "finish" => Role::Admin,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                "the action is start, reset or finish",
            )
                .into_response();
        }
    };
    let (players, row, _) = match start_change(&state, &user, role, character).await {
        Ok(found) => found,
        Err(answer) => return answer.into_response(),
    };
    if let Ok(quests) = quests_of(&state)
        && quests.summary(&request.objective).is_none()
    {
        return (StatusCode::BAD_REQUEST, "no such quest").into_response();
    }
    let Some(online) = players.online_named(&row.name) else {
        return (StatusCode::CONFLICT, "the player is not online").into_response();
    };
    let entity = online.entity;
    let objective = request.objective.clone();
    let action = match request.action.as_str() {
        "start" => AdminAction::StartQuest { entity, objective },
        "reset" => AdminAction::ResetQuest { entity, objective },
        _ => AdminAction::FinishQuest { entity, objective },
    };
    let target = target_of(&row);
    let detail = json!({ "entity": entity, "sim": online.sim, "objective": request.objective });
    let reply = players.send_to_owner(entity, action).await;
    let (status, result) = reply_answer(&reply);
    let audit_action = format!("quest_{}", request.action);
    record(
        &state,
        &players,
        &user,
        &audit_action,
        &target,
        detail,
        &result,
    )
    .await;
    result_answer(status, result, json!({}))
}

#[cfg(test)]
mod tests {
    use axum::http::Method;

    use super::*;
    use crate::server::tests::{add_user, log_in, request, send, state};

    #[tokio::test]
    async fn every_route_needs_a_session_and_says_when_the_page_is_off() {
        let state = state();
        let (status, _, _) = send(&state, request(Method::GET, PLAYERS_ROUTE, None, None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        add_user(&state, "viewer", Role::Viewer).await;
        let token = log_in(&state, "viewer").await;
        for path in [PLAYERS_ROUTE, PLACES_ROUTE] {
            let (status, _, _) = send(&state, request(Method::GET, path, None, Some(&token))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[tokio::test]
    async fn changes_check_the_role_before_anything_else() {
        let state = state();
        add_user(&state, "viewer", Role::Viewer).await;
        add_user(&state, "mod", Role::Moderator).await;
        let viewer = log_in(&state, "viewer").await;
        let moderator = log_in(&state, "mod").await;
        let character = Uuid::new_v4();
        let path = |action: &str| format!("/api/players/{character}/{action}");
        let reason = json!({ "reason": "test" });
        for action in ["kick", "unban"] {
            let (status, _, _) = send(
                &state,
                request(Method::POST, &path(action), Some(&reason), Some(&viewer)),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{action}");
        }
        let rank = json!({ "rank": "game_master" });
        let (status, _, _) = send(
            &state,
            request(Method::POST, &path("rank"), Some(&rank), Some(&moderator)),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "ranks need an admin");
        let (status, _, _) = send(
            &state,
            request(Method::POST, &path("kick"), Some(&reason), Some(&moderator)),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "a moderator gets past the role"
        );
        let bad = json!({ "rank": "king" });
        let (status, _, _) = send(
            &state,
            request(Method::POST, &path("rank"), Some(&bad), Some(&moderator)),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn reasons_are_trimmed_and_capped() {
        assert_eq!(
            reason_of(Some("  spam  ".to_owned())),
            Ok("spam".to_owned())
        );
        assert_eq!(reason_of(None), Ok(String::new()));
        assert!(reason_of(Some("x".repeat(MAX_REASON + 1))).is_err());
    }
}
