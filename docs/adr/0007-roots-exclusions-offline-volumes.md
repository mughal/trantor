# ADR 0007: Roots, exclusions, links and offline volumes

- **Status:** Accepted (2026-12-06)
- **Date:** 2026-12-06
- **Deciders:** Project owner
- **Related:** SPEC §0.6, §2.1, §6.1, §13, §18; ADR 0002 (schema); ADR 0003 (watchers, pending)

## Context

Trantor must index only what the user approved, must never silently index every user folder, must not show removed or disconnected files as live, and must not mass-delete records when a drive is unplugged. These rules have to be enforced in the scanner and in every query path (filename, FTS, vector, LLM evidence). This ADR fixes the semantics so `trantor-fs`, `trantor-storage` and `trantor-desktop` implement the same thing.

## Decision

### 1. Roots

- **No root is indexed until the user confirms it.** First run shows a "Choose what to index" screen that suggests the user's Documents, Desktop, Pictures and Downloads (resolved via Known Folder IDs, so redirected/OneDrive-backed folders resolve correctly). Suggestions are **pre-ticked** and nothing starts until the user presses "Start indexing". Users can untick all and add their own folders.
- A root is a directory path plus a policy (exclusions, size cap, hidden-file and link settings). Stored in `roots` (ADR 0002).
- **Root kinds**, detected with `GetDriveTypeW` and volume info:
  - `fixed`: watcher + periodic reconcile.
  - `removable`: same, plus offline handling below.
  - `network` (mapped drives, UNC): **refused by default**; allowed only after an explicit "include network location" toggle with a warning that change notifications are unreliable. Reconciled by polling (default every 6 h, and on reconnect), throttled I/O.
  - `cloud`: OneDrive / Files-On-Demand style placeholders inside any root are handled per file (§5), not as a root kind of their own; the `cloud` kind is reserved for a future provider-specific adapter.
- **No overlapping roots.** Every file belongs to exactly one root.
  - Adding a folder inside an existing root is refused, with an offer to adjust the parent's exclusions instead.
  - Adding a parent of existing roots offers to merge them into the new root; their per-root exclusions are carried over as path-scoped exclusions.
- Roots can be paused (no scanning, data kept) or **forgotten** (all index data for the root deleted after confirmation; source files untouched).
- Never cross into another volume: mount points and volume junctions inside a root are not followed.

### 2. Exclusions

Three layers, evaluated in this order (first match wins):

1. **Hard deny list (built-in, cannot be disabled):** `%WINDIR%`, `Program Files*`, `ProgramData`, `$Recycle.Bin`, `System Volume Information`, the pagefile/hiberfil, Trantor's own data directory, Windows credential and DPAPI stores (`AppData\Roaming\Microsoft\Credentials`, `...\Protect`, `AppData\Local\Microsoft\Credentials`, `...\Vault`), browser profile directories, `.ssh`, `.gnupg`, password manager vault files (`*.kdbx`, `*.1pif`, `*.opvault`). Files here are never enumerated.
2. **User rules:** include and exclude globs per root, and global excludes. User excludes beat user includes only when more specific; a user include can re-enable something from layer 3 but never layer 1.
3. **Default soft excludes (on by default, user can turn off individually):** `AppData\Local\Temp`, browser/app caches, `node_modules`, `target`, `.git` objects, `__pycache__`, `.venv`, `bin`/`obj` under Visual Studio projects, `*.tmp`, `~$*` Office lock files, thumbnail caches.

**Sensitive-name rule (default on):** files matching `.env*`, `*.pem`, `*.key`, `*.pfx`, `*.p12`, `id_rsa*`, `id_ed25519*`, `credentials*`, `secrets*` are indexed **name and metadata only**; content is never extracted, embedded, hashed for search, or offered as LLM evidence. Status shows `Skipped: sensitive name`. The user can switch this to "exclude entirely".

Matching semantics:

- gitignore-style globs (`**`, `*`, `?`, trailing `/` = directory) against the root-relative path; case-insensitive on Windows; NFC-normalised.
- Excluded directories are pruned during the walk, never enumerated.
- Changing exclusions takes effect immediately in queries (filter join) and then purges content of newly excluded files in a background writer batch (ADR 0002 §6). Newly included paths are queued for a scan.
- The same `PathPolicy` value object is used by the scanner, the watcher handler, and the query filter builder, and has its own unit test table.

### 3. Hidden and system files

- Files and folders with the `SYSTEM` attribute: skipped (reason recorded).
- `HIDDEN` files and dot-folders: indexed by default (users keep real work in them), subject to the exclusion lists above. Per-root toggle to skip.

### 4. Links, junctions and hard links

- Symbolic links and junctions (reparse points) are **recorded as entries but not followed** by default. Per-root opt-in "follow links that stay inside this root".
- Even with opt-in, a link whose target resolves outside the root is never followed (prevents scope escape, SPEC §13).
- Loop protection: the walker tracks `(volume_serial, file_ref)` of visited directories and stops on revisit.
- Other reparse tags (dedup, WIM, app-exec links): treated as regular files if readable; never followed as directories.
- Hard links: each path is its own `files` row; they share `file_ref` and `content_hash`, so extraction and embeddings are reused, not duplicated.

### 5. Cloud placeholders (OneDrive, Dropbox, iCloud Files-On-Demand)

