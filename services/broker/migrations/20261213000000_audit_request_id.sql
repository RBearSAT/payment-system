-- Which request made each change (X-Request-Id, see crates/common/src/request_id.rs),
-- so an audit row can be matched to the log lines of the Bank, the component and the
-- Broker. NULL for rows from before, and for what the Broker does by itself.
ALTER TABLE audit_log
    ADD COLUMN request_id TEXT CHECK (request_id ~ '^[A-Za-z0-9._-]{8,64}$');
CREATE INDEX audit_log_request_id_idx ON audit_log (request_id) WHERE request_id IS NOT NULL;
