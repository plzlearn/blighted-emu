// SPDX-License-Identifier: AGPL-3.0-or-later
//! The launcher API on `login.<domain>` (M2 spec sections 5 and 6).

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use data_encoding::BASE32_NOPAD;
use nw_db::{Account, BanKey};
use nw_protocol::aws_mirror::AwsMirror;
use nw_protocol::launcher_api::{
    AuthMode, CLIENT_PATCH_PATH, DISCORD_CODE_PATH, DISCORD_POLL_PATH, DISCORD_START_PATH,
    DiscordCode, DiscordPoll, DiscordPollReply, DiscordStart, INFO_PATH, LAUNCHER_DOWNLOAD_PATH,
    LAUNCHER_UPDATE_MANIFEST, LAUNCHER_UPDATE_PATH, LAUNCHER_WINDOWS_PLATFORM, LOGIN_PATH,
    LOGOUT_PATH, LauncherInfo, LauncherSession, MAX_CLIENT_PATCH_BYTES, MAX_LAUNCHER_UPDATE_BYTES,
    MAX_NEWS_FEED_BYTES, MAX_NEWS_PICTURE_BYTES, MAX_SEASONAL_RECIPE_BYTES, MAX_STEAM_CHUNK_BYTES,
    MAX_STEAM_MANIFEST_BYTES, NEWS_FEED_FILE, NEWS_MEDIA_DIR, NEWS_MOTD_FILE, NEWS_SITE_PATH,
    NEWS_SOURCE_PATH, NewsSource, PLAY_PATH, PasswordCredentials, PlayReply, REGISTER_PATH,
    RecoveryCodes, SEASONAL_PATH, SEASONAL_RECIPE_PATH, SEASONAL_STEAM_PATH, SeasonalEventState,
    SeasonalRecipeInfo, SeasonalState, TOTP_BEGIN_PATH, TOTP_CONFIRM_PATH, TOTP_OFF_PATH,
    TOTP_PATH, TotpCode, TotpSetup, TotpStatus,
};

use serde::Deserialize;
use uuid::Uuid;

use crate::config::{AuthConfig, EdgeConfig};
use crate::contact_keys::{ContactField, ContactKeys, discord_ban_key};
use crate::discord::{DISCORD_CALLBACK_PATH, DiscordApi, authorize_url, login_scope};
use crate::error::{ApiError, parse_json};
use crate::keys::{is_launcher_token, new_game_session_key, new_random_token, token_hash};
use crate::names::{check_password, normalize_username};
use crate::password::PasswordHasher;
use crate::store::{
    AccountStore, DiscordAttempt, DiscordStateStore, GameSessionStore, RateLimiter,
};
use crate::totp::{
    matching_step, new_recovery_codes, new_secret, normal_recovery_code, otpauth_uri, secret_text,
};
use nw_common::time::unix_seconds;

/// Lifetime of a launcher session: 30 days.
pub const LAUNCHER_SESSION_SECONDS: i64 = 30 * 24 * 60 * 60;
/// Time to use a new game session key.
pub const GAME_SESSION_CLAIM_SECONDS: u64 = 600;
/// Lifetime of a Discord login attempt.
pub const DISCORD_LOGIN_SECONDS: u64 = 300;

/// The archived Steam manifest in an event's `steam_archive` folder.
const STEAM_MANIFEST_FILE: &str = "manifest";
/// The archived Steam chunks there, by id.
const STEAM_CHUNKS_DIR: &str = "chunks";
/// A Steam chunk id: its SHA-1 in hex.
const STEAM_CHUNK_ID_LEN: usize = 40;
const BEARER_PREFIX: &str = "Bearer ";
const LOGIN_IP_LIMIT_PREFIX: &str = "login-ip:";
const LOGIN_USER_LIMIT_PREFIX: &str = "login-user:";
const REGISTER_IP_LIMIT_PREFIX: &str = "register-ip:";
const DISCORD_START_IP_LIMIT_PREFIX: &str = "discord-start-ip:";
/// Rate-limit key prefix of the authenticator code tries of one account.
const TOTP_LIMIT_PREFIX: &str = "totp-account:";
const CALLBACK_DONE: &str = "Login finished. Return to the launcher.";
const CALLBACK_EXPIRED: &str = "This login expired. Start again in the launcher.";
const CALLBACK_FAILED: &str = "Discord login failed. Start again in the launcher.";
const CALLBACK_BANNED: &str = "This account is banned.";
const CALLBACK_NOT_MEMBER: &str =
    "Join this server's Discord first, then start again in the launcher.";
const CALLBACK_NOT_ALLOWED: &str =
    "This Discord account may not log in to this server. Ask the server staff to add it.";

/// Everything the launcher routes need.
#[derive(Clone)]
pub struct LauncherState<A, G, R, D, X> {
    /// Server configuration.
    pub config: Arc<EdgeConfig>,
    /// Accounts and launcher sessions.
    pub accounts: A,
    /// Game session keys.
    pub game_sessions: G,
    /// Rate-limit counters.
    pub limits: R,
    /// Discord login attempts.
    pub discord_states: D,
    /// Discord API; `None` in password mode.
    pub discord: Option<X>,
    /// Argon2id worker pool.
    pub hasher: PasswordHasher,
    /// The certificate this server shows for the `[aws_mirror]` hosts, as PEM.
    pub aws_mirror_certificate_pem: Arc<str>,
    /// The machine's contact key: seals the stored emails, addresses and authenticator
    /// secrets, and makes the ban and rate-limit keys.
    pub contact_keys: ContactKeys,
}

/// The launcher routes.
pub fn launcher_router<A, G, R, D, X>(state: LauncherState<A, G, R, D, X>) -> Router
where
    A: AccountStore,
    G: GameSessionStore,
    R: RateLimiter,
    D: DiscordStateStore,
    X: DiscordApi,
{
    Router::new()
        .route(INFO_PATH, get(info::<A, G, R, D, X>))
        .route(NEWS_SOURCE_PATH, get(news_source::<A, G, R, D, X>))
        .route(CLIENT_PATCH_PATH, get(client_patch::<A, G, R, D, X>))
        .route(
            &format!("{LAUNCHER_UPDATE_PATH}/{{file}}"),
            get(launcher_update::<A, G, R, D, X>),
        )
        .route(
            LAUNCHER_DOWNLOAD_PATH,
            get(launcher_download::<A, G, R, D, X>),
        )
        .route(
            &format!("{NEWS_SITE_PATH}/{NEWS_FEED_FILE}"),
            get(news_feed::<A, G, R, D, X>),
        )
        .route(
            &format!("{NEWS_SITE_PATH}/{NEWS_MOTD_FILE}"),
            get(news_motd::<A, G, R, D, X>),
        )
        .route(
            &format!("{NEWS_SITE_PATH}/{NEWS_MEDIA_DIR}/{{file}}"),
            get(news_media::<A, G, R, D, X>),
        )
        .route(SEASONAL_PATH, get(seasonal::<A, G, R, D, X>))
        .route(
            &format!("{SEASONAL_RECIPE_PATH}/{{schedule}}"),
            get(seasonal_recipe::<A, G, R, D, X>),
        )
        .route(
            &format!("{SEASONAL_STEAM_PATH}/{{schedule}}/manifest"),
            get(seasonal_steam_manifest::<A, G, R, D, X>),
        )
        .route(
            &format!("{SEASONAL_STEAM_PATH}/{{schedule}}/chunk/{{chunk}}"),
            get(seasonal_steam_chunk::<A, G, R, D, X>),
        )
        .route(REGISTER_PATH, post(register::<A, G, R, D, X>))
        .route(LOGIN_PATH, post(login::<A, G, R, D, X>))
        .route(PLAY_PATH, post(play::<A, G, R, D, X>))
        .route(LOGOUT_PATH, post(logout::<A, G, R, D, X>))
        .route(DISCORD_START_PATH, post(discord_start::<A, G, R, D, X>))
        .route(
            DISCORD_CALLBACK_PATH,
            get(discord_callback::<A, G, R, D, X>),
        )
        .route(DISCORD_POLL_PATH, post(discord_poll::<A, G, R, D, X>))
        .route(DISCORD_CODE_PATH, post(discord_code::<A, G, R, D, X>))
        .route(TOTP_PATH, get(totp_status::<A, G, R, D, X>))
        .route(TOTP_BEGIN_PATH, post(totp_begin::<A, G, R, D, X>))
        .route(TOTP_CONFIRM_PATH, post(totp_confirm::<A, G, R, D, X>))
        .route(TOTP_OFF_PATH, post(totp_off::<A, G, R, D, X>))
        .with_state(state)
}

fn require_mode<A, G, R, D, X>(
    state: &LauncherState<A, G, R, D, X>,
    mode: AuthMode,
) -> Result<(), ApiError> {
    if state.config.auth.mode == mode {
        Ok(())
    } else {
        Err(ApiError::WrongMode)
    }
}

fn bearer_token(headers: &HeaderMap) -> Result<&str, ApiError> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix(BEARER_PREFIX))
        .filter(|token| is_launcher_token(token))
        .ok_or(ApiError::NoSession)
}

/// Counts one attempt on `key` and refuses it when the count goes above the login limit.
async fn reserve_attempt<R: RateLimiter>(
    limits: &R,
    auth: &AuthConfig,
    key: &str,
) -> Result<(), ApiError> {
    let attempts = limits
        .increment(key, auth.login_fail_window_seconds)
        .await?;
    if attempts > u64::from(auth.login_fail_limit) {
        Err(ApiError::RateLimited)
    } else {
        Ok(())
    }
}

/// The answer of a value that cannot be sealed or opened with the contact key.
fn contact_key_failed(error: &crate::contact_keys::ContactKeyError) -> ApiError {
    tracing::error!(%error, "contact key");
    ApiError::Unavailable
}

/// Refuses a login that a login ban refuses: one of `keys`, or with `account`, the account's
/// stored Discord email and user ([`AccountStore::login_ban`]).
async fn refuse_banned<A: AccountStore>(
    accounts: &A,
    account: Option<Uuid>,
    keys: &[BanKey],
) -> Result<(), ApiError> {
    match accounts.login_ban(account, keys).await? {
        Some(kind) => {
            tracing::info!(kind = kind.as_str(), "login refused by a login ban");
            Err(ApiError::Banned)
        }
        None => Ok(()),
    }
}

/// Refuses `account` when it is banned, or a login ban refuses the address `ip` or the
/// account's Discord email or user.
async fn admit<A: AccountStore>(
    accounts: &A,
    keys: &ContactKeys,
    account: &Account,
    ip: IpAddr,
) -> Result<(), ApiError> {
    if account.banned {
        return Err(ApiError::Banned);
    }
    refuse_banned(accounts, Some(account.id), &[keys.address_ban_key(ip)]).await
}

/// Stores the sealed address `ip` as the account's newest login address.
async fn record_address<A: AccountStore>(
    accounts: &A,
    keys: &ContactKeys,
    account: Uuid,
    ip: IpAddr,
) -> Result<(), ApiError> {
    let sealed = keys
        .address(ip)
        .map_err(|error| contact_key_failed(&error))?;
    accounts.record_login_address(account, &sealed).await?;
    Ok(())
}

