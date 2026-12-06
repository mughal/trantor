# ADR 0003: Detecting file changes on Windows

- **Status:** Proposed
- **Date:** 2026-12-06
- **Deciders:** Project owner
- **Owner:** Workstream B (`trantor-fs`)
- **Related:** SPEC §0.6, §2, §3, §6.1, §6.2, §13, §17 (acceptance rows "renamed without content change", "watcher queue overflow"); ADR 0002 (schema, writer batches); ADR 0007 (roots, exclusions, offline volumes); ADR 0011 (`ChangeSource`, `EventSink`, `DomainEvent`, `VerificationLevel`)

## Context

Phase 2 must keep the index current: "changes seen and persisted" (SPEC §15). Windows gives an application three ways to learn about changes, and none is complete on its own:

| Mechanism | What it gives | Limits |
|---|---|---|
| `ReadDirectoryChangesW` (what the `notify` crate uses on Windows) | Near real-time create / modify / delete / rename per watched directory tree, as a standard user, on NTFS, ReFS, FAT/exFAT and (unreliably) SMB shares | Only while Trantor is running. Fixed kernel buffer: a burst can overflow it, and Windows then reports "something changed" with no detail. Rename arrives as old/new name pairs that can be split across buffers. Editors save via temp file + rename. Network shares may drop or coalesce notifications. |
| NTFS USN change journal (`FSCTL_QUERY_USN_JOURNAL` / `FSCTL_READ_USN_JOURNAL`) | Every change on the volume since a remembered USN, including while Trantor was closed, keyed by file reference number | NTFS (and ReFS with differences) only; not on FAT/exFAT USB sticks or network shares. Reading through a volume handle normally needs administrator rights; newer Windows builds expose an unprivileged read variant whose availability and filtering must be verified. The journal is a fixed-size ring: if Trantor is closed long enough it wraps and the gap must be detected. The journal can be deleted or recreated (journal ID changes). Volume-wide, so it must be filtered to roots. |
| Re-walking the tree (reconcile) | The truth, as of now: `FindFirstFileExW` returns size, times and attributes for every entry of a directory in one call | Cost grows with the number of files. Gives no timing ("changed some time while closed"). |

SPEC §6.2 already sets the direction: a native watcher first, USN later behind capability detection, "never rely on USN alone". SPEC §2 forbids a privileged service in early phases and requires standard-user operation, and leaves a tray process as a later decision.

The owner's direction (2026-12-06): roots will keep being added over time, so **re-checking every file at every start is too costly**. Trantor should **stay running in the background** and see changes as they happen, and it should be **smarter about what it spends effort on**: every file should be findable by name, but deep indexing matters for documents, PDFs and images, not programs.

This ADR fixes how the pieces fit, the event pipeline, how gaps are found without full re-walks, and which files get content work.

## Decision

### 0. Trantor keeps running in the background

- Trantor runs as **one per-user process** in the user's session: not a Windows service, never elevated. Closing the main window hides it to the notification area (tray); the watchers, job queue and writer keep running. "Quit Trantor" in the tray menu really exits.
- **Start at sign-in is on by default** (per-user `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` entry, no admin), with a first-run checkbox and a setting to turn it off. The portable ZIP adds the entry only after the user agrees.
- The tray icon shows state (idle / indexing / paused / needs attention) and offers Open, Pause indexing for 1 h / until resumed, and Quit.
- Background work runs at low CPU and I/O priority (`PROCESS_MODE_BACKGROUND_BEGIN` for worker threads), pauses on battery saver, and honours the indexing-hours setting (SPEC §6.3). The watchers themselves cost almost nothing while idle.
- Because GUI, watchers and writer are one process, no local IPC is needed. The CLI keeps opening the database directly (SQLite WAL, ADR 0002); if a CLI command needs the writer while the background app runs, it waits for the lock with a clear message. A separate service and authenticated IPC (SPEC §2) remain out of scope.
- This takes up the tray option SPEC §2 deferred "until measurements": the owner chose it on 2026-12-06. Phase 2 benchmarks must still report idle CPU, memory and wake-ups of the background process.

