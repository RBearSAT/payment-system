-- Term deposits: certificates of deposit (CDs), common::certificates and
-- services/broker/src/certificates.rs.
--
-- - A deposit product may be a `certificate`: a term in months, a fixed APY and an
--   early-close penalty of so many days' interest; no monthly fee, never an overdraft or
--   a withdrawal limit, and a minimum opening deposit of at least 0.01. For ACH and the
--   bindings a CD is a savings account (account_type 'savings').
-- - A CD is funded once, at opening. Its term starts the day the opening deposit
--   arrives (`started_on`, `principal_minor`: what it held then), and it matures
--   `term_months` later (`matures_on`). It's never a payment's source, and takes no more
--   money in once funded (account_checks.rs); its interest compounds monthly as every
--   deposit's does (deposit_days.rs).
-- - Its owner chooses what happens at maturity: renew (the default) for another term on
--   the product's terms then, or pay out to a deposit of theirs (`pay_out_to`), which
--   closes it. A notice goes 30 days ahead (`notified_for`: the maturity it went for).
-- - Closing early pays its balance out less a penalty of `penalty_days` days' interest,
--   capped at the interest it earned this term, so its owner never gets back less than
--   the term began with. None in the 10 days after a renewal (`grace_ends`).
--
-- Only the Broker writes `certificates` (its role may add and change rows, never remove
-- them: src/database.rs).

ALTER TABLE deposit_products DROP CONSTRAINT deposit_products_kind_check;
ALTER TABLE deposit_products ADD CONSTRAINT deposit_products_kind_check
    CHECK (kind IN ('checking', 'savings', 'certificate'));

ALTER TABLE deposit_product_versions
    ADD COLUMN term_months  INTEGER CHECK (term_months BETWEEN 1 AND 120),
    ADD COLUMN penalty_days INTEGER CHECK (penalty_days BETWEEN 0 AND 730);
ALTER TABLE deposit_product_versions ADD CONSTRAINT term_with_penalty
    CHECK ((term_months IS NULL) = (penalty_days IS NULL));

-- What each kind may have (as common::products checks).
CREATE OR REPLACE FUNCTION deposit_version_suits_kind() RETURNS trigger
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
    IF (product_kind = 'certificate') <> (NEW.term_months IS NOT NULL) THEN
        RAISE EXCEPTION 'certificates, and only certificates, have a term'
            USING ERRCODE = 'check_violation';
    END IF;
    IF product_kind = 'certificate'
       AND (NEW.monthly_fee_minor <> 0 OR NEW.min_opening_minor < 1) THEN
        RAISE EXCEPTION 'a certificate has no monthly fee and opens with at least 0.01'
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END
$$;

-- A deposit's type is its product's kind; a certificate's is savings.
CREATE OR REPLACE FUNCTION deposit_matches_product() RETURNS trigger
    LANGUAGE plpgsql AS
$$
BEGIN
    IF NEW.kind = 'deposit' AND NEW.product_version_id IS NOT NULL
       AND NEW.account_type IS DISTINCT FROM (
        SELECT CASE p.kind WHEN 'certificate' THEN 'savings' ELSE p.kind END
        FROM deposit_product_versions v
        JOIN deposit_products p ON p.id = v.product_id
        WHERE v.id = NEW.product_version_id
    ) THEN
        RAISE EXCEPTION 'deposit % is %, but its product isn''t', NEW.account_ref, NEW.account_type
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END
$$;

CREATE TABLE certificates (
    account_ref     TEXT    PRIMARY KEY REFERENCES account_refs (account_ref)
                            CHECK (account_ref ~ '^ACC-[0-9]{8,}$'),
    -- The current term: from the day it was funded or last renewed. None until funded.
    started_on      DATE,
    matures_on      DATE,
    principal_minor BIGINT  CHECK (principal_minor >= 1),
    at_maturity     TEXT    NOT NULL DEFAULT 'renew' CHECK (at_maturity IN ('renew', 'pay_out')),
    pay_out_to      TEXT    CHECK (pay_out_to ~ '^ACC-[0-9]{8,}$' AND pay_out_to <> account_ref),
    -- After a renewal: it may be closed without a penalty before this day.
    grace_ends      DATE,
    -- The maturity the 30-day notice was sent for.
    notified_for    DATE,
    renewals        INTEGER NOT NULL DEFAULT 0 CHECK (renewals >= 0),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT term_is_whole CHECK (
        (started_on IS NULL) = (matures_on IS NULL)
        AND (started_on IS NULL) = (principal_minor IS NULL)
        AND (matures_on IS NULL OR matures_on > started_on)),
    CONSTRAINT pay_out_somewhere CHECK (at_maturity = 'renew' OR pay_out_to IS NOT NULL)
);
-- Day close: the ones maturing.
CREATE INDEX certificates_matures_on ON certificates (matures_on) WHERE matures_on IS NOT NULL;

-- A CD paid out (at maturity, or closed early) is its own kind of entry: a book entry
-- is always an instruction's.
ALTER TABLE ledger_entries DROP CONSTRAINT ledger_entries_kind_check;
ALTER TABLE ledger_entries ADD CONSTRAINT ledger_entries_kind_check
    CHECK (kind IN ('opening', 'cash_deposit', 'card_charge', 'book', 'settled',
                    'interest', 'fee', 'certificate'));

ALTER TABLE notices DROP CONSTRAINT notices_kind_check;
ALTER TABLE notices ADD CONSTRAINT notices_kind_check
    CHECK (kind IN ('dormant', 'reactivated', 'status', 'owner', 'payment_failed',
                    'statement', 'maturing', 'matured'));

-- Every account, as before, with a deposit's product kind and a CD's term.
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
           v.id AS product_version_id, v.version AS product_version,
           v.apy_bps, v.monthly_fee_minor, v.fee_waiver_balance_minor, v.min_opening_minor,
           v.overdraft_limit_minor, v.monthly_withdrawal_limit,
           p.kind AS product_kind, v.term_months, v.penalty_days,
           c.started_on AS cd_started_on, c.matures_on AS cd_matures_on,
           c.principal_minor AS cd_principal_minor, c.at_maturity AS cd_at_maturity,
           c.pay_out_to AS cd_pay_out_to, c.grace_ends AS cd_grace_ends
    FROM bank_accounts a
    LEFT JOIN deposit_product_versions v ON v.id = a.product_version_id
    LEFT JOIN deposit_products p ON p.id = v.product_id
    LEFT JOIN certificates c ON c.account_ref = a.account_ref
    UNION ALL
    SELECT 'external', id, account_ref, name, currency, status, kind, scheme,
           routing_number, account_type, sort_code, bic, country, card_brand,
           card_exp_month, card_exp_year, NULL::bigint, number_masked,
           created_at, updated_at, owner, NULL, NULL, NULL, NULL, NULL,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL
    FROM external_accounts
    UNION ALL
    SELECT 'billing', b.id, b.account_ref, b.name, b.currency, b.status, 'biller', NULL,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, b.number_masked,
           b.created_at, b.updated_at, b.owner,
           b.biller_id, r.name, biller_paid_by(r.routing_number), NULL, NULL,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL
    FROM billing_accounts b LEFT JOIN billers r ON r.id = b.biller_id;
