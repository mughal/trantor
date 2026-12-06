# Changelog

All notable changes are recorded here. The project is pre-release; versions
below `0.1.0` carry no compatibility promise.

## [Unreleased]

### Added — Phase 1 app and filename search
- `trantor-app`: `LocalApp`, the real `AppCommands` over the on-disk index,
  with a background indexer that runs durable `ScanRoot` jobs, resumes
  interrupted scans after restart, and pauses/resumes cooperatively.
  Unreachable folders go offline without marking files missing. Trantor's
  own data directory is never indexed. `AppCommands` gains `add_root`,
  `remove_root`, `category_counts` and `list_files`; `IndexHealth` gains
  scan progress, unscanned-root count and last error.
- First-run folder suggestions (Documents, Desktop, Pictures, Downloads via
  Known Folders), pre-ticked, nothing indexed before "Start indexing"
  (ADR-0007).
- Scans run through `trantor_fs::Scanner` (resumable `walk_session`) behind
  a `RootWalker` seam; add-root records kind and volume via `inspect_root`.
- `trantor-storage`: query-less browse queries (`extension_counts`,
  `list_files`) with the same visibility rules as search. No schema change.
- `trantor-desktop`: Explorer-style window (opens centred): navigation with
  folders and file types, colorful file-type dashboard, file list with
  preview pane (image thumbnails, open / show in folder / copy path),
  filename search, pause/resume, index health, footer with files seen.
- `trantor-cli`: `roots add|list|remove`, `scan [ROOT]`, and `search`
  against the real index (the mock search is gone).

### Added — Phase 1 folder scanner
- `trantor-fs`: `Scanner` implements `FileEnumerator` with a deterministic,
  depth-first walk (children sorted by name), batched `DiscoverySink` writes
  and checkpoints after every stored batch; `walk_session` resumes after a
  checkpoint without reopening finished subtrees; `scan_root` runs
  begin/walk/complete and handles pause, cancel and offline roots.
- ADR-0007 rules: built-in hard deny list (system folders, credential
  stores, browser profiles, `.ssh`, password vaults, Trantor's data dir),
  root exclusion globs plus extra soft excludes (gitignore-style,
  case-insensitive on Windows), hidden-file policy, SYSTEM files skipped,
  links recorded but not followed (opt-in follow within root with loop
  protection), network roots refused without `allow_network`, unreadable
  folders recorded and the walk continues, a vanished root never completes.
- Content profile (ADR-0003 §8 draft): every file is recorded by name and
  metadata; only documents, PDFs and images (or the root's
  `content_extensions`) are left eligible for content work. Others, cloud-only
  placeholders, sensitive names and oversize files carry a `skip_reason`.
- `inspect_root(path)` returns the root kind (UNC and mapped network drives
  detected) and volume serial for add-root.

### Added — Phase 1 storage
- `trantor-storage`: migration `0002_core_index` (roots, files, path
  history, trigram filename index, job queue, migration log) and a `Store`
  with one writer and a read pool implementing `RootRepository`,
  `FileRepository`, `JobQueue` and `SearchRepository` (filename/path
  search with root, state, extension, size and date filters).
- Resumable scan generations: interrupted scans resume their generation and
  checkpoint; files become `missing` only after a completed scan; offline
  roots change no file rows.
- Rename detection by stable file identity with path history.
- Durable job queue: dedupe keys, priorities, leases with expiry, retry
  backoff, checkpoints, cancellation.
- `trantor doctor` reports storage as implemented; full integrity check also
  verifies foreign keys and the filename index.

### Changed
- Contract v2: `RootId`/`FileId`/`ChunkId`/`JobId` are `i64` row ids
  (ADR-0002 §4); `DiscoverySink` takes `DiscoveredFile`; `ScanRoot` has a
  `kind`; new repository ports (see ADR-0011 addendum).

### Added — Phase 0 skeleton and contracts
- Cargo workspace with the twelve crates from `SPEC.md` §4 (Rust 1.95, edition 2024).
- `trantor-domain`: typed IDs, root policy, file/chunk/search/job DTOs, event
  envelope, error taxonomy, cancellation token and port traits, with frozen
  JSON contract fixtures.
- `trantor-storage`: SQLite connection setup (WAL, foreign keys, busy timeout),
  forward-only migration runner, placeholder migration `0001`.
- `trantor-app`: `AppCommands` API, `MockApp` over synthetic data, capability
  report, per-user data directory policy (`TRANTOR_DATA_DIR` override).
- `trantor-cli`: `--version`, `doctor [--check-database]`, mock `search`.
- `trantor-desktop` (`trantor` binary): egui window with search, keyboard
  selection, index health and pause/resume over mock data.
- Stub crates for fs, extract, embed, search, integrity, vision and llm.
- Windows CI: fmt, clippy (`-D warnings`), tests, release build, CLI smoke
  test, MSRV check.
- ADR-0011 for Phase 0 contracts and boundaries; synthetic fixture corpus.
