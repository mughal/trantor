# ADR 0003: Detecting file changes on Windows

- **Status:** Proposed
- **Date:** 2026-12-06
- **Deciders:** Project owner
- **Owner:** Workstream B (`trantor-fs`)
- **Related:** SPEC §0.6, §3, §6.1, §6.2, §13, §17 (acceptance rows "renamed without content change", "watcher queue overflow"); ADR 0002 (schema, writer batches); ADR 0007 (roots, exclusions, offline volumes); ADR 0011 (`ChangeSource`, `EventSink`, `DomainEvent`, `VerificationLevel`)

## Context

Phase 2 must keep the index current: "changes seen and persisted" (SPEC §15). Windows gives an application three ways to learn about changes, and none is complete on its own:

| Mechanism | What it gives | Limits |
|---|---|---|
| `ReadDirectoryChangesW` (what the `notify` crate uses on Windows) | Near real-time create / modify / delete / rename per watched directory tree, as a standard user, on NTFS, ReFS, FAT/exFAT and (unreliably) SMB shares | Only while Trantor is running. Fixed kernel buffer: a burst can overflow it, and Windows then reports "something changed" with no detail. Rename arrives as old/new name pairs that can be split across buffers. Editors save via temp file + rename. Network shares may drop or coalesce notifications. |
| NTFS USN change journal (`FSCTL_QUERY_USN_JOURNAL` / `FSCTL_READ_USN_JOURNAL`) | Every change on the volume since a remembered USN, including while Trantor was closed, keyed by file reference number | NTFS (and ReFS with differences) only; not on FAT/exFAT USB sticks or network shares. Reading through a volume handle normally needs administrator rights; newer Windows builds expose an unprivileged read variant whose availability and filtering must be verified. The journal is a fixed-size ring: if Trantor is closed long enough it wraps and the gap must be detected. The journal can be deleted or recreated (journal ID changes). Volume-wide, so it must be filtered to roots. |
| Re-walking the tree (reconcile) | The truth, as of now: `FindFirstFileExW` returns size, times and attributes for every entry of a directory in one call | Cost grows with the number of files. Gives no timing ("changed some time while closed"). |

SPEC §6.2 already sets the direction: a native watcher first, USN later behind capability detection, "never rely on USN alone". SPEC §2 forbids a privileged service in early phases and requires standard-user operation. This ADR fixes how the pieces fit, the event pipeline, and how gaps are made visible.

## Decision

### 1. Layered sources, one pipeline

`trantor-fs` implements `ChangeSource` (ADR 0011) with these layers per root:

1. **Watcher** (`EventSource::Watcher`): one recursive `ReadDirectoryChangesW` watch per root, through the `notify` crate's Windows backend (pin the version in `Cargo.toml` when the crate lands; currently 8.x, 9.x is in release candidate). Started after the root's first scan completes, and before the reconcile that follows a restart, so no change falls between them.
2. **Reconcile walk** (`EventSource::Reconcile`): a metadata-only walk that compares `(size, mtime, attributes, file_ref)` with the `files` table and emits the differences with `VerificationLevel::GapReconciled`. It reuses the Phase 1 enumerator and `PathPolicy`, so exclusions are identical.
3. **USN journal** (`EventSource::UsnJournal`): **not built in Phase 2.** The adapter is reserved for a later phase as an optional accelerator for layer 2 (see §6 and the open choice below).

Every layer feeds the same pipeline: **raw event → path policy filter → debounce/coalesce → verify by stat → writer batch → `EventEnvelope` to the `EventSink`**. Only the verify step decides what is stored; sources only nominate paths.

### 2. Filtering

- Events under a hard-deny or excluded path (ADR 0007 §2) are dropped before debouncing, without a stat, so excluded folders never cost I/O.
- Trantor's own data directory is in the hard deny list, so its SQLite writes never feed back into the watcher.
- Office lock files (`~$*`), `*.tmp` and similar soft excludes are dropped unless the user re-enabled them; they still matter for rename pairing (§3).

