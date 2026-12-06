-- Customer notices (services/broker/src/notices.rs): what the Bank tells a person about
-- their own accounts and payments. Each is written in the same transaction as the event
-- it tells of (and its audit row), for the account's owner (an Identity user name, as in
-- bank_accounts.owner):
--
-- | kind              | when                                                          |
-- |-------------------|---------------------------------------------------------------|
-- | dormant           | the Broker makes a deposit dormant                            |
-- | reactivated       | a dormant deposit is active again                             |
-- | status            | an admin freezes, unfreezes or closes an account              |
-- | owner             | an account is given to someone else (old and new owner)       |
-- | payment_failed    | a payment couldn't be sent, or the bank reported it failed    |
-- | statement         | a month closed: its statement is ready                        |
--
-- The text never holds a full account number. Opening the Notices page marks what it
-- shows as read; notices older than 12 months are removed as the Broker closes the days.

CREATE TABLE notices (
    id             BIGSERIAL PRIMARY KEY,
    owner          TEXT NOT NULL CHECK (owner ~ '^[A-Za-z0-9._@-]{1,64}$'),
    kind           TEXT NOT NULL CHECK (kind IN ('dormant', 'reactivated', 'status', 'owner',
                                                 'payment_failed', 'statement')),
    account_ref    TEXT,
    instruction_id BIGINT,
    message        TEXT NOT NULL CHECK (length(message) BETWEEN 1 AND 500),
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    read_at        TIMESTAMPTZ
);

-- A person's notices, newest first; and their unread ones, counted on every page.
CREATE INDEX notices_owner ON notices (owner, id DESC);
CREATE INDEX notices_unread ON notices (owner) WHERE read_at IS NULL;
-- The 12-month pruning.
CREATE INDEX notices_created ON notices (created_at);
-- One statement notice per account and month, even if a month end is run again.
CREATE UNIQUE INDEX notices_one_statement ON notices (account_ref, message)
    WHERE kind = 'statement';
