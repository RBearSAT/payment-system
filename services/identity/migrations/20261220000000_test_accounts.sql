-- Test accounts: a user who signs in with a password alone, no authenticator code.
-- Strictly for testing. Made only by `identity test-account <name>` on the server, with a
-- random password; never an admin (so the constraint below), and an admin can't give one
-- a setup code. Every sign-in is logged as a test account's.
ALTER TABLE users ADD COLUMN test_account BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE users ADD CONSTRAINT users_test_account_not_admin
    CHECK (NOT test_account OR role = 'user');
