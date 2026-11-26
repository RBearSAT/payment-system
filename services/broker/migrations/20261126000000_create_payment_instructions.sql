-- Payment instructions: payments, transfers and disbursements.
-- The allowed values mirror crates/common/src/instructions.rs; the CHECKs are a backstop
-- so bad data can't get in even if it bypasses the Broker's validation.
CREATE TABLE payment_instructions (
    id                BIGSERIAL   PRIMARY KEY,
    kind              TEXT        NOT NULL CHECK (kind IN ('payment', 'transfer', 'disbursement')),
    status            TEXT        NOT NULL DEFAULT 'pending'
                                  CHECK (status IN ('pending', 'completed', 'failed', 'cancelled')),
    -- Whole minor units (cents for USD): exact, no floating point.
    amount_minor      BIGINT      NOT NULL CHECK (amount_minor > 0),
    currency          TEXT        NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    debtor_account    TEXT        NOT NULL CHECK (debtor_account <> ''),
    creditor_account  TEXT        NOT NULL CHECK (creditor_account <> ''),
    reference         TEXT        NOT NULL DEFAULT '',
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT different_accounts CHECK (debtor_account <> creditor_account)
);

-- The list endpoint filters by kind and/or status, newest first.
CREATE INDEX payment_instructions_kind_idx   ON payment_instructions (kind, id DESC);
CREATE INDEX payment_instructions_status_idx ON payment_instructions (status, id DESC);
