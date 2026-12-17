// SPDX-License-Identifier: AGPL-3.0-or-later
//! JSON between the `launcher` and `edge-http` (M2 spec sections 5 and 6). This API is ours, not
//! the game client's, so its keys use snake_case.

use serde::{Deserialize, Serialize};

use crate::aws_mirror::AwsMirror;

/// `GET` server name, login mode and launch arguments.
pub const INFO_PATH: &str = "/launcher/info";
/// `POST` password sign-up.
pub const REGISTER_PATH: &str = "/launcher/register";
/// `POST` password login.
pub const LOGIN_PATH: &str = "/launcher/login";
/// `POST` new game session key.
pub const PLAY_PATH: &str = "/launcher/play";
/// `POST` end the launcher session.
pub const LOGOUT_PATH: &str = "/launcher/logout";
/// `GET` where the launcher reads the server's news ([`NewsSource`]). Old servers answer `404`:
/// then there is no news.
pub const NEWS_SOURCE_PATH: &str = "/launcher/news-source";
/// `GET` the signed client interface bundle (`crates/nw-client-patch`). No bundle: `404`.
pub const CLIENT_PATCH_PATH: &str = "/launcher/client-patch";
/// Largest client interface bundle served and read; the same as `nw_client_patch`'s
/// `MAX_BUNDLE_BYTES`.
pub const MAX_CLIENT_PATCH_BYTES: usize = 8 << 20;
/// `GET` the launcher's own update files under this path: `latest.json` (the Tauri updater
/// manifest) and the signed installers it names. No update folder: `404`.
pub const LAUNCHER_UPDATE_PATH: &str = "/launcher/update";
/// The updater manifest's file name in the update folder.
pub const LAUNCHER_UPDATE_MANIFEST: &str = "latest.json";
/// Largest launcher update file served.
pub const MAX_LAUNCHER_UPDATE_BYTES: u64 = 256 << 20;
/// `GET` the newest Windows launcher installer, the one `latest.json` names: a link to give new
/// players that never goes stale. No update folder or no installer: `404`.
pub const LAUNCHER_DOWNLOAD_PATH: &str = "/launcher/download";
/// The platform of the Windows installer in `latest.json`.
pub const LAUNCHER_WINDOWS_PLATFORM: &str = "windows-x86_64";
/// Where edge-http serves the server's own news folder (`[launcher] news_dir`, written by the
/// server panel), shaped like a community website: `[website] site_url` can name
/// `https://login.<domain>/news`.
pub const NEWS_SITE_PATH: &str = "/news";
/// The launcher news feed in the news folder, and its path after [`NEWS_SITE_PATH`].
pub const NEWS_FEED_FILE: &str = "api/news";
/// The game's message of the day in the news folder, and its path after [`NEWS_SITE_PATH`].
pub const NEWS_MOTD_FILE: &str = "api/game/cms/motd";
/// The folder of the post pictures in the news folder, and its path after [`NEWS_SITE_PATH`].
pub const NEWS_MEDIA_DIR: &str = "media";
/// Largest news feed or message of the day served (the launcher reads at most 1 MiB).
pub const MAX_NEWS_FEED_BYTES: u64 = 1 << 20;
/// Largest post picture served (the launcher reads at most 4 MiB).
pub const MAX_NEWS_PICTURE_BYTES: u64 = 4 << 20;
/// `GET` the seasonal events and whether each is on ([`SeasonalState`]), so the launcher can
/// build or put aside each event's client pak before the game starts.
pub const SEASONAL_PATH: &str = "/launcher/seasonal";
/// `GET` `<this>/<ScheduleId>`: the event's signed recipe (`nw_client_patch::seasonal`). No
/// recipe: `404`.
pub const SEASONAL_RECIPE_PATH: &str = "/launcher/seasonal/recipe";
/// Largest seasonal recipe served and read; the same as `nw_client_patch::seasonal`'s
/// `MAX_RECIPE_BYTES`.
pub const MAX_SEASONAL_RECIPE_BYTES: usize = 32 << 20;
/// `GET <this>/<ScheduleId>/manifest` and `GET <this>/<ScheduleId>/chunk/<id>`: our copy of the
/// older build's Steam manifest and of the content chunks the event's recipe reads, as Steam's
/// servers send them (encrypted with the depot's key, which only Steam gives, to accounts that
/// own the game). For logged-in players, once Steam no longer serves that build.
pub const SEASONAL_STEAM_PATH: &str = "/launcher/seasonal/steam";
/// Largest archived manifest served.
pub const MAX_STEAM_MANIFEST_BYTES: u64 = 64 << 20;
/// Largest archived chunk served.
pub const MAX_STEAM_CHUNK_BYTES: u64 = 8 << 20;
/// `POST` start a Discord login.
pub const DISCORD_START_PATH: &str = "/launcher/discord/start";
/// `POST` ask whether a Discord login finished.
pub const DISCORD_POLL_PATH: &str = "/launcher/discord/poll";
/// `POST` the authenticator code of a Discord login whose poll answered
/// [`DiscordPollReply::CodeNeeded`] ([`DiscordCode`]); the reply is a [`LauncherSession`].
pub const DISCORD_CODE_PATH: &str = "/launcher/discord/code";
/// `GET` the authenticator state of the session's account ([`TotpStatus`]). A server with the
/// authenticator off answers `404` with the code `totp_off`; an older server `404` too.
pub const TOTP_PATH: &str = "/launcher/totp";
/// `POST` a new authenticator secret for the session's account ([`TotpSetup`]).
pub const TOTP_BEGIN_PATH: &str = "/launcher/totp/begin";
/// `POST` the first code of the new secret ([`TotpCode`]); turns the authenticator on and
/// answers the recovery codes, once ([`RecoveryCodes`]).
pub const TOTP_CONFIRM_PATH: &str = "/launcher/totp/confirm";
/// `POST` a code or a recovery code ([`TotpCode`]); turns the authenticator off.
pub const TOTP_OFF_PATH: &str = "/launcher/totp/off";
/// Error code of a login that needs the authenticator code.
pub const TOTP_REQUIRED_CODE: &str = "totp_required";
/// Error code of a wrong or used authenticator code or recovery code.
pub const TOTP_WRONG_CODE: &str = "totp_wrong";
/// Error code of a server with the authenticator off.
pub const TOTP_OFF_CODE: &str = "totp_off";

