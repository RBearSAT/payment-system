-- Sessions are short-lived (20 minutes after last use) and swept every 30 minutes, so
-- they aren't worth a write to the WAL for every sign-in and every "last seen" update.
-- An UNLOGGED table skips the WAL: writes are cheaper, but Postgres empties it after a
-- crash or an unclean shutdown, which signs everyone out (they sign in again). A clean
-- restart keeps it. It also isn't replicated, should a standby ever be added.
--
-- Nothing references sessions, and an unlogged table may reference the logged users
-- table, so this is allowed. Its id sequence becomes unlogged with it.
ALTER TABLE sessions SET UNLOGGED;
