-- Instructions must refer to real accounts: a database backstop for the Broker's own
-- check (services/broker/src/account_checks.rs).
--
-- NOT VALID: enforced for every new instruction, but existing rows aren't re-checked,
-- because instructions created before accounts existed may name accounts that don't.
-- (Status updates don't touch these columns, so they're unaffected.)
ALTER TABLE payment_instructions
    ADD CONSTRAINT payment_instructions_debtor_account_fkey
        FOREIGN KEY (debtor_account) REFERENCES accounts (number) NOT VALID,
    ADD CONSTRAINT payment_instructions_creditor_account_fkey
        FOREIGN KEY (creditor_account) REFERENCES accounts (number) NOT VALID;
