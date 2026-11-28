-- The ledger: what each of the Bank's own accounts (ACC-) holds.
--
-- A double-entry journal: every entry has lines that sum to zero in each currency,
-- between customer accounts (ACC-…) and the Bank's own books (GL:…):
--
--   GL:opening          opening balances given when the ledger began
--   GL:cash             cash paid in at the Bank (an admin's cash deposit)
--   GL:card-purchases   what card holders bought (an admin posts each charge)
--   GL:clearing:<rail>  money on its way out or in through a rail (ACH, checks, …)
--
-- A deposit's balance is the sum of its lines; what it may spend (available) is that
-- less its holds: payments out of it still pending or submitted. A card's balance is
-- negative while something is owed on it.
--
-- Entries are only ever added: the Broker's role may not change or remove them.

CREATE TABLE ledger_entries (
    id             BIGSERIAL   PRIMARY KEY,
    at             TIMESTAMPTZ NOT NULL DEFAULT now(),
    kind           TEXT        NOT NULL
                   CHECK (kind IN ('opening', 'cash_deposit', 'card_charge', 'book', 'settled')),
    -- The instruction that moved the money (book and settled entries only).
    instruction_id BIGINT      REFERENCES payment_instructions (id),
    -- Who recorded it, as in the audit log.
    actor          TEXT        NOT NULL CHECK (actor <> ''),
    memo           TEXT        NOT NULL DEFAULT '' CHECK (length(memo) <= 200),
    CONSTRAINT entry_instruction CHECK ((kind IN ('book', 'settled')) = (instruction_id IS NOT NULL))
);

-- An instruction moves money once.
CREATE UNIQUE INDEX ledger_entries_one_per_instruction
    ON ledger_entries (instruction_id) WHERE instruction_id IS NOT NULL;

CREATE TABLE ledger_lines (
    id           BIGSERIAL PRIMARY KEY,
    entry_id     BIGINT    NOT NULL REFERENCES ledger_entries (id),
    account      TEXT      NOT NULL CHECK (account ~ '^(ACC-[0-9]{8,}|GL:[a-z][a-z:-]*)$'),
    currency     TEXT      NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    amount_minor BIGINT    NOT NULL CHECK (amount_minor <> 0)
);
CREATE INDEX ledger_lines_account ON ledger_lines (account);
CREATE INDEX ledger_lines_entry ON ledger_lines (entry_id);

-- Every entry balances: checked at commit, once all its lines are in.
CREATE FUNCTION ledger_entry_balances() RETURNS trigger AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM ledger_lines WHERE entry_id = NEW.entry_id
        GROUP BY currency HAVING sum(amount_minor) <> 0
    ) THEN
        RAISE EXCEPTION 'ledger entry % does not balance', NEW.entry_id;
    END IF;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

CREATE CONSTRAINT TRIGGER ledger_lines_balance
    AFTER INSERT ON ledger_lines
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION ledger_entry_balances();

-- What's posted to an account (positive: money in it; a card owes when negative).
CREATE FUNCTION ledger_posted(ref TEXT) RETURNS BIGINT AS $$
    SELECT COALESCE(sum(amount_minor), 0)::bigint FROM ledger_lines WHERE account = ref
$$ LANGUAGE sql STABLE;

-- What's held on an account: payments out of it not yet final, in dollars (a payment
-- abroad holds what it costs here, not what arrives).
CREATE FUNCTION ledger_held(ref TEXT) RETURNS BIGINT AS $$
    SELECT COALESCE(sum(COALESCE(source_amount_minor, amount_minor)), 0)::bigint
    FROM payment_instructions
    WHERE debtor_account = ref AND status IN ('pending', 'submitted') AND rail <> 'book'
$$ LANGUAGE sql STABLE;

-- Opening balances: $10,000 for each deposit that isn't closed.
WITH opened AS (
    INSERT INTO ledger_entries (kind, actor, memo)
    SELECT 'opening', 'migration', 'opening balance for ' || account_ref
    FROM bank_accounts
    WHERE kind = 'deposit' AND status <> 'closed'
    ORDER BY account_ref
    RETURNING id, memo
)
INSERT INTO ledger_lines (entry_id, account, currency, amount_minor)
SELECT id, substring(memo FROM 'ACC-[0-9]+$'), 'USD', 1000000 FROM opened
UNION ALL
SELECT id, 'GL:opening', 'USD', -1000000 FROM opened;

INSERT INTO audit_log (actor, via, action, target, detail)
SELECT 'migration', 'setup', 'ledger.opening', account_ref,
       'opening balance of 10,000.00 USD: the ledger began'
FROM bank_accounts
WHERE kind = 'deposit' AND status <> 'closed'
ORDER BY account_ref;

-- Every account, as before, with its balance and holds (the Bank's own only).
DROP VIEW account_directory;
CREATE VIEW account_directory AS
    SELECT 'bank'::text AS family, id, account_ref, name, currency, status, kind,
           NULL::text AS scheme, routing_number, account_type, NULL::text AS sort_code,
           NULL::text AS bic, NULL::text AS country,
           CASE kind WHEN 'credit_card' THEN 'bank' END AS card_brand,
           card_exp_month, card_exp_year, credit_limit_minor, number_masked,
           created_at, updated_at, owner,
           NULL::bigint AS biller_id, NULL::text AS biller_name, NULL::text AS paid_by,
           ledger_posted(account_ref) AS balance_minor,
           ledger_held(account_ref) AS held_minor
    FROM bank_accounts
    UNION ALL
    SELECT 'external', id, account_ref, name, currency, status, kind, scheme,
           routing_number, account_type, sort_code, bic, country, card_brand,
           card_exp_month, card_exp_year, NULL::bigint, number_masked,
           created_at, updated_at, owner, NULL, NULL, NULL, NULL, NULL
    FROM external_accounts
    UNION ALL
    SELECT 'billing', b.id, b.account_ref, b.name, b.currency, b.status, 'biller', NULL,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, b.number_masked,
           b.created_at, b.updated_at, b.owner,
           b.biller_id, r.name, biller_paid_by(r.routing_number), NULL, NULL
    FROM billing_accounts b LEFT JOIN billers r ON r.id = b.biller_id;
