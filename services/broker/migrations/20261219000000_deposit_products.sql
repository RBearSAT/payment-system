-- Deposit products (common::products): what the Bank offers depositors, each with terms
-- that are versioned. A version is never changed once written (the Broker's role may
-- only add one: src/database.rs); new terms are a new version. Every deposit is on one
-- version, and stays on it until an admin moves it.
--
-- Deposits that exist already go to one of two seeded products with neutral terms
-- (Basic Checking, Basic Savings: no interest, no fee, no minimum, no overdraft, no
-- withdrawal limit), the one matching their account type, so nothing about them changes.
-- account_type stays on the deposit, set from its product's kind: it's part of what the
-- bindings cover, and a product never changes kind.

CREATE TABLE deposit_products (
    id         BIGSERIAL   PRIMARY KEY,
    name       TEXT        NOT NULL UNIQUE CHECK (name = btrim(name) AND length(name) BETWEEN 1 AND 60),
    kind       TEXT        NOT NULL CHECK (kind IN ('checking', 'savings')),
    status     TEXT        NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'retired')),
    created_by TEXT        NOT NULL CHECK (created_by <> ''),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE deposit_product_versions (
    id                       BIGSERIAL   PRIMARY KEY,
    product_id               BIGINT      NOT NULL REFERENCES deposit_products (id),
    version                  INTEGER     NOT NULL CHECK (version >= 1),
    apy_bps                  INTEGER     NOT NULL CHECK (apy_bps BETWEEN 0 AND 2000),
    monthly_fee_minor        BIGINT      NOT NULL CHECK (monthly_fee_minor BETWEEN 0 AND 10000),
    fee_waiver_balance_minor BIGINT      CHECK (fee_waiver_balance_minor BETWEEN 1 AND 100000000),
    min_opening_minor        BIGINT      NOT NULL CHECK (min_opening_minor BETWEEN 0 AND 100000000),
    overdraft_limit_minor    BIGINT      NOT NULL CHECK (overdraft_limit_minor BETWEEN 0 AND 1000000),
    monthly_withdrawal_limit INTEGER     CHECK (monthly_withdrawal_limit BETWEEN 1 AND 100),
    created_by               TEXT        NOT NULL CHECK (created_by <> ''),
    created_at               TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (product_id, version),
    CONSTRAINT waiver_needs_fee CHECK (fee_waiver_balance_minor IS NULL OR monthly_fee_minor > 0)
);

-- Overdrafts are for checking, withdrawal limits for savings (as common::products checks).
CREATE FUNCTION deposit_version_suits_kind() RETURNS trigger
    LANGUAGE plpgsql AS
$$
DECLARE
    product_kind TEXT;
BEGIN
    SELECT kind INTO product_kind FROM deposit_products WHERE id = NEW.product_id;
    IF NEW.overdraft_limit_minor > 0 AND product_kind <> 'checking' THEN
        RAISE EXCEPTION 'only checking products may allow an overdraft'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.monthly_withdrawal_limit IS NOT NULL AND product_kind <> 'savings' THEN
        RAISE EXCEPTION 'only savings products may limit withdrawals'
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER deposit_version_suits_kind BEFORE INSERT ON deposit_product_versions
    FOR EACH ROW EXECUTE FUNCTION deposit_version_suits_kind();

INSERT INTO deposit_products (name, kind, created_by)
VALUES ('Basic Checking', 'checking', 'migration'),
       ('Basic Savings', 'savings', 'migration');
INSERT INTO deposit_product_versions (product_id, version, apy_bps, monthly_fee_minor,
                                      min_opening_minor, overdraft_limit_minor, created_by)
SELECT id, 1, 0, 0, 0, 0, 'migration' FROM deposit_products ORDER BY id;

ALTER TABLE bank_accounts
    ADD COLUMN product_version_id BIGINT REFERENCES deposit_product_versions (id);

UPDATE bank_accounts a SET product_version_id = v.id
FROM deposit_product_versions v JOIN deposit_products p ON p.id = v.product_id
WHERE a.kind = 'deposit' AND p.created_by = 'migration' AND p.kind = a.account_type;

INSERT INTO audit_log (actor, via, action, target, detail)
SELECT 'migration', 'setup', 'account.product', 'account ' || a.account_ref,
       'on ' || p.name || ' v1: deposit products began'
FROM bank_accounts a
JOIN deposit_product_versions v ON v.id = a.product_version_id
JOIN deposit_products p ON p.id = v.product_id
ORDER BY a.account_ref;

ALTER TABLE bank_accounts ADD CONSTRAINT deposit_product
    CHECK ((kind = 'deposit') = (product_version_id IS NOT NULL));

CREATE INDEX bank_accounts_product_version_idx
    ON bank_accounts (product_version_id) WHERE product_version_id IS NOT NULL;

-- A deposit's type is its product's kind, whatever version it moves to.
CREATE FUNCTION deposit_matches_product() RETURNS trigger
    LANGUAGE plpgsql AS
$$
BEGIN
    IF NEW.kind = 'deposit' AND NEW.product_version_id IS NOT NULL
       AND NEW.account_type IS DISTINCT FROM (
        SELECT p.kind FROM deposit_product_versions v
        JOIN deposit_products p ON p.id = v.product_id
        WHERE v.id = NEW.product_version_id
    ) THEN
        RAISE EXCEPTION 'deposit % is %, but its product isn''t', NEW.account_ref, NEW.account_type
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER bank_accounts_match_product
    BEFORE INSERT OR UPDATE OF product_version_id, account_type ON bank_accounts
    FOR EACH ROW EXECUTE FUNCTION deposit_matches_product();

-- Every account, as before, with a deposit's product and version.
DROP VIEW account_directory;
CREATE VIEW account_directory AS
    SELECT 'bank'::text AS family, a.id, a.account_ref, a.name, a.currency, a.status, a.kind,
           NULL::text AS scheme, a.routing_number, a.account_type, NULL::text AS sort_code,
           NULL::text AS bic, NULL::text AS country,
           CASE a.kind WHEN 'credit_card' THEN 'bank' END AS card_brand,
           a.card_exp_month, a.card_exp_year, a.credit_limit_minor, a.number_masked,
           a.created_at, a.updated_at, a.owner,
           NULL::bigint AS biller_id, NULL::text AS biller_name, NULL::text AS paid_by,
           ledger_posted(a.account_ref) AS balance_minor,
           ledger_held(a.account_ref) AS held_minor,
           p.id AS product_id, p.name AS product_name,
           v.id AS product_version_id, v.version AS product_version
    FROM bank_accounts a
    LEFT JOIN deposit_product_versions v ON v.id = a.product_version_id
    LEFT JOIN deposit_products p ON p.id = v.product_id
    UNION ALL
    SELECT 'external', id, account_ref, name, currency, status, kind, scheme,
           routing_number, account_type, sort_code, bic, country, card_brand,
           card_exp_month, card_exp_year, NULL::bigint, number_masked,
           created_at, updated_at, owner, NULL, NULL, NULL, NULL, NULL,
           NULL, NULL, NULL, NULL
    FROM external_accounts
    UNION ALL
    SELECT 'billing', b.id, b.account_ref, b.name, b.currency, b.status, 'biller', NULL,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, b.number_masked,
           b.created_at, b.updated_at, b.owner,
           b.biller_id, r.name, biller_paid_by(r.routing_number), NULL, NULL,
           NULL, NULL, NULL, NULL
    FROM billing_accounts b LEFT JOIN billers r ON r.id = b.biller_id;
