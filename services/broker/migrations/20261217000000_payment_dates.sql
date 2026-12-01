-- Payment dates (change request 2; see common::dates). Every instruction is to arrive
-- on its payment date, a weekday, and enters its window (it's being sent, and can no
-- longer change) on `sends_on`: the weekday before (book: the date itself; a check: 5
-- weekdays before). Instructions from before had neither: they're dated the day they
-- were made, so any still pending is due at once.
ALTER TABLE payment_instructions
    ADD COLUMN payment_date DATE,
    ADD COLUMN sends_on DATE,
    -- A payment abroad: when its exchange rate was fixed, as it was sent. Until then its
    -- fx_* columns hold the estimate it was made with.
    ADD COLUMN rate_fixed_at TIMESTAMPTZ;
UPDATE payment_instructions
SET payment_date = (created_at AT TIME ZONE 'America/New_York')::date,
    sends_on = (created_at AT TIME ZONE 'America/New_York')::date,
    rate_fixed_at = CASE WHEN fx_quote_id IS NOT NULL THEN created_at END;
ALTER TABLE payment_instructions
    ALTER COLUMN payment_date SET NOT NULL,
    ALTER COLUMN sends_on SET NOT NULL,
    ADD CONSTRAINT sends_by_payment_date CHECK (sends_on <= payment_date);

-- What's due: pending, by rail, oldest window first.
CREATE INDEX payment_instructions_due ON payment_instructions (rail, sends_on)
    WHERE status = 'pending';

-- What a deposit has promised: payments out being sent (funds are checked when a payment
-- enters its window, not when it's made), each at what it costs in dollars, its fee
-- included.
CREATE OR REPLACE FUNCTION ledger_held(ref TEXT) RETURNS BIGINT AS $$
    SELECT COALESCE(sum(COALESCE(source_amount_minor, amount_minor) + COALESCE(fx_fee_minor, 0)), 0)::bigint
    FROM payment_instructions
    WHERE debtor_account = ref AND status = 'submitted' AND rail <> 'book'
$$ LANGUAGE sql STABLE;

-- A payment's date and its rate are watched like the rest of what decides where money
-- goes.
DROP TRIGGER payment_instructions_protected ON payment_instructions;
CREATE TRIGGER payment_instructions_protected AFTER UPDATE ON payment_instructions
    FOR EACH ROW EXECUTE FUNCTION audit_protected_change(
        'kind', 'amount_minor', 'currency', 'debtor_account', 'creditor_account', 'reference',
        'rail', 'source_amount_minor', 'source_currency', 'fx_rate', 'fx_fee_minor',
        'submitted_by', 'book_account', 'payment_date');

-- A book transfer waits for its date (pending), then is posted (completed) or can't be
-- (failed), or is cancelled before it; it's never in a file (submitted).
ALTER TABLE payment_instructions
    DROP CONSTRAINT book_is_completed,
    ADD CONSTRAINT book_is_never_submitted CHECK (rail <> 'book' OR status <> 'submitted');

-- A payment that fails as it's sent (not enough money) is never in a file: failed, no
-- batch. One that's pending or cancelled is never in one either, nor a book transfer;
-- one submitted or completed on a filed rail always is.
ALTER TABLE payment_instructions
    DROP CONSTRAINT batch_matches_status,
    ADD CONSTRAINT batch_matches_status CHECK (
        CASE
            WHEN rail = 'book' OR status IN ('pending', 'cancelled') THEN batch_id IS NULL
            WHEN status = 'failed' THEN true
            ELSE batch_id IS NOT NULL
        END);
