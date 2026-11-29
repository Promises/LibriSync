-- Connected mode (CONNECTED_MODE.md): paired phones, their one-time pairing codes, and
-- the books each phone wants once the server has them.

-- A paired device. The bearer token is random (256 bits); only its SHA-256 is stored.
-- A revoked device keeps its row (so its name still explains old log lines) but its
-- token no longer authenticates.
CREATE TABLE devices (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    platform TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL,
    last_seen TEXT,
    revoked INTEGER NOT NULL DEFAULT 0
);

-- One-time pairing codes (10 minutes). Only the SHA-256 of the normalised code is stored.
CREATE TABLE pairing_codes (
    code_hash TEXT PRIMARY KEY,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    used INTEGER NOT NULL DEFAULT 0
);

-- "Server + phone": the device pulls the book once the server has downloaded it.
CREATE TABLE device_wants (
    device_id TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    book_id TEXT NOT NULL,
    added_at TEXT NOT NULL,
    PRIMARY KEY (device_id, book_id)
);
CREATE INDEX idx_device_wants_book ON device_wants(book_id);
