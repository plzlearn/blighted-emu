// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Quests page (server panel plan, feature 5): the quest catalog of the merged content bundle,
//! read with the item catalog (it needs `[items]`), and starting, resetting or finishing a quest
//! for an online player (`POST /api/players/{character}/quest`).

pub mod api;
pub mod catalog;
