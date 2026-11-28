-- Which outbox claimed each batch (the mock review's item 4).
--
-- A Settlement app finishes a batch left claimed from what its own outbox holds. With two
-- apps, one could find nothing in its outbox for a batch the other wrote, and release
-- it: its payments would be filed again. So a claim names the claiming app's outbox, and
-- only an app with that outbox marks it written or releases it. A batch claimed without
-- one (by an older app, or through the API by hand) is finished by whoever claimed it.

ALTER TABLE settlement_batches
    ADD COLUMN outbox TEXT CHECK (outbox ~ '^O-[0-9a-f]{16}$');
