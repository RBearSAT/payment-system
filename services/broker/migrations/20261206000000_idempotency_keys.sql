-- Idempotency keys on instructions.
--
-- Every request that creates an instruction now carries an Idempotency-Key header. The
-- Broker keeps it with the instruction, and a second request with the same key (from the
-- same person) gets that instruction back instead of a new one: a retry after a lost
-- answer, or a form sent twice, can't pay twice. Instructions from before have none.

ALTER TABLE payment_instructions
    ADD COLUMN idempotency_key TEXT
        CHECK (idempotency_key ~ '^[A-Za-z0-9_-]{16,64}$');

-- One instruction per key per person. Concurrent requests with the same key: one
-- inserts, the other hits this and is answered with the first.
CREATE UNIQUE INDEX payment_instructions_idempotency
    ON payment_instructions (submitted_by, idempotency_key)
    WHERE idempotency_key IS NOT NULL;
