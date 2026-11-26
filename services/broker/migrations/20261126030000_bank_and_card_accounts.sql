-- Bank and card accounts with sealed numbers, account references, payment rails and
-- settlement batches.
--
-- This STARTS OVER: every existing account and instruction is deleted (agreed: the old
-- accounts had no bank details). The allowed values mirror crates/common/src/
-- (accounts.rs, instructions.rs, settlement.rs); the CHECKs are a backstop so bad data
-- can't get in even if it bypasses the Broker's validation.

DROP TABLE payment_instructions;
DROP TABLE accounts;

-- Account references: ACC-00001001, ACC-00001002, …
CREATE SEQUENCE account_ref_seq START 1001;

CREATE TABLE accounts (
    id              BIGSERIAL   PRIMARY KEY,
    -- How every app refers to the account. Assigned by the Broker.
    account_ref     TEXT        NOT NULL UNIQUE CHECK (account_ref ~ '^ACC-[0-9]{8,}$'),
    name            TEXT        NOT NULL CHECK (name <> ''),
    currency        TEXT        NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    status          TEXT        NOT NULL DEFAULT 'active'
                                CHECK (status IN ('active', 'frozen', 'closed')),
    kind            TEXT        NOT NULL CHECK (kind IN ('us_bank', 'uk_bank', 'eu_bank', 'card')),

    -- Public bank codes and other non-sensitive details, in plain text.
    routing_number  TEXT        CHECK (routing_number ~ '^[0-9]{9}$'),
    account_type    TEXT        CHECK (account_type IN ('checking', 'savings')),
    sort_code       TEXT        CHECK (sort_code ~ '^[0-9]{6}$'),
    bic             TEXT        CHECK (bic ~ '^[A-Z]{6}[A-Z0-9]{2}([A-Z0-9]{3})?$'),
    country         TEXT        CHECK (country ~ '^[A-Z]{2}$'),
    card_brand      TEXT        CHECK (card_brand IN ('visa', 'mastercard', 'amex', 'discover')),
    card_exp_month  SMALLINT    CHECK (card_exp_month BETWEEN 1 AND 12),
    card_exp_year   SMALLINT    CHECK (card_exp_year BETWEEN 2000 AND 2100),

    -- The account number, IBAN or card number, sealed to the Settlement app's public
    -- key (crates/sealing). The Broker can't open it.
    number_sealed   BYTEA       NOT NULL CHECK (length(number_sealed) > 41),
    -- The same number with all but the last 4 characters replaced by X, for display.
    number_masked   TEXT        NOT NULL CHECK (number_masked ~ '^X*[A-Z0-9]{0,4}$'),
    -- HMAC-SHA256 of what identifies the bank account or card, to refuse duplicates.
    fingerprint     BYTEA       NOT NULL CHECK (length(fingerprint) = 32),

    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),

    -- Each kind has exactly its own fields.
    CONSTRAINT us_fields   CHECK ((kind = 'us_bank') = (routing_number IS NOT NULL)
                                  AND (kind = 'us_bank') = (account_type IS NOT NULL)),
    CONSTRAINT uk_fields   CHECK ((kind = 'uk_bank') = (sort_code IS NOT NULL)),
    CONSTRAINT eu_fields   CHECK ((kind = 'eu_bank') = (country IS NOT NULL)
                                  AND (kind = 'eu_bank' OR bic IS NULL)),
    CONSTRAINT card_fields CHECK ((kind = 'card') = (card_brand IS NOT NULL)
                                  AND (kind = 'card') = (card_exp_month IS NOT NULL)
                                  AND (kind = 'card') = (card_exp_year IS NOT NULL)),
    -- Bank accounts hold their country's currency; cards take any.
    CONSTRAINT kind_currency CHECK (
        CASE kind
            WHEN 'us_bank' THEN currency = 'USD'
            WHEN 'uk_bank' THEN currency = 'GBP'
            WHEN 'eu_bank' THEN currency = 'EUR'
            ELSE true
        END)
);

-- The list endpoint filters by status, newest first.
CREATE INDEX accounts_status_idx ON accounts (status, id DESC);
-- A bank account or card can only be open once (it can be opened again after closing).
CREATE UNIQUE INDEX accounts_open_fingerprint_idx ON accounts (fingerprint) WHERE status <> 'closed';

-- One transaction file written (or attempted) by the Settlement app.
CREATE TABLE settlement_batches (
    id          BIGSERIAL   PRIMARY KEY,
    rail        TEXT        NOT NULL CHECK (rail IN ('ach', 'bacs', 'sepa', 'card')),
    status      TEXT        NOT NULL DEFAULT 'claimed'
                            CHECK (status IN ('claimed', 'written', 'released')),
    -- Recorded when claimed, so it survives a release (which unlinks the instructions).
    instruction_count INTEGER NOT NULL CHECK (instruction_count > 0),
    file_name   TEXT        CHECK (file_name ~ '^[A-Za-z0-9._-]+$'),
    file_sha256 TEXT        CHECK (file_sha256 ~ '^[0-9a-f]{64}$'),
    error       TEXT,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT written_has_file CHECK ((status = 'written') = (file_name IS NOT NULL AND file_sha256 IS NOT NULL)),
    CONSTRAINT released_has_error CHECK ((status = 'released') = (error IS NOT NULL))
);

CREATE INDEX settlement_batches_id_idx ON settlement_batches (id DESC);

-- Each batch's total per currency (a card batch can hold several currencies).
CREATE TABLE settlement_batch_totals (
    batch_id     BIGINT NOT NULL REFERENCES settlement_batches (id),
    currency     TEXT   NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    amount_minor BIGINT NOT NULL CHECK (amount_minor > 0),
    PRIMARY KEY (batch_id, currency)
);

CREATE TABLE payment_instructions (
    id                BIGSERIAL   PRIMARY KEY,
    kind              TEXT        NOT NULL CHECK (kind IN ('payment', 'transfer', 'disbursement')),
    status            TEXT        NOT NULL DEFAULT 'pending'
                                  CHECK (status IN ('pending', 'submitted', 'completed', 'failed', 'cancelled')),
    -- Whole minor units (cents for USD): exact, no floating point.
    amount_minor      BIGINT      NOT NULL CHECK (amount_minor > 0),
    currency          TEXT        NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    -- Account references only: no account numbers are ever stored here.
    debtor_account    TEXT        NOT NULL REFERENCES accounts (account_ref),
    creditor_account  TEXT        NOT NULL REFERENCES accounts (account_ref),
    reference         TEXT        NOT NULL DEFAULT '',
    rail              TEXT        NOT NULL CHECK (rail IN ('ach', 'bacs', 'sepa', 'card')),
    -- The batch (file) it was sent in. Pending and cancelled instructions have none;
    -- submitted, completed and failed ones always do.
    batch_id          BIGINT      REFERENCES settlement_batches (id),
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT different_accounts CHECK (debtor_account <> creditor_account),
    CONSTRAINT batch_matches_status CHECK ((batch_id IS NULL) = (status IN ('pending', 'cancelled')))
);

-- The list endpoint filters by kind and/or status, newest first.
CREATE INDEX payment_instructions_kind_idx   ON payment_instructions (kind, id DESC);
CREATE INDEX payment_instructions_status_idx ON payment_instructions (status, id DESC);
-- Settlement claims the oldest pending instructions on one rail.
CREATE INDEX payment_instructions_claim_idx  ON payment_instructions (rail, id) WHERE status = 'pending';
CREATE INDEX payment_instructions_batch_idx  ON payment_instructions (batch_id);
