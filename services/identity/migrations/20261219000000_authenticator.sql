-- Two-step sign-in: a password, then a code from an authenticator app (TOTP, RFC 6238,
-- HMAC-SHA-256, 6 digits, 30 seconds). See src/mfa.rs and src/web.rs.

-- Each person's authenticator. The secret is sealed (XChaCha20-Poly1305 with Identity's
-- IDENTITY_TOTP_KEY, bound to the user's id), so a copy of the database or a backup
-- can't make codes. `totp_last_step` is the last 30-second step a code was accepted
-- for: a code is good once. A setup code is what an admin gives someone to set up (or
-- set up again) their authenticator; only its SHA-256 is kept.
ALTER TABLE users
    ADD COLUMN totp_secret        BYTEA,
    ADD COLUMN totp_since         TIMESTAMPTZ,
    ADD COLUMN totp_last_step     BIGINT,
    ADD COLUMN setup_code_hash    BYTEA CHECK (length(setup_code_hash) = 32),
    ADD COLUMN setup_code_expires TIMESTAMPTZ,
    ADD CONSTRAINT users_totp_complete CHECK ((totp_secret IS NULL) = (totp_since IS NULL)),
    ADD CONSTRAINT users_setup_code_complete
        CHECK ((setup_code_hash IS NULL) = (setup_code_expires IS NULL));

-- One-time recovery codes, for when the phone is lost: 10 at setup, each good once.
-- Only their SHA-256 is kept. Making new ones deletes the old.
CREATE TABLE recovery_codes (
    id         BIGSERIAL   PRIMARY KEY,
    user_id    BIGINT      NOT NULL REFERENCES users (id),
    code_hash  BYTEA       NOT NULL UNIQUE CHECK (length(code_hash) = 32),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    used_at    TIMESTAMPTZ
);
CREATE INDEX recovery_codes_user_idx ON recovery_codes (user_id);

-- A sign-in waiting for its code: made when the name and password are sent, whatever
-- they were, and used once. Whether the password was right is only kept here, never
-- told to the browser until the code is checked too. The browser's `__Host-signin`
-- cookie holds a random token; only its SHA-256 is kept. Stage 'setup' is someone who
-- gave a right setup code and is now scanning their new secret (sealed, as above).
-- Unlogged, as sessions are: a crash only means signing in again.
CREATE UNLOGGED TABLE pending_sign_ins (
    id          BIGSERIAL   PRIMARY KEY,
    token_hash  BYTEA       NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    stage       TEXT        NOT NULL CHECK (stage IN ('code', 'setup')),
    -- Who the name belongs to; none when it's nobody's.
    user_id     BIGINT      REFERENCES users (id),
    -- As typed, when it could be a name (to fill the form in again); else empty.
    name        TEXT        NOT NULL CHECK (length(name) <= 64),
    password_ok BOOLEAN     NOT NULL,
    back_to     TEXT        NOT NULL CHECK (length(back_to) <= 512),
    client_ip   TEXT        CHECK (length(client_ip) <= 64),
    new_secret  BYTEA,
    setup_hash  BYTEA       CHECK (length(setup_hash) = 32),
    tries       INTEGER     NOT NULL DEFAULT 0,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at  TIMESTAMPTZ NOT NULL,
    CHECK (stage = 'code' OR (new_secret IS NOT NULL AND setup_hash IS NOT NULL
                              AND user_id IS NOT NULL))
);
CREATE INDEX pending_sign_ins_expires_idx ON pending_sign_ins (expires_at);
