-- Interest and monthly fees on deposits (deposit_days.rs).
--
-- The Broker closes each day (a US Eastern day) once it's over, by itself:
--
-- - Every deposit not closed gets a row in deposit_accruals: its balance at the end of
--   the day, and the interest that balance earned that day (in fractions of a cent),
--   at the daily rate that compounds monthly to its product's APY. A balance of zero or
--   less earns nothing.
-- - On a month's last day, each deposit's interest for the month is paid, rounded to
--   the cent (GL:interest-expense to the deposit), and its product's monthly fee is
--   charged (the deposit to GL:fee-income) unless its balance stayed at or above the
--   fee waiver every day of the month. A deposit opened that month pays no fee.
--   deposit_month_ends records what that paid and charged.
--
-- A day is closed once: its deposit_days row is the record that it was. Nothing here is
-- ever changed afterwards (the Broker may only add rows).

ALTER TABLE ledger_entries DROP CONSTRAINT ledger_entries_kind_check;
ALTER TABLE ledger_entries ADD CONSTRAINT ledger_entries_kind_check
    CHECK (kind IN ('opening', 'cash_deposit', 'card_charge', 'book', 'settled',
                    'interest', 'fee'));

CREATE TABLE deposit_days (
    day        DATE        PRIMARY KEY,
    closed_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- "broker" when it closed by itself; else the admin who asked for missed days.
    closed_by  TEXT        NOT NULL CHECK (closed_by <> ''),
    -- Deposits not closed at the end of the day.
    deposits   INT         NOT NULL CHECK (deposits >= 0),
    -- Interest earned that day, every deposit together, in cents (fractions kept).
    accrued    NUMERIC(24, 8) NOT NULL CHECK (accrued >= 0)
);

CREATE TABLE deposit_accruals (
    account_ref   TEXT    NOT NULL CHECK (account_ref ~ '^ACC-[0-9]{8,}$'),
    day           DATE    NOT NULL REFERENCES deposit_days (day),
    -- Its balance at the end of the day.
    balance_minor BIGINT  NOT NULL,
    -- The APY it earned at (its product version's, at the close).
    apy_bps       INT     NOT NULL CHECK (apy_bps >= 0),
    -- Interest earned that day, in cents (fractions kept).
    accrued       NUMERIC(24, 8) NOT NULL CHECK (accrued >= 0),
    PRIMARY KEY (account_ref, day)
);
CREATE INDEX deposit_accruals_day ON deposit_accruals (day);

-- A month's last day: the interest paid and the fees charged.
CREATE TABLE deposit_month_ends (
    day                 DATE   PRIMARY KEY REFERENCES deposit_days (day),
    interest_paid_minor BIGINT NOT NULL CHECK (interest_paid_minor >= 0),
    interest_paid_to    INT    NOT NULL CHECK (interest_paid_to >= 0),
    fees_minor          BIGINT NOT NULL CHECK (fees_minor >= 0),
    fees_charged        INT    NOT NULL CHECK (fees_charged >= 0),
    fees_waived         INT    NOT NULL CHECK (fees_waived >= 0),
    CONSTRAINT last_day_of_month CHECK (extract(day FROM day + 1) = 1)
);