/// Starts a launcher session for an account that [`admit`] let in, and stores its address.
async fn new_launcher_session<A: AccountStore>(
    accounts: &A,
    keys: &ContactKeys,
    account: Uuid,
    ip: IpAddr,
) -> Result<LauncherSession, ApiError> {
    record_address(accounts, keys, account, ip).await?;
    let token = new_random_token().map_err(|_| ApiError::Unavailable)?;
    let expires_at = unix_seconds() + LAUNCHER_SESSION_SECONDS;
    accounts
        .create_launcher_session(token_hash(&token), account, expires_at)
        .await?;
    Ok(LauncherSession {
        launcher_token: token,
        expires_at,
    })
}

/// True when logins of `account` need an authenticator code: the server has authenticator
/// logins on and the account confirmed its authenticator.
async fn needs_code<A: AccountStore>(
    accounts: &A,
    auth: &AuthConfig,
    account: Uuid,
) -> Result<bool, ApiError> {
    if !auth.totp_enabled {
        return Ok(false);
    }
    Ok(accounts
        .totp(account)
        .await?
        .is_some_and(|totp| totp.confirmed))
}

/// The authenticator secret in a sealed value.
fn open_secret(keys: &ContactKeys, sealed: &[u8]) -> Result<Vec<u8>, ApiError> {
    let text = keys
        .open(ContactField::TotpSecret, sealed)
        .map_err(|error| contact_key_failed(&error))?;
    BASE32_NOPAD.decode(text.as_bytes()).map_err(|_| {
        tracing::error!("a stored authenticator secret is not base32");
        ApiError::Unavailable
    })
}

/// The step of a good authenticator code of `secret` now.
fn code_step(secret: &[u8], code: &str) -> Result<Option<i64>, ApiError> {
    matching_step(secret, code, unix_seconds()).map_err(|error| {
        tracing::error!(%error, "authenticator code check");
        ApiError::Unavailable
    })
}

/// Checks the authenticator code or recovery code `code` of the confirmed authenticator of
/// `account`; each code works once. Every wrong try counts against the account's login limit.
async fn check_code<A: AccountStore, R: RateLimiter>(
    accounts: &A,
    limits: &R,
    auth: &AuthConfig,
    keys: &ContactKeys,
    account: Uuid,
    code: &str,
) -> Result<(), ApiError> {
    let limit_key = format!("{TOTP_LIMIT_PREFIX}{account}");
    reserve_attempt(limits, auth, &limit_key).await?;
    let totp = accounts
        .totp(account)
        .await?
        .filter(|totp| totp.confirmed)
        .ok_or(ApiError::TotpNotStarted)?;
    let secret = open_secret(keys, &totp.secret_sealed)?;
    let good = match code_step(&secret, code)? {
        Some(step) => accounts.use_totp_step(account, step).await?,
        None => match normal_recovery_code(code) {
            Some(normal) => {
                accounts
                    .use_recovery_code(account, &keys.lookup(ContactField::RecoveryCode, &normal))
                    .await?
            }
            None => false,
        },
    };
    if good {
        limits.release(&limit_key).await?;
        Ok(())
    } else {
        Err(ApiError::TotpWrong)
    }
}

async fn info<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
) -> Json<LauncherInfo> {
    let config = &state.config;
    Json(LauncherInfo {
        server_name: config.server_name.clone(),
        auth_mode: config.auth.mode,
        allow_registration: config.auth.allow_registration,
        launch_arguments: config.launch_arguments(),
        aws_mirror: AwsMirror {
            hosts: config.aws_mirror.hosts.clone(),
            certificate_pem: state.aws_mirror_certificate_pem.to_string(),
            ping_port: config.public_ping_port,
        },
    })
}

/// `GET /launcher/news-source`: the website's launcher feed, or none without `[website]`.
async fn news_source<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
) -> Json<NewsSource> {
    Json(NewsSource {
        news_url: state
            .config
            .website
            .as_ref()
            .map(crate::config::WebsiteConfig::launcher_news_url),
    })
}

/// `GET /launcher/client-patch`: the signed interface bundle of `[launcher] client_patch`, read
/// on each request so a new bundle needs no restart. None, missing or too large: `404`. The
/// launcher checks the signature, so the file is served as it is.
async fn client_patch<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
) -> axum::response::Response {
    let Some(path) = state.config.launcher.client_patch.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match tokio::fs::read(path).await {
        Ok(bytes) if bytes.len() <= MAX_CLIENT_PATCH_BYTES => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response(),
        Ok(bytes) => {
            tracing::warn!(
                bytes = bytes.len(),
                "client patch bundle too large; not served"
            );
            StatusCode::NOT_FOUND.into_response()
        }
        Err(error) => {
            tracing::warn!(error = %error, "client patch bundle not readable; not served");
            StatusCode::NOT_FOUND.into_response()
        }
    }
}

/// Whether `name` may be served from the update folder: one plain file name of letters, digits,
/// `.`, `-` and `_`, not starting with a dot (no folders, no hidden files).
fn is_update_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

/// `GET /launcher/update/<file>`: a file of `[launcher] update_dir`, read on each request so a
/// new release needs no restart. `latest.json` is the Tauri updater manifest; the installers it
/// names are signed, and the launcher checks that signature, so the files are served as they
/// are. No folder, a name that is not a plain file name, a missing file or one over
/// [`MAX_LAUNCHER_UPDATE_BYTES`]: `404`.
async fn launcher_update<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    Path(file): Path<String>,
) -> axum::response::Response {
    let Some(dir) = state.config.launcher.update_dir.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !is_update_file_name(&file) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let content_type = if file == LAUNCHER_UPDATE_MANIFEST {
        "application/json"
    } else {
        "application/octet-stream"
    };
    serve_file(&dir.join(&file), content_type, MAX_LAUNCHER_UPDATE_BYTES).await
}

/// `GET /news/api/news`: the launcher news feed of `[launcher] news_dir` (the server panel
/// writes it). The launcher asks with `?target=launcher`; the query changes nothing.
async fn news_feed<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
) -> axum::response::Response {
    let Some(dir) = state.config.launcher.news_dir.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    serve_file(
        &dir.join(NEWS_FEED_FILE),
        "application/json",
        MAX_NEWS_FEED_BYTES,
    )
    .await
}

/// `GET /news/api/game/cms/motd`: the message of the day of `[launcher] news_dir`, which
/// edge-http itself pulls once a minute when `[website] site_url` names this folder.
async fn news_motd<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
) -> axum::response::Response {
    let Some(dir) = state.config.launcher.news_dir.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    serve_file(
        &dir.join(NEWS_MOTD_FILE),
        "application/json",
        MAX_NEWS_FEED_BYTES,
    )
    .await
}

/// `GET /news/media/<file>`: a post picture (a JPEG) of `[launcher] news_dir`; only plain
/// `.jpg` file names of the media folder itself.
async fn news_media<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    Path(file): Path<String>,
) -> axum::response::Response {
    let Some(dir) = state.config.launcher.news_dir.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !is_update_file_name(&file) || !file.ends_with(".jpg") {
        return StatusCode::NOT_FOUND.into_response();
    }
    serve_file(
        &dir.join(NEWS_MEDIA_DIR).join(&file),
        "image/jpeg",
        MAX_NEWS_PICTURE_BYTES,
    )
    .await
}

/// The file at `path` as it is, with `content_type` and no caching; a missing file, a folder or
/// a file over `max_bytes`: `404`.
async fn serve_file(
    path: &std::path::Path,
    content_type: &'static str,
    max_bytes: u64,
) -> axum::response::Response {
    let servable = tokio::fs::metadata(path)
        .await
        .is_ok_and(|meta| meta.is_file() && meta.len() <= max_bytes);
    if !servable {
        return StatusCode::NOT_FOUND.into_response();
    }
    match tokio::fs::read(path).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response(),
        Err(error) => {
            tracing::warn!(error = %error, path = %path.display(), "file not readable; not served");
            StatusCode::NOT_FOUND.into_response()
        }
    }
}

/// The file name of the Windows installer that the updater manifest `manifest` names: the last
/// part of its `platforms.windows-x86_64.url`, when that is a plain file name.
fn manifest_installer(manifest: &[u8]) -> Option<String> {
    let manifest: serde_json::Value = serde_json::from_slice(manifest).ok()?;
    let url = manifest
        .get("platforms")?
        .get(LAUNCHER_WINDOWS_PLATFORM)?
        .get("url")?
        .as_str()?;
    let name = url.rsplit('/').next()?;
    is_update_file_name(name).then(|| name.to_owned())
}

/// `GET /launcher/seasonal`: every event of `[seasonal_events]`, whether it runs now, and the
/// SHA-256 of its client recipe when it has one that can be read. The recipes are read on each
/// request, so a new one needs no restart; turning an event on or off does (as for the sims).
async fn seasonal<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
) -> Json<SeasonalState> {
    use sha2::{Digest, Sha256};
    let now = unix_seconds();
    let mut events = Vec::new();
    for (schedule, event) in &state.config.seasonal_events.events {
        let recipe = match &event.client_recipe {
            Some(path) => tokio::fs::read(path)
                .await
                .ok()
                .filter(|bytes| bytes.len() <= MAX_SEASONAL_RECIPE_BYTES)
                .map(|bytes| SeasonalRecipeInfo {
                    sha256: hex::encode(Sha256::digest(&bytes)),
                    bytes: bytes.len() as u64,
                }),
            None => None,
        };
        events.push(SeasonalEventState {
            schedule: schedule.clone(),
            open: event.is_open(now),
            enabled: event.enabled,
            start: event.start.clone(),
            end: event.end.clone(),
            recipe,
            steam_archive: event
                .steam_archive
                .as_ref()
                .is_some_and(|dir| dir.join(STEAM_MANIFEST_FILE).is_file()),
        });
    }
    Json(SeasonalState { events })
}

/// `GET /launcher/seasonal/recipe/<ScheduleId>`: the event's signed client recipe, as it is (the
/// launcher checks the signature). No such event, no recipe, a missing file or one over
/// [`MAX_SEASONAL_RECIPE_BYTES`]: `404`.
async fn seasonal_recipe<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    Path(schedule): Path<String>,
) -> axum::response::Response {
    let Some(path) = state
        .config
        .seasonal_events
        .events
        .get(&schedule)
        .and_then(|event| event.client_recipe.as_ref())
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    serve_file(path, "application/json", MAX_SEASONAL_RECIPE_BYTES as u64).await
}

/// `GET /launcher/seasonal/steam/<ScheduleId>/manifest`: our copy of the older build's Steam
/// manifest, for a logged-in player. No session: `401`; no such event or archive: `404`.
async fn seasonal_steam_manifest<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(schedule): Path<String>,
) -> Result<axum::response::Response, ApiError>
where
    A: AccountStore,
{
    let archive = steam_archive(&state, &headers, peer.ip(), &schedule).await?;
    Ok(match archive {
        Some(dir) => {
            serve_file(
                &dir.join(STEAM_MANIFEST_FILE),
                "application/octet-stream",
                MAX_STEAM_MANIFEST_BYTES,
            )
            .await
        }
        None => StatusCode::NOT_FOUND.into_response(),
    })
}

