-- Which shared biller each merged private biller went into (the mock review's item 6).
--
-- A bill's fingerprint (its duplicate check) is a keyed hash of its biller and customer
-- number. A bill moved by a merge keeps the one taken with its old biller: the number is
-- sealed to the Settlement app, so the Broker can't take it again. Knowing what was
-- merged into a biller, the Broker checks a new bill there against each of those too, as
-- it has the number in hand when one is added.
--
-- Earlier merges are filled in from the audit log ("... merged into biller N (...)").

ALTER TABLE billers
    ADD COLUMN merged_into BIGINT REFERENCES billers (id),
    ADD CONSTRAINT billers_merged_retired
        CHECK (merged_into IS NULL OR (status = 'retired' AND merged_into <> id));

UPDATE billers b
SET merged_into = m.into_id
FROM (
    SELECT DISTINCT ON (substring(target FROM '^biller ([0-9]+)$')::bigint)
           substring(target FROM '^biller ([0-9]+)$')::bigint AS from_id,
           substring(detail FROM ' merged into biller ([0-9]+) ')::bigint AS into_id
    FROM audit_log
    WHERE action = 'biller.merge'
      AND target ~ '^biller [0-9]+$'
      AND detail ~ ' merged into biller [0-9]+ '
    ORDER BY substring(target FROM '^biller ([0-9]+)$')::bigint, at DESC
) m
WHERE b.id = m.from_id AND b.status = 'retired' AND m.into_id <> b.id
  AND EXISTS (SELECT 1 FROM billers i WHERE i.id = m.into_id);

CREATE INDEX billers_merged_into_idx ON billers (merged_into) WHERE merged_into IS NOT NULL;
