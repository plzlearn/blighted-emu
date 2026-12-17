// SPDX-License-Identifier: AGPL-3.0-or-later
//! `serve`: reads the configuration, opens the panel schema of the global database, starts the
//! console and serves the panel until Ctrl-C or SIGTERM. `create_user`: makes a panel user from
//! the command line (the first owner).

use std::io::BufRead;
use std::path::Path;
use std::time::Duration;

use nw_common::logging::{LoggingError, init_logging};
use nw_db::NewPanelUser;
use nw_login::password::PasswordHasher;
use tokio::sync::watch;
use uuid::Uuid;

use crate::auth::store::{Store, StoreError};
use crate::auth::{CredentialError, PanelUser, Role, check_password, check_username};
use crate::bots::BotPage;
use crate::chat::{Chat, ChatStore};
use crate::config::{PanelConfig, PanelConfigError, PlayersConfig, load_panel_config};
use crate::console::Console;
use crate::items::Items;
use crate::perf::Perf;
use crate::players::Players;
use crate::server::{AppState, router};

/// Password hashes at a time.
const PARALLEL_HASHES: usize = 2;
/// How often expired sessions are removed.
const SWEEP_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// The panel failed.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// The configuration cannot be used.
    #[error(transparent)]
    Config(#[from] PanelConfigError),
    /// Logging cannot start.
    #[error(transparent)]
    Logging(#[from] LoggingError),
    /// The variable with the database password is not set.
    #[error("the variable {0} with a database password is not set")]
    MissingSecret(String),
    /// The database cannot be reached or migrated.
    #[error("global database: {0}")]
    Database(#[source] nw_db::DbError),
    /// A database of the Players page cannot be opened.
    #[error("players database: {0}")]
    PlayersDatabase(#[source] sqlx::Error),
    /// The store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A name or password breaks the rules.
    #[error(transparent)]
    Credential(#[from] CredentialError),
    /// Hashing failed.
    #[error("password hash: {0}")]
    Hash(#[source] nw_login::password::PasswordError),
    /// The runtime, the listener, the server or stdin failed.
    #[error("i/o: {0}")]
    Io(#[source] std::io::Error),
    /// No panel user has that name.
    #[error("no panel user is named {0}")]
    NoSuchUser(String),
}

async fn open_store(config: &PanelConfig) -> Result<Store, RunError> {
    let password = std::env::var(&config.global_database_password_env)
        .map_err(|_| RunError::MissingSecret(config.global_database_password_env.clone()))?;
    let pool = nw_db::connect_panel(&config.global_database, &password)
        .await
        .map_err(RunError::Database)?;
    Ok(Store::Db(pool))
}

/// The Players page of `players`: the global and world databases, the bus reader and the places.
async fn open_players(
    config: &PanelConfig,
    players: &PlayersConfig,
    closing: watch::Receiver<bool>,
) -> Result<Players, RunError> {
    let secret =
        |name: &String| std::env::var(name).map_err(|_| RunError::MissingSecret(name.clone()));
    let global = nw_db::connect(
        &config.global_database,
        &secret(&config.global_database_password_env)?,
    )
    .await
    .map_err(RunError::PlayersDatabase)?;
    let world = nw_db::connect(
        &players.world_database,
        &secret(&players.world_database_password_env)?,
    )
    .await
    .map_err(RunError::PlayersDatabase)?;
    Ok(Players::start(players, global, world, closing))
}

fn runtime() -> Result<tokio::runtime::Runtime, RunError> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(RunError::Io)
}

/// Serves the panel of `config_path` until stopped.
///
/// # Errors
///
/// [`RunError`] when the configuration, the database or the listener cannot be used.
pub fn serve(config_path: &Path) -> Result<(), RunError> {
    let config = load_panel_config(config_path)?;
    let _log_flush = init_logging(&config.log_filter)?;
    runtime()?.block_on(async {
        let store = open_store(&config).await?;
        let users = store.user_count().await?;
        if users == 0 {
            tracing::warn!(
                "the panel has no users yet: run `np-panel create-user <name> --role owner`"
            );
        }
        let hasher = PasswordHasher::new(PARALLEL_HASHES).map_err(RunError::Hash)?;
        let (close, closing) = watch::channel(false);
        let mut state = AppState::new(store.clone(), hasher, config.hosts())
            .with_secure_cookie(config.secure_cookie)
            .with_require_totp(config.require_totp)
            .with_public_hosts(config.hosts.clone());
        if let Some(console) = &config.console {
            state = state.with_console(
                Console::start(
                    console.logs_dir.clone(),
                    Duration::from_millis(console.sample_interval_ms),
                    closing.clone(),
                )
                .with_edge_config(console.edge_config.clone()),
            );
        }
        if let Some(performance) = &config.performance {
            let perf = Perf::start(performance, state.console.clone(), closing.clone());
            state = state.with_perf(perf);
        }
        if let Some(players_config) = &config.players {
            // This panel's bots are bots on the map and in the lists too.
            let mut players_config = players_config.clone();
            if let Some(bots) = &config.bots {
                for prefix in bots.character_prefixes() {
                    if !players_config.bot_prefixes.contains(&prefix) {
                        players_config.bot_prefixes.push(prefix);
                    }
                }
            }
            let players_config = &players_config;
            let players = open_players(&config, players_config, closing.clone()).await?;
            if let Some(bots) = &config.bots {
                state = state.with_bots(BotPage::new(bots));
            }
            if let (Some(chat), Store::Db(pool)) = (&config.chat, &store) {
                state = state.with_chat(Chat::start(
                    chat,
                    ChatStore::Db(pool.clone()),
                    players_config.nats_url.clone(),
                    players_config.world_id,
                    players.world.clone(),
                    closing.clone(),
                ));
            }
            state = state.with_players(players);
        }
        if let Some(items) = &config.items {
            match Items::start(items) {
                Ok(items) => state = state.with_items(items),
                Err(error) => tracing::warn!(%error, "the Items page is off"),
            }
        }
        if let Some(news) = &config.news {
            state = state.with_news(crate::news::News::new(news));
        }
        tokio::spawn(sweep_sessions(store));
        let listener = tokio::net::TcpListener::bind(config.listen)
            .await
            .map_err(RunError::Io)?;
        tracing::info!(listen = %config.listen, "serving the panel");
        axum::serve(listener, router(state))
            .with_graceful_shutdown(async move {
                if nw_common::shutdown::stop_signal().await.is_err() {
                    std::future::pending::<()>().await;
                }
                // The log streams end on this, so the server can finish.
                let _ = close.send(true);
            })
            .await
            .map_err(RunError::Io)
    })
}

async fn sweep_sessions(store: Store) {
    let mut timer = tokio::time::interval(SWEEP_INTERVAL);
    loop {
        timer.tick().await;
        let now = i64::try_from(nw_common::time::unix_ms()).unwrap_or(i64::MAX);
        if let Err(error) = store.sweep_sessions(now).await {
            tracing::debug!(%error, "expired sessions not removed");
        }
    }
}

/// Makes the panel user `username` with `role`; the password is the first line of `password`.
///
/// # Errors
///
/// [`RunError`] when the name or password breaks the rules, the name is taken, or the database
/// cannot be used.
pub fn create_user(
    config_path: &Path,
    username: &str,
    role: Role,
    password: impl BufRead,
) -> Result<PanelUser, RunError> {
    let config = load_panel_config(config_path)?;
    let mut line = String::new();
    password
        .take(1024)
        .read_line(&mut line)
        .map_err(RunError::Io)?;
    let password = line.trim_end_matches(['\r', '\n']).to_owned();
    check_username(username)?;
    check_password(&password)?;
    runtime()?.block_on(async {
        let store = open_store(&config).await?;
        let hasher = PasswordHasher::new(1).map_err(RunError::Hash)?;
        let hash = hasher.hash(password).await.map_err(RunError::Hash)?;
        let user = store
            .create_user(NewPanelUser {
                id: Uuid::new_v4(),
                username: username.to_owned(),
                password_hash: hash,
                role: role.name().to_owned(),
                created_by: None,
                created_ms: i64::try_from(nw_common::time::unix_ms()).unwrap_or(i64::MAX),
            })
            .await?;
        store
            .audit(
                user.created_ms,
                nw_db::PanelAuditEntry {
                    user: None,
                    username: "command line".to_owned(),
                    action: "user_create".to_owned(),
                    target: user.username.clone(),
                    detail: serde_json::json!({ "role": role.name() }),
                    result: "done".to_owned(),
                },
            )
            .await?;
        Ok(user)
    })
}

/// Removes the authenticator of the panel user `username` (a lost phone): the user sets up a new
/// one at the next login, also over the public address. Ends the user's sessions.
///
/// # Errors
///
/// [`RunError`] when there is no such user or the database cannot be used.
pub fn reset_totp(config_path: &Path, username: &str) -> Result<PanelUser, RunError> {
    let config = load_panel_config(config_path)?;
    runtime()?.block_on(async {
        let store = open_store(&config).await?;
        let Some((user, _)) = store.login(username).await? else {
            return Err(RunError::NoSuchUser(username.to_owned()));
        };
        store.reset_totp(user.id).await?;
        store.close_sessions_of(user.id).await?;
        store
            .audit(
                i64::try_from(nw_common::time::unix_ms()).unwrap_or(i64::MAX),
                nw_db::PanelAuditEntry {
                    user: None,
                    username: "command line".to_owned(),
                    action: "user_change".to_owned(),
                    target: user.username.clone(),
                    detail: serde_json::json!({ "totp_reset": true }),
                    result: "done".to_owned(),
                },
            )
            .await?;
        Ok(user)
    })
}