### 3. Debounce, coalesce, renames

- Events are coalesced **per path** in a bounded map (default 50 000 entries) with a **quiet period of 2 s**: a path is processed once no new event for it has arrived for 2 s, or after **30 s** at most, so a file being written continuously is still picked up.
- Coalescing keeps the strongest meaning: create + modify = create; create + delete = nothing; modify + delete = delete.
- **Rename pairing:** old/new name events are joined by `file_ref` from a stat of the new path, not by arrival order. A rename of a known `file_ref` updates the path in place (no re-extraction, no re-embedding; SPEC §17 row 4). A rename whose old half never arrives is a create; the next reconcile marks the orphan missing.
- **Atomic save** (write `doc.tmp`, delete `doc.docx`, rename `doc.tmp` → `doc.docx`): after coalescing, the path `doc.docx` exists with a new `file_ref`. The verify step treats a same-path, new-`file_ref` result as **modify**, keeping the `files.id`, history and integrity baseline.
- **Directory renames and moves** produce one event for the directory. The handler rewrites the path prefix of all descendants in one writer batch, without statting each child.
- If the coalescing map is full, the watcher stops accepting detail for that root and emits `ReconcileRequired` (§5).

### 4. Verify before storing

- For each coalesced path: `stat` (via `GetFileInformationByHandleEx` with share flags that do not block other writers). Compare `size`, `mtime`, `file_ref`, attributes with the stored row.
- No difference → event is discarded (Windows often reports touches, attribute or ACL changes). It is not written to `change_events`.
- Difference → upsert the file row with `VerificationLevel::MetadataConfirmed`, and enqueue extraction (and hashing for integrity-watched files, Phase 4). Content hash confirmation upgrades the event to `HashConfirmed` later.
- **Stabilisation:** extraction for a changed file waits until two stats 5 s apart return the same size and mtime, and the file can be opened for shared read. Locked files are retried with backoff (ADR 0002 job queue) and show `Waiting: file in use`.
- Cloud placeholders (ADR 0007 §5) are verified from attributes only and never opened.

### 5. Gaps, overflow, and catch-up after restart

Reconcile runs, per root, when any of these happens:

| Trigger | Scope |
|---|---|
| Trantor starts (or resumes from sleep) and the root is active | whole root |
| Watcher buffer overflow (`ERROR_NOTIFY_ENUM_DIR`) or watcher error | whole root |
| Coalescing map full | whole root |
| Root comes back online (ADR 0007 §6) | whole root |
| Periodic safety net: fixed and removable roots every **24 h**; network roots every **6 h** (they have no reliable watcher) | whole root |
| User presses "Check for changes now" | root or folder |

- Each trigger emits `DomainEvent::ReconcileRequired { root_id, reason }` so the UI shows "Checking for changes made while Trantor was closed" or "Too many changes at once; checking the whole folder", never silent catch-up.
- A reconcile walk is throttled I/O (same limits as the backlog scan), resumable from a checkpoint, cancellable, and runs at background priority. Watcher events keep flowing during it; the verify step makes the two idempotent.
- Files absent from a completed reconcile become `missing` under the same rule as scans (ADR 0007 §6): only after the walk of an `active` root completes.
- Changes found by reconcile are recorded with `GapReconciled`, and the timeline shows them as "changed between &lt;last seen&gt; and &lt;found&gt;", not at a precise time (SPEC §0.6, UC-04).

### 6. USN journal later (outline, not built in Phase 2)

When added, the USN adapter is only a faster way to do the startup reconcile on NTFS:

- Persist per volume `(journal_id, next_usn)` after each successful catch-up.
- On start, if the journal ID matches and `next_usn` is still within the journal, read records since then, filter to roots by parent `file_ref` chain, and feed paths into the verify step; skip the full walk.
- If access is denied, the volume is not NTFS, the journal ID changed, or `next_usn` has been overwritten: fall back to the reconcile walk, and show which one ran in Diagnostics.
- Full walks still run on the 24 h safety net, so USN is never the only source (SPEC §6.2).

