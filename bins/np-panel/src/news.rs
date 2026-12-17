// SPDX-License-Identifier: AGPL-3.0-or-later
//! The News page: the launcher news and the game's message of the day, kept in the news folder
//! of `[news] dir`, which edge-http serves to players under `https://login.<domain>/news/`
//! (`[launcher] news_dir` of the edge config).
//!
//! The folder holds:
//! - `panel-posts.json`: every post as the panel keeps it, drafts included (edge-http never
//!   serves it);
//! - `api/news`: the launcher feed, the published posts newest first, written at each change;
//! - `media/<hash>.jpg`: the post pictures (pictures no post names are removed at each change);
//! - `api/game/cms/motd`: the message of the day in the retail shape, which edge-http pulls once
//!   a minute.
//!
//! A post body is written in a small Markdown: paragraphs split by an empty line, `- ` or `1. `
//! lines for lists, `**strong**`, `*emphasis*`, `` `code` `` and `[text](https://...)`. It becomes
//! the HTML the launcher reads (`p strong em a ul ol li code br`, every other character escaped).
//!
//! - `GET /api/news`: the posts (with their HTML), the message of the day and the kinds.
//! - `POST /api/news/posts` `{id?, kind, title, body_markdown, picture?, created_at?,
//!   published}`: adds or changes a post (moderators).
//! - `POST /api/news/posts/<id>/delete`: removes a post (moderators).
//! - `POST /api/news/pictures` (a JPEG body): stores a picture, answers `{name}` (moderators).
//! - `GET /api/news/pictures/<name>`: a stored picture, for the page's preview.
//! - `POST /api/news/preview` `{body_markdown}`: `{html}`.
//! - `POST /api/news/motd` `{title, description, announcement, warning}`: the message of the
//!   day, the same text in every language (moderators).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use chrono::{DateTime, FixedOffset, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::auth::{PanelUser, Role};
use crate::config::NewsConfig;
use crate::server::{AppState, audit_entry, need};

/// The page's data.
pub const NEWS_ROUTE: &str = "/api/news";
/// Add or change a post.
pub const POSTS_ROUTE: &str = "/api/news/posts";
/// Remove a post.
pub const DELETE_ROUTE: &str = "/api/news/posts/{id}/delete";
/// Upload a picture.
pub const PICTURES_ROUTE: &str = "/api/news/pictures";
/// Read a picture.
pub const PICTURE_ROUTE: &str = "/api/news/pictures/{name}";
/// Turn a body into HTML.
pub const PREVIEW_ROUTE: &str = "/api/news/preview";
/// Change the message of the day.
pub const MOTD_ROUTE: &str = "/api/news/motd";

/// The panel's own list of posts in the news folder.
pub const POSTS_FILE: &str = "panel-posts.json";
/// The launcher feed in the news folder (`nw_protocol::launcher_api::NEWS_FEED_FILE`).
pub const FEED_FILE: &str = nw_protocol::launcher_api::NEWS_FEED_FILE;
/// The message of the day in the news folder (`nw_protocol::launcher_api::NEWS_MOTD_FILE`).
pub const MOTD_FILE: &str = nw_protocol::launcher_api::NEWS_MOTD_FILE;
/// The pictures in the news folder (`nw_protocol::launcher_api::NEWS_MEDIA_DIR`).
pub const MEDIA_DIR: &str = nw_protocol::launcher_api::NEWS_MEDIA_DIR;
/// Largest feed and largest picture: what edge-http serves and the launcher reads.
const MAX_FEED_BYTES: u64 = nw_protocol::launcher_api::MAX_NEWS_FEED_BYTES;
const MAX_PICTURE_BYTES: u64 = nw_protocol::launcher_api::MAX_NEWS_PICTURE_BYTES;
/// The post kinds the launcher knows, with their labels.
pub const KINDS: [(&str, &str); 4] = [
    ("news", "News"),
    ("patch_notes", "Patch notes"),
    ("dev_update", "Dev update"),
    ("downtime", "Downtime"),
];
/// Longest title and body, in characters.
const MAX_TITLE_CHARS: usize = 200;
const MAX_BODY_CHARS: usize = 20_000;
/// The start of every JPEG.
const JPEG_MAGIC: [u8; 3] = [0xFF, 0xD8, 0xFF];
/// Hex digits of a picture name (from its SHA-256).
const PICTURE_NAME_HEX: usize = 16;
const PICTURE_EXTENSION: &str = ".jpg";
/// The languages of the message of the day besides the base text, as in the retail document.
const MOTD_LANGUAGES: [&str; 7] = [
    "es-ES", "es-MX", "fr-FR", "de-DE", "pl-PL", "it-IT", "pt-BR",
];
/// Link schemes a body may use (the launcher opens only these).
const LINK_SCHEMES: [&str; 3] = ["https://", "http://", "mailto:"];

