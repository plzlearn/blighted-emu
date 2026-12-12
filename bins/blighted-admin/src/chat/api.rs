// SPDX-License-Identifier: AGPL-3.0-or-later
//! `GET /api/chat` (the kept public chat lines, oldest first) and `GET /api/chat/stream`
//! (server-sent events: a `lines` event with the new lines as JSON whenever there are some, until
//! the server closes). Both take `?channel=` (one public channel) and `?after=` (a line number);
//! the moderator role and up may read them. Without a `[live]` section both are 404.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use axum::{Extension, Router};
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use tokio::time::MissedTickBehavior;

use crate::access::session::Actor;
use crate::chat::{Chat, MAX_LINES, lock};
use crate::server::AppState;
use crate::staff::MODERATOR;

/// The kept lines.
pub const CHAT_ROUTE: &str = "/api/chat";
/// The stream of new lines.
pub const CHAT_STREAM_ROUTE: &str = "/api/chat/stream";
/// The name of each stream event.
pub const LINES_EVENT: &str = "lines";
/// Lines one answer gives by default.
const DEFAULT_LIMIT: usize = 500;

/// The chat routes.
pub fn chat_routes() -> Router<AppState> {
    Router::new()
        .route(CHAT_ROUTE, get(chat_lines))
        .route(CHAT_STREAM_ROUTE, get(stream_lines))
}

/// Query parameters of both routes.
#[derive(Debug, Default, Deserialize)]
pub struct ChatParams {
    /// One public channel (`area`, `global`, ...); every one when absent.
    pub channel: Option<String>,
    /// Only the lines after this number.
    #[serde(default)]
    pub after: u64,
    /// Most lines of the answer (the newest of them); the stream ignores it.
    pub limit: Option<usize>,
}

impl ChatParams {
    fn channel(&self) -> Option<&str> {
        self.channel
            .as_deref()
            .filter(|channel| !channel.is_empty())
    }
}

fn refused(actor: &Actor) -> Option<Response> {
    (actor.rank < MODERATOR).then(|| {
        (
            StatusCode::FORBIDDEN,
            format!("this needs the {} rank", MODERATOR.name()),
        )
            .into_response()
    })
}

async fn chat_lines(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(params): Query<ChatParams>,
) -> Response {
    let Some(chat) = &state.chat else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(refused) = refused(&actor) {
        return refused;
    }
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LINES);
    Json(lock(chat.log()).lines(params.after, params.channel(), limit)).into_response()
}

async fn stream_lines(
    State(state): State<AppState>,
    Extension(actor): Extension<Actor>,
    Query(params): Query<ChatParams>,
) -> Response {
    let Some(Chat {
        log,
        interval,
        mut closing,
    }) = state.chat
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(refused) = refused(&actor) {
        return refused;
    }
    let channel = params.channel().map(str::to_owned);
    let mut timer = tokio::time::interval(interval);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let events = stream::unfold(
        (timer, log, channel, params.after),
        |(mut timer, log, channel, mut after)| async move {
            loop {
                timer.tick().await;
                let lines = lock(&log).lines(after, channel.as_deref(), MAX_LINES);
                if let Some(last) = lines.last() {
                    after = last.id;
                    let event = Event::default().event(LINES_EVENT).json_data(lines);
                    return Some((event, (timer, log, channel, after)));
                }
            }
        },
    );
    let closed = async move {
        if closing.wait_for(|closing| *closing).await.is_err() {
            // Nobody can close the server any more: the stream runs until the page leaves.
            std::future::pending::<()>().await;
        }
    };
    Sse::new(events.take_until(closed))
        .keep_alive(KeepAlive::default())
        .into_response()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::{Request, header};
    use http_body_util::BodyExt;
    use nw_messages::social::chat::ChatChannel;
    use tokio::sync::watch;
    use tower::ServiceExt;

    use super::*;
    use crate::chat::SharedChat;
    use crate::chat::tests::{batch, joined, say};
    use crate::gm::api::tests::{LISTEN, fixture};
    use crate::server::router;

    const INTERVAL: Duration = Duration::from_millis(10);

    fn chat() -> Chat {
        let log = SharedChat::default();
        lock(&log).batch(
            batch(vec![
                joined(1, "Ada"),
                say(1, ChatChannel::Area, "hello"),
                say(1, ChatChannel::Whisper, "psst"),
                say(1, ChatChannel::Group, "group only"),
                say(1, ChatChannel::Help, "where is the inn"),
            ]),
            1,
        );
        Chat::new(log, INTERVAL, watch::channel(false).1)
    }

    fn get(uri: &str) -> Request<Body> {
        Request::builder()
            .uri(uri)
            .header(header::HOST, LISTEN)
            .body(Body::empty())
            .expect("request")
    }

    async fn json(app: Router, uri: &str) -> (StatusCode, serde_json::Value) {
        let response = app.oneshot(get(uri)).await.expect("response");
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        (
            status,
            serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
        )
    }

    #[tokio::test]
    async fn the_route_gives_the_public_lines_and_filters_by_channel() {
        let app = || router(fixture().state.with_chat(chat()));
        let (status, lines) = json(app(), CHAT_ROUTE).await;
        assert_eq!(status, StatusCode::OK);
        let texts: Vec<&str> = lines
            .as_array()
            .expect("lines")
            .iter()
            .filter_map(|line| line["text"].as_str())
            .collect();
        assert_eq!(
            texts,
            ["hello", "where is the inn"],
            "no whisper, no group line"
        );
        assert_eq!(lines[0]["name"], "Ada");
        let (_, help) = json(app(), &format!("{CHAT_ROUTE}?channel=help")).await;
        assert_eq!(help.as_array().map(Vec::len), Some(1));
        let (_, after) = json(app(), &format!("{CHAT_ROUTE}?after=1")).await;
        assert_eq!(after[0]["text"], "where is the inn");
        let (status, _) = json(router(fixture().state), CHAT_ROUTE).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "no chat without [live]");
    }

    #[tokio::test]
    async fn the_stream_sends_new_lines() {
        let chat = chat();
        let log = chat.log().clone();
        let response = router(fixture().state.with_chat(chat))
            .oneshot(get(&format!("{CHAT_STREAM_ROUTE}?after=2")))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        lock(&log).batch(batch(vec![say(2, ChatChannel::Global, "new line")]), 2);
        let mut body = response.into_body();
        let frame = body
            .frame()
            .await
            .expect("a frame")
            .expect("frame")
            .into_data()
            .expect("data");
        let text = String::from_utf8(frame.to_vec()).expect("text");
        assert!(text.contains(&format!("event: {LINES_EVENT}")));
        let data = text
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .expect("data line");
        let lines: serde_json::Value = serde_json::from_str(data).expect("json");
        assert_eq!(lines.as_array().map(Vec::len), Some(1));
        assert_eq!(lines[0]["text"], "new line");
    }
}