/// Discord login page. The server builds its login links on it; the launcher opens only links
/// to this page.
pub const DISCORD_AUTHORIZE_URL: &str = "https://discord.com/oauth2/authorize";

/// Placeholder in [`LauncherInfo::launch_arguments`] that the launcher replaces with the game
/// session key.
pub const SESSION_PLACEHOLDER: &str = "{session}";

/// Domains that a community server, and the launcher, must never use (M2 spec section 3.4). A
/// host equal to one of these or ending in `.<domain>` is refused.
pub const FORBIDDEN_DOMAINS: [&str; 5] = [
    "amazon.com",
    "amazonaws.com",
    "amazongames.com",
    "cloudfront.net",
    "a2z.com",
];

/// True when `host` is a forbidden domain or a sub-domain of one.
pub fn is_forbidden_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    FORBIDDEN_DOMAINS
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
}

/// How players log in on a server. One mode per server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// Username and password, made in the launcher.
    Password,
    /// Discord login in the browser.
    Discord,
}

/// Reply of `GET /launcher/info`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LauncherInfo {
    /// Name shown in the launcher.
    pub server_name: String,
    /// Login mode of this server.
    pub auth_mode: AuthMode,
    /// Whether password sign-up is open.
    pub allow_registration: bool,
    /// Game launch arguments; [`SESSION_PLACEHOLDER`] stands for the game session key.
    pub launch_arguments: Vec<String>,
    /// The Amazon names this server answers for the game process, with its certificate.
    pub aws_mirror: AwsMirror,
}

/// Body of `POST /launcher/register` and `POST /launcher/login`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordCredentials {
    /// Username as typed; the server stores it in lower case.
    pub username: String,
    /// Password.
    pub password: String,
    /// The authenticator code or a recovery code, for an account with the authenticator on.
    /// Sent only when the player typed one, so older servers take the body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub totp_code: Option<String>,
}

/// Reply of a successful login: a launcher session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LauncherSession {
    /// Bearer token for later launcher calls.
    pub launcher_token: String,
    /// Expiry, Unix seconds.
    pub expires_at: i64,
}

/// Reply of `POST /launcher/play`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayReply {
    /// One game session key for one client start.
    pub game_session_key: String,
}

/// Reply of `GET /launcher/seasonal`: the events the server sets, in id order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeasonalState {
    /// One entry per event of `[seasonal_events]`.
    pub events: Vec<SeasonalEventState>,
}

