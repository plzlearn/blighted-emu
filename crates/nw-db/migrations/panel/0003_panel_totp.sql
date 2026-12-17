-- Authenticator-app codes (TOTP, RFC 6238) of the panel users. totp_secret is the shared secret
-- (NULL: the user has not set up an authenticator yet); totp_last_step is the last 30-second
-- step a code was accepted for, so each code works only once.

ALTER TABLE panel_user ADD COLUMN totp_secret BYTEA NULL;
ALTER TABLE panel_user ADD COLUMN totp_last_step BIGINT NULL;