### 1. Layered sources, one pipeline

`trantor-fs` implements `ChangeSource` (ADR 0011) with these layers per root:

1. **Watcher** (`EventSource::Watcher`): one recursive `ReadDirectoryChangesW` watch per root, through the `notify` crate's Windows backend (pin the version in `Cargo.toml` when the crate lands; currently 8.x, 9.x is in release candidate). Started when the root's first scan starts (events for not-yet-scanned paths are simply verified when they arrive), and before any catch-up, so no change falls between them. This is the main source, since Trantor is normally running.
2. **Gap catch-up** (`EventSource::UsnJournal` or `EventSource::Reconcile`): only for periods when the watcher could not see changes (§5). On NTFS volumes where the change journal can be read, it is read from the last saved position; otherwise a metadata-only walk of the affected roots runs. Both feed paths into the same verify step and mark results `VerificationLevel::GapReconciled`.
3. **Rolling check** (`EventSource::Reconcile`): a slow background walk that re-checks a slice of each root during idle time and completes a full pass about once a week, as a safety net against anything the watcher silently missed. It never runs as a burst at start-up.

Adding a root scans **only that root** (low priority, resumable). Existing roots are never re-walked because a new one was added.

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

### 5. Gaps, overflow, and catch-up

Trantor records, per root, when its watcher was last known healthy (`watch_ok_until`, updated every few minutes and at clean exit) and, per NTFS volume, the change-journal position `(journal_id, next_usn)` when readable. Catch-up runs only when there may be a gap:

| Trigger | What runs |
|---|---|
| Start after a **clean exit** (normal sign-out / shutdown) | Change journal since `next_usn` where readable (usually seconds). Where not readable (FAT/exFAT, no permission): **no burst walk**; the root is moved to the front of the rolling check. |
| Start after a **crash, power loss or kill** (no clean-exit marker) | Change journal where readable; otherwise a metadata walk of each root at background priority. |
| Watcher buffer overflow (`ERROR_NOTIFY_ENUM_DIR`), watcher error, or coalescing map full | Change journal from the last position if readable; otherwise walk of the affected root (or only the affected subtree when the error names one). |
| Root comes back online (ADR 0007 §6), e.g. USB drive reconnected | Walk of that root (removable drives are often FAT/exFAT and may have been changed on another PC). |
| Network roots (no reliable watcher) | Walk every **6 h** and on reconnect. |
| Rolling check | Slice of each root during idle time; full pass about every **7 days**. |
| User presses "Check for changes now" | Walk of the root or folder. |

