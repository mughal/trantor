# Changelog

All notable changes are recorded here. The project is pre-release; versions
below `0.1.0` carry no compatibility promise.

## [Unreleased]

- Offer an optional verified English PaddleOCR download in Indexing settings.
  The standalone EXE downloads the verified ONNX Runtime on request if missing.
  Windows OCR remains the default. Engine selection keeps existing indexed text.

- Navigate highlighted passages with F3 and Shift+F3. Render and zoom
  Windows PDF pages on demand, with optional OCR word overlays.
- Add opt-in, paced Windows OCR for images and scanned PDFs. Settings
  persist locally. Pausing indexing also pauses recognition between pages.

- Suggest nearby spellings from the selected scope and optionally ignore
  Latin accents in names and text.
- Allow flexible whitespace in text and interpret common English file-type
  and date filters locally. Result tabs remember the filters.
- Add opt-in Multilingual E5 small with a separate vector namespace and
  a Match case option for names and text.

- Exact text and semantic queries now use Unicode case folding. Original
  document text, model prefixes and stored vectors are unchanged.

- Desktop search now separates names and paths, literal text and similar
  meaning. Added clickable examples, match counts and section-specific
  guidance for empty results. Existing indexes work without a rebuild.
- Duplicate groups now appear in descending copy count, then file size.

## [0.0.7] — 2026-12-13

### Added
- The preview pane shows a file's SHA-256 hash, with Copy and Find
  buttons. A missing hash is calculated on the spot (automatically up to
  256 MB, with a Calculate button for bigger files).
- Search by hash: paste a SHA-256 (any case, `sha256:` label or spaces are
  fine) into search to list every file with exactly that content. MD5 and
  SHA-1 values get a note that only SHA-256 is kept. A new "Hash every
  file" setting (Settings > Indexing, off by default) lets the search find
  files that have no copy.
- Remove duplicate copies: in a duplicates list, "Keep this one, remove the
  other copies…" asks which copies to move to the Recycle Bin and moves
  them only after you confirm. Right before moving, Trantor reads the kept
  file and every copy again and leaves any copy that changed, is not
  identical, or is the same file under another name. Nothing is ever
  deleted permanently. See ADR-0013.

## [0.0.6] — 2026-12-12

### Added
- Search is now its own panel that works like a chat. Type in the box at
  the bottom (Enter searches, Shift+Enter adds a line; Ctrl+Enter asks the
  AI when one is set up). Each search is answered with a dashboard of
  cards in three groups: file name matches, exact words inside files, and
  close matches by meaning, each its own list (a file can be in several)
  and split by file type. Clicking a card opens a tab with those files and
  a preview pane; tabs stay open until closed. In an exact-words tab the
  preview says how many times the words occur in the selected file (as a
  phrase and per word) and on which pages, slides or sheets.
  The results show as three cards side by side, each with its total,
  clickable type chips and its best four files (folder, the exact-match
  count and text around it, or how close in meaning); "Show all" opens the
  full list. The composer is a rounded search bar with a folder picker and
  a send button. Right-clicking a file offers Open (with the
  app for its type), Open with… (Windows), Show in Explorer, Open
  containing folder and Copy path.
- Code and Programs file groups next to Docs, Sheets, PDFs, Images and
  Videos, on the dashboard, in the side bar and in search results. Code is
  split by language ("5 TypeScript, 4 Java, 1 Python"). Every file's first
  bytes are checked, so renamed programs, `#!` scripts without extension
  and MPEG videos named `.ts` land in the right group; the preview says when
  a file's content and name disagree. Storage migration 0007 adds the
  detected type (`files.kind`), cleared when a file changes.
- Optional Magika file-type model (Google, Apache-2.0, about 3 MB) in
  Settings > File types (also Index > File types…), downloaded only when
  you press Download, pinned and checked by SHA-256, run with tract. It
  identifies files without a useful extension from their content.
- Updates on request: Help > About Trantor has "Check for updates". Trantor
  never checks by itself; the button asks utils.hrvertica.com for the newest
  version, and only after you press "Update and restart" does it download
  `trantor.exe` from this repository's GitHub releases, check its size and
  SHA-256, swap it in (the old exe is kept as `trantor.exe.old` until the
  next start) and restart. The index, settings and models stay as they are
  (ADR-0012).
