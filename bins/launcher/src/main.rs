// SPDX-License-Identifier: GPL-3.0-or-later
//! `ProjectNPLauncher`: the player launcher window.

// A window program on Windows: no console window opens beside the launcher.
#![windows_subsystem = "windows"]

use std::fmt::Display;
use std::process::ExitCode;

use launcher::commands::{self, AppState};
use launcher::install_crypto_provider;
use launcher::news::{NewsCache, NewsState};
use launcher::server::{first_start_server, server_override};
use launcher::session::Session;
use launcher::settings::{Settings, default_settings_path};
use launcher::steam;
use launcher::updates::{self, UpdateState};

/// Title of the error box. The window title is in `tauri.conf.json`.
const APP_NAME: &str = "Project NP";

fn main() -> ExitCode {
    install_crypto_provider();
    let path = match default_settings_path() {
        Ok(path) => path,
        Err(error) => {
            report_start_error(&error);
            return ExitCode::FAILURE;
        }
    };
    // A settings file that cannot be read stops the start, so it is never overwritten.
    let mut settings = match Settings::load(&path) {
        Ok(settings) => settings,
        Err(error) => {
            report_start_error(&error);
            return ExitCode::FAILURE;
        }
    };
    let lookup = |name: &str| std::env::var(name).ok();
    settings.options.fill_from_env(lookup);
    let found = steam::scan(lookup);
    settings.options.fill_from_scan(&found);
    let first_start = settings.profiles.is_empty();
    let mut session = Session::new(path, settings, found);
    // Debug builds only: a developer's test world named by PROJECTNP_SERVER. Otherwise a launcher
    // with no saved server yet connects to the community server it ships with.
    if let Some(server) = server_override(lookup) {
        session = session.with_server(server);
    } else if let Some(server) = first_start_server(first_start) {
        session = session.with_server(server.to_owned());
    }
    let news = NewsState::open(NewsCache::new(session.settings_dir()));
    // The updater plugin reads the `plugins.updater` block of `tauri.conf.json` (our endpoint and
    // key). Debug builds do not check for updates (`updates::UPDATES_ENABLED`).
    let builder = tauri::Builder::default();
    let builder = if updates::UPDATES_ENABLED {
        builder.plugin(tauri_plugin_updater::Builder::new().build())
    } else {
        builder
    };
    let result = builder
        .manage(AppState::new(session, news))
        .manage(UpdateState::default())
        .invoke_handler(tauri::generate_handler![
            commands::view,
            commands::connect,
            commands::rename_server,
            commands::remove_server,
            commands::log_in,
            commands::discord_log_in,
            commands::discord_code,
            commands::authenticator_status,
            commands::authenticator_begin,
            commands::authenticator_confirm,
            commands::authenticator_off,
            commands::play,
            commands::log_out,
            commands::set_options,
            commands::find_paths,
            commands::set_theme,
            commands::open_link,
            commands::news_view,
            commands::news_picture,
            commands::update_view,
            commands::install_update,
            commands::seasonal_view,
            commands::seasonal_check,
            commands::seasonal_get_files,
            commands::seasonal_stop,
            commands::seasonal_skip,
            commands::seasonal_remove_download,
            commands::seasonal_forget_steam,
        ])
        .setup(|app| {
            commands::start(app.handle());
            updates::start_check(app.handle().clone());
            Ok(())
        })
        .run(tauri::generate_context!());
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report_start_error(&error);
            ExitCode::FAILURE
        }
    }
}

/// Shows an error that stops the launcher before or while its window opens: a message box on
/// Windows, where the launcher has no console, and standard error elsewhere.
fn report_start_error(error: &dyn Display) {
    #[cfg(windows)]
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(APP_NAME)
        .set_description(error.to_string())
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
    #[cfg(not(windows))]
    eprintln!("{APP_NAME}: {error}");
}
