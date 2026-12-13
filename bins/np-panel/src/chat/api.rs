// SPDX-License-Identifier: AGPL-3.0-or-later
//! The World chat route. Every panel user reads it (moderators mute from the Players page).
//!
//! - `GET /api/chat?channel=&player=&q=&before=&after=&limit=`: the kept lines, newest first.
//!   `player` is a character id or part of a name, `q` part of the text; `before` and `after`
//!   are line ids (older pages, new lines); `limit` is 1 to 500 (200).

use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use nw_db::ChatFilter;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::chat::{CHANNELS, MAX_LIMIT};
use crate::server::AppState;

/// The chat log.
pub const CHAT_ROUTE: &str = "/api/chat";
/// Lines one read returns when it does not say.
const DEFAULT_LIMIT: i64 = 200;
/// Longest search text.
const MAX_SEARCH: usize = 200;

/// The World chat routes.
pub fn chat_routes() -> Router<AppState> {
    Router::new().route(CHAT_ROUTE, get(lines))
}

/// The filters of a read.
#[derive(Debug, Default, Deserialize)]
pub struct ChatParams {
    channel: Option<String>,
    player: Option<String>,
    q: Option<String>,
    before: Option<i64>,
    after: Option<i64>,
    limit: Option<i64>,
}

/// `params` as a filter of `world`; why not, for a value that is not allowed.
pub fn filter_of(world: Uuid, params: ChatParams) -> Result<ChatFilter, String> {
    let given = |value: Option<String>| {
        value
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    let channel = given(params.channel);
    if let Some(channel) = &channel
        && !CHANNELS.contains(&channel.as_str())
    {
        return Err(format!("unknown channel {channel:?}"));
    }
    let player = given(params.player);
    let text = given(params.q);
    if [&player, &text]
        .iter()
        .any(|value| value.as_ref().is_some_and(|value| value.len() > MAX_SEARCH))
    {
        return Err(format!(
            "search text is longer than {MAX_SEARCH} characters"
        ));
    }
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(format!("limit must be 1 to {MAX_LIMIT}"));
    }
    let (character, name) = match player.as_deref().map(Uuid::try_parse) {
        Some(Ok(id)) => (Some(id), None),
        _ => (None, player),
    };
    Ok(ChatFilter {
        world,
        channel,
        character,
        name,
        text,
        before: params.before,
        after: params.after,
        limit,
    })
}

async fn lines(State(state): State<AppState>, Query(params): Query<ChatParams>) -> Response {
    let Some(chat) = state.chat.clone() else {
        return (
            StatusCode::NOT_FOUND,
            "the chat log is off: no [chat] in the config",
        )
            .into_response();
    };
    let filter = match filter_of(chat.world(), params) {
        Ok(filter) => filter,
        Err(reason) => return (StatusCode::BAD_REQUEST, reason).into_response(),
    };
    match chat.store().lines(&filter).await {
        Ok(lines) => Json(json!({
            "lines": lines,
            "channels": CHANNELS,
            "retention_days": chat.retention_days(),
        }))
        .into_response(),
        Err(error) => {
            tracing::warn!(%error, "chat lines not read");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "the chat log cannot be read now",
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::http::Method;
    use nw_db::NewChatLine;

    use super::*;
    use crate::auth::Role;
    use crate::chat::{Chat, ChatStore};
    use crate::server::tests::{add_user, log_in, request, send, state};

    #[test]
    fn a_player_id_filters_by_character_and_other_text_by_name() {
        let world = Uuid::from_u128(1);
        let id = Uuid::from_u128(9);
        let by_id = filter_of(
            world,
            ChatParams {
                player: Some(id.to_string()),
                ..ChatParams::default()
            },
        )
        .expect("filter");
        assert_eq!((by_id.character, by_id.name), (Some(id), None));
        let by_name = filter_of(
            world,
            ChatParams {
                player: Some(" ann ".to_owned()),
                q: Some(String::new()),
                ..ChatParams::default()
            },
        )
        .expect("filter");
        assert_eq!(by_name.name.as_deref(), Some("ann"));
        assert_eq!((by_name.text, by_name.limit), (None, DEFAULT_LIMIT));
        let bad_channel = ChatParams {
            channel: Some("whisper".to_owned()),
            ..ChatParams::default()
        };
        assert!(filter_of(world, bad_channel).is_err());
        let bad_limit = ChatParams {
            limit: Some(MAX_LIMIT + 1),
            ..ChatParams::default()
        };
        assert!(filter_of(world, bad_limit).is_err());
    }

    #[tokio::test]
    async fn a_viewer_reads_the_lines_and_the_log_can_be_off() {
        let state = state();
        add_user(&state, "viewer", Role::Viewer).await;
        let token = log_in(&state, "viewer").await;
        let (off, _, _) = send(&state, request(Method::GET, CHAT_ROUTE, None, Some(&token))).await;
        assert_eq!(off, StatusCode::NOT_FOUND);
        let world = Uuid::from_u128(1);
        let store = ChatStore::memory();
        store
            .insert(&[NewChatLine {
                at_ms: 5,
                world,
                channel: "global".to_owned(),
                character: Uuid::from_u128(2),
                name: Some("Ann".to_owned()),
                sim: "sim-1".to_owned(),
                text: "hello".to_owned(),
            }])
            .await
            .expect("insert");
        let state = state.with_chat(Chat::new(store, world, 30));
        let (status, _, body) = send(
            &state,
            request(Method::GET, "/api/chat?channel=global", None, Some(&token)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("\"text\":\"hello\""), "{body}");
        let (unauthorized, _, _) = send(&state, request(Method::GET, CHAT_ROUTE, None, None)).await;
        assert_eq!(unauthorized, StatusCode::UNAUTHORIZED);
    }
}
