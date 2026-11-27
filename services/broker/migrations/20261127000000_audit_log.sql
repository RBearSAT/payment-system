-- Who changed what, and when: one row per change, written in the same transaction as
-- the change itself. The Broker's role may only add and read rows here (see
-- src/database.rs), so the log can't be edited or trimmed from the Broker.
CREATE TABLE audit_log (
    id      BIGSERIAL   PRIMARY KEY,
    at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- The person signed in to the web app.
    actor   TEXT        NOT NULL CHECK (actor ~ '^[A-Za-z0-9._@-]{1,64}$'),
    -- Which caller sent it: the web apps, the Settlement app, the Users app, or
    -- `broker add-admin` (setup).
    via     TEXT        NOT NULL CHECK (via IN ('web apps', 'settlement', 'users app', 'setup')),
    -- e.g. instruction.create, account.status, settlement.claim, user.create
    action  TEXT        NOT NULL,
    -- What it was done to, e.g. "instruction 12", "account ACC-1001", "user alice".
    target  TEXT        NOT NULL,
    -- A short description, never account numbers or other sealed details.
    detail  TEXT        NOT NULL DEFAULT ''
);
CREATE INDEX audit_log_at_idx ON audit_log (at DESC);
CREATE INDEX audit_log_actor_idx ON audit_log (actor, at DESC);
