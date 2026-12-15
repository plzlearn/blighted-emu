// SPDX-License-Identifier: AGPL-3.0-or-later
//! Login server logic (M2 spec): configuration, secrets, keys, entry ticket signatures, name
//! rules, password hashing, the contact key and authenticator codes, the stores behind them,
//! the launcher API, the game routes, and the stats and analytics services, the remote config
//! sets and the news the client reaches.
//! `edge-http` runs it.

pub mod analytics;
pub mod certificate;
pub mod cms;
pub mod config;
pub mod contact_keys;
pub mod discord;
pub mod error;
pub mod experience;
pub mod fast_travel;
pub mod game;
pub mod host;
pub mod keys;
pub mod launcher;
pub mod look;
#[cfg(test)]
mod memory;
pub mod motd_pull;
pub mod password;
pub mod pg;
pub mod privacy;
pub mod queue;
pub mod region_ping;
pub mod remote_config;
pub mod s3;
#[cfg(all(test, feature = "infra"))]
mod scripted_client;
pub mod seasonal_events;
pub mod secrets;
pub mod shop;
pub mod signature;
pub mod stats;
pub mod store;
#[cfg(test)]
mod test_http;
#[cfg(any(test, feature = "test-util"))]
pub mod test_support;
pub mod time;
pub mod totp;
pub mod valkey;
pub mod voice;

pub use nw_common::tls::install_crypto_provider;
pub use nw_protocol::names;
