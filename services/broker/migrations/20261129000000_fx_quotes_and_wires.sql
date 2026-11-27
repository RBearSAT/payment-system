-- Foreign payments go through the correspondent bank, in the payee's currency, at a rate
-- the person was quoted and accepted.
--
-- An instruction's amount_minor and currency stay what the payee receives (the target).
-- One paid in another currency also records what left the Bank account (source) and the
-- quote that fixed the rate; the FX columns are all set or all empty.

-- ---- Quotes ----

-- A quote holds for two minutes, for the person it was issued to, once.
CREATE TABLE fx_quotes (
    id                  TEXT          PRIMARY KEY CHECK (id ~ '^Q-[0-9a-f]{32}$'),
    issued_to           TEXT          NOT NULL,
    debtor_account      TEXT          NOT NULL REFERENCES account_refs (account_ref),
    creditor_account    TEXT          NOT NULL REFERENCES account_refs (account_ref),
    source_amount_minor BIGINT        NOT NULL CHECK (source_amount_minor > 0),
    source_currency     TEXT          NOT NULL CHECK (source_currency ~ '^[A-Z]{3}$'),
    target_amount_minor BIGINT        NOT NULL CHECK (target_amount_minor > 0),
    target_currency     TEXT          NOT NULL CHECK (target_currency ~ '^[A-Z]{3}$'),
    rate                NUMERIC(18,8) NOT NULL CHECK (rate > 0),
    mid_rate            NUMERIC(18,8) NOT NULL CHECK (mid_rate > 0),
    margin_bps          INTEGER       NOT NULL CHECK (margin_bps BETWEEN 0 AND 1000),
    rate_source         TEXT          NOT NULL,
    quoted_at           TIMESTAMPTZ   NOT NULL DEFAULT now(),
    expires_at          TIMESTAMPTZ   NOT NULL,
    -- Set when an instruction takes it; a used quote can't be taken again.
    used_at             TIMESTAMPTZ,
    CHECK (source_currency <> target_currency),
    CHECK (expires_at > quoted_at)
);

-- ---- Instructions ----

ALTER TABLE payment_instructions
    DROP CONSTRAINT payment_instructions_rail_check,
    ADD CONSTRAINT payment_instructions_rail_check
        CHECK (rail IN ('book', 'ach', 'bacs', 'sepa', 'card', 'wire')),
    ADD COLUMN source_amount_minor BIGINT CHECK (source_amount_minor > 0),
    ADD COLUMN source_currency     TEXT CHECK (source_currency ~ '^[A-Z]{3}$'),
    ADD COLUMN fx_rate             NUMERIC(18,8) CHECK (fx_rate > 0),
    ADD COLUMN fx_mid_rate         NUMERIC(18,8) CHECK (fx_mid_rate > 0),
    ADD COLUMN fx_margin_bps       INTEGER CHECK (fx_margin_bps BETWEEN 0 AND 1000),
    -- One quote, one instruction.
    ADD COLUMN fx_quote_id         TEXT UNIQUE REFERENCES fx_quotes (id),
    ADD COLUMN fx_rate_source      TEXT,
    ADD COLUMN fx_quoted_at        TIMESTAMPTZ,
    ADD CONSTRAINT fx_all_or_nothing CHECK (
        num_nulls(source_amount_minor, source_currency, fx_rate, fx_mid_rate,
                  fx_margin_bps, fx_quote_id, fx_rate_source, fx_quoted_at) IN (0, 8)),
    ADD CONSTRAINT fx_is_another_currency
        CHECK (source_currency IS NULL OR source_currency <> currency),
    -- Wires are new, so every one has its quote. (Bacs and SEPA instructions from before
    -- the correspondent were paid from the Bank's own GBP and EUR accounts, with none.)
    ADD CONSTRAINT wire_has_fx CHECK (rail <> 'wire' OR fx_quote_id IS NOT NULL);