/// The News page: its folder, the public address of that folder and a lock, so two changes
/// never write the folder at the same time.
#[derive(Debug, Clone)]
pub struct News {
    dir: Arc<PathBuf>,
    public_url: Arc<String>,
    writing: Arc<tokio::sync::Mutex<()>>,
}

impl News {
    /// The page of `config`.
    pub fn new(config: &NewsConfig) -> Self {
        Self {
            dir: Arc::new(config.dir.clone()),
            public_url: Arc::new(config.public_url.clone()),
            writing: Arc::default(),
        }
    }
}

/// One post as the panel keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPost {
    /// The post id the launcher knows the post by (its cached picture follows it).
    pub id: i64,
    /// One of [`KINDS`].
    pub kind: String,
    /// The title.
    pub title: String,
    /// The body as written ([`render_body`] makes its HTML).
    pub body_markdown: String,
    /// The picture's file name in [`MEDIA_DIR`], if any.
    pub picture: Option<String>,
    /// When the post was made: its date in the launcher and its place in the feed.
    pub created_at: DateTime<FixedOffset>,
    /// Whether players see it; a draft stays in the panel.
    pub published: bool,
}

/// Every post the panel keeps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredNews {
    /// The id of the next new post.
    pub next_id: i64,
    /// The posts, in no order.
    pub posts: Vec<StoredPost>,
}

impl Default for StoredNews {
    fn default() -> Self {
        Self {
            next_id: 1,
            posts: Vec::new(),
        }
    }
}

/// The news routes.
pub fn news_routes() -> Router<AppState> {
    Router::new()
        .route(NEWS_ROUTE, get(view))
        .route(POSTS_ROUTE, post(save_post))
        .route(DELETE_ROUTE, post(delete_post))
        .route(
            PICTURES_ROUTE,
            post(upload_picture).layer(DefaultBodyLimit::max(
                usize::try_from(MAX_PICTURE_BYTES).unwrap_or(usize::MAX) + 1,
            )),
        )
        .route(PICTURE_ROUTE, get(picture))
        .route(PREVIEW_ROUTE, post(preview))
        .route(MOTD_ROUTE, post(save_motd))
}

// --- The body format ---------------------------------------------------------------------------

