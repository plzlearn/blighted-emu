-- SPDX-License-Identifier: AGPL-3.0-or-later
-- ProjectNP: the names players give their weapon mastery preset tabs (migration 0055) in the
-- mastery window. A tab without a row shows its default name. Only sim writes these rows.

CREATE TABLE character_mastery_preset_name (
    character_id UUID NOT NULL REFERENCES player_character (character_id) ON DELETE CASCADE,
    -- The weapon mastery of the tree (CategoricalProgressionID).
    mastery TEXT NOT NULL CHECK (mastery <> ''),
    preset SMALLINT NOT NULL CHECK (preset >= 0 AND preset <= 2),
    -- At most 20 characters, as sim checks them.
    name TEXT NOT NULL CHECK (name <> '' AND char_length(name) <= 20),
    PRIMARY KEY (character_id, mastery, preset)
);
