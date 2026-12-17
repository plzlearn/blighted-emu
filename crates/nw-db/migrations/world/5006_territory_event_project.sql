-- SPDX-License-Identifier: AGPL-3.0-or-later
-- The Event town project of the territories (winter convergence findings, 2026-12-16).
--
-- The old Winter Convergence build's tables have the projects `EventProjectId` to
-- `EventProjectId3` (progression type and category Event, cost 0) and their town board
-- missions: the town's Tree of Light rises a tier at each project's points. No company starts
-- such a project: it runs in every town with a tree while the event is open, so its row names
-- no company and no player.

ALTER TABLE territory_project ALTER COLUMN company_id DROP NOT NULL;
ALTER TABLE territory_project ALTER COLUMN character_id DROP NOT NULL;