/// `text` with the HTML special characters escaped.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for letter in text.chars() {
        match letter {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Whether `url` may be a link: one of [`LINK_SCHEMES`], something after it, and no space,
/// quote or angle bracket.
fn is_link(url: &str) -> bool {
    LINK_SCHEMES
        .iter()
        .any(|scheme| url.len() > scheme.len() && url.starts_with(scheme))
        && !url
            .chars()
            .any(|letter| letter.is_whitespace() || matches!(letter, '"' | '\'' | '<' | '>'))
}

/// One line of a body as inline HTML: `` `code` ``, `**strong**`, `*emphasis*`,
/// `[text](url)` and `\` before a character that is to stay as it is.
fn inline(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(letter) = rest.chars().next() {
        if letter == '\\' {
            let after = &rest[1..];
            if let Some(next) = after.chars().next() {
                out.push_str(&escape(&next.to_string()));
                rest = &after[next.len_utf8()..];
            } else {
                out.push('\\');
                rest = after;
            }
            continue;
        }
        if letter == '`'
            && let Some(end) = rest[1..].find('`')
        {
            out.push_str("<code>");
            out.push_str(&escape(&rest[1..=end]));
            out.push_str("</code>");
            rest = &rest[end + 2..];
            continue;
        }
        if rest.starts_with("**")
            && let Some(end) = rest[2..].find("**").filter(|end| *end > 0)
        {
            out.push_str("<strong>");
            out.push_str(&inline(&rest[2..2 + end]));
            out.push_str("</strong>");
            rest = &rest[end + 4..];
            continue;
        }
        if letter == '*'
            && !rest.starts_with("**")
            && let Some(end) = rest[1..].find('*').filter(|end| {
                let inner = &rest[1..=*end];
                *end > 0
                    && !inner.starts_with(char::is_whitespace)
                    && !inner.ends_with(char::is_whitespace)
            })
        {
            out.push_str("<em>");
            out.push_str(&inline(&rest[1..=end]));
            out.push_str("</em>");
            rest = &rest[end + 2..];
            continue;
        }
        if letter == '['
            && let Some(close) = rest.find("](")
            && let Some(end) = rest[close + 2..].find(')')
        {
            let label = &rest[1..close];
            let url = &rest[close + 2..close + 2 + end];
            if is_link(url) && !label.is_empty() {
                out.push_str("<a href=\"");
                out.push_str(&escape(url));
                out.push_str("\">");
                out.push_str(&inline(label));
                out.push_str("</a>");
                rest = &rest[close + 3 + end..];
                continue;
            }
        }
        out.push_str(&escape(&letter.to_string()));
        rest = &rest[letter.len_utf8()..];
    }
    out
}

/// The text of a bullet list line (`- ` or `* `), or `None`.
fn bullet_item(line: &str) -> Option<&str> {
    let line = line.trim_start();
    line.strip_prefix("- ").or_else(|| line.strip_prefix("* "))
}

/// The text of a numbered list line (`1. `), or `None`.
fn numbered_item(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    line[digits..].strip_prefix(". ")
}

/// A post body as the HTML the launcher reads: an empty line starts a new paragraph or list,
/// a line break inside a paragraph stays one, and a block whose every line is a list line is a
/// list.
pub fn render_body(text: &str) -> String {
    let mut html = String::new();
    let mut block: Vec<&str> = Vec::new();
    let flush = |block: &mut Vec<&str>, html: &mut String| {
        if block.is_empty() {
            return;
        }
        let list = |tag: &str, item: fn(&str) -> Option<&str>, html: &mut String| {
            html.push_str(&format!("<{tag}>"));
            for line in block.iter() {
                html.push_str("<li>");
                html.push_str(&inline(item(line).unwrap_or(line).trim()));
                html.push_str("</li>");
            }
            html.push_str(&format!("</{tag}>"));
        };
        if block.iter().all(|line| bullet_item(line).is_some()) {
            list("ul", bullet_item, html);
        } else if block.iter().all(|line| numbered_item(line).is_some()) {
            list("ol", numbered_item, html);
        } else {
            html.push_str("<p>");
            let lines: Vec<String> = block.iter().map(|line| inline(line.trim())).collect();
            html.push_str(&lines.join("<br>"));
            html.push_str("</p>");
        }
        block.clear();
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            flush(&mut block, &mut html);
        } else {
            block.push(line);
        }
    }
    flush(&mut block, &mut html);
    html
}

// --- The folder ---------------------------------------------------------------------------------

/// Writes `bytes` to `path` through a file next to it, so a reader never sees half of it.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("no folder")?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let next = parent.join(format!(".{name}.np-panel"));
    std::fs::write(&next, bytes).map_err(|error| error.to_string())?;
    std::fs::rename(&next, path).map_err(|error| error.to_string())
}

