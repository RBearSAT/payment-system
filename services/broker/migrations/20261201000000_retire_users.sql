-- People are Identity's now: it has its own database and copied every user from this
-- table (`identity migrate`). The Broker no longer signs anyone in or keeps users.
--
-- The table is renamed rather than dropped, so nothing is lost if Identity hasn't copied
-- it yet (it reads either name), and `broker migrate` takes the Broker's role's access
-- away from it. Once Identity has everyone, an admin may drop it:
--   DROP TABLE retired_users;
ALTER TABLE users RENAME TO retired_users;
ALTER SEQUENCE users_id_seq RENAME TO retired_users_id_seq;
