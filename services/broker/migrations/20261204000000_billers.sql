-- The biller directory and check payments (Phase 8, step 3).
--
-- A biller is a company people pay bills to, shared by everyone. Every biller has a
-- mailing address and is paid by check there until an admin adds its bank account; then
-- by ACH. A bill (billing_accounts) is one person's account with one biller: the biller,
-- their account number with it (sealed) and a nickname (`name`).

CREATE TABLE billers (
    id              BIGSERIAL   PRIMARY KEY,
    name            TEXT        NOT NULL CHECK (char_length(name) BETWEEN 2 AND 60),
    category        TEXT        NOT NULL CHECK (category IN ('utility', 'card_issuer',
                                    'telecom', 'insurance', 'loan', 'government', 'other')),
    address_line1   TEXT        NOT NULL CHECK (address_line1 <> '' AND char_length(address_line1) <= 60),
    address_line2   TEXT        NOT NULL DEFAULT '' CHECK (char_length(address_line2) <= 60),
    city            TEXT        NOT NULL CHECK (city <> '' AND char_length(city) <= 40),
    state           TEXT        NOT NULL CHECK (state ~ '^[A-Z]{2}$'),
    postal_code     TEXT        NOT NULL CHECK (postal_code ~ '^[0-9]{5}(-[0-9]{4})?$'),
    -- Its own bank account, when an admin has added it: then it's paid by ACH. The
    -- routing number and type are plain; the number is sealed under `biller:<id>`.
    routing_number  TEXT        CHECK (routing_number ~ '^[0-9]{9}$'),
    account_type    TEXT        CHECK (account_type IN ('checking', 'savings')),
    number_sealed   BYTEA       CHECK (length(number_sealed) > 41),
    number_masked   TEXT        CHECK (number_masked ~ '^X*[0-9]{0,4}$'),
    fingerprint     BYTEA       CHECK (length(fingerprint) = 32),
    status          TEXT        NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'retired')),
    -- Who added it (an Identity user name).
    added_by        TEXT        NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT billers_bank_all_or_nothing CHECK (
        (routing_number IS NULL) = (account_type IS NULL)
        AND (routing_number IS NULL) = (number_sealed IS NULL)
        AND (routing_number IS NULL) = (number_masked IS NULL)
        AND (routing_number IS NULL) = (fingerprint IS NULL))
);

-- One active biller per name and ZIP code: adding it again finds the one there is.
CREATE UNIQUE INDEX billers_active_name_idx
    ON billers (lower(name), postal_code) WHERE status = 'active';
CREATE INDEX billers_name_idx ON billers (lower(name));

-- ---- Bills point at a biller ----
--
-- Bills used to name the biller's bank account (an EXT- account of the bill's owner).
-- None exist in the cluster; any elsewhere (a development database) are closed and keep
-- their history, since a biller needs an address they never had.

ALTER TABLE billing_accounts
    ADD COLUMN biller_id BIGINT REFERENCES billers (id);

UPDATE billing_accounts SET status = 'closed', updated_at = now() WHERE status <> 'closed';

DROP VIEW account_seals;
DROP VIEW account_directory;

ALTER TABLE billing_accounts
    DROP COLUMN linked_account,
    ADD CONSTRAINT billing_accounts_open_has_biller
        CHECK (biller_id IS NOT NULL OR status = 'closed');

CREATE INDEX billing_accounts_biller_idx ON billing_accounts (biller_id);

-- How a biller is paid, from its columns.
CREATE FUNCTION biller_paid_by(routing_number TEXT) RETURNS TEXT
    LANGUAGE sql IMMUTABLE AS
$$ SELECT CASE WHEN routing_number IS NULL THEN 'check' ELSE 'ach' END $$;

-- As in the owners migration, with the biller in place of the linked bank account.
CREATE VIEW account_directory AS
    SELECT 'bank'::text AS family, id, account_ref, name, currency, status, kind,
           NULL::text AS scheme, routing_number, account_type, NULL::text AS sort_code,
           NULL::text AS bic, NULL::text AS country,
           CASE kind WHEN 'credit_card' THEN 'bank' END AS card_brand,
           card_exp_month, card_exp_year, credit_limit_minor, number_masked,
           created_at, updated_at, owner,
           NULL::bigint AS biller_id, NULL::text AS biller_name, NULL::text AS paid_by
    FROM bank_accounts
    UNION ALL
    SELECT 'external', id, account_ref, name, currency, status, kind, scheme,
           routing_number, account_type, sort_code, bic, country, card_brand,
           card_exp_month, card_exp_year, NULL::bigint, number_masked,
           created_at, updated_at, owner, NULL, NULL, NULL
    FROM external_accounts
    UNION ALL
    SELECT 'billing', b.id, b.account_ref, b.name, b.currency, b.status, 'biller', NULL,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, b.number_masked,
           b.created_at, b.updated_at, b.owner,
           b.biller_id, r.name, biller_paid_by(r.routing_number)
    FROM billing_accounts b LEFT JOIN billers r ON r.id = b.biller_id;

-- What a transaction file needs about each account. A bill is paid to its biller: by
-- ACH into the biller's bank account (its number sealed under `biller:<id>`), or by a
-- check to its address (no number: number_sealed is empty). Either way the customer's
-- number with the biller goes with it.
CREATE VIEW account_seals AS
    SELECT account_ref, account_ref AS sealed_ref, number_sealed,
           NULL::bytea AS customer_number_sealed,
           NULL::text AS payee_routing_number, NULL::text AS payee_account_type,
           NULL::text AS payee_name, NULL::text AS payee_line1, NULL::text AS payee_line2,
           NULL::text AS payee_city, NULL::text AS payee_state, NULL::text AS payee_postal_code
    FROM bank_accounts
    UNION ALL
    SELECT account_ref, sealed_ref, number_sealed, NULL, NULL, NULL,
           NULL, NULL, NULL, NULL, NULL, NULL
    FROM external_accounts
    UNION ALL
    SELECT b.account_ref, 'biller:' || r.id, COALESCE(r.number_sealed, ''::bytea),
           b.number_sealed, r.routing_number, r.account_type,
           r.name, r.address_line1, r.address_line2, r.city, r.state, r.postal_code
    FROM billing_accounts b JOIN billers r ON r.id = b.biller_id;

-- ---- The check rail ----

ALTER TABLE payment_instructions
    DROP CONSTRAINT payment_instructions_rail_check,
    ADD CONSTRAINT payment_instructions_rail_check
        CHECK (rail IN ('book', 'ach', 'bacs', 'sepa', 'card', 'wire', 'check'));

ALTER TABLE settlement_batches
    DROP CONSTRAINT settlement_batches_rail_check,
    ADD CONSTRAINT settlement_batches_rail_check
        CHECK (rail IN ('ach', 'bacs', 'sepa', 'card', 'wire', 'check'));
