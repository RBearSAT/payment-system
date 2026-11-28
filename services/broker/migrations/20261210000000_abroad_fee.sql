-- A flat fee on each payment abroad (phase 9): wire $25, Bacs $5, SEPA $5, charged to
-- the payer in dollars on top of what the currency costs. The quote fixes it, and the
-- instruction keeps what was charged. Payments from before the fee were charged none.
ALTER TABLE fx_quotes
    ADD COLUMN fee_minor BIGINT NOT NULL DEFAULT 0 CHECK (fee_minor >= 0);
ALTER TABLE fx_quotes ALTER COLUMN fee_minor DROP DEFAULT;

ALTER TABLE payment_instructions
    ADD COLUMN fx_fee_minor BIGINT CHECK (fx_fee_minor >= 0);
UPDATE payment_instructions SET fx_fee_minor = 0 WHERE fx_quote_id IS NOT NULL;
ALTER TABLE payment_instructions
    ADD CONSTRAINT fx_fee_with_fx CHECK ((fx_fee_minor IS NULL) = (fx_quote_id IS NULL));

-- What a deposit has promised: payments out not yet done, each at what it costs in
-- dollars, its fee included.
CREATE OR REPLACE FUNCTION ledger_held(ref TEXT) RETURNS BIGINT AS $$
    SELECT COALESCE(sum(COALESCE(source_amount_minor, amount_minor) + COALESCE(fx_fee_minor, 0)), 0)::bigint
    FROM payment_instructions
    WHERE debtor_account = ref AND status IN ('pending', 'submitted') AND rail <> 'book'
$$ LANGUAGE sql STABLE;
