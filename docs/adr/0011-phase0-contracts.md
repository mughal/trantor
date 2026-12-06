# ADR-0011: Phase 0 public contracts and crate boundaries

- **Status:** Accepted (2026-12-06)
- **Owner:** Workstream A (contracts & integration)
- **Date:** 2026-12-06

## Context

`AGENTS.md` requires a shared integration spine before workstreams run in
parallel: compile-ready domain types, port traits, a migration owner, a CLI
skeleton and Windows CI. Without it, parallel agents would define incompatible
types independently.

## Decision

1. **Workspace layout** follows `SPEC.md` §4: twelve crates under `crates/`.
   `trantor-jobs` from the §3 diagram is not a separate crate yet; job DTOs live
   in `trantor-domain::job` and the queue will live in `trantor-storage`.
2. **`trantor-domain` owns all shared contracts** and depends on no Trantor crate:
   - Typed IDs: `RootId`, `FileId`, `ChunkId`, `JobId` wrap the SQLite row id
     (`i64`) per ADR-0002 §4 (changed in contract v2, Phase 1); `EventId` stays
     a UUID because events are created before persistence.
   - Roots: `ScanRoot`, `RootPolicy` (defaults per ADR-0007: symlinks recorded
     not followed, hidden files included, network roots opt-in, common cache and
     secret directories excluded), `RootState`.
   - Files: `FileRecord`, `FileState`, `IndexStage`, `ExtractorStatus`,
     `HashState`, `FileIdentity`.
   - Content: `ChunkRecord`, `Provenance`.
   - Search: `SearchRequest` (validated: non-empty query, `1..=500` limit),
     `SearchFilters`, `SearchMode`, `SearchHit`, `MatchKind`, `SearchPage`
     (with `mode_used` and `index_incomplete` so results never overclaim).
   - Jobs: `JobKind` with a stable `dedupe_key()`, `JobStatus`, `JobRecord`.
   - Events: versioned `EventEnvelope` wrapping `DomainEvent`, with
     `EventSource` and `VerificationLevel` separating *observed* from
     *verified* changes.
   - Errors: one `TrantorError { kind: ErrorKind, message }`. `ErrorKind` is
     `#[non_exhaustive]`, maps from `std::io::Error`, and defines retryability.
   - `CancelToken` for cooperative cancellation.
   - Port traits (`ports`): `FileEnumerator`, `ChangeSource`, `DiscoverySink`,
     `EventSink`, `ContentExtractor`, `Embedder`, `SearchRepository`; from
     contract v2 also `RootRepository`, `FileRepository` and `JobQueue`
     (implemented by `trantor-storage`), with `DiscoverySink` taking
     `DiscoveredFile` (storage assigns `FileId`).
3. **Ports return `TrantorResult<T>`, not `anyhow::Result`**, so the UI and
   scheduler can act on `ErrorKind` (status label, retry, offline handling).
   Ports are synchronous and take a `CancelToken`; async can be added per port
   where cancellation of I/O demands it.
4. **Serialization contract:** DTOs derive serde with `snake_case` enums and
   RFC 3339 timestamps. Frozen JSON fixtures in `tests/fixtures/contracts/` are
   round-tripped by `crates/trantor-domain/tests/contract_fixtures.rs`. A
   breaking change must update fixtures and bump `CONTRACT_VERSION`.
5. **Schema ownership:** only `trantor-storage` defines SQL. Migrations are
   embedded, numbered, forward-only, applied one transaction each, tracked by
   `PRAGMA user_version`. A database newer than the binary is refused, never
   downgraded. Migration `0001_placeholder` creates only `schema_info` and
   `settings`; real tables are designed in ADR-0002.
6. **App command API:** `trantor-app::AppCommands` is the only surface the GUI
   and CLI use. `MockApp` implements it over synthetic data and always reports
   `mode_used = Filename` and `index_incomplete = true`.
7. **Capability flags:** `trantor-app` features `semantic`, `integrity`,
   `vision`, `llm` (default on, all stubs today). The core builds with
   `--no-default-features`; the GUI builds headless without the `gui` feature.
   Each feature crate exports a `STATUS: CrateStatus` that `doctor` prints, so
   stubs are never presented as working features.
8. **GUI:** `egui/eframe 0.38` with the `glow` renderer and AccessKit enabled.
   View logic is in `trantor_desktop::state` (testable headless); rendering is
   in the binary only. ADR-0001 still owns the final GUI decision.
9. **MSRV:** Rust 1.95 (required by eframe 0.38), checked in CI.
10. `CompletionProvider` (LLM) is intentionally **not** defined yet; it belongs
    to workstream I after search hits stabilize.

## Alternatives considered

- `anyhow` in ports (spec sketch): rejected; callers need typed error kinds.
- Async-first ports: rejected for Phase 0; most work is CPU/blocking file I/O
  on worker threads, and async everywhere is discouraged by the spec.
- `refinery`/`sqlx` migrations: unnecessary weight for a small forward-only
  runner; can be revisited by the storage owner.
- `wgpu` renderer: heavier build and larger binary; `glow` is sufficient now.

## Consequences

- Workstreams B, C, D and H can start against these types immediately.
- Any DTO change touches fixtures and all consumers; this is intentional.
- `trantor-storage` must keep `0001_placeholder` unchanged after merge.

## Rollback

Phase 0 has no persisted user data beyond an empty schema; reverting the PR or
deleting `%LOCALAPPDATA%\Trantor\data` fully rolls back.

## Verification

`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
`cargo test --workspace`, and the Windows CI workflow (`.github/workflows/ci.yml`).

## Addendum: contract v2 (Phase 1 storage, 2026-12-06)

- `RootId`, `FileId`, `ChunkId`, `JobId` are `i64` newtypes (ADR-0002 §4
  made this decision; this records it in the contract). IDs are assigned by
  the database, so `ScanRoot::new(path)` is replaced by `NewRoot::new(path)`
  (persisted with `RootRepository::add_root`) and `ScanRoot::from_new`.
- `ScanRoot` gains `kind: RootKind`; `NewRoot` carries `VolumeInfo`
  (ADR-0007 §1, §6).
- `DiscoverySink::accept_batch` takes `Vec<DiscoveredFile>`: what the walker
  knows (path, relative path, identity, size, times, state, skip reason).
  Storage resolves it to a `FileRecord`, including rename detection.
- `JobRecord` gains `checkpoint` so a re-leased job can resume. `JobCounts`
  added.
- New ports `RootRepository`, `FileRepository`, `JobQueue` and DTOs
  `ScanSession`, `UpsertOutcome`, `PathChange`, `Coverage`.
- `CONTRACT_VERSION` = 2; JSON fixtures updated (IDs are JSON numbers).
