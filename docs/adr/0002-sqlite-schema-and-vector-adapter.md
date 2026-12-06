# ADR 0002: SQLite schema, transaction pattern and vector adapter

- **Status:** Accepted (2026-12-06)
- **Date:** 2026-12-06
- **Deciders:** Project owner; schema owner (Agent C) reviewed by contracts owner (Agent A)
- **Related:** SPEC §5, §6, §8, §13, §14, §18, §19.3; ADR 0007 (roots/exclusions)

## Context

SPEC §5 requires one per-user SQLite database, WAL, foreign keys, transactional migrations, FTS5 for text, and a pluggable `VectorStore` so we can choose a vector backend after measuring. Index data is disposable and rebuildable; source files are never modified.

Hard requirements this schema must satisfy:

- Every enumerated file has a durable status and a reason when skipped or failed.
- Root and exclusion filters apply in filename, FTS **and** vector retrieval, not only in the UI (SPEC §13, acceptance test "user excludes secret directory").
- Embeddings keyed by content hash + chunker version + model; incompatible vector spaces never compared.
- A rename with unchanged content does not cause re-extraction or re-embedding.
- Offline roots never cause mass deletion (ADR 0007).
- Crash-safe job queue with leases; at-least-once, idempotent writes.

## Decision

### 1. Driver and file

- `rusqlite` with the `bundled` feature (ships a known SQLite version with FTS5 compiled in; no system SQLite on Windows). Pin the SQLite version via the crate version and record it in `trantor doctor`.
- Database at `%LOCALAPPDATA%\Trantor\data\trantor.sqlite3`. Thumbnails and model files are **not** stored in SQLite; they live in sibling directories and are referenced by cache key.
- Connection pragmas on open: `journal_mode=WAL`, `synchronous=NORMAL`, `foreign_keys=ON`, `busy_timeout=5000`, `temp_store=MEMORY`, `cache_size=-65536` (64 MiB), and periodic `wal_checkpoint(TRUNCATE)` when idle. `PRAGMA quick_check` on startup (full `integrity_check` from `trantor doctor`).

### 2. Transaction pattern: single writer, bounded readers

- One **writer thread** owns the only read-write connection. Other components send typed `WriteCommand`s over a bounded channel (back-pressure, never an unbounded queue).
- The writer groups commands into batches: commit every 500 rows or 250 ms, whichever comes first, using `BEGIN IMMEDIATE`. A failing command rolls back its own savepoint, not the whole batch.
- A small **read pool** (default 4 connections, `query_only=ON`) serves search and the GUI. WAL means readers never block the writer.
- Feature crates never open the DB or write SQL. They call repository traits implemented in `trantor-storage`.

### 3. Migrations

- Ordered, embedded SQL files in `crates/trantor-storage/migrations/NNNN_name.sql`, applied in one transaction each; version tracked in `PRAGMA user_version` (with a `schema_migrations` table recording timestamp and app version for diagnostics).
- Before any migration that drops or rewrites data, take a backup with the SQLite online backup API to `trantor.sqlite3.bak-<schema_version>`.
- Opening a DB with a newer schema than the app knows: refuse to write, show "index created by a newer Trantor", offer rebuild.
- CI test: upgrade from every released schema version fixture to head.
- Because the index is rebuildable, a migration may instead declare `rebuild_required` (drop index tables, keep `roots`, `settings`, integrity baselines and consent), shown to the user before running.

### 4. Identifiers

- All tables use `INTEGER PRIMARY KEY` (rowid alias). FTS5 external-content tables require integer rowids, and integer joins are the cheapest at 1M+ files.
- Domain newtypes in `trantor-domain` wrap `i64` (`FileId(i64)`, `RootId(i64)`, `ChunkId(i64)`). This replaces the `uuid::Uuid` in SPEC §4.1's sketch. Local IDs never leave the device except as opaque citation references in an LLM evidence packet, so global uniqueness buys nothing today. If a future export/sync feature needs global IDs, add a `uuid` column then.

### 5. Path representation (Windows)

Each file row stores:

