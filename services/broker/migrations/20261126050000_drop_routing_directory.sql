-- Remove the US routing directory added by 20261126040000_routing_directory.sql. The
-- Federal Reserve's full FedACH directory is only available through FedLine, so the
-- table could never be filled; routing numbers are checked for their check digit only.
--
-- (That migration stays: databases that already applied it need it to still exist.)

ALTER TABLE accounts
    DROP CONSTRAINT bank_name_us_only,
    DROP COLUMN bank_name;

DROP TABLE routing_directory;
