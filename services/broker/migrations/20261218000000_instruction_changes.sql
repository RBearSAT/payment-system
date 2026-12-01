-- Change request 2: a pending instruction's amount and payment date can change before its
-- window opens (see instructions.rs `change`). The database logs every change to them
-- with the old and new values (they aren't secret); the other protected columns, as
-- before, by name only.
CREATE FUNCTION audit_instruction_change() RETURNS trigger
    LANGUAGE plpgsql AS
$$
DECLARE
    changed TEXT;
    shown   TEXT;
    who     TEXT := left(regexp_replace(current_user, '[^A-Za-z0-9._@-]', '_', 'g'), 64);
BEGIN
    SELECT string_agg(c, ', ' ORDER BY c) INTO changed
    FROM unnest(TG_ARGV) AS c
    WHERE to_jsonb(OLD) -> c IS DISTINCT FROM to_jsonb(NEW) -> c;
    SELECT string_agg(c || ' ' || (to_jsonb(OLD) ->> c) || ' → ' || (to_jsonb(NEW) ->> c), '; '
                      ORDER BY c) INTO shown
    FROM unnest(ARRAY['amount_minor', 'payment_date']) AS c
    WHERE to_jsonb(OLD) -> c IS DISTINCT FROM to_jsonb(NEW) -> c;
    IF changed IS NOT NULL THEN
        INSERT INTO audit_log (actor, via, action, target, detail)
        VALUES (who, 'database', 'database.change', 'payment_instructions ' || NEW.id,
                'changed ' || changed || COALESCE(' (' || shown || ')', ''));
    END IF;
    RETURN NULL;
END
$$;

DROP TRIGGER payment_instructions_protected ON payment_instructions;
CREATE TRIGGER payment_instructions_protected AFTER UPDATE ON payment_instructions
    FOR EACH ROW EXECUTE FUNCTION audit_instruction_change(
        'kind', 'amount_minor', 'currency', 'debtor_account', 'creditor_account', 'reference',
        'rail', 'source_amount_minor', 'source_currency', 'fx_rate', 'fx_fee_minor',
        'submitted_by', 'book_account', 'payment_date');
