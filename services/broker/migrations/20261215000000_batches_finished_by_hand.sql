-- A batch claimed by an outbox that's gone for good can be finished by an admin, from
-- the Settlement app's batch page: released, or marked written when it was sent. The
-- Settlement app that wrote its file is gone, so no one has its SHA-256 (and, for ACH
-- and checks, maybe not its name): such a batch is marked `by_hand`, and only then may
-- it be written without them.
ALTER TABLE settlement_batches
    ADD COLUMN by_hand BOOLEAN NOT NULL DEFAULT false,
    DROP CONSTRAINT written_has_file,
    ADD CONSTRAINT written_has_file CHECK (
        CASE
            WHEN status = 'written' AND NOT by_hand
                THEN file_name IS NOT NULL AND file_sha256 IS NOT NULL
            WHEN status = 'written' THEN file_sha256 IS NULL
            ELSE file_name IS NULL AND file_sha256 IS NULL
        END),
    ADD CONSTRAINT by_hand_is_finished CHECK (NOT by_hand OR status <> 'claimed');
