// SPDX-License-Identifier: AGPL-3.0-or-later
//! `old-client-bot` (M3 spec section 8): the client side of the REP connection, used by the test
//! client program and by the `rep-gateway` tests.

pub mod achievements;
pub mod activity;
pub mod arena;
pub mod bot_error;
pub mod chat;
pub mod config;
pub mod crossing_state;
pub mod elite_chest;
pub mod faction_board;
pub mod ffa_zone;
pub mod findings;
pub mod fishing;
pub mod fleet;
pub mod gather;
pub mod gm_help;
pub mod group;
pub mod group_finder;
pub mod housing;
pub mod hunt;
pub mod influence_tower;
pub mod mob_trees;
pub mod pair;
pub mod play;
pub mod random_queue;
pub mod record_walk;
pub mod respawn;
pub mod retail_compare;
pub mod road_route;
pub mod route;
pub mod store;
pub mod swarm;
pub mod sync;
pub mod systems;
pub mod tutorial;
pub mod view;
pub mod voice;

pub use nw_rep_client::login as walk;
pub use nw_rep_client::{rep, udp};
