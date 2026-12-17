// SPDX-License-Identifier: AGPL-3.0-or-later
//! `np-panel`: the Project NP server panel (docs/server-panel-plan.md), apart from
//! blighted-admin's pages. It has its own panel users and reuses blighted-admin's server-side
//! readers: the stack control, the logs and, later, the bus readers.

pub mod assets;
pub mod auth;
pub mod bots;
pub mod chat;
pub mod config;
pub mod console;
pub mod items;
pub mod news;
pub mod perf;
pub mod players;
pub mod quests;
pub mod run;
pub mod server;
