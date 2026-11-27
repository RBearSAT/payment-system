-- Who may sign in to the web apps. Passwords are argon2id hashes (PHC strings), checked
-- by the Broker; the web apps never see them. Nobody is ever deleted (the Broker's role
-- can't): a person who leaves is disabled, so their name in the audit log stays theirs.
CREATE TABLE users (
    id                  BIGSERIAL   PRIMARY KEY,
    name                TEXT        NOT NULL UNIQUE CHECK (name ~ '^[A-Za-z0-9._@-]{1,64}$'),
    password_hash       TEXT        NOT NULL CHECK (password_hash LIKE '$argon2id$%'),
    -- admin: may also use the Users app.
    role                TEXT        NOT NULL CHECK (role IN ('admin', 'user')),
    active              BOOLEAN     NOT NULL DEFAULT true,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    password_changed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
