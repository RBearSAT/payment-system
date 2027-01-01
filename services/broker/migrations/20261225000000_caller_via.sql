-- Each web app is its own caller now. Older rows keep "web apps".
ALTER TABLE audit_log DROP CONSTRAINT audit_log_via_check;
ALTER TABLE audit_log ADD CONSTRAINT audit_log_via_check
    CHECK (via IN (
        'web apps', 'instruction', 'account', 'external-account', 'money',
        'settlement', 'users app', 'setup', 'broker', 'database'
    ));