/// `GET /launcher/seasonal/steam/<ScheduleId>/chunk/<id>`: one content chunk of our copy, as
/// Steam's servers send it (encrypted), for a logged-in player. The id is the chunk's SHA-1 in
/// 40 lower-case hex digits. No session: `401`; anything else missing: `404`.
async fn seasonal_steam_chunk<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path((schedule, chunk)): Path<(String, String)>,
) -> Result<axum::response::Response, ApiError>
where
    A: AccountStore,
{
    let archive = steam_archive(&state, &headers, peer.ip(), &schedule).await?;
    let chunk_id = chunk.len() == STEAM_CHUNK_ID_LEN
        && chunk
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    Ok(match archive {
        Some(dir) if chunk_id => {
            serve_file(
                &dir.join(STEAM_CHUNKS_DIR).join(&chunk),
                "application/octet-stream",
                MAX_STEAM_CHUNK_BYTES,
            )
            .await
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    })
}

/// The Steam archive folder of event `schedule`, once the request's session is checked.
async fn steam_archive<A: AccountStore, G, R, D, X>(
    state: &LauncherState<A, G, R, D, X>,
    headers: &HeaderMap,
    ip: IpAddr,
    schedule: &str,
) -> Result<Option<std::path::PathBuf>, ApiError> {
    session_account(
        &state.accounts,
        &state.config,
        &state.contact_keys,
        headers,
        ip,
    )
    .await?;
    Ok(state
        .config
        .seasonal_events
        .events
        .get(schedule)
        .and_then(|event| event.steam_archive.clone()))
}

/// `GET /launcher/download`: the newest Windows installer, the one the `latest.json` of
/// `[launcher] update_dir` names, as a download under its own file name. A link for new players
/// that follows each release with no change. No folder, no manifest, a manifest that names no
/// plain file name, or a missing installer: `404`.
async fn launcher_download<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
) -> axum::response::Response {
    let Some(dir) = state.config.launcher.update_dir.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(manifest) = tokio::fs::read(dir.join(LAUNCHER_UPDATE_MANIFEST)).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(installer) = manifest_installer(&manifest) else {
        tracing::warn!("latest.json names no installer; no download");
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = serve_file(
        &dir.join(&installer),
        "application/octet-stream",
        MAX_LAUNCHER_UPDATE_BYTES,
    )
    .await;
    if response.status().is_success()
        && let Ok(disposition) =
            header::HeaderValue::from_str(&format!("attachment; filename=\"{installer}\""))
    {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, disposition);
    }
    response
}

async fn register<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Result<Json<LauncherSession>, ApiError>
where
    A: AccountStore,
    R: RateLimiter,
{
    require_mode(&state, AuthMode::Password)?;
    if !state.config.auth.allow_registration {
        return Err(ApiError::RegistrationClosed);
    }
    if !state.config.auth.is_unlimited(peer.ip()) {
        reserve_attempt(
            &state.limits,
            &state.config.auth,
            &format!(
                "{REGISTER_IP_LIMIT_PREFIX}{}",
                state.contact_keys.limit_address(peer.ip())
            ),
        )
        .await?;
    }
    refuse_banned(
        &state.accounts,
        None,
        &[state.contact_keys.address_ban_key(peer.ip())],
    )
    .await?;
    let credentials: PasswordCredentials = parse_json(&body)?;
    let username = normalize_username(&credentials.username)?;
    check_password(&credentials.password)?;
    let hash = state
        .hasher
        .hash(credentials.password)
        .await
        .map_err(|_| ApiError::Unavailable)?;
    let account = state
        .accounts
        .create_password_account(&username, &hash)
        .await?;
    Ok(Json(
        new_launcher_session(&state.accounts, &state.contact_keys, account.id, peer.ip()).await?,
    ))
}

async fn login<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Result<Json<LauncherSession>, ApiError>
where
    A: AccountStore,
    R: RateLimiter,
{
    require_mode(&state, AuthMode::Password)?;
    let credentials: PasswordCredentials = parse_json(&body)?;
    let username = normalize_username(&credentials.username).ok();
    // An unlimited address keeps the user name's count: only its own count goes.
    let mut limit_keys: Vec<String> = (!state.config.auth.is_unlimited(peer.ip()))
        .then(|| {
            format!(
                "{LOGIN_IP_LIMIT_PREFIX}{}",
                state.contact_keys.limit_address(peer.ip())
            )
        })
        .into_iter()
        .collect();
    limit_keys.extend(
        username
            .as_ref()
            .map(|name| format!("{LOGIN_USER_LIMIT_PREFIX}{name}")),
    );
    // Every attempt is counted before the hash, so parallel requests cannot pass the limit
    // (review finding 2). A correct password takes its attempt back.
    for key in &limit_keys {
        reserve_attempt(&state.limits, &state.config.auth, key).await?;
    }
    let stored = match &username {
        Some(name) => state.accounts.password_login(name).await?,
        None => None,
    };
    let (account, hash) = match stored {
        Some((account, hash)) => (Some(account), Some(hash)),
        None => (None, None),
    };
    let matches = state
        .hasher
        .verify(credentials.password, hash)
        .await
        .map_err(|_| ApiError::Unavailable)?;
    match account {
        Some(account) if matches => {
            for key in &limit_keys {
                state.limits.release(key).await?;
            }
            admit(&state.accounts, &state.contact_keys, &account, peer.ip()).await?;
            if needs_code(&state.accounts, &state.config.auth, account.id).await? {
                let code = credentials
                    .totp_code
                    .as_deref()
                    .ok_or(ApiError::TotpRequired)?;
                check_code(
                    &state.accounts,
                    &state.limits,
                    &state.config.auth,
                    &state.contact_keys,
                    account.id,
                    code,
                )
                .await?;
            }
            Ok(Json(
                new_launcher_session(&state.accounts, &state.contact_keys, account.id, peer.ip())
                    .await?,
            ))
        }
        _ => Err(ApiError::InvalidCredentials),
    }
}

/// The account of the request's launcher session. Like a ban or a login ban of the request's
/// address `ip`, a Discord user off the allow list (`discord.allow_list`) is refused here,
/// though its session was made before; its server roles are those of its last login.
async fn session_account<A: AccountStore>(
    accounts: &A,
    config: &EdgeConfig,
    keys: &ContactKeys,
    headers: &HeaderMap,
    ip: IpAddr,
) -> Result<Account, ApiError> {
    let token = bearer_token(headers)?;
    let account = accounts
        .launcher_session_account(token_hash(token))
        .await?
        .ok_or(ApiError::NoSession)?;
    admit(accounts, keys, &account, ip).await?;
    if config.auth.mode == AuthMode::Discord && config.discord.allow_list {
        let login = accounts.discord_login(account.id).await?;
        if !login.is_some_and(|login| config.discord.allows(&login.user_id, &login.guild_role_ids))
        {
            return Err(ApiError::NotAllowed);
        }
    }
    Ok(account)
}

async fn play<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<PlayReply>, ApiError>
where
    A: AccountStore,
    G: GameSessionStore,
{
    let account = session_account(
        &state.accounts,
        &state.config,
        &state.contact_keys,
        &headers,
        peer.ip(),
    )
    .await?;
    record_address(&state.accounts, &state.contact_keys, account.id, peer.ip()).await?;
    let key = new_game_session_key().map_err(|_| ApiError::Unavailable)?;
    state
        .game_sessions
        .create(&key, account.id, GAME_SESSION_CLAIM_SECONDS)
        .await?;
    Ok(Json(PlayReply {
        game_session_key: key,
    }))
}

async fn logout<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError>
where
    A: AccountStore,
{
    let token = bearer_token(&headers)?;
    state
        .accounts
        .delete_launcher_session(token_hash(token))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn callback_url(config: &EdgeConfig) -> String {
    format!(
        "https://{}{DISCORD_CALLBACK_PATH}",
        config.login_authority()
    )
}

async fn discord_start<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Result<Json<DiscordStart>, ApiError>
where
    A: AccountStore,
    R: RateLimiter,
    D: DiscordStateStore,
{
    require_mode(&state, AuthMode::Discord)?;
    reserve_attempt(
        &state.limits,
        &state.config.auth,
        &format!(
            "{DISCORD_START_IP_LIMIT_PREFIX}{}",
            state.contact_keys.limit_address(peer.ip())
        ),
    )
    .await?;
    refuse_banned(
        &state.accounts,
        None,
        &[state.contact_keys.address_ban_key(peer.ip())],
    )
    .await?;
    let login_state = new_random_token().map_err(|_| ApiError::Unavailable)?;
    let verifier = new_random_token().map_err(|_| ApiError::Unavailable)?;
    let url = authorize_url(
        &state.config.discord.client_id,
        &callback_url(&state.config),
        &login_state,
        &verifier,
        login_scope(state.config.discord.required_guild_id()),
    )
    .map_err(|_| ApiError::Unavailable)?;
    state
        .discord_states
        .begin(&login_state, &verifier, DISCORD_LOGIN_SECONDS)
        .await?;
    Ok(Json(DiscordStart {
        authorize_url: url,
        state: login_state,
    }))
}

/// Query of the Discord redirect.
#[derive(Debug, Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
}

async fn discord_callback<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(query): Query<CallbackQuery>,
) -> impl IntoResponse
where
    A: AccountStore,
    D: DiscordStateStore,
    X: DiscordApi,
{
    match finish_discord_login(&state, query, peer.ip()).await {
        Ok(()) => (StatusCode::OK, CALLBACK_DONE),
        Err(ApiError::Banned) => (StatusCode::FORBIDDEN, CALLBACK_BANNED),
        Err(ApiError::NotGuildMember) => (StatusCode::FORBIDDEN, CALLBACK_NOT_MEMBER),
        Err(ApiError::NotAllowed) => (StatusCode::FORBIDDEN, CALLBACK_NOT_ALLOWED),
        Err(ApiError::UnknownLogin | ApiError::WrongMode) => {
            (StatusCode::NOT_FOUND, CALLBACK_EXPIRED)
        }
        Err(error) => (error.status(), CALLBACK_FAILED),
    }
}

/// Finishes a Discord login whose browser came back from `ip`. Bans of the Discord user, its
/// email and `ip` refuse it before an account is made; an account with the authenticator on
/// waits for its code ([`discord_code`]).
async fn finish_discord_login<A, G, R, D, X>(
    state: &LauncherState<A, G, R, D, X>,
    query: CallbackQuery,
    ip: IpAddr,
) -> Result<(), ApiError>
where
    A: AccountStore,
    D: DiscordStateStore,
    X: DiscordApi,
{
    require_mode(state, AuthMode::Discord)?;
    let discord = state.discord.as_ref().ok_or(ApiError::WrongMode)?;
    let (Some(code), Some(login_state)) = (query.code, query.state) else {
        return Err(ApiError::Discord);
    };
    let verifier = state
        .discord_states
        .take_verifier(&login_state)
        .await?
        .ok_or(ApiError::UnknownLogin)?;
    let user = discord
        .user_for_code(
            &code,
            &verifier,
            &callback_url(&state.config),
            state.config.discord.required_guild_id(),
        )
        .await
        .map_err(|error| {
            tracing::warn!(error = %error, "Discord login failed");
            ApiError::Discord
        })?;
    if user.guild_member == Some(false) {
        return Err(ApiError::NotGuildMember);
    }
    if !state
        .config
        .discord
        .allows(&user.profile.user_id, &user.profile.guild_role_ids)
    {
        return Err(ApiError::NotAllowed);
    }
    let keys = &state.contact_keys;
    let profile = &user.profile;
    let mut ban_keys = vec![discord_ban_key(&profile.user_id), keys.address_ban_key(ip)];
    ban_keys.extend(
        profile
            .email
            .as_deref()
            .map(|email| keys.email_ban_key(email)),
    );
    refuse_banned(&state.accounts, None, &ban_keys).await?;
    let email = profile
        .email
        .as_deref()
        .map(|email| keys.email(email))
        .transpose()
        .map_err(|error| contact_key_failed(&error))?;
    let account = state
        .accounts
        .discord_account(profile, email.as_ref())
        .await?;
    admit(&state.accounts, keys, &account, ip).await?;
    if needs_code(&state.accounts, &state.config.auth, account.id).await? {
        return Ok(state
            .discord_states
            .need_code(&login_state, account.id, DISCORD_LOGIN_SECONDS)
            .await?);
    }
    let session = new_launcher_session(&state.accounts, keys, account.id, ip).await?;
    state
        .discord_states
        .complete(&login_state, &session, DISCORD_LOGIN_SECONDS)
        .await?;
    Ok(())
}

