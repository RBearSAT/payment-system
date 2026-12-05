-- Opening deposits and the products' limits (common::products):
--
-- - A new deposit whose product has a minimum opening deposit is `pending_funding` until
--   its balance reaches it, then the Broker makes it active (ledger.rs). Only the Bank's
--   own accounts can be pending.
-- - The account directory carries each deposit's terms, so what it may spend (its
--   overdraft) and how many payments out it may make a month are shown with it.

ALTER TABLE bank_accounts DROP CONSTRAINT bank_accounts_status_check;
ALTER TABLE bank_accounts ADD CONSTRAINT bank_accounts_status_check
    CHECK (status IN ('pending_funding', 'active', 'frozen', 'closed'));
-- Only a deposit waits for its opening deposit.
ALTER TABLE bank_accounts ADD CONSTRAINT pending_is_a_deposit
    CHECK (status <> 'pending_funding' OR kind = 'deposit');

-- Counting a deposit's payments out in a month.
CREATE INDEX payment_instructions_debtor_date_idx
    ON payment_instructions (debtor_account, payment_date);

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
           v.overdraft_limit_minor, v.monthly_withdrawal_limit
    FROM bank_accounts a
    LEFT JOIN deposit_product_versions v ON v.id = a.product_version_id
    LEFT JOIN deposit_products p ON p.id = v.product_id
    UNION ALL
    SELECT 'external', id, account_ref, name, currency, status, kind, scheme,
           routing_number, account_type, sort_code, bic, country, card_brand,
           card_exp_month, card_exp_year, NULL::bigint, number_masked,
           created_at, updated_at, owner, NULL, NULL, NULL, NULL, NULL,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL
    FROM external_accounts
    UNION ALL
    SELECT 'billing', b.id, b.account_ref, b.name, b.currency, b.status, 'biller', NULL,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, b.number_masked,
           b.created_at, b.updated_at, b.owner,
           b.biller_id, r.name, biller_paid_by(r.routing_number), NULL, NULL,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL
    FROM billing_accounts b LEFT JOIN billers r ON r.id = b.biller_id;