- `display_path TEXT`: what the user sees (original case, `\` separators, no `\\?\` prefix).
- `path_key TEXT`: lookup key; full path, Unicode NFC, case-folded with simple case folding (matches NTFS case-insensitive behaviour closely enough; exact NTFS upcase table not attempted), separators normalised.
- `path_raw BLOB NULL`: raw UTF-16LE bytes, only when the name contains unpaired surrogates and cannot round-trip through UTF-8.
- `rel_path TEXT`: path relative to its root; used for exclusion matching and for rebinding when a drive letter changes (ADR 0007).

### 6. Logical schema (v1)

Columns abbreviated; types, `NOT NULL` and `CHECK` constraints are in the migration.

```sql
roots(id, path, path_key UNIQUE, kind CHECK(kind IN('fixed','removable','network','cloud')),
      volume_guid, volume_serial, policy_json, state CHECK(state IN('active','paused','offline','forgotten')),
      scan_generation, last_complete_generation, last_scan_checkpoint, last_seen_online_at, created_at)

files(id, root_id → roots ON DELETE CASCADE, parent_dir_id → dirs,
      rel_path, display_path, path_key UNIQUE, path_raw,
      volume_serial, file_ref BLOB,            -- 128-bit FILE_ID_INFO, NULL where unsupported
      size, mtime_ns, ctime_ns, attrs, ext, mime,
      state CHECK(state IN('present','missing','excluded','unreadable')),  -- 'offline' derived from roots.state
      skip_reason, stage CHECK(stage IN('discovered','metadata','extracted','embedded','complete','failed')),
      stage_error, content_hash BLOB NULL,     -- SHA-256 when known
      last_seen_generation, first_seen_at, updated_at)
  INDEX(root_id, last_seen_generation), INDEX(volume_serial, file_ref), INDEX(content_hash)

dirs(id, root_id, rel_path, path_key UNIQUE, state, last_seen_generation)   -- for coverage per folder and reconcile

file_locations(id, file_id → files, path_key, display_path, from_at, to_at)  -- rename history

files_name_fts USING fts5(name, rel_path, content='', tokenize="trigram")    -- filename/path substring search (UC-01)

extraction_runs(id, file_id, content_hash, extractor_id, extractor_version, chunker_version,
                status, warnings_json, created_at)  UNIQUE(file_id, content_hash, extractor_version, chunker_version)

chunks(id, extraction_run_id → extraction_runs ON DELETE CASCADE, ordinal, text,
       byte_start, byte_end, page, slide, sheet, text_hash)

fts_chunks USING fts5(text, content='chunks', content_rowid='id', tokenize="unicode61 remove_diacritics 2")
  -- kept in sync by triggers on chunks

vector_namespaces(id, model_id, model_version, modality CHECK(modality IN('text','image')),
                  dimension, metric, normalized, created_at)  UNIQUE(model_id, model_version, modality)

embeddings(id, namespace_id → vector_namespaces, source_kind CHECK(source_kind IN('chunk','image')),
           source_hash BLOB)   -- text_hash of the chunk or SHA-256 of image region
  UNIQUE(namespace_id, source_kind, source_hash)

vec_ns_<namespace_id> USING vec0(embedding float[<dimension>] distance_metric=cosine)
  -- one sqlite-vec table per namespace, created by the storage layer when a namespace is registered;
  -- vec0 rowid = embeddings.id. Vectors live only here.

job_queue(id, kind, dedupe_key UNIQUE, priority, status, attempts, max_attempts,
          lease_owner, lease_expires_at, run_after, checkpoint_json, last_error, created_at, updated_at)

change_events(id, file_id NULL, root_id, observed_at, source CHECK(source IN('watcher','usn','reconcile','scan')),
              kind, confidence CHECK(confidence IN('observed','verified')), old_path, new_path)

integrity_baselines, integrity_verifications, image_assets, image_matches, model_registry, settings
  -- columns as SPEC §5; detailed in their phase ADRs (0004, 0010) before their migrations land
```

Notes:

- **Embeddings are keyed by content (`source_hash`), not by file.** Two identical chunks in different files share one vector; a rename or copy re-uses it. Search joins `embeddings.source_hash → chunks.text_hash → extraction_runs → files` and applies root/state/exclusion filters in the same query.
- **Rename** with matching `(volume_serial, file_ref)` or matching `content_hash` + size updates the `files` row in place and appends to `file_locations`; no new extraction.
- **Offline** is a root state, not a per-file write: queries join `roots.state`, so unplugging a drive with 500k files is one row update.
- **Missing** is set only by reconcile after a scan generation completes successfully: `UPDATE files SET state='missing' WHERE root_id=? AND last_seen_generation < ?`.
- **Exclusion change** deletes `extraction_runs` (cascading to `chunks`, FTS via triggers) for newly excluded files and sets them to `excluded` in one writer batch, so excluded content disappears from FTS and vector joins immediately. Orphaned embeddings are garbage-collected later; they are unreachable through joins in the meantime.
- Two FTS indexes: trigram for filenames/paths (substring matches like `final2` in `budget_final2.xlsx`), `unicode61` for document text.

### 7. Vector adapter

`trantor-storage` exposes:

```rust
pub trait VectorStore: Send + Sync {
    fn upsert(&self, ns: NamespaceId, items: &[(SourceKey, &[f32])]) -> Result<()>;
    fn knn(&self, ns: NamespaceId, query: &[f32], k: usize, filter: &SearchFilter) -> Result<Vec<(SourceKey, f32)>>;
    fn delete_unreferenced(&self, ns: NamespaceId) -> Result<u64>;
    fn stats(&self, ns: NamespaceId) -> Result<VectorStats>;
}
```

**Implementation from Phase 3: `SqliteVecStore`**, using [`sqlite-vec`](https://github.com/asg017/sqlite-vec) `vec0` virtual tables (owner decision, 2026-12-06).

- **Version:** pin the latest stable release (v0.1.9 at the time of writing), which does exact (flat) KNN. Do not use the v0.1.10 alphas (DiskANN / rescore / IVF) until a stable release ships them; adopting ANN later is a separate addendum after benchmarks.
- **Linking:** use the `sqlite-vec` Rust crate, which compiles the C source with `cc` and is registered on every connection via `sqlite3_auto_extension` before rusqlite opens it. Statically linked into `trantor.exe`; no runtime DLL loading, and `load_extension` stays disabled. Requires an MSVC C toolchain in CI (already present on Windows runners). Record the sqlite-vec version in `trantor doctor`.
- **Layout:** one `vec0` table per vector namespace (`vec_ns_<id>`, dimension fixed per table), `distance_metric=cosine`, vectors stored as f32. `embeddings` keeps the metadata and its `id` is the `vec0` rowid. Inserts and deletes on `embeddings` and `vec_ns_*` happen in the same writer transaction.
- **Filtering (root, state, exclusions):** embeddings are content-keyed and can be shared by files in different roots, so root cannot be a `vec0` partition key. Search runs KNN with an over-fetch (`k × 4`, minimum 200), joins the candidates through `chunks → extraction_runs → files → roots`, applies the filters in SQL, and repeats with a larger `k` (up to a cap) if too few survive. Exclusion correctness therefore never depends on sqlite-vec; only recall under very restrictive filters does, and that is measured.
- **Cargo feature:** `vectors-sqlite-vec`, on by default in `trantor-desktop` and `trantor-cli`. With it off (or embeddings disabled) the core still builds and runs (SPEC §4); semantic search reports `Unavailable`.
- **Risks accepted:** pre-1.0 extension in the trust boundary of our DB; a C dependency in a Rust-first build; upgrades may change on-disk `vec0` format. Mitigation: pinned version, fuzz-tested upstream, and the vector index is rebuildable (re-embed from chunks) if a format change or corruption occurs.

**Fallback adapter:** a small `BlobVectorStore` (exact brute force over f32 BLOBs) is kept for tests and as the rollback target; it is not shipped by default. SQLite's `vec1` (IVF + product quantisation) is noted as a future ANN candidate to evaluate alongside sqlite-vec's DiskANN.

## Alternatives

- **UUID primary keys** (SPEC sketch): portable across devices but larger indexes and incompatible with FTS5 `content_rowid` without a mapping table. Rejected for now.
- **Plain SQLite BLOBs with our own brute-force scan as the default:** no C extension and fewer moving parts, but more custom code and we would end up adopting an ANN extension later anyway. Not chosen; kept as the test/rollback adapter.
- **Separate vector DB (LanceDB, Qdrant embedded, usearch file):** second storage engine, separate transactions and backup story; filters duplicated. Rejected for MVP; can sit behind `VectorStore` later.
- **Diesel / SQLx:** heavier; SQLx async adds little given a single writer thread. `rusqlite` keeps SQL explicit and reviewable.
- **Multiple writer connections:** SQLite serialises writers anyway; contention and `SQLITE_BUSY` handling get harder.

## Consequences

- Agent C owns all SQL. Other agents propose schema changes in PR/ADR text (AGENTS.md rule 6).
- SPEC §4.1 domain ID types change from `Uuid` to `i64` newtypes; Agent A records this in the contracts PR.
- Vector search is exact (sqlite-vec flat KNN) until a stable sqlite-vec ANN release is benchmarked and adopted.
- Windows CI must build C code (sqlite-vec) alongside bundled SQLite; licence of sqlite-vec (MIT OR Apache-2.0) recorded in the dependency audit.
- Phase 4–6 tables are deliberately left to later ADRs so we do not freeze guesses.

## Rollback

- Any schema mistake before v0.1 ships: edit the initial migration freely.
- After release: forward migrations only, or `rebuild_required` migration that rebuilds the index from source files while keeping roots, settings and baselines.
- Vector backend: switch `VectorStore` to `BlobVectorStore` (or another adapter), copy vectors out of `vec_ns_*` or re-embed from chunks, drop the `vec0` tables.

## Verification

- [ ] Migration test: fresh DB → head; every released fixture DB → head; FK check clean.
- [ ] Kill the process during a 100k-file scan batch; restart: no duplicate or lost `files` rows, expired leases requeue.
- [ ] Rename fixture: `files.id` unchanged, `file_locations` has history, zero new `extraction_runs` or `embeddings`.
- [ ] Exclusion fixture: after excluding a folder, filename, FTS and vector queries return nothing from it.
- [ ] Unplug simulation: root `offline`, zero rows changed in `files`.
- [ ] Filename search p95 ≤ 300 ms on 100k synthetic files; record hardware.
- [ ] sqlite-vec KNN p95 at 10k / 100k / 1M chunks recorded with hardware; ANN decision recorded in an addendum.
- [ ] Filtered KNN fixture: a query whose nearest neighbours are all in an excluded folder still returns k results from allowed roots (over-fetch loop works).
- [ ] Windows release build links sqlite-vec statically; `trantor doctor` reports its version; `load_extension` is disabled.

## Addendum: Phase 1 implementation notes (2026-12-06)

Migration `0002_core_index` implements the Phase 1 subset: `schema_migrations`,
`roots`, `files`, `file_locations`, `files_name_fts` and `job_queue`.
`dirs`, `change_events`, content, vector and integrity tables are left to the
phases that use them. Differences from the logical schema above, all before
v0.1 so the initial migration could still change:

- **`roots.state`** uses the `RootState` contract values
  (`not_scanned, scanning, paused, idle, offline, inaccessible`) rather than
  `active/…/forgotten`. Forgetting a root deletes its row (cascading to files,
  history and jobs), so no `forgotten` state is stored. `roots` also stores
  `display_name`.
- **`files`** adds search keys `rel_key`/`name_key` (NFC, always
  case-folded) next to the identity key `path_key` (case-folded on Windows
  only, so case-sensitive filesystems never collide). It stores
  `extract_status`/`extract_detail`/`extractor_version` so every file has a
  durable extractor status (`ExtractorStatus`) before Phase 2's
  `extraction_runs` exists. `parent_dir_id` waits for `dirs`.
- **`files_name_fts`** indexes only `rel_key` (it contains the name), as
  external content over `files`, trigram tokenizer. Terms shorter than three
  characters are matched with `instr` on `rel_key`; all terms are checked
  exactly with `instr`, so FTS is only a pre-filter.
- **`job_queue`** adds `kind_json` (the serialized `JobKind`), nullable
  `root_id`/`file_id` foreign keys so jobs are removed with their target,
  `rerun` (a running job re-enqueued runs again after it completes) and
  `last_error_json`.
- Times are `INTEGER` Unix milliseconds; file times `INTEGER` nanoseconds.
- **Writer:** one write connection behind a mutex; each repository call is one
  `BEGIN IMMEDIATE` transaction (a discovery batch is one transaction). The
  dedicated writer thread with a bounded `WriteCommand` channel and 500-row /
  250 ms group commits is deferred until profiling shows per-call
  transactions are a bottleneck; it can be added behind the same repository
  API. Readers: a pool of `query_only` connections (default 4).
- **Missing marking** (`complete_scan`) only touches `present`/`unreadable`
  rows: excluded rows stay excluded even though the walker no longer visits
  them.
- **Rename detection** during a scan: a new path whose `(volume_serial,
  file_ref)` matches a row in the same root that has not been seen in the
  current generation updates that row in place and appends to
  `file_locations`. A second hard link seen in the same generation gets its
  own row (ADR-0007 §4). Matching by `content_hash` + size waits for hashing.

Verification status: migration fresh→head and v1→head tests, FK and FTS
integrity checks, interrupted-scan resume, rename, unplug and
excluded-file fixtures pass (`cargo test -p trantor-storage`). Filename
search on 100k synthetic files: p50 35 ms, p95 93 ms (release build,
4-vCPU Xeon 2.1 GHz cloud VM, Linux; `tests/perf.rs`, ignored by default).
