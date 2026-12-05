-- Dormant deposits (common::accounts::DORMANT_AFTER_MONTHS, services/broker/src/dormancy.rs):
--
-- - A deposit nobody has used for 12 months becomes `dormant` as the Broker closes the
--   days: it still takes money in and earns interest, but pays nothing out.
-- - Its owner (or an admin) reactivates it, and that counts as using it: `reactivated_on`
--   is the day they did (the Bank's today), so the 12 months start again from then.
-- - `dormant_since` is the day it went dormant, for its pages; cleared on reactivation.
-- Only a deposit goes dormant.

ALTER TABLE bank_accounts DROP CONSTRAINT bank_accounts_status_check;
ALTER TABLE bank_accounts ADD CONSTRAINT bank_accounts_status_check
    CHECK (status IN ('pending_funding', 'active', 'dormant', 'frozen', 'closed'));
ALTER TABLE bank_accounts ADD CONSTRAINT dormant_is_a_deposit
    CHECK (status <> 'dormant' OR kind = 'deposit');

ALTER TABLE bank_accounts ADD COLUMN reactivated_on DATE;
ALTER TABLE bank_accounts ADD COLUMN dormant_since DATE;
ALTER TABLE bank_accounts ADD CONSTRAINT dormant_since_when_dormant
    CHECK ((status = 'dormant') = (dormant_since IS NOT NULL));

-- The last day a deposit was used (US Eastern): opened, reactivated, money in or out by
-- anything but the Bank's own interest and fees, or a payment made from it (even one
-- since cancelled: the owner was there).
CREATE FUNCTION deposit_last_used(ref TEXT, opened TIMESTAMPTZ, reactivated DATE) RETURNS DATE AS $$
    SELECT GREATEST(
        (opened AT TIME ZONE 'America/New_York')::date,
        reactivated,
        (SELECT max((e.at AT TIME ZONE 'America/New_York')::date)
         FROM ledger_lines l JOIN ledger_entries e ON e.id = l.entry_id
         WHERE l.account = ref AND e.kind NOT IN ('interest', 'fee', 'opening')),
        (SELECT max((i.created_at AT TIME ZONE 'America/New_York')::date)
         FROM payment_instructions i WHERE i.debtor_account = ref)
    )
$$ LANGUAGE sql STABLE;