Files with `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`, `RECALL_ON_OPEN` or `OFFLINE` are **metadata-only by default**: name, path, size and times are indexed, but Trantor never opens them for content, because reading triggers a download. Status: `Cloud-only: content not indexed`. Per-root opt-in to "download and index cloud-only files", off by default. Once the user makes a file available offline, it is indexed normally.

### 6. Offline volumes

- A root records its volume GUID and serial number when added.
- At scan start, on device-arrival/removal notifications, and on watcher errors, Trantor checks the root:
  - path missing or volume serial differs → root `offline`. No file rows are changed; queries show those files greyed as `Offline (last seen <date>)`.
  - path present with the same volume → root `active`, reconcile scan starts.
- **Drive letter changed** (removable drive comes back as `F:` instead of `E:`): match by volume GUID/serial, ask the user once "Trantor found your drive at F:\. Update the location?", then rewrite root path and derived `display_path`/`path_key` in one batch. `rel_path` is unchanged, so nothing is re-extracted.
- **Missing vs offline:** files become `missing` only after a scan generation of an `active` root completes successfully. A scan interrupted by a volume going away leaves file state unchanged and resumes from its checkpoint later.
- **Retention:** offline roots keep their index **indefinitely** until the user forgets them. The roots screen shows "offline since <date>" and offers "Forget this drive". (No automatic expiry in v0.x; revisit if index size becomes a problem.)
- Files that are `missing` keep a tombstone with last-seen time for the timeline for 30 days (configurable), then their rows and content are purged.

### 7. Access denied, long paths, odd names

- Directories or files that return access denied are recorded as `unreadable` with the error; the walk continues. They count against coverage (SPEC UC-10).
- Trantor never elevates or takes ownership to read something.
- All filesystem calls use `\\?\` extended paths, so paths over 260 characters work. Names with trailing dots/spaces or unpaired surrogates are kept via `path_raw` (ADR 0002 §5).

## Alternatives

- **Silent default roots (index the user profile automatically):** rejected by SPEC §2.1.
- **No suggestions, empty first run:** safest, but most users would have to browse for Documents themselves; the pre-ticked list still needs an explicit click, so consent is preserved. Owner chose pre-ticked suggestions (2026-12-06).
- **Allow overlapping roots with per-root policies:** ambiguous ownership and duplicate work for the same file. Rejected.
- **Follow links by default:** risks scope escape and loops; rejected.
- **Hydrate cloud files by default:** silent bulk downloads and bandwidth/storage surprises; rejected.
- **Auto-forget offline roots after N days:** loses data for backup drives connected monthly; rejected for now.

## Consequences

- `trantor-fs` needs volume identity, drive-type, attribute and device-notification code (Windows-specific adapter behind a trait, with a portable fallback for tests).
- One `PathPolicy` type in `trantor-domain` shared by scanner and query layers; acceptance test "user excludes secret directory" is enforced there.
- Coverage numbers will show skipped, cloud-only, sensitive and unreadable counts explicitly, so 100 % is never claimed falsely.

## Rollback

All of these are policy defaults stored per root in `policy_json`. Changing a default is a settings migration plus a rescan; no schema change. Making the hard deny list stricter is always safe; relaxing it requires a new ADR.

## Verification

- [ ] Fresh profile: nothing is scanned before "Start indexing" is pressed.
- [ ] Hard-deny and sensitive-name fixtures: no FTS, vector or LLM evidence hits; names visible only for sensitive-name files.
- [ ] Exclude a folder after indexing: it disappears from all query types immediately; content purged afterwards.
- [ ] Symlink to outside the root and a junction loop: not followed, no hang, entries recorded.
- [ ] Cloud placeholder fixture (attribute set): never opened (verify with a handle-tracking test or Process Monitor), status `Cloud-only`.
- [ ] Unplug removable root mid-scan: root `offline`, zero files marked missing; replug at a new letter: prompt, then path rewrite without re-extraction.
- [ ] Network root refused without the explicit toggle.
- [ ] 300-character path and Unicode/odd names indexed and openable.

## Implementation notes (Phase 1 scanner, 2026-12-06)

What `trantor-fs` does today where it differs from or narrows the decision above:

- `PathPolicy` lives in `trantor-fs` for now; moving it to `trantor-domain` (so query filters share it) is a contract change for Workstream A.
- `RootPolicy` has no include globs yet, and its `exclude_globs` hold both the default soft excludes and user rules, so layers 2 and 3 are one list. The scanner adds a few extra soft excludes (`*.tmp`, `~$*`, `Thumbs.db`, `.venv`, app caches) that can be turned off together in `ScanOptions`. `bin`/`obj` under Visual Studio projects are not excluded yet.
- SYSTEM attribute: files are recorded as `excluded` with reason `system file`; folders are skipped only when they are also HIDDEN, because a SYSTEM-only folder is usually a user folder with a custom icon.
- Excluded entries are not recorded. A previously indexed file that becomes excluded turns `missing` after the next completed scan until the exclusion-purge job exists.
- Removable drives are reported as `fixed` (needs `GetDriveTypeW`; offline handling does not depend on it). `ScanRoot` does not carry the volume serial, so "same letter, different drive" is not detected yet; a missing folder is treated as offline.
- Network detection: UNC paths, and mapped drive letters by resolving the path to `\\?\UNC\...`.
- File identity on Windows opens each file with no data access (`file-id`), never for cloud placeholders or links.