### 7. Limits that are surfaced, not hidden

- **Network roots** (opt-in per ADR 0007): watcher is attempted, but the root status says "Changes on network folders are checked every 6 hours" and the 6 h reconcile is the source of truth.
- **Removable FAT/exFAT drives:** watcher works while connected; changes made on another computer are found by the reconcile on reconnect.
- **Changes while Trantor is closed** are found at next start, with `GapReconciled` timing. Trantor does not run a tray or service process in Phase 2 (SPEC §2 defers this until measurements exist).

## Alternatives

- **USN journal as the primary source:** needs admin or an unprivileged variant not yet verified on target editions; NTFS only; SPEC forbids relying on it alone. Deferred to a later phase as an accelerator (§6).
- **Polling only (periodic reconcile, no watcher):** simplest and robust, but changes would appear minutes to hours late, which fails "changes seen" in Phase 2. Kept as the network-root mode.
- **Write our own `ReadDirectoryChangesW` wrapper instead of `notify`:** more control over buffer size and `FILE_NOTIFY_EXTENDED_INFORMATION` (which carries `file_ref` directly). Start with `notify`; switch the Windows backend inside `trantor-fs` only if the rename/overflow tests show `notify` loses information we need. The `ChangeSource` contract does not change either way.
- **Tray/background process at login so changes are seen while the window is closed:** better freshness, but SPEC §2 defers it until measurements exist. Reconsider after Phase 2 benchmarks.
- **Prune reconcile by directory mtime:** NTFS directory times change on add/remove/rename but not when a file's content changes, so pruning would miss edits. Rejected; each directory listing already returns every child's size and mtime in one call.

## Consequences

- `trantor-fs` gains: the watcher adapter, the coalescer with rename pairing, the verify step, and reconcile scheduling. Writes still go only through `trantor-storage` writer batches.
- `trantor-storage` needs a per-root `last_reconciled_at` and reconcile checkpoint (proposed to Workstream C; schema owner decides the columns per ADR 0002).
- `trantor-desktop` shows reconcile state and reason per root, and the timeline distinguishes observed, verified and gap-reconciled changes.
- Startup after a long close costs a metadata walk of every root. On a typical SSD this is expected to be seconds to low minutes for hundreds of thousands of files (target, to be benchmarked in Phase 2, not a claim).

## Rollback

Debounce timings, map size and reconcile intervals are settings, not schema. Replacing `notify` with a custom backend, or adding USN, stays inside `trantor-fs` behind `ChangeSource`. If the watcher proves unreliable on some setup, a per-root "check periodically instead of watching" toggle falls back to polling with no data migration.

## Verification

- [ ] 10 000 file creates in one minute under a root: no crash, either all are indexed or an overflow triggers a visible reconcile that ends with all indexed (SPEC §17).
- [ ] Rename a file, and a folder with 1 000 files: paths updated, zero extraction or embedding jobs queued.
- [ ] Word / Notepad++ / VS Code style atomic save: one `modify` for the same `files.id`, history preserved.
- [ ] Touch / attribute-only change: no stored change event.
- [ ] Changes under an excluded folder and under Trantor's data directory: no events, no stats (counted in a test hook).
- [ ] File held open for writing for 60 s: extraction waits, then runs once.
- [ ] Close Trantor, create / edit / delete / rename files, start Trantor: all four found, marked `GapReconciled`, UI shows the reconcile reason.
- [ ] Unplug a removable root while watching: root goes `offline`, no files marked missing; replug: reconcile runs.
- [ ] Network root (test with a local SMB share): status explains the 6 h check; manual "Check now" works.
- [ ] All of the above as a standard (non-admin) Windows user.