- The status bar shows the AI service at a glance: "AI: Ollama · llama3.2 ·
  1,234 summaries" (provider named from the address: OpenAI, Azure OpenAI,
  Ollama, LM Studio and others, else the host), or "AI: not set up".
  Hover for the address, where it runs and summaries to go or failed;
  click to open AI settings.
- `AppCommands::search_overview` and `search_section`, backed by
  `Store::count_by_extension` and `Store::find_from`, which count and list
  name and text matches separately (a file can be in both).

### Changed
- Settings is a centred dialog with tabs (Indexing, Search by meaning, File
  types, AI assistant) instead of one long scrolling page; the rest of the
  window dims behind it, and Esc, a click outside or Close shuts it. Menu
  items and status-bar badges open the matching tab. A new Indexing tab
  shows status, folders and files with Indexed folders, Rescan and Pause.
- A clearly drawn application window: on Windows 11 the window gets a
  coloured system border and a dark title bar, and on every system a thin
  outline is drawn around the window's edge. Dialogs have visible borders
  and rounder corners; the main screen keeps its usual colours. The desktop
  crate allows `unsafe` only for that one Windows call
  (`DwmSetWindowAttribute`), as storage does for sqlite-vec.
- A new version reuses everything already on the computer: the index,
  settings, the search model and the file-type model. Index format changes
  are applied in place. Settings now offers "Reindex everything" (Indexing
  tab; the current index stays searchable meanwhile) and "Download again"
  for the search model and the Magika file-type model.
- A pause of indexing is remembered: Trantor opens paused, says so in a
  banner and the status bar, and offers Resume. Search, including search by
  meaning, keeps working on what is already indexed while paused.
- A search model already on this computer is never downloaded again: an
  earlier download whose files are complete but were not yet checked and
  moved into place is finished from disk, Settings offers "Turn on" instead
  of "Download" when the model is there, and the download offer is not
  shown.

## [0.0.5] — 2026-12-08

