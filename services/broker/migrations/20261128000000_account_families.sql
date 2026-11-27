-- Account families: ACC- (this Bank's own accounts), EXT- (external funding accounts)
-- and BIL- (billers), each in its own table. Mirrors crates/common/src/accounts.rs; the
-- CHECKs are a backstop so bad data can't get in even if it bypasses the Broker.
--
-- Every account that exists today becomes an EXT- account (none was issued by this
-- Bank): us_bank and card keep their kinds, uk_bank and eu_bank become foreign_bank. Its
-- number stays sealed under the old ACC- reference (`sealed_ref`) until the Settlement
-- app, the only holder of the private key, re-seals it under the new one. Instructions
-- are rewritten to the new references in the same transaction; their rails and history
-- stay as they are.

-- Every reference, whatever its family: what instructions point at. One sequence
-- (account_ref_seq) numbers all three families, so a number is never reused.
CREATE TABLE account_refs (
    account_ref TEXT PRIMARY KEY CHECK (account_ref ~ '^(ACC|EXT|BIL)-[0-9]{8,}$'),
    family      TEXT NOT NULL CHECK (family IN ('bank', 'external', 'billing')),
    CONSTRAINT prefix_matches_family CHECK (
        left(account_ref, 3) = CASE family WHEN 'bank' THEN 'ACC'
                                           WHEN 'external' THEN 'EXT'
                                           ELSE 'BIL' END),
    -- For the family tables' foreign keys, which pin each reference to one family.
    UNIQUE (account_ref, family)
);

-- ---- ACC-: issued by this Bank, in USD ----

-- Deposit and card numbers are random (crates/common/src/bank_identity.rs), not counted
-- up, so nothing here says what they are: the fingerprint keeps them unique.

CREATE TABLE bank_accounts (
    id                 BIGSERIAL   PRIMARY KEY,
    account_ref        TEXT        NOT NULL UNIQUE CHECK (account_ref ~ '^ACC-[0-9]{8,}$'),
    family             TEXT        NOT NULL DEFAULT 'bank' CHECK (family = 'bank'),
    name               TEXT        NOT NULL CHECK (name <> ''),
    currency           TEXT        NOT NULL DEFAULT 'USD' CHECK (currency = 'USD'),
    status             TEXT        NOT NULL DEFAULT 'active'
                                   CHECK (status IN ('active', 'frozen', 'closed')),
    kind               TEXT        NOT NULL CHECK (kind IN ('deposit', 'credit_card')),
    -- The Bank's routing number when it was issued (deposits are numbered under it).
    routing_number     TEXT        NOT NULL CHECK (routing_number ~ '^[0-9]{9}$'),
    account_type       TEXT        CHECK (account_type IN ('checking', 'savings')),
    credit_limit_minor BIGINT      CHECK (credit_limit_minor > 0),
    card_exp_month     SMALLINT    CHECK (card_exp_month BETWEEN 1 AND 12),
    card_exp_year      SMALLINT    CHECK (card_exp_year BETWEEN 2000 AND 2100),
    -- The issued account or card number, sealed to the Settlement app's public key and
    -- bound to account_ref.
    number_sealed      BYTEA       NOT NULL CHECK (length(number_sealed) > 41),
    number_masked      TEXT        NOT NULL CHECK (number_masked ~ '^X*[0-9]{0,4}$'),
    -- A keyed hash of the issued number: unique for good (closed accounts too), so a
    -- number is never issued twice.
    fingerprint        BYTEA       NOT NULL UNIQUE CHECK (length(fingerprint) = 32),
    created_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    FOREIGN KEY (account_ref, family) REFERENCES account_refs (account_ref, family),
    CONSTRAINT deposit_fields CHECK ((kind = 'deposit') = (account_type IS NOT NULL)),
    CONSTRAINT card_fields CHECK ((kind = 'credit_card') = (credit_limit_minor IS NOT NULL)
                                  AND (kind = 'credit_card') = (card_exp_month IS NOT NULL)
                                  AND (kind = 'credit_card') = (card_exp_year IS NOT NULL))
);

CREATE INDEX bank_accounts_status_idx ON bank_accounts (status, id DESC);

-- ---- EXT-: held at other banks, or cards issued elsewhere ----

CREATE TABLE external_accounts (
    id              BIGSERIAL   PRIMARY KEY,
    account_ref     TEXT        NOT NULL UNIQUE CHECK (account_ref ~ '^EXT-[0-9]{8,}$'),
    family          TEXT        NOT NULL DEFAULT 'external' CHECK (family = 'external'),
    name            TEXT        NOT NULL CHECK (name <> ''),
    currency        TEXT        NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    status          TEXT        NOT NULL DEFAULT 'active'
                                CHECK (status IN ('active', 'frozen', 'closed')),
    kind            TEXT        NOT NULL CHECK (kind IN ('us_bank', 'foreign_bank', 'card')),
    -- Foreign accounts: how they're paid.
    scheme          TEXT        CHECK (scheme IN ('bacs', 'sepa', 'wire')),

    routing_number  TEXT        CHECK (routing_number ~ '^[0-9]{9}$'),
    account_type    TEXT        CHECK (account_type IN ('checking', 'savings')),
    sort_code       TEXT        CHECK (sort_code ~ '^[0-9]{6}$'),
    bic             TEXT        CHECK (bic ~ '^[A-Z]{6}[A-Z0-9]{2}([A-Z0-9]{3})?$'),
    country         TEXT        CHECK (country ~ '^[A-Z]{2}$'),
    card_brand      TEXT        CHECK (card_brand IN ('visa', 'mastercard', 'amex', 'discover')),
    card_exp_month  SMALLINT    CHECK (card_exp_month BETWEEN 1 AND 12),
    card_exp_year   SMALLINT    CHECK (card_exp_year BETWEEN 2000 AND 2100),

    number_sealed   BYTEA       NOT NULL CHECK (length(number_sealed) > 41),
    number_masked   TEXT        NOT NULL CHECK (number_masked ~ '^X*[A-Z0-9]{0,4}$'),
    -- HMAC-SHA256 of what identifies the bank account or card, to refuse duplicates.
    fingerprint     BYTEA       NOT NULL CHECK (length(fingerprint) = 32),
    -- The reference number_sealed is bound to: account_ref, or the old ACC- one until
    -- the Settlement app re-seals it.
    sealed_ref      TEXT        NOT NULL CHECK (sealed_ref ~ '^(ACC|EXT)-[0-9]{8,}$'),

    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    FOREIGN KEY (account_ref, family) REFERENCES account_refs (account_ref, family),

    -- Each kind has exactly its own fields. (COALESCE: a NULL scheme compares as
    -- "not this scheme", not as unknown, which a CHECK would let through.)
    CONSTRAINT us_fields      CHECK ((kind = 'us_bank') = (routing_number IS NOT NULL)
                                     AND (kind = 'us_bank') = (account_type IS NOT NULL)),
    CONSTRAINT foreign_fields CHECK ((kind = 'foreign_bank') = (scheme IS NOT NULL)),
    CONSTRAINT bacs_fields    CHECK (COALESCE(scheme = 'bacs', false) = (sort_code IS NOT NULL)),
    CONSTRAINT sepa_wire_fields CHECK (COALESCE(scheme IN ('sepa', 'wire'), false) = (country IS NOT NULL)
                                       AND (bic IS NULL OR COALESCE(scheme IN ('sepa', 'wire'), false))
                                       AND (bic IS NOT NULL OR NOT COALESCE(scheme = 'wire', false))),
    CONSTRAINT card_fields    CHECK ((kind = 'card') = (card_brand IS NOT NULL)
                                     AND (kind = 'card') = (card_exp_month IS NOT NULL)
                                     AND (kind = 'card') = (card_exp_year IS NOT NULL)),
    -- Bank accounts hold their scheme's currency; cards take any.
    CONSTRAINT kind_currency CHECK (
        CASE
            WHEN kind = 'us_bank' THEN currency = 'USD'
            WHEN scheme = 'bacs' THEN currency = 'GBP'
            WHEN scheme = 'sepa' THEN currency = 'EUR'
            WHEN scheme = 'wire' THEN currency IN ('CAD', 'MXN', 'CHF', 'JPY', 'AUD')
            ELSE true
        END)
);

CREATE INDEX external_accounts_status_idx ON external_accounts (status, id DESC);
-- A bank account or card can only be open once (it can be opened again after closing).
CREATE UNIQUE INDEX external_accounts_open_fingerprint_idx
    ON external_accounts (fingerprint) WHERE status <> 'closed';
-- Settlement asks for the ones still sealed under an old reference.
CREATE INDEX external_accounts_reseal_idx ON external_accounts (id) WHERE sealed_ref <> account_ref;

-- ---- BIL-: billers, paid by ACH to a linked EXT- US bank account ----

CREATE TABLE billing_accounts (
    id              BIGSERIAL   PRIMARY KEY,
    account_ref     TEXT        NOT NULL UNIQUE CHECK (account_ref ~ '^BIL-[0-9]{8,}$'),
    family          TEXT        NOT NULL DEFAULT 'billing' CHECK (family = 'billing'),
    -- The biller, e.g. "City Power".
    name            TEXT        NOT NULL CHECK (name <> ''),
    currency        TEXT        NOT NULL DEFAULT 'USD' CHECK (currency = 'USD'),
    status          TEXT        NOT NULL DEFAULT 'active'
                                CHECK (status IN ('active', 'frozen', 'closed')),
    -- The biller's own bank account (a us_bank one; the Broker checks).
    linked_account  TEXT        NOT NULL REFERENCES external_accounts (account_ref),
    -- The customer's account number with the biller, sealed and bound to account_ref.
    number_sealed   BYTEA       NOT NULL CHECK (length(number_sealed) > 41),
    number_masked   TEXT        NOT NULL CHECK (number_masked ~ '^X*[A-Z0-9]{0,4}$'),
    fingerprint     BYTEA       NOT NULL CHECK (length(fingerprint) = 32),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    FOREIGN KEY (account_ref, family) REFERENCES account_refs (account_ref, family)
);

CREATE INDEX billing_accounts_status_idx ON billing_accounts (status, id DESC);
CREATE UNIQUE INDEX billing_accounts_open_fingerprint_idx
    ON billing_accounts (fingerprint) WHERE status <> 'closed';

-- ---- Carry the existing accounts over as EXT- ----

INSERT INTO account_refs (account_ref, family)
SELECT 'EXT-' || substr(account_ref, 5), 'external' FROM accounts;

INSERT INTO external_accounts (account_ref, name, currency, status, kind, scheme,
        routing_number, account_type, sort_code, bic, country, card_brand, card_exp_month,
        card_exp_year, number_sealed, number_masked, fingerprint, sealed_ref,
        created_at, updated_at)
SELECT 'EXT-' || substr(account_ref, 5), name, currency, status,
       CASE kind WHEN 'uk_bank' THEN 'foreign_bank' WHEN 'eu_bank' THEN 'foreign_bank' ELSE kind END,
       CASE kind WHEN 'uk_bank' THEN 'bacs' WHEN 'eu_bank' THEN 'sepa' END,
       routing_number, account_type, sort_code, bic, country, card_brand, card_exp_month,
       card_exp_year, number_sealed, number_masked, fingerprint, account_ref,
       created_at, updated_at
FROM accounts
ORDER BY id;

-- Instructions now point at the reference registry, under the new references.
ALTER TABLE payment_instructions
    DROP CONSTRAINT IF EXISTS payment_instructions_debtor_account_fkey,
    DROP CONSTRAINT IF EXISTS payment_instructions_creditor_account_fkey;
UPDATE payment_instructions
SET debtor_account = 'EXT-' || substr(debtor_account, 5),
    creditor_account = 'EXT-' || substr(creditor_account, 5)
WHERE debtor_account LIKE 'ACC-%' OR creditor_account LIKE 'ACC-%';
ALTER TABLE payment_instructions
    ADD CONSTRAINT payment_instructions_debtor_account_fkey
        FOREIGN KEY (debtor_account) REFERENCES account_refs (account_ref),
    ADD CONSTRAINT payment_instructions_creditor_account_fkey
        FOREIGN KEY (creditor_account) REFERENCES account_refs (account_ref);

DROP TABLE accounts;

-- ---- Bill payments and book transfers ----

ALTER TABLE payment_instructions
    DROP CONSTRAINT payment_instructions_kind_check,
    ADD CONSTRAINT payment_instructions_kind_check
        CHECK (kind IN ('payment', 'transfer', 'disbursement', 'bill_payment')),
    DROP CONSTRAINT payment_instructions_rail_check,
    ADD CONSTRAINT payment_instructions_rail_check
        CHECK (rail IN ('book', 'ach', 'bacs', 'sepa', 'card')),
    -- A book transfer completes at once, in the transaction that creates it, without a
    -- batch; everything else still has a batch exactly when it's past pending.
    DROP CONSTRAINT batch_matches_status,
    ADD CONSTRAINT batch_matches_status
        CHECK ((batch_id IS NULL) = (status IN ('pending', 'cancelled') OR rail = 'book')),
    ADD CONSTRAINT book_is_completed CHECK (rail <> 'book' OR status = 'completed');

-- ---- Reading every family at once ----

-- What may leave the Broker about any account (no sealed numbers, no fingerprints).
-- Each family's id is its own table's.
CREATE VIEW account_directory AS
    SELECT 'bank'::text AS family, id, account_ref, name, currency, status, kind,
           NULL::text AS scheme, routing_number, account_type, NULL::text AS sort_code,
           NULL::text AS bic, NULL::text AS country,
           CASE kind WHEN 'credit_card' THEN 'bank' END AS card_brand,
           card_exp_month, card_exp_year, credit_limit_minor, NULL::text AS linked_account,
           number_masked, created_at, updated_at
    FROM bank_accounts
    UNION ALL
    SELECT 'external', id, account_ref, name, currency, status, kind, scheme,
           routing_number, account_type, sort_code, bic, country, card_brand,
           card_exp_month, card_exp_year, NULL::bigint, NULL::text, number_masked,
           created_at, updated_at
    FROM external_accounts
    UNION ALL
    SELECT 'billing', id, account_ref, name, currency, status, 'biller', NULL, NULL, NULL,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, linked_account, number_masked,
           created_at, updated_at
    FROM billing_accounts;

-- What a transaction file needs about each account: its sealed number and the reference
-- it's bound to. A biller is paid into its linked bank account, so it carries that
-- account's routing number, type and number, plus the customer's number with the
-- biller.
CREATE VIEW account_seals AS
    SELECT account_ref, account_ref AS sealed_ref, number_sealed,
           NULL::bytea AS customer_number_sealed,
           NULL::text AS payee_routing_number, NULL::text AS payee_account_type
    FROM bank_accounts
    UNION ALL
    SELECT account_ref, sealed_ref, number_sealed, NULL, NULL, NULL
    FROM external_accounts
    UNION ALL
    SELECT b.account_ref, e.sealed_ref, e.number_sealed, b.number_sealed,
           e.routing_number, e.account_type
    FROM billing_accounts b JOIN external_accounts e ON e.account_ref = b.linked_account;
