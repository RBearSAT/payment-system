-- Accounts. The allowed values mirror crates/common/src/accounts.rs; the CHECKs are a
-- backstop so bad data can't get in even if it bypasses the Broker's validation.
CREATE TABLE accounts (
    id          BIGSERIAL   PRIMARY KEY,
    -- The identifier payments and transfers refer to (debtor/creditor account).
    number      TEXT        NOT NULL UNIQUE CHECK (number <> '' AND number !~ '\s'),
    name        TEXT        NOT NULL CHECK (name <> ''),
    currency    TEXT        NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    status      TEXT        NOT NULL DEFAULT 'active'
                            CHECK (status IN ('active', 'frozen', 'closed')),
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- The list endpoint filters by status, newest first.
CREATE INDEX accounts_status_idx ON accounts (status, id DESC);
