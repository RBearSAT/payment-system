-- Paying someone at this Bank (Phase 8, step 2). They're added like any payee: an
-- external US bank account, with this Bank's routing number. The Broker can't unseal its
-- number (it holds only the public key), so when such a payee is added it also stores
-- the fingerprint a deposit account with that number has (`bank:<number>`): paying the
-- payee matches that deposit and books the money to it at once.

ALTER TABLE external_accounts
    ADD COLUMN book_fingerprint BYTEA,
    ADD CONSTRAINT external_accounts_book_fingerprint_us_bank
        CHECK (book_fingerprint IS NULL OR kind = 'us_bank');

-- The deposit account a book payment to such a payee went to. The payee (the EXT-
-- account) stays the creditor on record, so the payer never learns the deposit's ACC-
-- reference; the deposit's owner sees the payment through this column.
ALTER TABLE payment_instructions
    ADD COLUMN book_account TEXT,
    ADD CONSTRAINT payment_instructions_book_account_is_book
        CHECK (book_account IS NULL OR rail = 'book');

CREATE INDEX payment_instructions_book_account_idx
    ON payment_instructions (book_account) WHERE book_account IS NOT NULL;
