# Trantor — Phased Delivery Plan

The phases are **capability gates**, not promised completion dates. Each gate should produce a usable, demonstrable GitHub artifact. `SPEC.md` is authoritative on requirements and exit conditions.

## Phase 0 — Skeleton and contracts
- Workspace, crate stubs, compile-ready DTOs, traits, error taxonomy.
- Windows CI, formatting/clippy/test workflow, sample fixtures, CLI `doctor`.
- SQLite migration skeleton and `trantor-desktop` starts with mock data.
- **Demo:** run unit tests; launch native window; CLI prints version.

## Phase 1 — Useful local file finder (`v0.1`)
- Root selection and exclusions; resumable scanner; durable metadata.
- Filename/path search in native GUI and CLI, local results open/reveal.
- Index coverage/errors panel; pause/resume; restart persistence.
- **Demo:** add a selected folder, interrupt/restart scan, search renamed file.

## Phase 2 — Document contents and history (`v0.2`)
- Safe text/PDF/Office extraction with provenance, FTS5, events and reconciliation.
- File timeline; root offline handling, bad-file resilience.
- **Demo:** search a sentence from a PDF and a slide; unplug drive without purge.

## Phase 3 — Local semantic retrieval (`v0.3`)
- Model registry, ONNX inference, vector adapter, hybrid search.
- Offline natural language search and relevant excerpt previews.
- **Demo:** locate a document without recalling its exact vocabulary.

## Phase 4 — Integrity (`v0.4`)
- Opt-in protected roots, SHA-256 baseline and verification events.
- Alerts and inspection view with clear confidence/caveats.
- **Demo:** modify protected file, verify hash mismatch and history.

## Phase 5 — Basic visual search (`v0.5`)
- Image thumbnail pipeline, hashes, perceptual hash and visual embeddings.
- Same/near-same/similar matching modes and clear labels.
- **Demo:** find recompressed/resized copies of a sample image.

## Phase 6 — Visual containment (`v0.5+` or later)
- Crop/region matching with verification and parent PDF/PPTX media mapping.
- **Demo:** upload/select crop and discover its appearance within another photo and slide.

## Phase 7 — LLM explanations (`v0.6`)
- External/on-prem/local provider profile, consent, local retrieval evidence packet.
- Cited answers, no unrestricted filesystem access to model.
- **Demo:** explain finding with citations while proving search works with model disabled.

## Phase 8 — Release hardening (`v1.0`)
- Public code and GitHub Releases; portable EXE ZIP, optional installer.
- Automated tests and benchmarks, permissions/privacy validation, license audit and SBOM.
- **Demo:** install/run on a clean user-profile machine, scan and search without internet.

## Parallelization recommendation

- **Stream 1 (foundational):** Agent A types and contracts; Agent C persistence.
- **Stream 2 (input):** Agent B filesystem; Agent D extractors.
- **Stream 3 (experience):** Agent H GUI with mocks; Agent J CI/test fixtures.
- **After contracts land:** Agent E search and embeddings; Agent F integrity; Agent G vision.
- **After search hits stabilize:** Agent I LLM.

**Do not** start all agents making their own database schema. Contracts and migration ownership come first.

## First sprint suggested issues

1. Workspace initialization and crate graph.
2. Root policy DTO/exclusion policy tests.
3. SQLite schema migration v1 and `files` repository.
4. Resumable metadata enumerator and cancellation.
5. Native search UI with mocked results.
6. CLI `roots add`, `scan`, `search`, `doctor` command placeholders.
7. Windows x64 build and fixture smoke test.
8. Architecture decision record template, privacy policy draft.

## Decision checkpoints

At each phase, ask: does it remain offline useful? Are all missing/failed files visible? Can the feature be disabled without breaking other crates? Are error cases covered? Did resource use remain bounded? Can a fresh contributor rebuild the same tagged source into a working binary?
