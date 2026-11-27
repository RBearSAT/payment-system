-- Bacs, SEPA and wire files go to the correspondent bank, which answers for each payment
-- a little later. A batch keeps the correspondent's id for its file, to ask; a failed
-- instruction keeps the reason it gave.

ALTER TABLE settlement_batches
    DROP CONSTRAINT settlement_batches_rail_check,
    ADD CONSTRAINT settlement_batches_rail_check
        CHECK (rail IN ('ach', 'bacs', 'sepa', 'card', 'wire')),
    ADD COLUMN correspondent_file_id TEXT CHECK (correspondent_file_id ~ '^[A-Za-z0-9-]{1,64}$'),
    ADD CONSTRAINT correspondent_file_is_written
        CHECK (correspondent_file_id IS NULL OR status = 'written');

ALTER TABLE payment_instructions
    ADD COLUMN failure_reason TEXT CHECK (char_length(failure_reason) BETWEEN 1 AND 200),
    ADD CONSTRAINT failure_reason_is_failed CHECK (failure_reason IS NULL OR status = 'failed');
