# ADR 0002: SQLite schema, transaction pattern and vector adapter

- **Status:** Proposed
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

## Decision (proposed)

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
           source_hash BLOB,   -- text_hash of the chunk or SHA-256 of image region
           vector BLOB)        -- little-endian f32 × dimension
  UNIQUE(namespace_id, source_kind, source_hash)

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

**Default implementation for Phase 3: `BlobVectorStore`**, vectors as f32 BLOBs in the plain `embeddings` table, exact brute-force cosine (vectors pre-normalised, so dot product) with SIMD via a portable crate, streaming rows from the read pool, filter applied by SQL join before scoring. No SQLite extension to load or ship.

Rough cost at 384 dimensions: 100k chunks ≈ 150 MB of vectors read per query from page cache; well within the 1.5 s semantic target on a modern laptop, to be measured. At 1M chunks a full scan is likely too slow, which is the trigger to add an ANN adapter.

**Optional adapters behind cargo features, evaluated at Phase 3 benchmark:**

- `sqlite-vec` (`vec0` virtual table). Stable v0.1.9 is flat/exact search; ANN (DiskANN, rescore) is only in v0.1.10 alphas as of this ADR. Re-check before choosing.
- SQLite's `vec1` extension (IVF + product quantisation, v0.8). Check licence and Windows build (AVX2 vs multi-arch target).

Switching adapters is a rebuild of the vector index from `embeddings` or from re-embedding; no other table changes.

## Alternatives

- **UUID primary keys** (SPEC sketch): portable across devices but larger indexes and incompatible with FTS5 `content_rowid` without a mapping table. Rejected for now.
- **`sqlite-vec` as the default from day one:** less code, but pre-1.0, ANN still alpha, adds a C extension to the Windows build and makes root filtering depend on its metadata/partition support. Kept as an optional adapter.
- **Separate vector DB (LanceDB, Qdrant embedded, usearch file):** second storage engine, separate transactions and backup story; filters duplicated. Rejected for MVP; can sit behind `VectorStore` later.
- **Diesel / SQLx:** heavier; SQLx async adds little given a single writer thread. `rusqlite` keeps SQL explicit and reviewable.
- **Multiple writer connections:** SQLite serialises writers anyway; contention and `SQLITE_BUSY` handling get harder.

## Consequences

- Agent C owns all SQL. Other agents propose schema changes in PR/ADR text (AGENTS.md rule 6).
- SPEC §4.1 domain ID types change from `Uuid` to `i64` newtypes; Agent A records this in the contracts PR.
- Vector search is exact (good recall, simple tests) until data shows it is too slow.
- Phase 4–6 tables are deliberately left to later ADRs so we do not freeze guesses.

## Rollback

- Any schema mistake before v0.1 ships: edit the initial migration freely.
- After release: forward migrations only, or `rebuild_required` migration that rebuilds the index from source files while keeping roots, settings and baselines.
- Vector backend: switch `VectorStore` implementation and rebuild the vector index.

## Verification

- [ ] Migration test: fresh DB → head; every released fixture DB → head; FK check clean.
- [ ] Kill the process during a 100k-file scan batch; restart: no duplicate or lost `files` rows, expired leases requeue.
- [ ] Rename fixture: `files.id` unchanged, `file_locations` has history, zero new `extraction_runs` or `embeddings`.
- [ ] Exclusion fixture: after excluding a folder, filename, FTS and vector queries return nothing from it.
- [ ] Unplug simulation: root `offline`, zero rows changed in `files`.
- [ ] Filename search p95 ≤ 300 ms on 100k synthetic files; record hardware.
- [ ] `BlobVectorStore` kNN p95 at 10k / 100k / 1M chunks recorded; ANN adapter decision recorded in an addendum.
