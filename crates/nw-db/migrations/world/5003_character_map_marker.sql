-- SPDX-License-Identifier: AGPL-3.0-or-later
-- ProjectNP: the named markers players place on their world map (the map markers client mod).
-- Each has a small id of its own, a position on the map in whole metres, a colour and an icon
-- (indexes into the client's lists) and a name. They belong to the progression of migration
-- 0006 and are saved with it. Only sim writes these rows.

CREATE TABLE character_map_marker (
    character_id UUID NOT NULL REFERENCES player_character (character_id) ON DELETE CASCADE,
    marker SMALLINT NOT NULL CHECK (marker >= 1),
    x INTEGER NOT NULL,
    y INTEGER NOT NULL,
    color SMALLINT NOT NULL CHECK (color >= 0),
    icon SMALLINT NOT NULL CHECK (icon >= 0),
    -- At most 24 characters, as sim checks them.
    name TEXT NOT NULL CHECK (name <> '' AND char_length(name) <= 24),
    PRIMARY KEY (character_id, marker)
);
