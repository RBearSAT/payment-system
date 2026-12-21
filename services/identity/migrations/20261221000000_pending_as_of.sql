-- A waiting sign-in remembers which password it was checked against: the user's
-- `password_changed_at` as it was then. If the password has been changed or reset since,
-- the sign-in can't be finished (nor an authenticator set up with it). Empty when the
-- name is nobody's, and for rows from before this: those people start again.
ALTER TABLE pending_sign_ins ADD COLUMN credentials_as_of TIMESTAMPTZ;
