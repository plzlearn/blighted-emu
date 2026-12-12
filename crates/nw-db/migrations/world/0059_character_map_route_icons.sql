-- SPDX-License-Identifier: AGPL-3.0-or-later
-- ProjectNP: an icon on each waypoint of a map route (migration 0058): 0 is a plain dot, 1 and
-- more an icon of the client mod's list, in the order of the waypoints. A route saved before
-- has none, so all its waypoints are dots. Only sim writes these rows.

ALTER TABLE character_map_route
    ADD COLUMN icons SMALLINT[] NOT NULL DEFAULT '{}'
        CHECK (cardinality(icons) <= 100);
