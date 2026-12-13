CREATE TABLE receiver_pairings (
    token_digest BLOB PRIMARY KEY CHECK(length(token_digest)=32),
    claim_digest BLOB NOT NULL UNIQUE CHECK(length(claim_digest)=32),
    expires INTEGER NOT NULL,
    printer_id TEXT REFERENCES printers(id)
);
CREATE INDEX receiver_pairing_expiry ON receiver_pairings(expires) WHERE printer_id IS NULL;
