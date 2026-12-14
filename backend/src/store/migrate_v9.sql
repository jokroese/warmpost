ALTER TABLE accounts ADD COLUMN deleted INTEGER;
CREATE INDEX accounts_by_deletion ON accounts(deleted) WHERE deleted IS NOT NULL;
CREATE TABLE deleted_identities (
    digest BLOB PRIMARY KEY NOT NULL CHECK (length(digest)=32),
    deleted INTEGER NOT NULL
) WITHOUT ROWID;

CREATE INDEX invitations_by_sender ON invitations(accepted_by);
CREATE INDEX grants_by_account ON grants(account_id);