### Changed
- Search by meaning indexes many times faster, above all on older
  processors: with `onnxruntime.dll` (Microsoft's ONNX Runtime) next to
  `trantor.exe`, the model runs on ONNX Runtime on half the processor's
  threads. On a 2012 Intel Core i5-3340M a 280-token passage now takes
  about 0.3 s instead of 15 s (about 50x faster), so a collection of
  28,500 passages is indexed in hours rather than days. Without the DLL
  Trantor uses tract as before. ONNX Runtime's telemetry is turned off.
  Settings and `trantor-cli model status` say which one runs the model;
  `trantor-cli doctor` says whether the DLL loaded. The release and the
  ZIP now include `onnxruntime.dll` (ADR-0004).
- Each GitHub release page now opens with "What's new in this release",
  taken from this changelog's section for that version.

## [0.0.4] — 2026-12-07

### Fixed
- Document reading stopped for good on a PDF whose text had a multi-byte
  character (such as an en dash) where the text splitter starts looking
  for a break: the splitter panicked, the background reader died and the
  status bar stayed on "Reading document 1 of N". The splitter now moves
  that point to a character boundary, and a crash while reading one
  document is recorded as a failed read for that file instead of
  stopping all indexing.

## [0.0.3] — 2026-12-07

### Changed
- The status bar names the document being read, with a count such as
  "Reading document 12 of 1,583", and names the file being indexed
  for meaning, and says "starts after document reading" or "loading model"
  instead of a plain spinner while the search model gets ready.
- Search by meaning no longer waits for the duplicate check: once document
  text is read, duplicate hashing and meaning indexing run side by side.

## [0.0.2] — 2026-12-07

### Added — optional AI service: summaries and Ask AI (ADR-0008)
- `trantor-llm`: OpenAI Chat Completions client (ureq + rustls), endpoint
  normalisation and local / private network / internet classification,
  plain-language errors, connection test, summary and question prompts with
  an injection guard, citation checking. API key in Windows Credential
  Manager (`keyring`), never in the index.
- `trantor-storage` migration `0006_summaries`: one summary per file keyed by
  size and mtime (backlog and new/changed files form one work list),
  `fts_summaries` full-text index, `match_chunks_any` and `chunk_text` for
  question retrieval.
- `trantor-domain`: `MatchKind::Summary`.
- `trantor-app`: background summary thread (pausable, back-off on service
  problems), summaries merged into search, `ai_status`, `test_ai`, `save_ai`
  (only after a passed test of the same values), `remove_ai`,
  `set_ai_paused`, `retry_ai_failures`, `ask_ai`, `file_summary`, and shared
  privacy wording `ai_copy`.
- Desktop: Settings › AI assistant (URL, model, optional key, Test, Save
  enabled only after a passed test, boxed privacy notice); summaries in the
  preview pane with "sent to *host*, which can read it"; status-bar progress
  with Pause/Resume; "Ask AI" button (Ctrl+Enter) with an answer panel,
  numbered sources and a note of what was sent where.

### Added — Phase 3 semantic search (ADR-0004)
- `trantor-embed`: offline ONNX embedding with tract (pure Rust, no native
  runtime): tokenizer.json via `tokenizers`, dynamic batch/sequence sizes,
  CLS or mean pooling, L2 normalisation, query/passage prefixes. Built-in
  catalog entry BGE small English v1.5 (pinned revision and SHA-256),
  downloaded only on explicit request with checksum verification and an
  atomic install. Any compatible model folder can be used instead
  (`trantor-model.json` optional).
- `trantor-storage` migration `0005_vectors_and_settings`: `vector_namespaces`,
  content-keyed `embeddings`, `app_settings`; sqlite-vec `vec0` table per
  namespace (exact cosine KNN), registered once via `sqlite3_auto_extension`
  (feature `vectors-sqlite-vec`, on by default). Semantic search over-fetches
  and applies the same root/type/date/size/state filters as keyword search
  in SQL, retrying with a larger k when too few results survive.
- `trantor-search`: `fuse` — file-name matches first, then Reciprocal Rank
  Fusion of keyword and semantic results, one hit per file.
- `trantor-app`: `Hybrid` (default) and `Semantic` modes use the model when
  ready; the indexer embeds chunks after extraction. New commands
  `semantic_status`, `download_semantic_model`, `cancel_semantic_download`,
  `use_semantic_model_folder`, `disable_semantic` (default implementations
  keep `MockApp` unchanged).
- CLI: `model status|download|use <folder>|off`; `scan` also embeds;
  `doctor` reports the sqlite-vec version.
- Test fixture: a 1 KB synthetic ONNX model (`tests/fixtures/tiny-embed-model`)
  so CI covers the whole semantic pipeline without downloads.
- Desktop: the search-model window closes itself once the download is done
  (or on "Keep downloading in the background"), so the app is usable right
  away. The status bar shows search by meaning on the right: downloading,
  getting ready, indexing N%, ready, off or problem; clicking it opens
  Settings. A short notice says when it is ready.
- A search model already on disk (an earlier download, or copied into the
  `models` folder) is used on launch without offering the download again,
  unless search by meaning was turned off. Pressing Download with the files
  already present reuses them.

### Added — Apache-2.0 licence
- The source is now licensed under the Apache License, Version 2.0
  (`LICENSE`), with a `NOTICE` that carries the copyright line and credits
  Yasir (github.com/mughal) as originator of the concept and product idea.
  Every crate declares `license = "Apache-2.0"`, and the portable ZIP now
  ships `LICENSE` and `NOTICE`.

### Added — exact duplicate files on the dashboard
- Background duplicate check: files that share their size with another
  file are SHA-256 hashed (a file with a unique size cannot have a copy),
  smallest first, in 1 MiB chunks, whenever no scan is waiting. Pause and
  shutdown stop it mid-file. Hashing is incremental: a rescan that sees a
  change clears the hash and re-queues the file. Size and modification time
  must be the same before and after reading. Cloud-only placeholders,
  sensitive names, links and system files are never opened; files skipped
  only for text extraction (not a document type, too large) are hashed.
  Unreadable files are recorded once and not retried until they change.
- `trantor-storage` migration `0004_duplicates`: `hash_failures` table, a
  trigger that clears a failure when the file changes, and an index on
  `files.size`. New methods `pending_hash`, `pending_hash_count`,
  `save_hash`, `mark_hash_failed`, `duplicate_rows`, `list_duplicates`.
- `trantor-app`: `dupes::hash_batch`, `AppCommands::duplicate_counts` and
  `list_duplicates`, `DuplicateCounts`/`DuplicateStat`, and
  `IndexHealth::duplicates_pending`.
- Desktop: each file-type tile shows a small "N duplicates" badge (sets of
  identical copies within that type). Clicking it lists every file in
  those sets, largest first, copies of a set together and numbered
  ("#3 ×2"), with how much space the extra copies use. The dashboard and
  side bar also link to duplicates of every type. The preview pane lists a
  file's other copies. Nothing is ever deleted or moved.

Migration: databases at schema v3 upgrade to v4 automatically; existing
files are checked in the background after the upgrade.

### Changed — desktop polish
- The window sizes itself to the screen's work area on the first frame
  (accounts for display scaling and the taskbar), so the footer is always
  visible.
- Menu bar (File, Index, Help) and an "Indexed folders" window listing each
  folder with status, file count and last scan, with Open, Rescan, Remove
  and Add folder.
- Preview pane shows quick facts read from file metadata only: PDF page
  count, Word pages and words, Excel sheet count and names, PowerPoint
  slides, image dimensions (`trantor_app::facts`, off the UI thread,
  cloud-only files never opened), and a placeholder for future AI
  summaries. Open / Show in folder / Copy path sit right under the name.
- Search box searches names and document text (default hybrid mode);
  content hits show the matching text and page/slide/sheet in the list and
  preview. Footer and index health show documents read/waiting/unreadable.
### Added — Phase 2 document text and content search
- `trantor-extract`: real extractors for plain text/Markdown/CSV/`.eml`
  (UTF-8, UTF-16, Windows-1252), HTML (visible text only), Word `.docx` and
  `.odt` (body, footnotes, comments), PowerPoint `.pptx` and `.odp` (per
  slide, with speaker notes), spreadsheets `.xlsx`/`.xlsm`/`.xlsb`/`.xls`/
  `.ods` via calamine (per sheet, values only), and PDF via lopdf (per page).
  Files are read once and SHA-256 hashed; ZIP entries, total expansion,
  text size, cells and pages are bounded; parser panics become a per-file
  `InvalidInput`; password-protected files are reported as `Encrypted`.
  Macros, scripts and embedded objects are never opened. Deterministic
  chunker (~1,200 bytes, never across pages/slides/sheets) with provenance.
  Also returns page, slide and sheet counts, word count and title.
- `trantor-storage` migration `0003_content_index`: `extraction_runs`,
  `chunks` (with `text_hash` for future embeddings) and `fts_chunks`
  (FTS5 `unicode61`, diacritics folded). Triggers drop a file's text as soon
  as a rescan sees it changed or it becomes excluded, and with its root.
  New repository methods: `pending_extraction`, `save_extraction` (refuses
  stale saves when the file changed while being read), `mark_extraction`,
  `requeue_extraction`, `content_counts`, `content_info`, `file_chunks`.
- Search: every mode except `Filename` now also matches document text.
  Order is exact name, name, content (best BM25 chunk per file), then
  path-only. Content hits carry an excerpt and page/slide/sheet provenance;
  the last word matches as a prefix; FTS syntax in queries is treated as
  text. `index_incomplete` is also true while documents await extraction.
- `trantor-app`: the background indexer extracts waiting documents in
  batches of 32 whenever no scan is queued (pause and shutdown respected
  between files). `IndexHealth` gains `documents_pending`,
  `documents_indexed` and `documents_unreadable`.
- CLI: `scan` also reads document text (`--no-content` to skip); `search`
  searches content by default and prints excerpts (`--names-only` for the
  old behaviour).

Migration: databases at schema v2 upgrade to v3 automatically; existing
documents are queued for extraction on the next run.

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