/// One seasonal event as the launcher sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeasonalEventState {
    /// The schedule id (`EventWinter`).
    pub schedule: String,
    /// Whether the event runs now: the client needs its pak.
    pub open: bool,
    /// Whether it is turned on (it may start later).
    pub enabled: bool,
    /// Its window, UTC `YYYY-MM-DDTHH:MM:SS`, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// The end of its window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// Its recipe ([`SEASONAL_RECIPE_PATH`]), when the event has a client pak.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<SeasonalRecipeInfo>,
    /// Whether the server keeps a copy of the older build's chunks ([`SEASONAL_STEAM_PATH`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub steam_archive: bool,
}

/// Which recipe the server has for an event, so the launcher fetches it only when it changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeasonalRecipeInfo {
    /// SHA-256 of the recipe file, lower-case hex.
    pub sha256: String,
    /// Its size in bytes.
    pub bytes: u64,
}

/// Reply of `POST /launcher/discord/start`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscordStart {
    /// Discord login page to open in the browser.
    pub authorize_url: String,
    /// Login attempt id for [`DiscordPoll`].
    pub state: String,
}

/// Body of `POST /launcher/discord/poll`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscordPoll {
    /// Login attempt id from [`DiscordStart`].
    pub state: String,
}

/// Reply of `POST /launcher/discord/poll`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum DiscordPollReply {
    /// The player has not finished the Discord login yet.
    Pending,
    /// Login finished.
    Ready(LauncherSession),
    /// Discord login finished; the account needs its authenticator code ([`DISCORD_CODE_PATH`]).
    CodeNeeded,
}

/// Body of `POST /launcher/discord/code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscordCode {
    /// Login attempt id from [`DiscordStart`].
    pub state: String,
    /// The authenticator code or a recovery code.
    pub code: String,
}

/// Reply of `GET /launcher/totp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TotpStatus {
    /// Logins of the account need an authenticator code.
    pub active: bool,
    /// Recovery codes that were not used.
    pub recovery_codes_left: u32,
}

/// Reply of `POST /launcher/totp/begin`: the new secret, for the authenticator app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TotpSetup {
    /// The secret as base32, to type into the app.
    pub secret: String,
    /// The `otpauth://totp/...` link of the secret.
    pub otpauth_uri: String,
}

/// Body of `POST /launcher/totp/confirm` and `POST /launcher/totp/off`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TotpCode {
    /// The authenticator code; for `off` a recovery code works too.
    pub code: String,
}

/// Reply of `POST /launcher/totp/confirm`: the recovery codes, shown once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryCodes {
    /// Each works once in place of an authenticator code.
    pub codes: Vec<String>,
}

/// Reply of `GET /launcher/news-source`: the site feed the launcher reads its news from. It is a
/// path of its own, so [`LauncherInfo`] stays the same for older launchers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewsSource {
    /// The feed (`https://<site>/api/news?target=launcher`); `None` when the server has no site.
    pub news_url: Option<String>,
}

/// Error body of every `edge-http` route that has no client-defined error shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorBody {
    /// Stable snake_case error code.
    pub code: String,
    /// Text for people.
    pub message: String,
}

#[cfg(test)]
mod tests {
    use crate::aws_mirror::CLIENT_PING_PORT;

    use super::*;

    const TOKEN: &str = "launcher-token";
    const EXPIRES_AT: i64 = 1_760_400_000;

