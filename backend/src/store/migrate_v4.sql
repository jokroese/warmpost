CREATE TABLE receiving (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id),
    printer_id TEXT NOT NULL UNIQUE REFERENCES printers(id)
);
-- Select automatically only when there is exactly one enabled destination.
INSERT INTO receiving SELECT owner_id, min(id) FROM printers
WHERE deleted IS NULL AND enabled=1 GROUP BY owner_id HAVING count(*)=1;
ALTER TABLE invitations RENAME TO old_invitations;
ALTER TABLE grants RENAME TO old_grants;
CREATE TABLE invitations (
    id TEXT PRIMARY KEY,
    recipient_id TEXT NOT NULL REFERENCES accounts(id),
    token_digest BLOB NOT NULL UNIQUE CHECK (length(token_digest)=32),
    created INTEGER NOT NULL,
    expires INTEGER NOT NULL,
    cancelled INTEGER,
    accepted_by TEXT REFERENCES accounts(id)
);
INSERT INTO invitations SELECT i.id, p.owner_id, i.token_digest, i.created, i.expires,
    CASE WHEN p.deleted IS NOT NULL THEN coalesce(i.cancelled,p.deleted) ELSE i.cancelled END,
    i.accepted_by FROM old_invitations i JOIN printers p ON p.id=i.printer_id;
CREATE TABLE grants (
    recipient_id TEXT NOT NULL REFERENCES accounts(id),
    account_id TEXT NOT NULL REFERENCES accounts(id),
    allowed INTEGER NOT NULL DEFAULT 1 CHECK (allowed IN (0,1)),
    PRIMARY KEY (recipient_id, account_id)
);
-- A block on any destination wins when permissions are combined.
INSERT INTO grants SELECT p.owner_id, g.account_id, min(g.allowed)
FROM old_grants g JOIN printers p ON p.id=g.printer_id
WHERE p.deleted IS NULL GROUP BY p.owner_id, g.account_id;
DROP TABLE old_invitations;
DROP TABLE old_grants;
CREATE INDEX invitations_by_recipient ON invitations(recipient_id,created);
CREATE INDEX grants_by_sender ON grants(account_id,recipient_id) WHERE allowed=1;

DROP VIEW jobs;
CREATE VIEW jobs AS
    SELECT d.id, d.post_id, d.printer_id, d.created, d.expires, d.state, d.claimed,
           d.resolved, d.rowid AS sequence, p.name AS printer_name, p.owner_id,
           a.id AS author_id, a.name AS author_name, recipient.name AS recipient_name
    FROM deliveries d
    JOIN printers p ON p.id=d.printer_id
    JOIN posts ON posts.id=d.post_id
    JOIN accounts a ON a.id=posts.author_id
    JOIN accounts recipient ON recipient.id=p.owner_id;

-- Apply combined blocks to all unattempted deliveries; preserve authorised evidence.
UPDATE deliveries SET state='cancelled', claimed=0, finished=unixepoch()
WHERE state IN ('queued','received') AND EXISTS (
    SELECT 1 FROM posts post JOIN printers p ON p.id=deliveries.printer_id
    JOIN grants g ON g.recipient_id=p.owner_id AND g.account_id=post.author_id
    WHERE post.id=deliveries.post_id AND g.allowed=0
);
