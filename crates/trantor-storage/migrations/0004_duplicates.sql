-- 0004: exact-duplicate detection (byte-identical copies).
--
-- `files.content_hash` (SHA-256 of the whole file, ADR-0002) is filled in
-- the background only for files that share their size with another visible
-- file, since a file with a unique size cannot have a copy. A rescan that
-- sees a change clears the hash, which re-queues the file.
--
-- Files that could not be read for hashing (locked, access denied, changed
-- while being read) are remembered here so they are not retried in a loop;
-- the entry is dropped when a rescan sees the file change.

CREATE TABLE hash_failures (
    file_id   INTEGER PRIMARY KEY NOT NULL REFERENCES files (id) ON DELETE CASCADE,
    reason    TEXT NOT NULL,
    failed_at INTEGER NOT NULL
) STRICT;

CREATE TRIGGER files_hash_retry AFTER UPDATE OF content_hash ON files
WHEN new.content_hash IS NULL BEGIN
    DELETE FROM hash_failures WHERE file_id = new.id;
END;

-- Size-first grouping: find files that share a size with another file.
CREATE INDEX files_size ON files (size) WHERE size > 0;