    fn keys(value: &serde_json::Value) -> Vec<&str> {
        let mut keys: Vec<&str> = value
            .as_object()
            .expect("json object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        keys
    }

    fn json<T: Serialize>(value: &T) -> serde_json::Value {
        serde_json::to_value(value).expect("serialize")
    }

    #[test]
    fn forbidden_hosts_are_detected() {
        assert!(is_forbidden_host("cloudfront.net"));
        assert!(is_forbidden_host("d2c74t4zimux3r.CloudFront.net."));
        assert!(is_forbidden_host("client.amazongames.com"));
        assert!(!is_forbidden_host("notcloudfront.net"));
        assert!(!is_forbidden_host("example.org"));
    }

    #[test]
    fn news_source_has_the_documented_keys() {
        let source = NewsSource {
            news_url: Some("https://example.org/api/news?target=launcher".to_owned()),
        };
        assert_eq!(keys(&json(&source)), ["news_url"]);
        let none: NewsSource = serde_json::from_str(r#"{"news_url":null}"#).expect("none");
        assert_eq!(none.news_url, None);
    }

    #[test]
    fn info_has_the_documented_keys() {
        let info = LauncherInfo {
            server_name: "Test".to_owned(),
            auth_mode: AuthMode::Discord,
            allow_registration: false,
            launch_arguments: vec![
                "-LoginChannelOverride".to_owned(),
                SESSION_PLACEHOLDER.to_owned(),
            ],
            aws_mirror: AwsMirror {
                hosts: vec!["ags-javelin-remote-config.s3.amazonaws.com".to_owned()],
                certificate_pem: "-----BEGIN CERTIFICATE-----".to_owned(),
                ping_port: CLIENT_PING_PORT,
            },
        };
        let value = json(&info);
        assert_eq!(
            keys(&value),
            [
                "allow_registration",
                "auth_mode",
                "aws_mirror",
                "launch_arguments",
                "server_name"
            ]
        );
        assert_eq!(
            keys(&value["aws_mirror"]),
            ["certificate_pem", "hosts", "ping_port"]
        );
        assert_eq!(value["auth_mode"], "discord");
        assert_eq!(
            serde_json::from_value::<LauncherInfo>(value).expect("parse"),
            info
        );
    }

    #[test]
    fn poll_reply_is_tagged_by_status() {
        let ready = DiscordPollReply::Ready(LauncherSession {
            launcher_token: TOKEN.to_owned(),
            expires_at: EXPIRES_AT,
        });
        let value = json(&ready);
        assert_eq!(keys(&value), ["expires_at", "launcher_token", "status"]);
        assert_eq!(value["status"], "ready");
        assert_eq!(
            json(&DiscordPollReply::Pending),
            serde_json::json!({"status": "pending"})
        );
        assert_eq!(
            json(&DiscordPollReply::CodeNeeded),
            serde_json::json!({"status": "code_needed"})
        );
        assert_eq!(
            serde_json::from_value::<DiscordPollReply>(value).expect("parse"),
            ready
        );
    }

    #[test]
    fn unknown_keys_are_refused() {
        let text = r#"{"username":"ada","password":"secret-1","extra":1}"#;
        assert!(serde_json::from_str::<PasswordCredentials>(text).is_err());
    }

    #[test]
    fn credentials_carry_a_code_only_when_one_was_typed() {
        let mut credentials = PasswordCredentials {
            username: "ada".to_owned(),
            password: "secret-1".to_owned(),
            totp_code: None,
        };
        assert_eq!(keys(&json(&credentials)), ["password", "username"]);
        let old: PasswordCredentials =
            serde_json::from_str(r#"{"username":"ada","password":"secret-1"}"#).expect("old");
        assert_eq!(old, credentials);
        credentials.totp_code = Some("123456".to_owned());
        assert_eq!(
            keys(&json(&credentials)),
            ["password", "totp_code", "username"]
        );
    }

    #[test]
    fn authenticator_bodies_have_the_documented_keys() {
        let status = TotpStatus {
            active: true,
            recovery_codes_left: 9,
        };
        assert_eq!(keys(&json(&status)), ["active", "recovery_codes_left"]);
        let setup = TotpSetup {
            secret: "GEZDGNBV".to_owned(),
            otpauth_uri: "otpauth://totp/x".to_owned(),
        };
        assert_eq!(keys(&json(&setup)), ["otpauth_uri", "secret"]);
        let code = TotpCode {
            code: "123456".to_owned(),
        };
        assert_eq!(keys(&json(&code)), ["code"]);
        let codes = RecoveryCodes {
            codes: vec!["AAAA-BBBB-CCCC-DDDD".to_owned()],
        };
        assert_eq!(keys(&json(&codes)), ["codes"]);
        let discord = DiscordCode {
            state: "state".to_owned(),
            code: "123456".to_owned(),
        };
        assert_eq!(keys(&json(&discord)), ["code", "state"]);
    }

    #[test]
    fn error_body_round_trip() {
        let error = ErrorBody {
            code: "bad_session".to_owned(),
            message: "log in again".to_owned(),
        };
        assert_eq!(keys(&json(&error)), ["code", "message"]);
        assert_eq!(
            serde_json::from_value::<ErrorBody>(json(&error)).expect("parse"),
            error
        );
    }
}