- The change journal is an accelerator only: if the journal ID changed, the saved position was overwritten, or access is denied, Trantor falls back to a walk, and Diagnostics shows which method ran and why (SPEC §6.2 "never rely on USN alone").
- Each catch-up that can change results emits `DomainEvent::ReconcileRequired { root_id, reason }`, so the UI shows "Catching up on changes since {time}" or "Too many changes at once; checking this folder", never silent catch-up.
- A walk is throttled I/O (same limits as the backlog scan), resumable from a checkpoint, cancellable, and runs at background priority. Watcher events keep flowing during it; the verify step makes the two idempotent.
- Cost of a walk is bounded by §8: it reads directory listings (one call per folder returns every child's size and times); it does not open files except changed files of content types.
- Files absent from a completed reconcile become `missing` under the same rule as scans (ADR 0007 §6): only after the walk of an `active` root completes.
- Changes found by reconcile are recorded with `GapReconciled`, and the timeline shows them as "changed between {last seen} and {found}", not at a precise time (SPEC §0.6, UC-04).

### 6. Change-journal reader (Phase 2, optional capability)

- Capability-detected per volume at start: NTFS, journal active, and readable by the current user. Phase 2 starts with a spike that verifies, on Windows 10 22H2 and Windows 11 as a standard user, whether `FSCTL_READ_UNPRIVILEGED_USN_JOURNAL` (or an equivalent unprivileged path) works. **If it does not, the reader ships disabled and Trantor relies on the watcher, the clean-exit rule and walks; nothing else in this ADR changes.** Trantor never asks for elevation to read it.
- Persist per volume `(journal_id, next_usn)` after each successful catch-up and at clean exit.
- Read records since `next_usn`, keep only those whose parent `file_ref` chain is inside a root, and feed paths into the verify step.
- Behind the `usn` feature flag (SPEC §4 capability flags).

### 7. Limits that are surfaced, not hidden

- **Network roots** (opt-in per ADR 0007): watcher is attempted, but the root status says "Changes on network folders are checked every 6 hours" and the 6 h reconcile is the source of truth.
- **Removable FAT/exFAT drives:** watcher works while connected; changes made on another computer are found by the reconcile on reconnect.
- **Changes while Trantor is not running** (the user quit it, or turned off start at sign-in) are found by the change journal where readable, otherwise by the rolling check or "Check for changes now", with `GapReconciled` timing. The roots screen says "Trantor was not running from {time} to {time}; changes from then are being checked" until the check completes.

### 8. Where the effort goes: content types

Every file in a root gets a **metadata entry** (name, path, size, dates, type): this is cheap, comes from directory listings, and makes every file findable by name, type, date and size. **Content work** (opening the file, extracting text, embedding, image hashing) is spent only on content types, selected by a per-root **content profile**:

| Group | Default | Examples |
|---|---|---|
| Documents | content indexed | `.pdf`, `.docx`, `.doc`, `.xlsx`, `.xls`, `.pptx`, `.ppt`, `.odt`, `.ods`, `.odp`, `.rtf`, `.txt`, `.md`, `.csv`, `.html`, `.eml`, `.msg` (as extractors land per SPEC §7) |
| Images | content indexed (visual phases) | `.jpg`, `.jpeg`, `.png`, `.webp`, `.gif`, `.bmp`, `.tif`, `.tiff`, `.heic` |
| Programs and binaries | **name and metadata only** | `.exe`, `.dll`, `.msi`, `.sys`, `.lib`, `.obj`, `.pdb`, `.iso`, `.img`, `.vhd(x)` |
| Source code and config | name and metadata only (per-root opt-in to index content) | `.rs`, `.py`, `.js`, `.ts`, `.c`, `.cpp`, `.cs`, `.java`, `.json`, `.toml`, `.yaml` |
| Archives, audio, video, everything else | name and metadata only | `.zip`, `.7z`, `.mp3`, `.mp4`, `.mkv` |

- The profile picks *whether* to try content work by extension; the extractor is still chosen by magic bytes (SPEC §7), so a renamed file is never parsed by the wrong parser.
- Changes to non-content files are verified by stat only: no stabilisation wait, no extraction jobs. A rebuild of a code project therefore costs one metadata update per changed file, and the soft excludes of ADR 0007 (`target`, `node_modules`, `bin`/`obj`, `.git`) already drop most of it before debouncing.
- Watcher events for content types are processed first in the queue (documents, then images, then metadata-only), so the files the user cares about are current soonest.
- The profile is stored in `policy_json` (ADR 0007 rollback rules apply). Changing it queues content work for newly included types, or purges content of newly excluded types, in background batches.

## Alternatives

- **Re-walk every root at every start (the first draft of this ADR):** simple and works everywhere, but its cost grows with every root added. Rejected by the owner (2026-12-06) in favour of the background process plus targeted catch-up.
- **USN journal as the primary source:** needs admin or an unprivileged variant not yet verified on target editions; NTFS only; SPEC forbids relying on it alone. Used only as a catch-up accelerator (§6).
- **Windows service running as SYSTEM:** would see changes before sign-in and read the journal without question, but needs admin to install, runs privileged code that parses untrusted files, and SPEC §2 rules it out for early phases. Rejected.
- **Index content of every file type:** wastes CPU, disk and embedding time on binaries and build output the owner does not search. Rejected for the default; available per root by changing the content profile.
- **Polling only (periodic reconcile, no watcher):** simplest and robust, but changes would appear minutes to hours late, which fails "changes seen" in Phase 2. Kept as the network-root mode.
- **Write our own `ReadDirectoryChangesW` wrapper instead of `notify`:** more control over buffer size and `FILE_NOTIFY_EXTENDED_INFORMATION` (which carries `file_ref` directly). Start with `notify`; switch the Windows backend inside `trantor-fs` only if the rename/overflow tests show `notify` loses information we need. The `ChangeSource` contract does not change either way.
- **Prune walks by directory mtime:** NTFS directory times change on add/remove/rename but not when a file's content changes, so pruning would miss edits. Rejected; each directory listing already returns every child's size and mtime in one call.

## Consequences

- `trantor-fs` gains: the watcher adapter, the coalescer with rename pairing, the verify step, catch-up and rolling-check scheduling, and the optional change-journal reader.
- `trantor-storage` needs per-root `watch_ok_until`, rolling-check cursor and walk checkpoint, per-volume `(journal_id, next_usn)`, and a clean-exit marker (proposed to Workstream C; the schema owner decides the columns per ADR 0002).
- `trantor-desktop` gains tray mode, start-at-sign-in setting, catch-up state and reason per root, and a content-profile editor per root; the timeline distinguishes observed, verified and gap-reconciled changes.
- `trantor-domain`: `RootPolicy` gains a content profile (contract change, owned by Workstream A; additive with a default, so existing serialized policies keep working).
- A normal start costs a journal read or nothing; a full walk happens only after a crash without a readable journal, a removable drive reconnect, an overflow, or the slow rolling check.
- The background process must stay light: idle CPU, memory and wake-ups are measured and reported in Phase 2 (targets, not claims).

## Rollback

Debounce timings, map size, rolling-check period and the content profile are settings, not schema. Replacing `notify` with a custom backend, or disabling the change-journal reader, stays inside `trantor-fs` behind `ChangeSource`. Turning off start at sign-in or tray mode returns to "watch only while open, catch up on start" with no data migration. If the watcher proves unreliable on some setup, a per-root "check periodically instead of watching" toggle falls back to polling.

## Verification

- [ ] 10 000 file creates in one minute under a root: no crash, either all are indexed or an overflow triggers a visible reconcile that ends with all indexed (SPEC §17).
- [ ] Rename a file, and a folder with 1 000 files: paths updated, zero extraction or embedding jobs queued.
- [ ] Word / Notepad++ / VS Code style atomic save: one `modify` for the same `files.id`, history preserved.
- [ ] Touch / attribute-only change: no stored change event.
- [ ] Changes under an excluded folder and under Trantor's data directory: no events, no stats (counted in a test hook).
- [ ] File held open for writing for 60 s: extraction waits, then runs once.
- [ ] Close the window: Trantor stays in the tray and a file edited afterwards is re-indexed within seconds. Quit from the tray: process exits.
- [ ] Start at sign-in: entry created only after consent, removed when the setting is turned off; works as a standard user.
- [ ] Clean exit, edit / create / delete / rename files, start: found via the change journal on NTFS when readable (Diagnostics says so), otherwise by the prioritised rolling check; no full walk burst at start.
- [ ] Kill the process, change files, start: all changes found, marked `GapReconciled`, UI shows the catch-up reason.
- [ ] Add a second root: only that root is scanned; no walk of the first.
- [ ] Content profile: `.exe`, `.dll`, `.zip` and source files get metadata only and no extraction jobs; `.pdf`, `.docx`, `.jpg` get content jobs; a `.txt` renamed to `.pdf` is not handed to the PDF parser.
- [ ] Rebuild a Rust or .NET project inside a root: no extraction or embedding jobs; CPU stays at background levels.
- [ ] Idle background process for 1 h: CPU, memory and wake-ups recorded in the Phase 2 benchmark report.
- [ ] Unplug a removable root while watching: root goes `offline`, no files marked missing; replug: reconcile runs.
- [ ] Network root (test with a local SMB share): status explains the 6 h check; manual "Check now" works.
- [ ] All of the above as a standard (non-admin) Windows user.
