-- Sign-in limits survive an Identity restart and a database crash: these tables are
-- logged, unlike sessions. One row per name-and-address, and one per
-- address. Identity may delete a row when a sign-in goes through, or when it is old
-- (see database.rs). The counters are not secrets: a name and the browser's address.

CREATE TABLE sign_in_name_strikes (
    name    TEXT        NOT NULL CHECK (name ~ '^[A-Za-z0-9._@*-]{1,64}$'),
    client  TEXT        NOT NULL CHECK (length(client) BETWEEN 1 AND 64),
    strikes INTEGER     NOT NULL CHECK (strikes >= 0 AND strikes <= 1000000),
    last_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (name, client)
);

CREATE TABLE sign_in_client_strikes (
    client  TEXT        PRIMARY KEY CHECK (length(client) BETWEEN 1 AND 64),
    strikes INTEGER     NOT NULL CHECK (strikes >= 0 AND strikes <= 1000000),
    since   TIMESTAMPTZ NOT NULL,
    last_at TIMESTAMPTZ NOT NULL
);