/// The posts of the news folder `dir`; none when the panel has written none yet.
pub fn load_posts(dir: &Path) -> Result<StoredNews, String> {
    match std::fs::read(dir.join(POSTS_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(StoredNews::default()),
        Err(error) => Err(error.to_string()),
    }
}

/// The posts newest first (the same time: the higher id first).
fn newest_first(posts: &[StoredPost]) -> Vec<&StoredPost> {
    let mut sorted: Vec<&StoredPost> = posts.iter().collect();
    sorted.sort_by(|one, other| {
        other
            .created_at
            .cmp(&one.created_at)
            .then(other.id.cmp(&one.id))
    });
    sorted
}

/// The launcher feed of `news`: the published posts newest first, their pictures at
/// `<public_url>/media/<name>`.
pub fn feed(news: &StoredNews, public_url: &str) -> Value {
    let posts: Vec<Value> = newest_first(&news.posts)
        .into_iter()
        .filter(|post| post.published)
        .map(|post| {
            json!({
                "id": post.id,
                "kind": post.kind,
                "title": post.title,
                "bodyMarkdown": post.body_markdown,
                "bodyHtml": render_body(&post.body_markdown),
                "pictureUrl": post
                    .picture
                    .as_ref()
                    .map(|name| format!("{public_url}/{MEDIA_DIR}/{name}")),
                "createdAt": post.created_at.to_rfc3339(),
            })
        })
        .collect();
    json!({ "posts": posts })
}

/// Writes `news` to the folder `dir`: the panel's list, then the launcher feed, then removes the
/// pictures no post names any more.
pub fn save_news(dir: &Path, public_url: &str, news: &StoredNews) -> Result<(), String> {
    let feed = serde_json::to_vec_pretty(&feed(news, public_url)).map_err(|e| e.to_string())?;
    if u64::try_from(feed.len()).unwrap_or(u64::MAX) > MAX_FEED_BYTES {
        return Err("the feed would be larger than 1 MiB: shorten or remove a post".to_owned());
    }
    let posts = serde_json::to_vec_pretty(news).map_err(|e| e.to_string())?;
    write_atomic(&dir.join(POSTS_FILE), &posts)?;
    write_atomic(&dir.join(FEED_FILE), &feed)?;
    let named: HashSet<&str> = news
        .posts
        .iter()
        .filter_map(|post| post.picture.as_deref())
        .collect();
    if let Ok(entries) = std::fs::read_dir(dir.join(MEDIA_DIR)) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_picture_name(&name) && !named.contains(name.as_str()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    Ok(())
}

/// Whether `name` is a picture name this page makes: hex digits and `.jpg`.
fn is_picture_name(name: &str) -> bool {
    name.strip_suffix(PICTURE_EXTENSION).is_some_and(|stem| {
        stem.len() == PICTURE_NAME_HEX && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

/// The name a picture of `bytes` is stored under: its SHA-256 in short.
fn picture_name(bytes: &[u8]) -> String {
    let digest = hex::encode(Sha256::digest(bytes));
    format!("{}{PICTURE_EXTENSION}", &digest[..PICTURE_NAME_HEX])
}

/// The message of the day as the page edits it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MotdText {
    /// The global announcement's title.
    pub title: String,
    /// The global announcement's text.
    pub description: String,
    /// The world's announcement.
    pub announcement: String,
    /// The world's warning.
    pub warning: String,
}

/// The text of a message of the day document (the first world's announcement and warning).
pub fn motd_text(document: &Value) -> MotdText {
    let text = |value: Option<&Value>, key: &str| {
        value
            .and_then(|value| value.get(key))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let global = document.get("globalAnnouncement");
    let world = document
        .get("worlds")
        .and_then(Value::as_object)
        .and_then(|worlds| worlds.values().next());
    MotdText {
        title: text(global, "title"),
        description: text(global, "description"),
        announcement: text(world, "announcement"),
        warning: text(world, "warning"),
    }
}

/// Sets `key` and each language's `<language>-<key>` of `object` to `value`.
fn set_every_language(object: &mut Value, key: &str, value: &str) {
    let Some(object) = object.as_object_mut() else {
        return;
    };
    object.insert(key.to_owned(), json!(value));
    for language in MOTD_LANGUAGES {
        object.insert(format!("{language}-{key}"), json!(value));
    }
}

/// `document` with `text` in every language: the global announcement and every world's
/// announcement and warning. The rest of the document stays.
pub fn with_motd_text(mut document: Value, text: &MotdText) -> Value {
    if let Some(global) = document.get_mut("globalAnnouncement") {
        set_every_language(global, "title", &text.title);
        set_every_language(global, "description", &text.description);
    }
    if let Some(worlds) = document.get_mut("worlds").and_then(Value::as_object_mut) {
        for world in worlds.values_mut() {
            set_every_language(world, "announcement", &text.announcement);
            set_every_language(world, "warning", &text.warning);
        }
    }
    document
}

// --- The routes ---------------------------------------------------------------------------------

/// The page, or the answer when the panel config has no `[news]`.
fn news_of(state: &AppState) -> Result<News, Box<Response>> {
    state.news.clone().ok_or_else(|| {
        Box::new(
            (
                StatusCode::NOT_FOUND,
                "no news folder: set [news] in the panel config",
            )
                .into_response(),
        )
    })
}

/// Runs `work` on a blocking thread; a panic there is a 500.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| Err("the news folder could not be read".to_owned()))
}

async fn view(State(state): State<AppState>) -> Response {
    let news = match news_of(&state) {
        Ok(news) => news,
        Err(answer) => return *answer,
    };
    let dir = news.dir.clone();
    let read = blocking(move || {
        let stored = load_posts(&dir)?;
        let motd = std::fs::read(dir.join(MOTD_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        Ok((stored, motd))
    })
    .await;
    match read {
        Ok((stored, motd)) => {
            let posts: Vec<Value> = newest_first(&stored.posts)
                .into_iter()
                .map(|post| {
                    let mut value = json!(post);
                    value["body_html"] = json!(render_body(&post.body_markdown));
                    value
                })
                .collect();
            Json(json!({
                "public_url": news.public_url.as_str(),
                "posts": posts,
                "motd": motd.as_ref().map(motd_text),
                "kinds": KINDS.iter().map(|(id, label)| json!({ "id": id, "label": label })).collect::<Vec<_>>(),
            }))
            .into_response()
        }
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error).into_response(),
    }
}

/// The body of a post change.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostRequest {
    /// The post to change; none adds one.
    #[serde(default)]
    pub id: Option<i64>,
    /// One of [`KINDS`].
    pub kind: String,
    /// The title.
    pub title: String,
    /// The body ([`render_body`]).
    #[serde(default)]
    pub body_markdown: String,
    /// The picture's name from an upload, or none.
    #[serde(default)]
    pub picture: Option<String>,
    /// When the post was made (RFC 3339); none: now for a new post, unchanged for another.
    #[serde(default)]
    pub created_at: Option<String>,
    /// Whether players see it.
    pub published: bool,
}

/// Why `request` cannot be saved, or `None`.
fn post_problem(request: &PostRequest) -> Option<&'static str> {
    if !KINDS.iter().any(|(id, _)| *id == request.kind) {
        return Some("not a post kind");
    }
    if request.title.trim().is_empty() {
        return Some("the post needs a title");
    }
    if request.title.chars().count() > MAX_TITLE_CHARS {
        return Some("the title is longer than 200 characters");
    }
    if request.body_markdown.chars().count() > MAX_BODY_CHARS {
        return Some("the text is longer than 20,000 characters");
    }
    if request
        .picture
        .as_deref()
        .is_some_and(|name| !is_picture_name(name))
    {
        return Some("not a picture of this page");
    }
    None
}

/// `news` with the post of `request` added or changed at `now`; its id.
fn apply_post(
    news: &mut StoredNews,
    request: PostRequest,
    now: DateTime<FixedOffset>,
) -> Result<i64, String> {
    let created_at = match request
        .created_at
        .as_deref()
        .filter(|text| !text.is_empty())
    {
        Some(text) => Some(
            DateTime::parse_from_rfc3339(text)
                .map_err(|_| "the date is not an RFC 3339 time".to_owned())?,
        ),
        None => None,
    };
    let post = StoredPost {
        id: 0,
        kind: request.kind,
        title: request.title.trim().to_owned(),
        body_markdown: request.body_markdown,
        picture: request.picture,
        created_at: created_at.unwrap_or(now),
        published: request.published,
    };
    match request.id {
        Some(id) => {
            let stored = news
                .posts
                .iter_mut()
                .find(|stored| stored.id == id)
                .ok_or_else(|| "no such post".to_owned())?;
            let created_at = created_at.unwrap_or(stored.created_at);
            *stored = StoredPost {
                id,
                created_at,
                ..post
            };
            Ok(id)
        }
        None => {
            let id = news.next_id;
            news.next_id = id + 1;
            news.posts.push(StoredPost { id, ..post });
            Ok(id)
        }
    }
}

async fn save_post(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Json(request): Json<PostRequest>,
) -> Response {
    if let Err(refused) = need(&user, Role::Moderator) {
        return refused.into_response();
    }
    let news = match news_of(&state) {
        Ok(news) => news,
        Err(answer) => return *answer,
    };
    if let Some(problem) = post_problem(&request) {
        return (StatusCode::BAD_REQUEST, problem).into_response();
    }
    let detail = json!({
        "id": request.id,
        "kind": request.kind,
        "title": request.title,
        "published": request.published,
    });
    let _writing = news.writing.lock().await;
    let (dir, public_url) = (news.dir.clone(), news.public_url.clone());
    let saved = blocking(move || {
        let mut stored = load_posts(&dir)?;
        if let Some(name) = &request.picture
            && !dir.join(MEDIA_DIR).join(name).is_file()
        {
            return Err("the picture is not on the server: upload it again".to_owned());
        }
        let now = Utc::now().fixed_offset();
        let id = apply_post(&mut stored, request, now)?;
        save_news(&dir, &public_url, &stored)?;
        Ok(id)
    })
    .await;
    let result = if saved.is_ok() { "done" } else { "failed" };
    let target = saved
        .as_ref()
        .map_or_else(|_| "post".to_owned(), |id| format!("post {id}"));
    state
        .audit(audit_entry(&user, "news_post", target, detail, result))
        .await;
    match saved {
        Ok(id) => Json(json!({ "id": id })).into_response(),
        Err(why) => (StatusCode::CONFLICT, why).into_response(),
    }
}

async fn delete_post(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    UrlPath(id): UrlPath<i64>,
) -> Response {
    if let Err(refused) = need(&user, Role::Moderator) {
        return refused.into_response();
    }
    let news = match news_of(&state) {
        Ok(news) => news,
        Err(answer) => return *answer,
    };
    let _writing = news.writing.lock().await;
    let (dir, public_url) = (news.dir.clone(), news.public_url.clone());
    let removed = blocking(move || {
        let mut stored = load_posts(&dir)?;
        let before = stored.posts.len();
        stored.posts.retain(|post| post.id != id);
        if stored.posts.len() == before {
            return Err("no such post".to_owned());
        }
        save_news(&dir, &public_url, &stored)
    })
    .await;
    let result = if removed.is_ok() { "done" } else { "failed" };
    state
        .audit(audit_entry(
            &user,
            "news_post_delete",
            format!("post {id}"),
            json!({ "id": id }),
            result,
        ))
        .await;
    match removed {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(why) => (StatusCode::CONFLICT, why).into_response(),
    }
}

async fn upload_picture(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    body: Bytes,
) -> Response {
    if let Err(refused) = need(&user, Role::Moderator) {
        return refused.into_response();
    }
    let news = match news_of(&state) {
        Ok(news) => news,
        Err(answer) => return *answer,
    };
    if !body.starts_with(&JPEG_MAGIC) {
        return (StatusCode::BAD_REQUEST, "the picture must be a JPEG").into_response();
    }
    if u64::try_from(body.len()).unwrap_or(u64::MAX) > MAX_PICTURE_BYTES {
        return (StatusCode::BAD_REQUEST, "the picture is larger than 4 MiB").into_response();
    }
    let name = picture_name(&body);
    let dir = news.dir.clone();
    let path_name = name.clone();
    let written =
        blocking(move || write_atomic(&dir.join(MEDIA_DIR).join(&path_name), &body)).await;
    let result = if written.is_ok() { "done" } else { "failed" };
    state
        .audit(audit_entry(
            &user,
            "news_picture",
            &name,
            json!({ "name": name }),
            result,
        ))
        .await;
    match written {
        Ok(()) => Json(json!({ "name": name })).into_response(),
        Err(why) => (StatusCode::INTERNAL_SERVER_ERROR, why).into_response(),
    }
}

async fn picture(State(state): State<AppState>, UrlPath(name): UrlPath<String>) -> Response {
    let news = match news_of(&state) {
        Ok(news) => news,
        Err(answer) => return *answer,
    };
    if !is_picture_name(&name) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match tokio::fs::read(news.dir.join(MEDIA_DIR).join(&name)).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "image/jpeg"),
                (header::CACHE_CONTROL, "max-age=86400"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The body of a preview.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewRequest {
    /// The body to show.
    pub body_markdown: String,
}

async fn preview(Json(request): Json<PreviewRequest>) -> Response {
    if request.body_markdown.chars().count() > MAX_BODY_CHARS {
        return (StatusCode::BAD_REQUEST, "the text is too long").into_response();
    }
    Json(json!({ "html": render_body(&request.body_markdown) })).into_response()
}

async fn save_motd(
    State(state): State<AppState>,
    Extension(user): Extension<PanelUser>,
    Json(text): Json<MotdText>,
) -> Response {
    if let Err(refused) = need(&user, Role::Moderator) {
        return refused.into_response();
    }
    let news = match news_of(&state) {
        Ok(news) => news,
        Err(answer) => return *answer,
    };
    let detail = json!(text);
    let _writing = news.writing.lock().await;
    let dir = news.dir.clone();
    let written = blocking(move || {
        let path = dir.join(MOTD_FILE);
        let bytes = std::fs::read(&path).map_err(|_| {
            "no message of the day file in the news folder yet: copy one there first".to_owned()
        })?;
        let document: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let changed = with_motd_text(document, &text);
        let out = serde_json::to_vec_pretty(&changed).map_err(|e| e.to_string())?;
        write_atomic(&path, &out)
    })
    .await;
    let result = if written.is_ok() { "done" } else { "failed" };
    state
        .audit(audit_entry(&user, "news_motd", "motd", detail, result))
        .await;
    match written {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(why) => (StatusCode::CONFLICT, why).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time(text: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(text).expect("time")
    }

    fn request(title: &str) -> PostRequest {
        PostRequest {
            id: None,
            kind: "news".to_owned(),
            title: title.to_owned(),
            body_markdown: "Hello".to_owned(),
            picture: None,
            created_at: None,
            published: true,
        }
    }

    #[test]
    fn bodies_become_the_launchers_tags_and_nothing_else() {
        assert_eq!(
            render_body("One\ntwo\n\nThree"),
            "<p>One<br>two</p><p>Three</p>"
        );
        assert_eq!(
            render_body("- a\n- **b**\n\n1. x\n2. y"),
            "<ul><li>a</li><li><strong>b</strong></li></ul><ol><li>x</li><li>y</li></ol>"
        );
        assert_eq!(
            render_body("Join [our Discord](https://discord.com) *now* with `!help`"),
            "<p>Join <a href=\"https://discord.com\">our Discord</a> <em>now</em> with <code>!help</code></p>"
        );
        assert_eq!(
            render_body("<script>alert(1)</script> & \"q\""),
            "<p>&lt;script&gt;alert(1)&lt;/script&gt; &amp; &quot;q&quot;</p>"
        );
        assert_eq!(
            render_body("[bad](javascript:alert(1))"),
            "<p>[bad](javascript:alert(1))</p>"
        );
        assert_eq!(render_body("2 * 3 * 4"), "<p>2 * 3 * 4</p>");
        assert_eq!(render_body(r"2 \* 3"), "<p>2 * 3</p>");
        assert_eq!(render_body("**open"), "<p>**open</p>");
        assert_eq!(render_body("- a\nnot a list"), "<p>- a<br>not a list</p>");
        assert_eq!(render_body("\n\n"), "");
    }

    #[test]
    fn the_feed_has_the_published_posts_newest_first() {
        let mut news = StoredNews::default();
        let now = time("2026-12-17T12:00:00Z");
        let mut old = request("Old");
        old.created_at = Some("2026-12-01T00:00:00Z".to_owned());
        apply_post(&mut news, old, now).expect("old");
        let mut draft = request("Draft");
        draft.published = false;
        apply_post(&mut news, draft, now).expect("draft");
        let mut new = request("New");
        new.picture = Some("0123456789abcdef.jpg".to_owned());
        apply_post(&mut news, new, now).expect("new");
        let feed = feed(&news, "https://login.example.org/news");
        let posts = feed["posts"].as_array().expect("posts");
        assert_eq!(posts.len(), 2, "the draft stays out");
        assert_eq!(posts[0]["title"], "New");
        assert_eq!(posts[0]["id"], 3);
        assert_eq!(
            posts[0]["pictureUrl"],
            "https://login.example.org/news/media/0123456789abcdef.jpg"
        );
        assert_eq!(posts[0]["bodyHtml"], "<p>Hello</p>");
        assert_eq!(posts[1]["title"], "Old");
        assert_eq!(posts[1]["pictureUrl"], Value::Null);
        assert_eq!(news.next_id, 4);
    }

    #[test]
    fn a_change_keeps_the_id_and_the_date() {
        let mut news = StoredNews::default();
        let now = time("2026-12-17T12:00:00Z");
        let id = apply_post(&mut news, request("First"), now).expect("add");
        let mut change = request("Changed");
        change.id = Some(id);
        apply_post(&mut news, change, time("2026-12-18T12:00:00Z")).expect("change");
        assert_eq!(news.posts.len(), 1);
        assert_eq!(news.posts[0].title, "Changed");
        assert_eq!(news.posts[0].created_at, now);
        let mut missing = request("x");
        missing.id = Some(99);
        assert!(apply_post(&mut news, missing, now).is_err());
    }

    #[test]
    fn bad_posts_are_refused() {
        let mut bad = request("x");
        bad.kind = "other".to_owned();
        assert!(post_problem(&bad).is_some());
        assert!(post_problem(&request("  ")).is_some());
        let mut picture = request("x");
        picture.picture = Some("../panel-posts.json".to_owned());
        assert!(post_problem(&picture).is_some());
        assert!(post_problem(&request("Fine")).is_none());
    }

    #[test]
    fn saving_writes_the_feed_and_removes_pictures_no_post_names() {
        let dir = tempfile::tempdir().expect("dir");
        let media = dir.path().join(MEDIA_DIR);
        std::fs::create_dir_all(&media).expect("mkdir");
        let kept = "0123456789abcdef.jpg";
        let dropped = "fedcba9876543210.jpg";
        std::fs::write(media.join(kept), b"a").expect("write");
        std::fs::write(media.join(dropped), b"b").expect("write");
        std::fs::write(media.join("1.jpg"), b"old").expect("write");
        let mut news = StoredNews::default();
        let mut post = request("Pictured");
        post.picture = Some(kept.to_owned());
        apply_post(&mut news, post, time("2026-12-17T12:00:00Z")).expect("add");
        save_news(dir.path(), "https://x.org/news", &news).expect("save");
        assert!(media.join(kept).exists());
        assert!(!media.join(dropped).exists());
        assert!(media.join("1.jpg").exists(), "files of other names stay");
        let feed: Value =
            serde_json::from_slice(&std::fs::read(dir.path().join(FEED_FILE)).expect("feed"))
                .expect("json");
        assert_eq!(feed["posts"][0]["title"], "Pictured");
        assert_eq!(load_posts(dir.path()).expect("load"), news);
    }

    #[test]
    fn picture_names_are_short_hashes() {
        let name = picture_name(b"\xFF\xD8\xFFjpeg");
        assert!(is_picture_name(&name), "{name}");
        assert!(!is_picture_name("1.jpg"));
        assert!(!is_picture_name("../0123456789abcdef.jpg"));
    }

    #[test]
    fn the_motd_text_goes_into_every_language_and_world() {
        let document = json!({
            "worlds": { "w1": { "announcement": "", "fr-FR-announcement": "", "warning": "" } },
            "globalAnnouncement": { "title": "Old", "description": "" },
            "worldSets": { "live": { "setName": "Project NP" } },
        });
        let text = MotdText {
            title: "Hello".to_owned(),
            description: "Desc".to_owned(),
            announcement: "Ann".to_owned(),
            warning: "Warn".to_owned(),
        };
        let changed = with_motd_text(document, &text);
        assert_eq!(changed["globalAnnouncement"]["de-DE-title"], "Hello");
        assert_eq!(changed["worlds"]["w1"]["fr-FR-announcement"], "Ann");
        assert_eq!(changed["worlds"]["w1"]["pt-BR-warning"], "Warn");
        assert_eq!(changed["worldSets"]["live"]["setName"], "Project NP");
        assert_eq!(motd_text(&changed), text);
    }
}
