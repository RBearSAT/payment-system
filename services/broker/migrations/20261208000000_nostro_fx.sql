-- Payments abroad: what their currency cost the Bank, and those left pending too long.
--
-- A payment abroad that completes is booked at the correspondent's rate (what it charged
-- for the currency), not at the quote the customer got: the ledger keeps the difference
-- as the Bank's exchange gain or loss (GL:fx-gain-loss), and each nostro account's
-- movements (GL:nostro:<currency>) to check against the correspondent's statement.
ALTER TABLE payment_instructions
    ADD COLUMN settled_rate      NUMERIC(18, 8) CHECK (settled_rate > 0),
    ADD COLUMN settled_usd_minor BIGINT         CHECK (settled_usd_minor > 0),
    ADD CONSTRAINT settled_together CHECK ((settled_rate IS NULL) = (settled_usd_minor IS NULL)),
    ADD CONSTRAINT settled_completed CHECK (settled_rate IS NULL OR status = 'completed');

-- The Bank cancels a payment abroad left pending too long (its quoted rate is too old),
-- and says why.
ALTER TABLE payment_instructions
    DROP CONSTRAINT failure_reason_is_failed,
    ADD CONSTRAINT failure_reason_is_failed
        CHECK (failure_reason IS NULL OR status IN ('failed', 'cancelled'));

CREATE INDEX payment_instructions_pending_abroad ON payment_instructions (created_at)
    WHERE status = 'pending' AND rail IN ('bacs', 'sepa', 'wire');

-- What the Broker does by itself (expiring those payments) is logged as its own.
ALTER TABLE audit_log
    DROP CONSTRAINT audit_log_via_check,
    ADD CONSTRAINT audit_log_via_check
        CHECK (via IN ('web apps', 'settlement', 'users app', 'setup', 'broker'));
