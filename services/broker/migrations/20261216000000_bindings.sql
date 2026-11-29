-- Bindings: keyed MACs (BINDING_KEY, which only the Broker and the Settlement app hold)
-- over what a transaction file is made from, so that writing to this database alone
-- can't change where money goes. See crates/sealing (Binder) and src/bindings.rs.

-- An instruction's: over who pays whom, how much and how (see
-- common::settlement::instruction_binding_input). NULL until the Broker binds it.
ALTER TABLE payment_instructions ADD COLUMN binding BYTEA;

-- Each account's (one row per account_ref in account_seals): over its whole settlement
-- party (common::settlement::party_binding_input), a bill's biller included. Made
-- again whenever any of that legitimately changes.
CREATE TABLE party_bindings (
    account_ref TEXT        PRIMARY KEY,
    binding     BYTEA       NOT NULL,
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- When the Broker bound everything from before bindings, once. The Broker may only add
-- a row here (src/database.rs), so this can't be undone to have it bind again whatever
-- the database holds by then.
CREATE TABLE binding_backfills (
    version INTEGER     PRIMARY KEY,
    done_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    parties BIGINT      NOT NULL,
    instructions BIGINT NOT NULL
);

-- Changes to what decides where money goes are logged by the database itself, whoever
-- makes them (the Broker's role, or anyone with the admin's): the columns changed,
-- never their values.
ALTER TABLE audit_log DROP CONSTRAINT audit_log_via_check;
ALTER TABLE audit_log ADD CONSTRAINT audit_log_via_check
    CHECK (via IN ('web apps', 'settlement', 'users app', 'setup', 'broker', 'database'));

CREATE FUNCTION audit_protected_change() RETURNS trigger
    LANGUAGE plpgsql AS
$$
DECLARE
    changed TEXT;
    who     TEXT := left(regexp_replace(current_user, '[^A-Za-z0-9._@-]', '_', 'g'), 64);
BEGIN
    SELECT string_agg(c, ', ' ORDER BY c) INTO changed
    FROM unnest(TG_ARGV) AS c
    WHERE to_jsonb(OLD) -> c IS DISTINCT FROM to_jsonb(NEW) -> c;
    IF changed IS NOT NULL THEN
        INSERT INTO audit_log (actor, via, action, target, detail)
        VALUES (who, 'database', 'database.change',
                TG_TABLE_NAME || ' ' || COALESCE(to_jsonb(NEW) ->> 'account_ref', to_jsonb(NEW) ->> 'id'),
                'changed ' || changed);
    END IF;
    RETURN NULL;
END
$$;

CREATE TRIGGER payment_instructions_protected AFTER UPDATE ON payment_instructions
    FOR EACH ROW EXECUTE FUNCTION audit_protected_change(
        'kind', 'amount_minor', 'currency', 'debtor_account', 'creditor_account', 'reference',
        'rail', 'source_amount_minor', 'source_currency', 'fx_rate', 'fx_fee_minor',
        'submitted_by', 'book_account');
CREATE TRIGGER bank_accounts_protected AFTER UPDATE ON bank_accounts
    FOR EACH ROW EXECUTE FUNCTION audit_protected_change(
        'account_ref', 'name', 'kind', 'routing_number', 'account_type', 'number_sealed');
CREATE TRIGGER external_accounts_protected AFTER UPDATE ON external_accounts
    FOR EACH ROW EXECUTE FUNCTION audit_protected_change(
        'account_ref', 'name', 'currency', 'kind', 'scheme', 'routing_number', 'account_type',
        'sort_code', 'bic', 'country', 'number_sealed', 'sealed_ref');
CREATE TRIGGER billing_accounts_protected AFTER UPDATE ON billing_accounts
    FOR EACH ROW EXECUTE FUNCTION audit_protected_change(
        'account_ref', 'name', 'biller_id', 'number_sealed');
CREATE TRIGGER billers_protected AFTER UPDATE ON billers
    FOR EACH ROW EXECUTE FUNCTION audit_protected_change(
        'name', 'address_line1', 'address_line2', 'city', 'state', 'postal_code',
        'routing_number', 'account_type', 'number_sealed');
