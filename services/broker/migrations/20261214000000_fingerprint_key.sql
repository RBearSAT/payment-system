-- Which fingerprint key every stored fingerprint was made with (see
-- src/fingerprint_key.rs). One row. NULL until the Broker first starts with this
-- migration: it then records the key it was given (or FINGERPRINT_KEY_OLD, if set).
-- Fingerprints are compared with each other (duplicates; book payees against deposits),
-- so they all use the one key, changed only by a rotation that replaces them all at once.
CREATE TABLE fingerprint_key (
    one        BOOLEAN     PRIMARY KEY DEFAULT true CHECK (one),
    active     TEXT        CHECK (active ~ '^[0-9a-f]{16}$'),
    changed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
INSERT INTO fingerprint_key (one) VALUES (true);
