-- Every account belongs to a person, and every instruction records who submitted it:
-- an Identity user name (unique, and Identity never renames anyone), as audit_log.actor
-- and fx_quotes.issued_to already hold.
--
-- Accounts that exist already go to one person, named when the migration runs:
-- `broker migrate` passes EXISTING_DATA_OWNER as the setting payments.existing_owner.
-- Instructions take their submitter from their `instruction.create` row in the audit
-- log, and that same person when there is none (older instructions predate the log). A
-- database with no rows to fill needs no owner; one with rows and no owner is refused,
-- rather than filled with a made-up name.

ALTER TABLE bank_accounts     ADD COLUMN owner TEXT CHECK (owner ~ '^[A-Za-z0-9._@-]{1,64}$');
ALTER TABLE external_accounts ADD COLUMN owner TEXT CHECK (owner ~ '^[A-Za-z0-9._@-]{1,64}$');
ALTER TABLE billing_accounts  ADD COLUMN owner TEXT CHECK (owner ~ '^[A-Za-z0-9._@-]{1,64}$');
ALTER TABLE payment_instructions
    ADD COLUMN submitted_by TEXT CHECK (submitted_by ~ '^[A-Za-z0-9._@-]{1,64}$');

UPDATE payment_instructions i SET submitted_by = a.actor
FROM (SELECT DISTINCT ON (target) target, actor FROM audit_log
      WHERE action = 'instruction.create' ORDER BY target, id) a
WHERE a.target = 'instruction ' || i.id;

DO $$
DECLARE
    owner_name text := nullif(current_setting('payments.existing_owner', true), '');
BEGIN
    IF owner_name IS NULL THEN
        IF EXISTS (SELECT 1 FROM bank_accounts) OR EXISTS (SELECT 1 FROM external_accounts)
           OR EXISTS (SELECT 1 FROM billing_accounts)
           OR EXISTS (SELECT 1 FROM payment_instructions WHERE submitted_by IS NULL) THEN
            RAISE EXCEPTION 'this database has accounts or instructions with no owner yet: '
                'set EXISTING_DATA_OWNER to the Identity user who should own them, and run '
                '`broker migrate` again';
        END IF;
    ELSIF owner_name !~ '^[A-Za-z0-9._@-]{1,64}$' THEN
        RAISE EXCEPTION 'EXISTING_DATA_OWNER isn''t a valid user name';
    ELSE
        UPDATE bank_accounts     SET owner = owner_name WHERE owner IS NULL;
        UPDATE external_accounts SET owner = owner_name WHERE owner IS NULL;
        UPDATE billing_accounts  SET owner = owner_name WHERE owner IS NULL;
        UPDATE payment_instructions SET submitted_by = owner_name WHERE submitted_by IS NULL;
    END IF;
END $$;

ALTER TABLE bank_accounts     ALTER COLUMN owner SET NOT NULL;
ALTER TABLE external_accounts ALTER COLUMN owner SET NOT NULL;
ALTER TABLE billing_accounts  ALTER COLUMN owner SET NOT NULL;
ALTER TABLE payment_instructions ALTER COLUMN submitted_by SET NOT NULL;

-- An outside account or a bill can be open once per person, not once in the whole Bank:
-- two people may well pay the same landlord, and neither should learn the other has.
DROP INDEX external_accounts_open_fingerprint_idx;
CREATE UNIQUE INDEX external_accounts_open_fingerprint_idx
    ON external_accounts (owner, fingerprint) WHERE status <> 'closed';
DROP INDEX billing_accounts_open_fingerprint_idx;
CREATE UNIQUE INDEX billing_accounts_open_fingerprint_idx
    ON billing_accounts (owner, fingerprint) WHERE status <> 'closed';

-- A person's own accounts and instructions, newest first.
CREATE INDEX bank_accounts_owner_idx     ON bank_accounts (owner, id DESC);
CREATE INDEX external_accounts_owner_idx ON external_accounts (owner, id DESC);
CREATE INDEX billing_accounts_owner_idx  ON billing_accounts (owner, id DESC);
CREATE INDEX payment_instructions_submitted_by_idx ON payment_instructions (submitted_by, id DESC);
CREATE INDEX payment_instructions_debtor_idx   ON payment_instructions (debtor_account, id DESC);
CREATE INDEX payment_instructions_creditor_idx ON payment_instructions (creditor_account, id DESC);

-- The directory gains the owner (added last: a view can only grow at the end).
CREATE OR REPLACE VIEW account_directory AS
    SELECT 'bank'::text AS family, id, account_ref, name, currency, status, kind,
           NULL::text AS scheme, routing_number, account_type, NULL::text AS sort_code,
           NULL::text AS bic, NULL::text AS country,
           CASE kind WHEN 'credit_card' THEN 'bank' END AS card_brand,
           card_exp_month, card_exp_year, credit_limit_minor, NULL::text AS linked_account,
           number_masked, created_at, updated_at, owner
    FROM bank_accounts
    UNION ALL
    SELECT 'external', id, account_ref, name, currency, status, kind, scheme,
           routing_number, account_type, sort_code, bic, country, card_brand,
           card_exp_month, card_exp_year, NULL::bigint, NULL::text, number_masked,
           created_at, updated_at, owner
    FROM external_accounts
    UNION ALL
    SELECT 'billing', id, account_ref, name, currency, status, 'biller', NULL, NULL, NULL,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, linked_account, number_masked,
           created_at, updated_at, owner
    FROM billing_accounts;
