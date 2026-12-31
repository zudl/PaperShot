-- All *_at columns are epoch milliseconds, UTC. All *_sha256 are lowercase hex.

CREATE TABLE account (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    -- To the apps, which keep it in their links for good: made once, whatever way to sign in or address comes later.
    public_id         TEXT    NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    space_limit_bytes INTEGER CHECK (space_limit_bytes >= 0), -- null: the common one; 0: no limit
    created_at        INTEGER NOT NULL
) STRICT;

-- A way to sign in to an account. Two are never joined because their email is equal.
CREATE TABLE sign_in (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id   INTEGER NOT NULL REFERENCES account (id) ON DELETE CASCADE,
    issuer       TEXT    NOT NULL, -- the sign-in service: sub is unique only within it
    sub          TEXT    NOT NULL, -- its id: an email address can pass to another person
    email        TEXT    NOT NULL, -- lowercase
    created_at   INTEGER NOT NULL,
    signed_in_at INTEGER NOT NULL, -- the last time
    UNIQUE (issuer, sub)
) STRICT;

CREATE INDEX sign_in_account_idx ON sign_in (account_id);

CREATE TABLE setting (
    id                INTEGER PRIMARY KEY CHECK (id = 1),
    space_limit_bytes INTEGER NOT NULL CHECK (space_limit_bytes >= 0) -- 0: no limit
) STRICT;

INSERT INTO setting VALUES (1, 1000000000);

CREATE TABLE session (
    token_sha256 TEXT    PRIMARY KEY,
    sign_in_id   INTEGER NOT NULL REFERENCES sign_in (id) ON DELETE CASCADE,
    expires_at   INTEGER NOT NULL
) STRICT;

CREATE INDEX session_sign_in_idx ON session (sign_in_id);

CREATE TABLE device (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    sign_in_id     INTEGER NOT NULL REFERENCES sign_in (id) ON DELETE CASCADE,
    name           TEXT    NOT NULL,
    token_sha256   TEXT    NOT NULL UNIQUE,
    session_sha256 TEXT,             -- of the browser that connected it, on the same computer
    app_system     TEXT,             -- null: a client that does not name itself
    app_version    TEXT,
    created_at     INTEGER NOT NULL,
    last_used_at   INTEGER NOT NULL
) STRICT;

CREATE INDEX device_sign_in_idx ON device (sign_in_id);

CREATE TABLE media (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    public_id    TEXT    NOT NULL UNIQUE,
    account_id   INTEGER NOT NULL REFERENCES account (id),
    file_name    TEXT    NOT NULL,
    content_type TEXT    NOT NULL,
    size_bytes   INTEGER NOT NULL CHECK (size_bytes > 0),
    sha256       TEXT,             -- null, like uploaded_at, while the upload is in progress
    created_at   INTEGER NOT NULL,
    received_at  INTEGER NOT NULL, -- the last bytes of the upload
    uploaded_at  INTEGER,
    expires_at   INTEGER NOT NULL, -- 0: its deletion has begun
    CHECK ((uploaded_at IS NULL) = (sha256 IS NULL))
) STRICT;

-- Ids name files, and the file system may ignore case.
CREATE UNIQUE INDEX media_file_idx ON media (public_id COLLATE NOCASE);
CREATE INDEX media_account_idx ON media (account_id, created_at, public_id);
CREATE INDEX media_expires_idx ON media (expires_at);
