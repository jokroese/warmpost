CREATE TABLE accounts (
    id TEXT PRIMARY KEY,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    name TEXT NOT NULL,
    UNIQUE (issuer, subject)
);
CREATE TABLE sessions (
    id BLOB PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id),
    expires INTEGER NOT NULL,
    provider_token TEXT NOT NULL,
    checked_at INTEGER NOT NULL
);
CREATE INDEX session_expiry ON sessions(expires);
CREATE TABLE printers (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL REFERENCES accounts(id),
    name TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    token_digest BLOB UNIQUE CHECK (token_digest IS NULL OR length(token_digest)=32),
    last_contact INTEGER,
    deleted INTEGER,
    timezone TEXT NOT NULL DEFAULT 'UTC',
    windows TEXT NOT NULL DEFAULT '[]',
    paused INTEGER NOT NULL DEFAULT 0 CHECK (paused IN (0, 1)),
    per_sender_limit INTEGER,
    total_limit INTEGER
);
CREATE INDEX printers_by_owner ON printers(owner_id) WHERE deleted IS NULL;
CREATE TABLE invitations (
    id TEXT PRIMARY KEY,
    printer_id TEXT NOT NULL REFERENCES printers(id),
    token_digest BLOB NOT NULL UNIQUE CHECK (length(token_digest)=32),
    created INTEGER NOT NULL,
    expires INTEGER NOT NULL,
    cancelled INTEGER,
    accepted_by TEXT REFERENCES accounts(id)
);
CREATE INDEX invitations_by_printer ON invitations(printer_id, created);
CREATE TABLE grants (
    printer_id TEXT NOT NULL REFERENCES printers(id),
    account_id TEXT NOT NULL REFERENCES accounts(id),
    allowed INTEGER NOT NULL DEFAULT 1 CHECK (allowed IN (0, 1)),
    PRIMARY KEY (printer_id, account_id)
);
CREATE INDEX grants_by_sender ON grants(account_id, printer_id) WHERE allowed=1;
CREATE TABLE previews (
    id TEXT PRIMARY KEY,
    author_id TEXT NOT NULL REFERENCES accounts(id),
    created INTEGER NOT NULL,
    height INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    raster BLOB NOT NULL
);
CREATE INDEX previews_by_author ON previews(author_id, created);
CREATE INDEX preview_expiry ON previews(created);
CREATE TABLE posts (
    id TEXT PRIMARY KEY,
    author_id TEXT NOT NULL REFERENCES accounts(id),
    created INTEGER NOT NULL,
    height INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    raster BLOB,
    idempotency_key TEXT NOT NULL,
    request_digest BLOB NOT NULL CHECK (length(request_digest)=32),
    submission TEXT,
    UNIQUE (author_id, idempotency_key)
);
CREATE INDEX posts_by_author ON posts(author_id, created);
CREATE INDEX post_content_expiry ON posts(created) WHERE raster IS NOT NULL;
CREATE TABLE deliveries (
    id TEXT PRIMARY KEY,
    post_id TEXT NOT NULL REFERENCES posts(id),
    printer_id TEXT NOT NULL REFERENCES printers(id),
    created INTEGER NOT NULL,
    expires INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN (
        'queued', 'received', 'attempting', 'sent', 'failed', 'uncertain', 'expired', 'cancelled'
    )),
    claimed INTEGER NOT NULL DEFAULT 0 CHECK (claimed IN (0, 1)),
    received INTEGER NOT NULL DEFAULT 0 CHECK (received IN (0, 1)),
    resolved INTEGER NOT NULL DEFAULT 0 CHECK (resolved IN (0, 1)),
    attempted_at INTEGER,
    finished INTEGER,
    UNIQUE (post_id, printer_id),
    CHECK ((attempted_at IS NOT NULL) = (state IN ('attempting', 'sent', 'uncertain'))),
    CHECK (attempted_at IS NULL OR received=1),
    CHECK (state NOT IN ('received', 'attempting') OR claimed=1),
    CHECK (claimed=0 OR state IN ('queued', 'received', 'attempting')),
    CHECK (resolved=0 OR state='uncertain')
);
CREATE UNIQUE INDEX claimed_by_printer ON deliveries(printer_id)
    WHERE claimed=1 AND state IN ('queued', 'received', 'attempting');
CREATE INDEX delivery_queue ON deliveries(printer_id, created)
    WHERE state IN ('queued', 'received');
CREATE INDEX pending_expiry ON deliveries(expires) WHERE state IN ('queued', 'received');
CREATE INDEX unfinished_attempts ON deliveries(printer_id)
    WHERE state='uncertain' AND resolved=0;
CREATE INDEX printer_usage ON deliveries(printer_id, attempted_at)
    WHERE attempted_at IS NOT NULL;
CREATE VIEW jobs AS
    SELECT d.id, d.post_id, d.printer_id, d.created, d.expires, d.state, d.claimed,
           d.resolved, d.rowid AS sequence, p.name AS printer_name, p.owner_id,
           a.id AS author_id, a.name AS author_name
    FROM deliveries d
    JOIN printers p ON p.id=d.printer_id
    JOIN posts ON posts.id=d.post_id
    JOIN accounts a ON a.id=posts.author_id;
