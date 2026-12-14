ALTER TABLE printers ADD COLUMN firmware_installed_version TEXT;
ALTER TABLE printers ADD COLUMN firmware_attempted_sequence INTEGER;
ALTER TABLE printers ADD COLUMN firmware_attempted_version TEXT;
ALTER TABLE printers ADD COLUMN firmware_outcome TEXT;
ALTER TABLE printers ADD COLUMN firmware_reported_at INTEGER;

CREATE TABLE firmware_releases (
    sequence INTEGER PRIMARY KEY CHECK(sequence BETWEEN 1 AND 4294967295),
    digest TEXT NOT NULL CHECK(length(digest)=64),
    image_size INTEGER NOT NULL CHECK(image_size BETWEEN 304 AND 1572864),
    envelope BLOB NOT NULL
);

CREATE TABLE firmware_offer (
    id INTEGER PRIMARY KEY CHECK(id=1),
    last_activated_sequence INTEGER REFERENCES firmware_releases(sequence),
    active INTEGER NOT NULL DEFAULT 0 CHECK(active IN (0,1)),
    CHECK(active=0 OR last_activated_sequence IS NOT NULL)
);
INSERT INTO firmware_offer (id) VALUES (1);
