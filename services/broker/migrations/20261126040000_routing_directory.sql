-- The routing directory: every US routing number that can receive ACH payments, and its
-- bank, from the Federal Reserve's FedACH directory file (crates/common/src/
-- routing_directory.rs). It starts empty; loading a file replaces all of it.
--
-- There's deliberately no foreign key from accounts.routing_number: a reload may drop a
-- routing number that an open account still uses.

CREATE TABLE routing_directory (
    routing_number     TEXT        PRIMARY KEY CHECK (routing_number ~ '^[0-9]{9}$'),
    main_office        BOOLEAN     NOT NULL,
    servicing_frb      TEXT        NOT NULL CHECK (servicing_frb ~ '^[0-9]{9}$'),
    -- 0 a Federal Reserve Bank, 1 active, 2 replaced by new_routing_number.
    record_type        SMALLINT    NOT NULL CHECK (record_type IN (0, 1, 2)),
    change_date        DATE,
    new_routing_number TEXT        CHECK (new_routing_number ~ '^[0-9]{9}$'),
    bank_name          TEXT        NOT NULL CHECK (bank_name <> ''),
    address            TEXT        NOT NULL,
    city               TEXT        NOT NULL,
    state              TEXT        NOT NULL,
    zip                TEXT        NOT NULL,
    phone              TEXT        NOT NULL,
    loaded_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT replaced_has_new CHECK ((record_type = 2) = (new_routing_number IS NOT NULL))
);

-- A US bank account's bank, as the directory named it. Set when the account is opened,
-- and refreshed each time the directory is loaded.
ALTER TABLE accounts
    ADD COLUMN bank_name TEXT CHECK (bank_name <> ''),
    ADD CONSTRAINT bank_name_us_only CHECK (kind = 'us_bank' OR bank_name IS NULL);
