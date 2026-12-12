# ADR-0013: Showing file hashes, search by hash, and removing duplicate copies

- **Status:** Accepted
- **Date:** 2026-12-12

## Context

Trantor already computes SHA-256 hashes to find exact duplicates, but only
for files that share their size with another file (a file with a unique
size cannot have a copy, so reading it would be wasted I/O). Users asked to
see a file's hash, to paste a hash into search to find the file, and to get
rid of extra copies once duplicates are found.

`SPEC.md` keeps *automatic* file deletion out of the MVP and requires that
opening or previewing never modifies a file. Removing copies is the first
feature that changes the user's files, so it needs explicit rules.

## Decision

1. **Hash in the preview.** The preview pane shows the file's SHA-256 with
   Copy and Find buttons. A missing hash is calculated on request on a
   background thread: automatically for files up to 256 MiB, by a
   "Calculate" button above that. Cloud-only placeholders, offline drives
   and other files Trantor never opens are not read (ADR-0007 §5).
2. **Search by hash.** A query that is a SHA-256 (64 hex digits, any case,
   optionally labelled `sha256:` or spaced) is answered with one section,
   "Files with this SHA-256 hash", instead of name/text/meaning matches.
   A query that looks like an MD5, SHA-1 or SHA-512 gets a note that only
   SHA-256 is kept. When nothing matches and some files have no hash yet,
   the reply says how many and points to the new **Hash every file**
   setting (Settings > Indexing, off by default), which drops the
   same-size condition from background hashing.
3. **Removing copies.** In the duplicates list, "Keep this one, remove the
   other copies…" opens a confirmation listing the kept file and each copy
   (each can be unticked). Only after "Move N copies to the Recycle Bin":
   - the kept copy is read again and must still match its stored hash,
     else nothing at all is removed;
   - each copy must have the same stored hash, not be the kept file or a
     hard link to it, still exist, and be read again and still match;
   - the kept copy must still exist before each removal;
   - files go to the Recycle Bin (the `trash` crate; never a permanent
     delete) and are marked missing in the index at once.
   Skipped copies are listed with the reason. This is user-initiated, one
   set at a time; there is no automatic or bulk deletion.

`MatchKind::Hash` and `SearchSection::Hash` are additive contract changes.
No storage migration: the existing `files.content_hash` and
`hash_failures` are reused; the setting lives in `app_settings`.

## Alternatives

- Hash every file by default: simplest for search by hash, but reads every
  byte on every drive (hours for media libraries). Kept opt-in.
- Permanent delete: frees space at once but cannot be undone. Rejected.
- Trusting the stored hash at removal time: a copy edited since the last
  scan would be lost. Rejected in favour of re-reading.

## Consequences

Removing copies re-reads the kept file and each copy, which takes time for
large files; progress shows in the list header. The Recycle Bin on another
drive or a network share may refuse; those copies are reported and left.

## Rollback

Remove the preview button and the confirmation window; no data migration.

## Verification

`crates/trantor-app/tests/hash_and_recycle.rs` (search by hash, coverage
note, hash every file, on-request hashing, kept-copy changed, copy changed,
non-identical copy, removal marks missing) and the desktop state test
`keeping_a_copy_offers_the_others_and_needs_a_confirm`.