async fn discord_poll<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    body: Bytes,
) -> Result<Json<DiscordPollReply>, ApiError>
where
    D: DiscordStateStore,
{
    require_mode(&state, AuthMode::Discord)?;
    let poll: DiscordPoll = parse_json(&body)?;
    match state.discord_states.poll(&poll.state).await? {
        DiscordAttempt::Unknown => Err(ApiError::UnknownLogin),
        DiscordAttempt::Pending => Ok(Json(DiscordPollReply::Pending)),
        DiscordAttempt::Ready(session) => Ok(Json(DiscordPollReply::Ready(session))),
        DiscordAttempt::CodeNeeded => Ok(Json(DiscordPollReply::CodeNeeded)),
    }
}

/// `POST /launcher/discord/code`: the authenticator code of a Discord login that waits for it.
async fn discord_code<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Result<Json<LauncherSession>, ApiError>
where
    A: AccountStore,
    R: RateLimiter,
    D: DiscordStateStore,
{
    require_mode(&state, AuthMode::Discord)?;
    let request: DiscordCode = parse_json(&body)?;
    let account_id = state
        .discord_states
        .code_account(&request.state)
        .await?
        .ok_or(ApiError::UnknownLogin)?;
    let account = state
        .accounts
        .account(account_id)
        .await?
        .ok_or(ApiError::UnknownLogin)?;
    admit(&state.accounts, &state.contact_keys, &account, peer.ip()).await?;
    if needs_code(&state.accounts, &state.config.auth, account.id).await? {
        check_code(
            &state.accounts,
            &state.limits,
            &state.config.auth,
            &state.contact_keys,
            account.id,
            &request.code,
        )
        .await?;
    }
    let session =
        new_launcher_session(&state.accounts, &state.contact_keys, account.id, peer.ip()).await?;
    state.discord_states.end_attempt(&request.state).await?;
    Ok(Json(session))
}

/// Refuses the authenticator routes while authenticator logins are off.
fn require_totp<A, G, R, D, X>(state: &LauncherState<A, G, R, D, X>) -> Result<(), ApiError> {
    if state.config.auth.totp_enabled {
        Ok(())
    } else {
        Err(ApiError::TotpOff)
    }
}

/// The account of an authenticator route: the server has authenticator logins on and the
/// request has a live launcher session.
async fn totp_account<A: AccountStore, G, R, D, X>(
    state: &LauncherState<A, G, R, D, X>,
    headers: &HeaderMap,
    ip: IpAddr,
) -> Result<Account, ApiError> {
    require_totp(state)?;
    session_account(
        &state.accounts,
        &state.config,
        &state.contact_keys,
        headers,
        ip,
    )
    .await
}

/// `GET /launcher/totp`: whether the account has the authenticator on.
async fn totp_status<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<TotpStatus>, ApiError>
where
    A: AccountStore,
{
    let account = totp_account(&state, &headers, peer.ip()).await?;
    let active = needs_code(&state.accounts, &state.config.auth, account.id).await?;
    let recovery_codes_left = if active {
        state.accounts.recovery_codes_left(account.id).await?
    } else {
        0
    };
    Ok(Json(TotpStatus {
        active,
        recovery_codes_left,
    }))
}

/// `POST /launcher/totp/begin`: a new secret, stored sealed until the first good code confirms
/// it. An account with the authenticator on gets [`ApiError::TotpActive`].
async fn totp_begin<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<TotpSetup>, ApiError>
where
    A: AccountStore,
{
    let account = totp_account(&state, &headers, peer.ip()).await?;
    let secret = new_secret().map_err(|_| ApiError::Unavailable)?;
    let text = secret_text(&secret);
    let sealed = state
        .contact_keys
        .seal(ContactField::TotpSecret, &text)
        .map_err(|error| contact_key_failed(&error))?;
    if !state.accounts.begin_totp(account.id, &sealed).await? {
        return Err(ApiError::TotpActive);
    }
    Ok(Json(TotpSetup {
        otpauth_uri: otpauth_uri(&state.config.server_name, &account.display_name, &secret),
        secret: text,
    }))
}

/// `POST /launcher/totp/confirm`: the first good code turns the authenticator on; the reply
/// holds the recovery codes, which the server keeps only as keyed hashes.
async fn totp_confirm<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<RecoveryCodes>, ApiError>
where
    A: AccountStore,
    R: RateLimiter,
{
    let account = totp_account(&state, &headers, peer.ip()).await?;
    let request: TotpCode = parse_json(&body)?;
    let limit_key = format!("{TOTP_LIMIT_PREFIX}{}", account.id);
    reserve_attempt(&state.limits, &state.config.auth, &limit_key).await?;
    let totp = match state.accounts.totp(account.id).await? {
        None => return Err(ApiError::TotpNotStarted),
        Some(totp) if totp.confirmed => return Err(ApiError::TotpActive),
        Some(totp) => totp,
    };
    let secret = open_secret(&state.contact_keys, &totp.secret_sealed)?;
    let step = code_step(&secret, &request.code)?.ok_or(ApiError::TotpWrong)?;
    let codes = new_recovery_codes().map_err(|_| ApiError::Unavailable)?;
    let code_keys: Vec<Vec<u8>> = codes
        .iter()
        .filter_map(|code| normal_recovery_code(code))
        .map(|normal| {
            state
                .contact_keys
                .lookup(ContactField::RecoveryCode, &normal)
        })
        .collect();
    if !state
        .accounts
        .confirm_totp(account.id, step, &code_keys)
        .await?
    {
        return Err(ApiError::TotpNotStarted);
    }
    state.limits.release(&limit_key).await?;
    Ok(Json(RecoveryCodes { codes }))
}

