-- Identity's own database: who may sign in, their sessions, and a log of changes.
-- Applied by `identity migrate` (as the database admin), which also creates the
-- `identity` role with only the rights it needs (see src/database.rs).

-- Who may sign in. Passwords are argon2id hashes (PHC strings); nobody ever sees the
-- passwords themselves. Nobody is deleted: a person who leaves is disabled, so their
-- name in the audit logs stays theirs.
CREATE TABLE users (
    id                  BIGSERIAL   PRIMARY KEY,
    name                TEXT        NOT NULL UNIQUE CHECK (name ~ '^[A-Za-z0-9._@-]{1,64}$'),
    password_hash       TEXT        NOT NULL CHECK (password_hash LIKE '$argon2id$%'),
    role                TEXT        NOT NULL CHECK (role IN ('admin', 'user')),
    active              BOOLEAN     NOT NULL DEFAULT true,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    password_changed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- One row per signed-in browser. The cookie holds a random token; only its SHA-256 is
-- stored, so this table can't be used to sign in. A session is good while it isn't
-- revoked, hasn't expired (20 minutes after it was last used), its user is active, and
-- it began after their last password change. Expired and stale rows are swept away.
CREATE TABLE sessions (
    id           BIGSERIAL   PRIMARY KEY,
    token_hash   BYTEA       NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    user_id      BIGINT      NOT NULL REFERENCES users (id),
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at   TIMESTAMPTZ NOT NULL,
    revoked_at   TIMESTAMPTZ,
    -- Shown on the person's own account page, so they can spot a session they don't know.
    client_ip    TEXT        CHECK (length(client_ip) <= 64),
    user_agent   TEXT        CHECK (length(user_agent) <= 256)
);
CREATE INDEX sessions_user_idx ON sessions (user_id);
CREATE INDEX sessions_expires_idx ON sessions (expires_at);

-- Who changed what: sign-ins, sign-outs, users and passwords. Identity's role may only
-- add and read rows here.
CREATE TABLE audit_log (
    id      BIGSERIAL   PRIMARY KEY,
    at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    actor   TEXT        NOT NULL CHECK (actor ~ '^[A-Za-z0-9._@-]{1,64}$'),
    -- e.g. session.start, session.end, user.create, user.change, user.password
    action  TEXT        NOT NULL,
    target  TEXT        NOT NULL,
    detail  TEXT        NOT NULL DEFAULT ''
);
CREATE INDEX audit_log_at_idx ON audit_log (at DESC);
