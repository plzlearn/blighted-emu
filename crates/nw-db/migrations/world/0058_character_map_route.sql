-- SPDX-License-Identifier: AGPL-3.0-or-later
-- ProjectNP: the routes players draw on their world map (the map routes client mod): a named,
-- coloured line through waypoints in order, for node and chest runs. Each has a small id of its
-- own, a colour (an index into the client's list), whether its last waypoint joins its first,
-- whether it is drawn, and its waypoints as whole metres on the map, x and y in turn. They
-- belong to the progression of migration 0006 and are saved with it. Only sim writes these rows.

CREATE TABLE character_map_route (
    character_id UUID NOT NULL REFERENCES player_character (character_id) ON DELETE CASCADE,
    route SMALLINT NOT NULL CHECK (route >= 1),
    -- At most 24 characters, as sim checks them.
    name TEXT NOT NULL CHECK (name <> '' AND char_length(name) <= 24),
    color SMALLINT NOT NULL CHECK (color >= 0),
    looped BOOLEAN NOT NULL,
    shown BOOLEAN NOT NULL,
    -- x1, y1, x2, y2, ...: at most 100 waypoints, as sim checks them.
    points INTEGER[] NOT NULL
        CHECK (cardinality(points) % 2 = 0 AND cardinality(points) <= 200),
    PRIMARY KEY (character_id, route)
);
