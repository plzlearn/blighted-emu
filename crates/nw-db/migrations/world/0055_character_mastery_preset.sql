-- SPDX-License-Identifier: AGPL-3.0-or-later
-- ProjectNP: weapon mastery presets. Each weapon tree of a character has three preset tabs
-- (0 to 2); a tab holds the tree's points and mapped slots as they were when the player left
-- it, and one tab per tree is active (the tree as it is now). The mastery window's tabs switch
-- them through the `!preset` chat line. They belong to the progression of migration 0006 and are
-- saved with it. Only sim writes these rows.

CREATE TABLE character_mastery_preset_point (
    character_id UUID NOT NULL REFERENCES player_character (character_id) ON DELETE CASCADE,
    -- The weapon mastery of the tree (CategoricalProgressionID).
    mastery TEXT NOT NULL CHECK (mastery <> ''),
    preset SMALLINT NOT NULL CHECK (preset >= 0 AND preset <= 2),
    -- The ProgressionPointId and its level in the preset.
    point_id TEXT NOT NULL CHECK (point_id <> ''),
    level INTEGER NOT NULL CHECK (level > 0),
    -- The order the points were assigned in.
    position INTEGER NOT NULL CHECK (position >= 0),
    PRIMARY KEY (character_id, mastery, preset, point_id)
);

CREATE TABLE character_mastery_preset_slot (
    character_id UUID NOT NULL REFERENCES player_character (character_id) ON DELETE CASCADE,
    mastery TEXT NOT NULL CHECK (mastery <> ''),
    preset SMALLINT NOT NULL CHECK (preset >= 0 AND preset <= 2),
    -- The mapped slot (0 to 2) and the ProgressionPointId of the ability in it.
    slot SMALLINT NOT NULL CHECK (slot >= 0 AND slot <= 2),
    ability TEXT NOT NULL CHECK (ability <> ''),
    PRIMARY KEY (character_id, mastery, preset, slot)
);

CREATE TABLE character_mastery_preset_active (
    character_id UUID NOT NULL REFERENCES player_character (character_id) ON DELETE CASCADE,
    mastery TEXT NOT NULL CHECK (mastery <> ''),
    -- The tab the tree is on; a tree without a row is on tab 0.
    preset SMALLINT NOT NULL CHECK (preset >= 0 AND preset <= 2),
    PRIMARY KEY (character_id, mastery)
);
