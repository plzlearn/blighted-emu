// SPDX-License-Identifier: AGPL-3.0-or-later
//! `np-panel`: the Project NP server panel.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use np_panel::auth::Role;

/// The committed example configuration.
const DEFAULT_CONFIG: &str = "config/np-panel.toml";

#[derive(Parser)]
#[command(name = "np-panel", about = "The Project NP server panel.")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serves the panel until Ctrl-C.
    Serve {
        /// Configuration file.
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
    },
    /// Makes a panel user (the first owner). Reads the password from the first line of stdin.
    CreateUser {
        /// Configuration file (it names the global database).
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        /// The login name: 3 to 32 letters, digits, '_', '-' or '.'.
        username: String,
        /// The role: viewer, moderator, admin or owner.
        #[arg(long, value_parser = parse_role)]
        role: Role,
    },
    /// Removes the authenticator of a panel user (a lost phone): it sets up a new one at the
    /// next login. Ends the user's sessions.
    ResetTotp {
        /// Configuration file (it names the global database).
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        /// The login name.
        username: String,
    },
}

fn parse_role(name: &str) -> Result<Role, String> {
    Role::from_name(name).ok_or_else(|| "viewer, moderator, admin or owner".to_owned())
}

fn report(error: &dyn std::error::Error) -> ExitCode {
    eprintln!("error: {error}");
    let mut cause = error.source();
    while let Some(inner) = cause {
        eprintln!("  caused by: {inner}");
        cause = inner.source();
    }
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Serve { config } => match np_panel::run::serve(&config) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => report(&error),
        },
        Command::CreateUser {
            config,
            username,
            role,
        } => match np_panel::run::create_user(&config, &username, role, std::io::stdin().lock()) {
            Ok(user) => {
                println!("made panel user {} ({})", user.username, user.role.name());
                ExitCode::SUCCESS
            }
            Err(error) => report(&error),
        },
        Command::ResetTotp { config, username } => {
            match np_panel::run::reset_totp(&config, &username) {
                Ok(user) => {
                    println!(
                        "{}: authenticator removed; a new one is set up at the next login",
                        user.username
                    );
                    ExitCode::SUCCESS
                }
                Err(error) => report(&error),
            }
        }
    }
}
