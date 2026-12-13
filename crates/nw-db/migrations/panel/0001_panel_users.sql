-- Users, sessions and audit log of the server panel (np-panel). These tables live in the
-- np_panel schema with their own migration history, apart from the global migrations.
-- Times are Unix milliseconds.

CREATE TABLE panel_user (
    id UUID PRIMARY KEY,
    username TEXT NOT NULL,
    password_hash TEXT NOT NULL,
    role TEXT NOT NULL,
    disabled BOOLEAN NOT NULL DEFAULT FALSE,
    created_by UUID NULL REFERENCES panel_user (id) ON DELETE SET NULL,
    created_ms BIGINT NOT NULL,
    last_login_ms BIGINT NULL
);

-- Usernames are unique without regard to case.
CREATE UNIQUE INDEX panel_user_username_key ON panel_user (lower(username));

CREATE TABLE panel_session (
    token_hash BYTEA PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES panel_user (id) ON DELETE CASCADE,
    created_ms BIGINT NOT NULL,
    expires_ms BIGINT NOT NULL
);

CREATE INDEX panel_session_user_idx ON panel_session (user_id);

CREATE TABLE panel_audit (
    id BIGSERIAL PRIMARY KEY,
    at_ms BIGINT NOT NULL,
    user_id UUID NULL,
    username TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT NOT NULL,
    detail JSONB NOT NULL,
    result TEXT NOT NULL
);
