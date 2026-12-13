CREATE TABLE receiver_setups (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id),
    name TEXT NOT NULL,
    code_digest BLOB NOT NULL UNIQUE CHECK (length(code_digest)=32),
    expires INTEGER NOT NULL,
    cancelled INTEGER,
    printer_id TEXT REFERENCES printers(id)
);
CREATE INDEX receiver_setups_by_account ON receiver_setups(account_id);
