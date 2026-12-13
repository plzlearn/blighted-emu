-- The world chat log of the server panel: the public chat lines players send, as the panel read
-- them from the bus. The panel deletes lines older than its retention. Times are Unix
-- milliseconds.

CREATE TABLE panel_chat (
    id BIGSERIAL PRIMARY KEY,
    at_ms BIGINT NOT NULL,
    world_id UUID NOT NULL,
    channel TEXT NOT NULL,
    character_id UUID NOT NULL,
    name TEXT NULL,
    sim TEXT NOT NULL,
    text TEXT NOT NULL
);

CREATE INDEX panel_chat_at_idx ON panel_chat (at_ms);
CREATE INDEX panel_chat_character_idx ON panel_chat (character_id, id);
