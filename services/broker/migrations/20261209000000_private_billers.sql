-- Private billers until they're electronic (phase 9, task B).
--
-- A biller without bank details is private to whoever added it (admins see every one):
-- it keeps `added_by`. Once an admin gives it bank details it's paid by ACH and shared
-- with everyone, and belongs to no one: `added_by` is cleared. Who first added it stays
-- in the audit log (`biller.add`).
--
-- On a database from before, electronic billers (the seeded ones among them) become
-- public; check-only ones stay with whoever added them (`seed` for the seeded ones, so
-- only admins see those until they're cleared or retired).

ALTER TABLE billers ALTER COLUMN added_by DROP NOT NULL;

UPDATE billers SET added_by = NULL WHERE routing_number IS NOT NULL;

ALTER TABLE billers
    ADD CONSTRAINT billers_private_until_electronic
        CHECK ((routing_number IS NULL) = (added_by IS NOT NULL));

-- One active public biller per name and ZIP code, and one active private one per person:
-- a private biller never blocks (and so never reveals) someone else's.
DROP INDEX billers_active_name_idx;
CREATE UNIQUE INDEX billers_public_name_idx
    ON billers (lower(name), postal_code) WHERE status = 'active' AND added_by IS NULL;
CREATE UNIQUE INDEX billers_private_name_idx
    ON billers (lower(name), postal_code, added_by) WHERE status = 'active' AND added_by IS NOT NULL;