/// `POST /launcher/totp/off`: a good code or recovery code turns the authenticator off.
async fn totp_off<A, G, R, D, X>(
    State(state): State<LauncherState<A, G, R, D, X>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError>
where
    A: AccountStore,
    R: RateLimiter,
{
    let account = totp_account(&state, &headers, peer.ip()).await?;
    let request: TotpCode = parse_json(&body)?;
    check_code(
        &state.accounts,
        &state.limits,
        &state.config.auth,
        &state.contact_keys,
        account.id,
        &request.code,
    )
    .await?;
    state.accounts.clear_totp(account.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
pub(crate) mod tests {
    use axum::extract::connect_info::MockConnectInfo;
    use axum::http::HeaderValue;

    use super::*;
    use crate::config::DiscordConfig;
    use crate::config::tests::valid;
    use crate::discord::tests::{
        FAKE_EMAIL, FAKE_GUILD_ID, FAKE_ROLE_ID, FAKE_USER_ID, FAKE_USERNAME, FakeDiscord,
        GOOD_CODE,
    };
    use crate::memory::{
        MemoryAccounts, MemoryDiscordStates, MemoryGameSessions, MemoryRateLimiter,
    };
    use crate::test_http::{self, error_code};
    use crate::test_support::TEST_AWS_MIRROR_CERTIFICATE_PEM;
    use crate::test_support::test_contact_keys as test_keys;

    const PEER: ([u8; 4], u16) = ([192, 0, 2, 7], 50_000);
    const USERNAME: &str = "Ada";
    const PASSWORD: &str = "password-ok";
    const ONE_HASH_AT_A_TIME: usize = 1;
    /// Wrong-password logins sent at the same time.
    const PARALLEL_LOGINS: usize = 40;
    /// A Discord user id other than [`FAKE_USER_ID`].
    const OTHER_DISCORD_USER_ID: &str = "175928847299117063";

    pub(crate) type TestState = LauncherState<
        MemoryAccounts,
        MemoryGameSessions,
        MemoryRateLimiter,
        MemoryDiscordStates,
        FakeDiscord,
    >;

    pub(crate) fn state(mode: AuthMode) -> TestState {
        let mut config = valid();
        config.auth.mode = mode;
        config.discord.client_id = "123".to_owned();
        LauncherState {
            config: Arc::new(config),
            accounts: MemoryAccounts::default(),
            game_sessions: MemoryGameSessions::default(),
            limits: MemoryRateLimiter::default(),
            discord_states: MemoryDiscordStates::default(),
            discord: (mode == AuthMode::Discord).then_some(FakeDiscord),
            hasher: PasswordHasher::new(ONE_HASH_AT_A_TIME).expect("hasher"),
            aws_mirror_certificate_pem: TEST_AWS_MIRROR_CERTIFICATE_PEM.into(),
            contact_keys: test_keys(),
        }
    }

    fn app(state: TestState) -> Router {
        launcher_router(state).layer(MockConnectInfo(SocketAddr::from(PEER)))
    }

    async fn send(
        app: &Router,
        method: &str,
        uri: &str,
        bearer: Option<&str>,
        body: &str,
    ) -> (StatusCode, Bytes) {
        let mut request = test_http::request(method, uri, body);
        if let Some(token) = bearer {
            let value = HeaderValue::from_str(&format!("{BEARER_PREFIX}{token}")).expect("header");
            request.headers_mut().insert(header::AUTHORIZATION, value);
        }
        test_http::send(app, request).await
    }

    fn credentials(username: &str, password: &str) -> String {
        credentials_with_code(username, password, None)
    }

    fn credentials_with_code(username: &str, password: &str, code: Option<&str>) -> String {
        serde_json::to_string(&PasswordCredentials {
            username: username.to_owned(),
            password: password.to_owned(),
            totp_code: code.map(str::to_owned),
        })
        .expect("json")
    }

    async fn register_ok(app: &Router) -> LauncherSession {
        let (status, body) = send(
            app,
            "POST",
            REGISTER_PATH,
            None,
            &credentials(USERNAME, PASSWORD),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        serde_json::from_slice(&body).expect("session")
    }

    #[tokio::test]
    async fn the_news_source_names_the_website_feed_or_none() {
        let (status, body) = send(
            &app(state(AuthMode::Password)),
            "GET",
            NEWS_SOURCE_PATH,
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let none: NewsSource = serde_json::from_slice(&body).expect("source");
        assert_eq!(none.news_url, None);
        let mut with_site = state(AuthMode::Password);
        let mut config = (*with_site.config).clone();
        config.website = Some(crate::config::WebsiteConfig {
            site_url: "https://example.org".to_owned(),
        });
        with_site.config = Arc::new(config);
        let (_, body) = send(&app(with_site), "GET", NEWS_SOURCE_PATH, None, "").await;
        let source: NewsSource = serde_json::from_slice(&body).expect("source");
        assert_eq!(
            source.news_url.as_deref(),
            Some("https://example.org/api/news?target=launcher")
        );
    }

    #[tokio::test]
    async fn the_client_patch_is_the_configured_file_or_404() {
        let (status, _) = send(
            &app(state(AuthMode::Password)),
            "GET",
            CLIENT_PATCH_PATH,
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "none configured");
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("bundle.json");
        let with_patch = |path: std::path::PathBuf| {
            let mut patched = state(AuthMode::Password);
            let mut config = (*patched.config).clone();
            config.launcher.client_patch = Some(path);
            patched.config = Arc::new(config);
            app(patched)
        };
        let (status, _) = send(
            &with_patch(file.clone()),
            "GET",
            CLIENT_PATCH_PATH,
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "configured but missing");
        let bundle = b"{\"format\":\"test\"}";
        std::fs::write(&file, bundle).expect("write");
        let (status, body) = send(
            &with_patch(file.clone()),
            "GET",
            CLIENT_PATCH_PATH,
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_ref(), bundle);
        std::fs::write(&file, vec![b' '; MAX_CLIENT_PATCH_BYTES + 1]).expect("write");
        let (status, _) = send(&with_patch(file), "GET", CLIENT_PATCH_PATH, None, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "too large");
    }

    #[tokio::test]
    async fn seasonal_events_and_their_recipes_are_served() {
        use crate::seasonal_events::SeasonalEvent;
        let dir = tempfile::tempdir().expect("dir");
        let recipe = dir.path().join("EventWinter-recipe.json");
        std::fs::write(&recipe, b"{\"format\":\"recipe\"}").expect("write");
        let event = |enabled: bool, window: Option<(&str, &str)>, client_recipe| SeasonalEvent {
            enabled,
            start: window.map(|(start, _)| start.to_owned()),
            end: window.map(|(_, end)| end.to_owned()),
            world_layer: None,
            client_recipe,
            steam_archive: None,
        };
        let mut with_events = state(AuthMode::Password);
        let mut config = (*with_events.config).clone();
        let events = &mut config.seasonal_events.events;
        events.insert(
            "EventWinter".into(),
            event(true, None, Some(recipe.clone())),
        );
        events.insert(
            "EventSpring".into(),
            event(
                true,
                Some(("2000-01-01T00:00:00", "2000-02-01T00:00:00")),
                Some(dir.path().join("missing.json")),
            ),
        );
        events.insert("TurkeyTerror".into(), event(false, None, None));
        with_events.config = Arc::new(config);
        let app = app(with_events);

        let (status, body) = send(&app, "GET", SEASONAL_PATH, None, "").await;
        assert_eq!(status, StatusCode::OK);
        let reply: SeasonalState = serde_json::from_slice(&body).expect("json");
        let seen: Vec<(&str, bool, bool)> = reply
            .events
            .iter()
            .map(|event| (event.schedule.as_str(), event.open, event.recipe.is_some()))
            .collect();
        assert_eq!(
            seen,
            [
                ("EventSpring", false, false),
                ("EventWinter", true, true),
                ("TurkeyTerror", false, false),
            ],
            "a window that ended is closed; a missing recipe is left out"
        );
        let winter = &reply.events[1];
        assert_eq!(
            winter.recipe.as_ref().map(|info| info.bytes),
            Some(19),
            "{winter:?}"
        );

        let (status, body) = send(
            &app,
            "GET",
            &format!("{SEASONAL_RECIPE_PATH}/EventWinter"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_ref(), b"{\"format\":\"recipe\"}");
        for missing in ["EventSpring", "TurkeyTerror", "Nothing", "..%2Fsecret"] {
            let (status, _) = send(
                &app,
                "GET",
                &format!("{SEASONAL_RECIPE_PATH}/{missing}"),
                None,
                "",
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
        }
    }

    #[tokio::test]
    async fn the_steam_archive_is_served_to_players_only() {
        use crate::seasonal_events::SeasonalEvent;
        let dir = tempfile::tempdir().expect("dir");
        let archive = dir.path().join("EventWinter-steam");
        let chunk = "0123456789abcdef0123456789abcdef01234567";
        std::fs::create_dir_all(archive.join(STEAM_CHUNKS_DIR)).expect("dir");
        std::fs::write(archive.join(STEAM_MANIFEST_FILE), b"manifest").expect("write");
        std::fs::write(archive.join(STEAM_CHUNKS_DIR).join(chunk), b"chunk").expect("write");
        let mut with_archive = state(AuthMode::Password);
        let mut config = (*with_archive.config).clone();
        config.seasonal_events.events.insert(
            "EventWinter".into(),
            SeasonalEvent {
                enabled: true,
                start: None,
                end: None,
                world_layer: None,
                client_recipe: None,
                steam_archive: Some(archive.clone()),
            },
        );
        with_archive.config = Arc::new(config);
        let app = app(with_archive);

        let (_, body) = send(&app, "GET", SEASONAL_PATH, None, "").await;
        let reply: SeasonalState = serde_json::from_slice(&body).expect("json");
        assert!(reply.events[0].steam_archive);

        let manifest = format!("{SEASONAL_STEAM_PATH}/EventWinter/manifest");
        let chunk_path = format!("{SEASONAL_STEAM_PATH}/EventWinter/chunk/{chunk}");
        let (status, _) = send(&app, "GET", &chunk_path, None, "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "no session");

        let session = register_ok(&app).await;
        let token = Some(session.launcher_token.as_str());
        let (status, body) = send(&app, "GET", &manifest, token, "").await;
        assert_eq!(
            (status, body.as_ref()),
            (StatusCode::OK, b"manifest".as_ref())
        );
        let (status, body) = send(&app, "GET", &chunk_path, token, "").await;
        assert_eq!((status, body.as_ref()), (StatusCode::OK, b"chunk".as_ref()));
        for bad in [
            format!("{SEASONAL_STEAM_PATH}/EventWinter/chunk/{}", &chunk[1..]),
            format!("{SEASONAL_STEAM_PATH}/EventWinter/chunk/..%2Fmanifest"),
            format!(
                "{SEASONAL_STEAM_PATH}/EventWinter/chunk/{}",
                chunk.to_uppercase()
            ),
            format!("{SEASONAL_STEAM_PATH}/EventSpring/manifest"),
            format!("{SEASONAL_STEAM_PATH}/EventWinter/chunk/{}", "f".repeat(40)),
        ] {
            let (status, _) = send(&app, "GET", &bad, token, "").await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{bad}");
        }
    }

    #[test]
    fn an_event_is_open_inside_its_window() {
        use crate::seasonal_events::SeasonalEvent;
        let event = SeasonalEvent {
            enabled: true,
            start: Some("2026-12-13T00:00:00".into()),
            end: Some("2027-01-06T17:00:00".into()),
            world_layer: None,
            client_recipe: None,
            steam_archive: None,
        };
        let at = |text: &str| nw_common::time::unix_seconds_of_date_time(text).expect("date");
        assert!(!event.is_open(at("2026-12-12T23:59:59")));
        assert!(event.is_open(at("2026-12-13T00:00:00")));
        assert!(event.is_open(at("2027-01-06T16:59:59")));
        assert!(!event.is_open(at("2027-01-06T17:00:00")));
        let off = SeasonalEvent {
            enabled: false,
            ..event.clone()
        };
        assert!(!off.is_open(at("2026-12-20T00:00:00")));
        let always = SeasonalEvent {
            start: None,
            end: None,
            ..event
        };
        assert!(always.is_open(0));
    }

    #[tokio::test]
    async fn launcher_update_files_come_from_the_update_folder() {
        let manifest = format!("{LAUNCHER_UPDATE_PATH}/{LAUNCHER_UPDATE_MANIFEST}");
        let (status, _) = send(&app(state(AuthMode::Password)), "GET", &manifest, None, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "no folder configured");
        let dir = tempfile::tempdir().expect("dir");
        let updates = dir.path().join("updates");
        std::fs::create_dir(&updates).expect("mkdir");
        std::fs::write(
            updates.join(LAUNCHER_UPDATE_MANIFEST),
            b"{\"version\":\"0.2.0\"}",
        )
        .expect("write");
        std::fs::write(updates.join("ProjectNP_0.2.0_x64-setup.exe"), b"installer").expect("write");
        std::fs::write(updates.join(".hidden"), b"no").expect("write");
        std::fs::write(dir.path().join("secret.txt"), b"no").expect("write");
        let with_updates = || {
            let mut updated = state(AuthMode::Password);
            let mut config = (*updated.config).clone();
            config.launcher.update_dir = Some(updates.clone());
            updated.config = Arc::new(config);
            app(updated)
        };
        let (status, body) = send(&with_updates(), "GET", &manifest, None, "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_ref(), b"{\"version\":\"0.2.0\"}");
        let installer = format!("{LAUNCHER_UPDATE_PATH}/ProjectNP_0.2.0_x64-setup.exe");
        let (status, body) = send(&with_updates(), "GET", &installer, None, "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_ref(), b"installer");
        for refused in [".hidden", "..%2Fsecret.txt", "missing.exe", "%2E%2E"] {
            let (status, _) = send(
                &with_updates(),
                "GET",
                &format!("{LAUNCHER_UPDATE_PATH}/{refused}"),
                None,
                "",
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{refused}");
        }
    }

    #[tokio::test]
    async fn the_download_is_the_installer_latest_json_names() {
        let (status, _) = send(
            &app(state(AuthMode::Password)),
            "GET",
            LAUNCHER_DOWNLOAD_PATH,
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "no folder configured");
        let dir = tempfile::tempdir().expect("dir");
        let with_updates = || {
            let mut updated = state(AuthMode::Password);
            let mut config = (*updated.config).clone();
            config.launcher.update_dir = Some(dir.path().to_path_buf());
            updated.config = Arc::new(config);
            app(updated)
        };
        let (status, _) = send(&with_updates(), "GET", LAUNCHER_DOWNLOAD_PATH, None, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "no manifest");
        let manifest = r#"{"version":"0.2.3","platforms":{"windows-x86_64":{"signature":"s","url":"https://login.example.org/launcher/update/ProjectNP_0.2.3_x64-setup.exe"}}}"#;
        std::fs::write(dir.path().join(LAUNCHER_UPDATE_MANIFEST), manifest).expect("write");
        let (status, _) = send(&with_updates(), "GET", LAUNCHER_DOWNLOAD_PATH, None, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "installer missing");
        std::fs::write(dir.path().join("ProjectNP_0.2.3_x64-setup.exe"), b"new").expect("write");
        std::fs::write(dir.path().join("ProjectNP_0.2.2_x64-setup.exe"), b"old").expect("write");
        let (status, body) = send(&with_updates(), "GET", LAUNCHER_DOWNLOAD_PATH, None, "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_ref(), b"new");
    }

    #[tokio::test]
    async fn the_news_folder_serves_the_feed_the_motd_and_pictures_only() {
        let feed_path = format!("{NEWS_SITE_PATH}/{NEWS_FEED_FILE}");
        let motd_path = format!("{NEWS_SITE_PATH}/{NEWS_MOTD_FILE}");
        let (status, _) = send(&app(state(AuthMode::Password)), "GET", &feed_path, None, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "no folder configured");
        let dir = tempfile::tempdir().expect("dir");
        let news = dir.path().join("news");
        std::fs::create_dir_all(news.join("api/game/cms")).expect("mkdir");
        std::fs::create_dir_all(news.join(NEWS_MEDIA_DIR)).expect("mkdir");
        std::fs::write(news.join(NEWS_FEED_FILE), b"{\"posts\":[]}").expect("write");
        std::fs::write(news.join(NEWS_MOTD_FILE), b"{\"worlds\":{}}").expect("write");
        std::fs::write(news.join(NEWS_MEDIA_DIR).join("a1.jpg"), b"jpeg").expect("write");
        std::fs::write(news.join(NEWS_MEDIA_DIR).join("notes.txt"), b"no").expect("write");
        std::fs::write(news.join("panel-posts.json"), b"no").expect("write");
        let with_news = || {
            let mut configured = state(AuthMode::Password);
            let mut config = (*configured.config).clone();
            config.launcher.news_dir = Some(news.clone());
            configured.config = Arc::new(config);
            app(configured)
        };
        let (status, body) = send(
            &with_news(),
            "GET",
            &format!("{feed_path}?target=launcher"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_ref(), b"{\"posts\":[]}");
        let (status, body) = send(&with_news(), "GET", &motd_path, None, "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_ref(), b"{\"worlds\":{}}");
        let picture = format!("{NEWS_SITE_PATH}/{NEWS_MEDIA_DIR}/a1.jpg");
        let (status, body) = send(&with_news(), "GET", &picture, None, "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_ref(), b"jpeg");
        for refused in [
            format!("{NEWS_SITE_PATH}/{NEWS_MEDIA_DIR}/notes.txt"),
            format!("{NEWS_SITE_PATH}/{NEWS_MEDIA_DIR}/..%2Fpanel-posts.json"),
            format!("{NEWS_SITE_PATH}/panel-posts.json"),
            format!("{NEWS_SITE_PATH}/{NEWS_MEDIA_DIR}/missing.jpg"),
        ] {
            let (status, _) = send(&with_news(), "GET", &refused, None, "").await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{refused}");
        }
    }

    #[test]
    fn the_manifest_names_only_plain_installer_names() {
        let named = |url: &str| {
            manifest_installer(
                format!(r#"{{"platforms":{{"windows-x86_64":{{"url":"{url}"}}}}}}"#).as_bytes(),
            )
        };
        assert_eq!(
            named("https://x.org/launcher/update/ProjectNP_1.0.0_x64-setup.exe").as_deref(),
            Some("ProjectNP_1.0.0_x64-setup.exe")
        );
        assert_eq!(named("https://x.org/launcher/update/.hidden"), None);
        assert_eq!(named("https://x.org/launcher/update/"), None);
        assert_eq!(manifest_installer(b"{\"platforms\":{}}"), None);
        assert_eq!(manifest_installer(b"not json"), None);
    }

    #[test]
    fn update_file_names_are_plain_names() {
        assert!(is_update_file_name("latest.json"));
        assert!(is_update_file_name("ProjectNP_0.2.0_x64-setup.exe"));
        for name in ["", ".", "..", ".env", "a/b", "a\\b", "../x", "a b"] {
            assert!(!is_update_file_name(name), "{name}");
        }
    }

    #[tokio::test]
    async fn info_describes_the_server() {
        let (status, body) =
            send(&app(state(AuthMode::Password)), "GET", INFO_PATH, None, "").await;
        assert_eq!(status, StatusCode::OK);
        let info: LauncherInfo = serde_json::from_slice(&body).expect("info");
        assert_eq!(info.server_name, "Test server");
        assert_eq!(info.auth_mode, AuthMode::Password);
        assert!(info.allow_registration);
        assert_eq!(info.launch_arguments, valid().launch_arguments());
        assert_eq!(info.aws_mirror.hosts, valid().aws_mirror.hosts);
        assert_eq!(
            info.aws_mirror.certificate_pem,
            TEST_AWS_MIRROR_CERTIFICATE_PEM
        );
    }

    #[tokio::test]
    async fn register_login_play_and_logout() {
        let app = app(state(AuthMode::Password));
        let registered = register_ok(&app).await;
        assert!(is_launcher_token(&registered.launcher_token));
        let (status, body) = send(
            &app,
            "POST",
            LOGIN_PATH,
            None,
            &credentials("ADA", PASSWORD),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let session: LauncherSession = serde_json::from_slice(&body).expect("session");
        let token = session.launcher_token.as_str();
        let (status, body) = send(&app, "POST", PLAY_PATH, Some(token), "").await;
        assert_eq!(status, StatusCode::OK);
        let play: PlayReply = serde_json::from_slice(&body).expect("play");
        assert!(crate::keys::is_game_session_key(&play.game_session_key));
        let (status, _) = send(&app, "POST", LOGOUT_PATH, Some(token), "").await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, body) = send(&app, "POST", PLAY_PATH, Some(token), "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(error_code(&body), "no_session");
    }

    #[tokio::test]
    async fn bad_sign_ups_are_refused() {
        let app = app(state(AuthMode::Password));
        register_ok(&app).await;
        let cases = [
            (
                credentials(USERNAME, PASSWORD),
                StatusCode::CONFLICT,
                "username_taken",
            ),
            (
                credentials("a b", PASSWORD),
                StatusCode::BAD_REQUEST,
                "invalid_username",
            ),
            (
                credentials("bob", "short"),
                StatusCode::BAD_REQUEST,
                "invalid_password",
            ),
            (
                "not json".to_owned(),
                StatusCode::BAD_REQUEST,
                "bad_request",
            ),
        ];
        for (body, status, code) in cases {
            let (found, reply) = send(&app, "POST", REGISTER_PATH, None, &body).await;
            assert_eq!((found, error_code(&reply).as_str()), (status, code));
        }
    }

    #[tokio::test]
    async fn closed_registration_and_wrong_mode_are_refused() {
        let mut closed = state(AuthMode::Password);
        let mut config = (*closed.config).clone();
        config.auth.allow_registration = false;
        closed.config = Arc::new(config);
        let (status, body) = send(
            &app(closed),
            "POST",
            REGISTER_PATH,
            None,
            &credentials(USERNAME, PASSWORD),
        )
        .await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::FORBIDDEN, "registration_closed")
        );
        let discord = app(state(AuthMode::Discord));
        let (status, body) = send(
            &discord,
            "POST",
            LOGIN_PATH,
            None,
            &credentials(USERNAME, PASSWORD),
        )
        .await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::NOT_FOUND, "wrong_mode")
        );
        let password = app(state(AuthMode::Password));
        let (status, _) = send(&password, "POST", DISCORD_START_PATH, None, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn failed_logins_are_rate_limited() {
        let app = app(state(AuthMode::Password));
        register_ok(&app).await;
        let limit = valid().auth.login_fail_limit;
        for _ in 0..limit {
            let (status, body) = send(
                &app,
                "POST",
                LOGIN_PATH,
                None,
                &credentials(USERNAME, "wrong-password"),
            )
            .await;
            assert_eq!(
                (status, error_code(&body).as_str()),
                (StatusCode::UNAUTHORIZED, "invalid_credentials")
            );
        }
        let (status, body) = send(
            &app,
            "POST",
            LOGIN_PATH,
            None,
            &credentials(USERNAME, PASSWORD),
        )
        .await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::TOO_MANY_REQUESTS, "rate_limited")
        );
    }

    #[tokio::test]
    async fn parallel_failed_logins_are_rate_limited() {
        let app = app(state(AuthMode::Password));
        register_ok(&app).await;
        let mut logins = tokio::task::JoinSet::new();
        for _ in 0..PARALLEL_LOGINS {
            let app = app.clone();
            logins.spawn(async move {
                let wrong = credentials(USERNAME, "wrong-password");
                send(&app, "POST", LOGIN_PATH, None, &wrong).await.0
            });
        }
        let statuses = logins.join_all().await;
        let checked = statuses
            .iter()
            .filter(|status| **status == StatusCode::UNAUTHORIZED)
            .count();
        let limit = usize::try_from(valid().auth.login_fail_limit).expect("small");
        assert_eq!(checked, limit);
    }

    #[tokio::test]
    async fn an_unlimited_address_has_no_address_count() {
        let register_all = |app: Router| async move {
            let mut statuses = Vec::new();
            for number in 0..=valid().auth.login_fail_limit {
                let body = credentials(&format!("bot{number}"), PASSWORD);
                statuses.push(send(&app, "POST", REGISTER_PATH, None, &body).await.0);
            }
            statuses
        };
        let limited = register_all(app(state(AuthMode::Password))).await;
        assert_eq!(limited.last(), Some(&StatusCode::TOO_MANY_REQUESTS));
        let mut unlimited = state(AuthMode::Password);
        let mut config = (*unlimited.config).clone();
        config.auth.unlimited_addresses = vec![SocketAddr::from(PEER).ip()];
        unlimited.config = Arc::new(config);
        let unlimited = app(unlimited);
        let mut statuses = Vec::new();
        for number in 0..=valid().auth.login_fail_limit {
            // A bot's login for a name that has no account yet fails before its register.
            let body = credentials(&format!("new{number}"), PASSWORD);
            statuses.push(send(&unlimited, "POST", LOGIN_PATH, None, &body).await.0);
        }
        assert!(
            statuses
                .iter()
                .all(|status| *status == StatusCode::UNAUTHORIZED),
            "{statuses:?}"
        );
        let statuses = register_all(unlimited.clone()).await;
        assert!(
            statuses.iter().all(|status| *status == StatusCode::OK),
            "{statuses:?}"
        );
        let wrong = credentials("bot0", "wrong-password");
        for _ in 0..valid().auth.login_fail_limit {
            send(&unlimited, "POST", LOGIN_PATH, None, &wrong).await;
        }
        let (status, _) = send(&unlimited, "POST", LOGIN_PATH, None, &wrong).await;
        assert_eq!(
            status,
            StatusCode::TOO_MANY_REQUESTS,
            "the name's own count"
        );
    }

    #[tokio::test]
    async fn successful_logins_do_not_use_up_the_limit() {
        let app = app(state(AuthMode::Password));
        register_ok(&app).await;
        for _ in 0..=valid().auth.login_fail_limit {
            let (status, _) = send(
                &app,
                "POST",
                LOGIN_PATH,
                None,
                &credentials(USERNAME, PASSWORD),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
    }

    #[tokio::test]
    async fn discord_starts_are_rate_limited() {
        let app = app(state(AuthMode::Discord));
        for _ in 0..valid().auth.login_fail_limit {
            let (status, _) = send(&app, "POST", DISCORD_START_PATH, None, "").await;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, body) = send(&app, "POST", DISCORD_START_PATH, None, "").await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::TOO_MANY_REQUESTS, "rate_limited")
        );
    }

    #[tokio::test]
    async fn unknown_user_and_banned_account_cannot_log_in() {
        let state = state(AuthMode::Password);
        let accounts = state.accounts.clone();
        let app = app(state);
        let (status, _) = send(
            &app,
            "POST",
            LOGIN_PATH,
            None,
            &credentials("nobody", PASSWORD),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let session = register_ok(&app).await;
        let (account, _) = accounts
            .password_login("ada")
            .await
            .expect("store")
            .expect("account");
        accounts.set_banned(account.id, true);
        let (status, body) = send(
            &app,
            "POST",
            LOGIN_PATH,
            None,
            &credentials(USERNAME, PASSWORD),
        )
        .await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::FORBIDDEN, "banned")
        );
        let (status, _) = send(&app, "POST", PLAY_PATH, Some(&session.launcher_token), "").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn play_needs_a_well_formed_token() {
        let app = app(state(AuthMode::Password));
        let (status, _) = send(&app, "POST", PLAY_PATH, None, "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = send(&app, "POST", PLAY_PATH, Some("not-a-token"), "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn discord_login_finishes_through_the_callback() {
        let state = state(AuthMode::Discord);
        let accounts = state.accounts.clone();
        let app = app(state);
        let (status, body) = send(&app, "POST", DISCORD_START_PATH, None, "").await;
        assert_eq!(status, StatusCode::OK);
        let start: DiscordStart = serde_json::from_slice(&body).expect("start");
        assert!(
            start
                .authorize_url
                .contains(&format!("state={}", start.state))
        );
        let poll = serde_json::to_string(&DiscordPoll {
            state: start.state.clone(),
        })
        .expect("poll");
        let (_, body) = send(&app, "POST", DISCORD_POLL_PATH, None, &poll).await;
        assert_eq!(
            serde_json::from_slice::<DiscordPollReply>(&body).expect("pending"),
            DiscordPollReply::Pending
        );
        let callback = format!(
            "{DISCORD_CALLBACK_PATH}?code={GOOD_CODE}&state={}",
            start.state
        );
        let (status, body) = send(&app, "GET", &callback, None, "").await;
        assert_eq!(
            (status, &body[..]),
            (StatusCode::OK, CALLBACK_DONE.as_bytes())
        );
        let (status, body) = send(&app, "GET", &callback, None, "").await;
        assert_eq!(
            (status, &body[..]),
            (StatusCode::NOT_FOUND, CALLBACK_EXPIRED.as_bytes()),
            "a second callback with the same state is refused"
        );
        let (status, body) = send(&app, "POST", DISCORD_POLL_PATH, None, &poll).await;
        assert_eq!(status, StatusCode::OK);
        let DiscordPollReply::Ready(session) = serde_json::from_slice(&body).expect("ready") else {
            panic!("expected a finished login");
        };
        let (status, _) = send(&app, "POST", PLAY_PATH, Some(&session.launcher_token), "").await;
        assert_eq!(status, StatusCode::OK);
        let (stored, email) = accounts
            .discord_profile(FAKE_USER_ID)
            .expect("stored profile");
        assert_eq!(
            (stored.username.as_str(), stored.email_verified),
            (FAKE_USERNAME, true)
        );
        let email = email.expect("sealed email");
        assert_eq!(
            test_keys()
                .open(ContactField::Email, &email.sealed)
                .expect("open"),
            FAKE_EMAIL,
            "the email is stored sealed"
        );
        assert_eq!(email.key, test_keys().email_ban_key(FAKE_EMAIL).key);
        let (status, body) = send(&app, "POST", DISCORD_POLL_PATH, None, &poll).await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::NOT_FOUND, "unknown_login")
        );
    }

    #[tokio::test]
    async fn discord_callback_refuses_bad_codes_and_unknown_states() {
        let state = state(AuthMode::Discord);
        let accounts = state.accounts.clone();
        let app = app(state);
        let (_, body) = send(&app, "POST", DISCORD_START_PATH, None, "").await;
        let start: DiscordStart = serde_json::from_slice(&body).expect("start");
        let bad = format!("{DISCORD_CALLBACK_PATH}?code=bad&state={}", start.state);
        let (status, _) = send(&app, "GET", &bad, None, "").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        let retry = format!(
            "{DISCORD_CALLBACK_PATH}?code={GOOD_CODE}&state={}",
            start.state
        );
        let (status, _) = send(&app, "GET", &retry, None, "").await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "a failed callback uses up its state"
        );
        let unknown = format!("{DISCORD_CALLBACK_PATH}?code={GOOD_CODE}&state=unknown");
        let (status, body) = send(&app, "GET", &unknown, None, "").await;
        assert_eq!(
            (status, &body[..]),
            (StatusCode::NOT_FOUND, CALLBACK_EXPIRED.as_bytes())
        );
        let account = accounts
            .discord_account(
                &nw_db::DiscordProfile {
                    user_id: FAKE_USER_ID.to_owned(),
                    username: FAKE_USERNAME.to_owned(),
                    display_name: "Nelly".to_owned(),
                    email: None,
                    email_verified: false,
                    guild_role_ids: Vec::new(),
                },
                None,
            )
            .await
            .expect("account");
        accounts.set_banned(account.id, true);
        // The failed callback above used up its state, so the banned login starts again.
        let (_, body) = send(&app, "POST", DISCORD_START_PATH, None, "").await;
        let again: DiscordStart = serde_json::from_slice(&body).expect("start again");
        let banned = format!(
            "{DISCORD_CALLBACK_PATH}?code={GOOD_CODE}&state={}",
            again.state
        );
        let (status, _) = send(&app, "GET", &banned, None, "").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    /// A Discord mode state whose `[discord]` is changed by `change`.
    fn discord_state(change: impl FnOnce(&mut DiscordConfig)) -> TestState {
        let mut state = state(AuthMode::Discord);
        let mut config = (*state.config).clone();
        change(&mut config.discord);
        state.config = Arc::new(config);
        state
    }

    /// Starts a Discord login and calls back with the good code; returns the start, the
    /// callback status and the callback page.
    async fn callback_login(app: &Router) -> (DiscordStart, StatusCode, Vec<u8>) {
        let (_, body) = send(app, "POST", DISCORD_START_PATH, None, "").await;
        let start: DiscordStart = serde_json::from_slice(&body).expect("start");
        let callback = format!(
            "{DISCORD_CALLBACK_PATH}?code={GOOD_CODE}&state={}",
            start.state
        );
        let (status, body) = send(app, "GET", &callback, None, "").await;
        (start, status, body.to_vec())
    }

    /// Logs in through the callback with a server that `guild_id` names; returns the callback
    /// status and page.
    async fn guild_login(guild_id: &str) -> (StatusCode, Vec<u8>, MemoryAccounts) {
        let state = discord_state(|discord| discord.guild_id = guild_id.to_owned());
        let accounts = state.accounts.clone();
        let (start, status, body) = callback_login(&app(state)).await;
        assert!(start.authorize_url.contains("guilds.members.read"));
        (status, body, accounts)
    }

    #[tokio::test]
    async fn a_required_discord_server_refuses_users_outside_it() {
        let (status, body, accounts) = guild_login("999").await;
        assert_eq!(
            (status, &body[..]),
            (StatusCode::FORBIDDEN, CALLBACK_NOT_MEMBER.as_bytes())
        );
        assert_eq!(
            accounts.discord_profile(FAKE_USER_ID),
            None,
            "no account for a user outside the server"
        );
        let (status, body, accounts) = guild_login(FAKE_GUILD_ID).await;
        assert_eq!(
            (status, &body[..]),
            (StatusCode::OK, CALLBACK_DONE.as_bytes())
        );
        assert!(accounts.discord_profile(FAKE_USER_ID).is_some());
    }

    #[tokio::test]
    async fn an_allow_list_refuses_other_discord_users_at_login_and_at_play() {
        let allow_only = |user_id: &str| {
            let user_id = user_id.to_owned();
            move |discord: &mut DiscordConfig| {
                discord.allow_list = true;
                discord.allowed_user_ids = vec![user_id];
            }
        };
        let listed = discord_state(allow_only(FAKE_USER_ID));
        let accounts = listed.accounts.clone();
        let unlisted = TestState {
            config: discord_state(allow_only(OTHER_DISCORD_USER_ID)).config,
            ..listed.clone()
        };
        let unlisted_app = app(unlisted);
        let (_, status, body) = callback_login(&unlisted_app).await;
        assert_eq!(
            (status, &body[..]),
            (StatusCode::FORBIDDEN, CALLBACK_NOT_ALLOWED.as_bytes())
        );
        assert_eq!(
            accounts.discord_profile(FAKE_USER_ID),
            None,
            "no account for a user off the list"
        );
        let listed_app = app(listed);
        let (start, status, body) = callback_login(&listed_app).await;
        assert_eq!(
            (status, &body[..]),
            (StatusCode::OK, CALLBACK_DONE.as_bytes())
        );
        let poll = serde_json::to_string(&DiscordPoll { state: start.state }).expect("poll");
        let (_, body) = send(&listed_app, "POST", DISCORD_POLL_PATH, None, &poll).await;
        let DiscordPollReply::Ready(session) = serde_json::from_slice(&body).expect("ready") else {
            panic!("expected a finished login");
        };
        let token = session.launcher_token.as_str();
        let (status, _) = send(&listed_app, "POST", PLAY_PATH, Some(token), "").await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = send(&unlisted_app, "POST", PLAY_PATH, Some(token), "").await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::FORBIDDEN, "not_allowed"),
            "a user taken off the list cannot play on its older session"
        );
    }

    #[tokio::test]
    async fn an_allowed_server_role_lets_its_holder_log_in_and_play() {
        /// A role [`FAKE_USER_ID`] does not hold.
        const OTHER_ROLE_ID: &str = "1000000000000000004";
        let allow_role = |role_id: &str| {
            let role_id = role_id.to_owned();
            move |discord: &mut DiscordConfig| {
                discord.guild_id = FAKE_GUILD_ID.to_owned();
                discord.allow_list = true;
                discord.allowed_user_ids = vec![OTHER_DISCORD_USER_ID.to_owned()];
                discord.allowed_role_ids = vec![role_id];
            }
        };
        let by_role = discord_state(allow_role(FAKE_ROLE_ID));
        let accounts = by_role.accounts.clone();
        let other_role = TestState {
            config: discord_state(allow_role(OTHER_ROLE_ID)).config,
            ..by_role.clone()
        };
        let other_role_app = app(other_role);
        let (_, status, body) = callback_login(&other_role_app).await;
        assert_eq!(
            (status, &body[..]),
            (StatusCode::FORBIDDEN, CALLBACK_NOT_ALLOWED.as_bytes()),
            "neither the user nor its role is allowed"
        );
        let by_role_app = app(by_role);
        let (start, status, body) = callback_login(&by_role_app).await;
        assert_eq!(
            (status, &body[..]),
            (StatusCode::OK, CALLBACK_DONE.as_bytes())
        );
        assert_eq!(
            accounts
                .discord_profile(FAKE_USER_ID)
                .map(|(profile, _)| profile.guild_role_ids),
            Some(vec![FAKE_ROLE_ID.to_owned()]),
            "the login stores the server roles"
        );
        let poll = serde_json::to_string(&DiscordPoll { state: start.state }).expect("poll");
        let (_, body) = send(&by_role_app, "POST", DISCORD_POLL_PATH, None, &poll).await;
        let DiscordPollReply::Ready(session) = serde_json::from_slice(&body).expect("ready") else {
            panic!("expected a finished login");
        };
        let token = session.launcher_token.as_str();
        let (status, _) = send(&by_role_app, "POST", PLAY_PATH, Some(token), "").await;
        assert_eq!(status, StatusCode::OK, "the stored role lets it play");
        let (status, body) = send(&other_role_app, "POST", PLAY_PATH, Some(token), "").await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::FORBIDDEN, "not_allowed"),
            "a role taken off the list cannot play on the older session"
        );
    }

    /// The address of [`PEER`].
    fn peer_ip() -> IpAddr {
        SocketAddr::from(PEER).ip()
    }

    #[tokio::test]
    async fn a_banned_address_refuses_sign_up_login_discord_start_and_play() {
        let state = state(AuthMode::Password);
        let accounts = state.accounts.clone();
        let site = app(state);
        let session = register_ok(&site).await;
        let (account, _) = accounts
            .password_login("ada")
            .await
            .expect("store")
            .expect("account");
        let stored = accounts.login_address(account.id).expect("address");
        assert_eq!(
            test_keys()
                .open(ContactField::Address, &stored.sealed)
                .expect("open"),
            peer_ip().to_string(),
            "the login address is stored sealed"
        );
        accounts.ban_login(test_keys().address_ban_key(peer_ip()));
        let (status, body) = send(
            &site,
            "POST",
            LOGIN_PATH,
            None,
            &credentials(USERNAME, PASSWORD),
        )
        .await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::FORBIDDEN, "banned")
        );
        let (status, body) = send(
            &site,
            "POST",
            REGISTER_PATH,
            None,
            &credentials("bob", PASSWORD),
        )
        .await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::FORBIDDEN, "banned")
        );
        assert_eq!(
            accounts.password_login("bob").await.expect("store"),
            None,
            "no account is made"
        );
        let (status, body) =
            send(&site, "POST", PLAY_PATH, Some(&session.launcher_token), "").await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::FORBIDDEN, "banned"),
            "an older session cannot play from the banned address"
        );
        let discord_state = state_with(AuthMode::Discord, |_| {});
        discord_state
            .accounts
            .ban_login(test_keys().address_ban_key(peer_ip()));
        let (status, body) = send(&app(discord_state), "POST", DISCORD_START_PATH, None, "").await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::FORBIDDEN, "banned")
        );
    }

    #[tokio::test]
    async fn a_banned_email_or_discord_user_cannot_log_in_or_make_an_account() {
        for ban in [
            test_keys().email_ban_key(" NELLY@example.org "),
            crate::contact_keys::discord_ban_key(FAKE_USER_ID),
        ] {
            let state = state(AuthMode::Discord);
            let accounts = state.accounts.clone();
            accounts.ban_login(ban.clone());
            let (_, status, body) = callback_login(&app(state)).await;
            assert_eq!(
                (status, &body[..]),
                (StatusCode::FORBIDDEN, CALLBACK_BANNED.as_bytes()),
                "{:?}",
                ban.kind
            );
            assert_eq!(
                accounts.discord_profile(FAKE_USER_ID),
                None,
                "no account for a banned {:?}",
                ban.kind
            );
        }
        let state = state(AuthMode::Discord);
        let accounts = state.accounts.clone();
        let app = app(state);
        let session = discord_session(&app).await;
        accounts.ban_login(test_keys().email_ban_key(FAKE_EMAIL));
        let (status, body) = send(&app, "POST", PLAY_PATH, Some(&session.launcher_token), "").await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::FORBIDDEN, "banned"),
            "a ban of the stored email ends the older session"
        );
    }

    /// A state of `mode` whose `[auth]` is changed by `change`.
    fn state_with(mode: AuthMode, change: impl FnOnce(&mut AuthConfig)) -> TestState {
        let mut state = state(mode);
        let mut config = (*state.config).clone();
        change(&mut config.auth);
        state.config = Arc::new(config);
        state
    }

    /// Logs in with Discord through the callback and the poll.
    async fn discord_session(app: &Router) -> LauncherSession {
        let (start, status, _) = callback_login(app).await;
        assert_eq!(status, StatusCode::OK);
        let poll = serde_json::to_string(&DiscordPoll { state: start.state }).expect("poll");
        let (_, body) = send(app, "POST", DISCORD_POLL_PATH, None, &poll).await;
        let DiscordPollReply::Ready(session) = serde_json::from_slice(&body).expect("ready") else {
            panic!("expected a finished login");
        };
        session
    }

    /// The code of `secret` (base32) at the time step `offset` steps from now.
    fn code_of(secret: &str, offset: i64) -> String {
        let secret = BASE32_NOPAD.decode(secret.as_bytes()).expect("base32");
        let step = crate::totp::totp_step(unix_seconds()) + offset;
        let digits = crate::totp::TOTP_DIGITS;
        let value =
            crate::totp::hotp(&secret, u64::try_from(step).expect("step"), digits).expect("hotp");
        format!("{value:0width$}", width = digits as usize)
    }

    async fn post_json<T: serde::Serialize>(
        app: &Router,
        path: &str,
        token: &str,
        body: &T,
    ) -> (StatusCode, Bytes) {
        let body = serde_json::to_string(body).expect("json");
        send(app, "POST", path, Some(token), &body).await
    }

    fn code(text: &str) -> TotpCode {
        TotpCode {
            code: text.to_owned(),
        }
    }

    /// Turns the authenticator on for the session `token`; returns the secret and the
    /// recovery codes.
    async fn turn_totp_on(app: &Router, token: &str) -> (String, Vec<String>) {
        let (status, body) = send(app, "POST", TOTP_BEGIN_PATH, Some(token), "").await;
        assert_eq!(status, StatusCode::OK);
        let setup: TotpSetup = serde_json::from_slice(&body).expect("setup");
        assert!(
            setup
                .otpauth_uri
                .starts_with("otpauth://totp/Test%20server:")
        );
        assert!(
            setup
                .otpauth_uri
                .contains(&format!("secret={}", setup.secret))
        );
        let (status, body) = post_json(app, TOTP_CONFIRM_PATH, token, &code("000000x")).await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::UNAUTHORIZED, "totp_wrong")
        );
        let (status, body) = post_json(
            app,
            TOTP_CONFIRM_PATH,
            token,
            &code(&code_of(&setup.secret, 0)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let codes: RecoveryCodes = serde_json::from_slice(&body).expect("codes");
        (setup.secret, codes.codes)
    }

    #[tokio::test]
    async fn the_authenticator_routes_answer_totp_off_while_the_switch_is_off() {
        let app = app(state(AuthMode::Password));
        let session = register_ok(&app).await;
        let token = session.launcher_token.as_str();
        for (method, path) in [
            ("GET", TOTP_PATH),
            ("POST", TOTP_BEGIN_PATH),
            ("POST", TOTP_CONFIRM_PATH),
            ("POST", TOTP_OFF_PATH),
        ] {
            let (status, body) = send(&app, method, path, Some(token), "").await;
            assert_eq!(
                (status, error_code(&body).as_str()),
                (StatusCode::NOT_FOUND, "totp_off"),
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn a_password_login_with_the_authenticator_on_needs_a_code_and_each_code_works_once() {
        let state = state_with(AuthMode::Password, |auth| auth.totp_enabled = true);
        let app = app(state);
        let session = register_ok(&app).await;
        let token = session.launcher_token.as_str();
        let (_, body) = send(&app, "GET", TOTP_PATH, Some(token), "").await;
        assert_eq!(
            serde_json::from_slice::<TotpStatus>(&body).expect("status"),
            TotpStatus {
                active: false,
                recovery_codes_left: 0,
            }
        );
        let (status, body) = post_json(&app, TOTP_CONFIRM_PATH, token, &code("123456")).await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::CONFLICT, "totp_not_started")
        );
        let (secret, recovery) = turn_totp_on(&app, token).await;
        assert_eq!(recovery.len(), crate::totp::RECOVERY_CODE_COUNT);
        let (status, body) = send(&app, "POST", TOTP_BEGIN_PATH, Some(token), "").await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::CONFLICT, "totp_active")
        );
        let (_, body) = send(&app, "GET", TOTP_PATH, Some(token), "").await;
        assert_eq!(
            serde_json::from_slice::<TotpStatus>(&body).expect("status"),
            TotpStatus {
                active: true,
                recovery_codes_left: u32::try_from(crate::totp::RECOVERY_CODE_COUNT)
                    .expect("count"),
            }
        );
        let login = async |code: Option<&str>| {
            let body = credentials_with_code(USERNAME, PASSWORD, code);
            let (status, reply) = send(&app, "POST", LOGIN_PATH, None, &body).await;
            let code = if status == StatusCode::OK {
                String::new()
            } else {
                error_code(&reply)
            };
            (status, code)
        };
        assert_eq!(
            login(None).await,
            (StatusCode::UNAUTHORIZED, "totp_required".to_owned())
        );
        assert_eq!(
            login(Some(&code_of(&secret, 0))).await,
            (StatusCode::UNAUTHORIZED, "totp_wrong".to_owned()),
            "the confirm used this step"
        );
        let next = code_of(&secret, 1);
        assert_eq!(login(Some(&next)).await, (StatusCode::OK, String::new()));
        assert_eq!(
            login(Some(&next)).await,
            (StatusCode::UNAUTHORIZED, "totp_wrong".to_owned()),
            "a code works once"
        );
        assert_eq!(
            login(Some(&recovery[0].to_lowercase())).await,
            (StatusCode::OK, String::new())
        );
        assert_eq!(
            login(Some(&recovery[0])).await,
            (StatusCode::UNAUTHORIZED, "totp_wrong".to_owned()),
            "a recovery code works once"
        );
        let (status, _) = post_json(&app, TOTP_OFF_PATH, token, &code(&recovery[1])).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(login(None).await, (StatusCode::OK, String::new()));
    }

    #[tokio::test]
    async fn wrong_authenticator_codes_are_rate_limited() {
        let state = state_with(AuthMode::Password, |auth| auth.totp_enabled = true);
        let app = app(state);
        let session = register_ok(&app).await;
        let (secret, _) = turn_totp_on(&app, &session.launcher_token).await;
        // The setup counted one wrong code already.
        const WRONG_SETUP_CODES: u32 = 1;
        for _ in WRONG_SETUP_CODES..valid().auth.login_fail_limit {
            let body = credentials_with_code(USERNAME, PASSWORD, Some("ZZZZ"));
            let (status, _) = send(&app, "POST", LOGIN_PATH, None, &body).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let body = credentials_with_code(USERNAME, PASSWORD, Some(&code_of(&secret, 1)));
        let (status, reply) = send(&app, "POST", LOGIN_PATH, None, &body).await;
        assert_eq!(
            (status, error_code(&reply).as_str()),
            (StatusCode::TOO_MANY_REQUESTS, "rate_limited")
        );
    }

    #[tokio::test]
    async fn a_discord_login_with_the_authenticator_on_waits_for_the_code() {
        let state = state_with(AuthMode::Discord, |auth| auth.totp_enabled = true);
        let app = app(state);
        let first = discord_session(&app).await;
        let (secret, _) = turn_totp_on(&app, &first.launcher_token).await;
        let (start, status, _) = callback_login(&app).await;
        assert_eq!(status, StatusCode::OK);
        let poll = serde_json::to_string(&DiscordPoll {
            state: start.state.clone(),
        })
        .expect("poll");
        for _ in 0..2 {
            let (_, body) = send(&app, "POST", DISCORD_POLL_PATH, None, &poll).await;
            assert_eq!(
                serde_json::from_slice::<DiscordPollReply>(&body).expect("reply"),
                DiscordPollReply::CodeNeeded
            );
        }
        let attempt = |code: String| DiscordCode {
            state: start.state.clone(),
            code,
        };
        let wrong = serde_json::to_string(&attempt("000000".to_owned())).expect("json");
        let (status, body) = send(&app, "POST", DISCORD_CODE_PATH, None, &wrong).await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::UNAUTHORIZED, "totp_wrong")
        );
        let good = serde_json::to_string(&attempt(code_of(&secret, 1))).expect("json");
        let (status, body) = send(&app, "POST", DISCORD_CODE_PATH, None, &good).await;
        assert_eq!(status, StatusCode::OK);
        let session: LauncherSession = serde_json::from_slice(&body).expect("session");
        let (status, _) = send(&app, "POST", PLAY_PATH, Some(&session.launcher_token), "").await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = send(&app, "POST", DISCORD_CODE_PATH, None, &good).await;
        assert_eq!(
            (status, error_code(&body).as_str()),
            (StatusCode::NOT_FOUND, "unknown_login"),
            "the attempt ended"
        );
    }
}
