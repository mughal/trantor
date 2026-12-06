# Trantor — Product and Engineering Specification

**Status:** Development baseline / proposal  
**Version:** 1.0.0-draft  
**Date:** 2026-12-06  
**License goal:** Open source, permissive licensing subject to dependency audit  
**Primary platform:** Windows 11 x64; Windows 10 x64 best-effort, subject to support policy  
**Primary implementation:** Rust, native binaries, offline-first  
**Repository:** `trantor` (proposed; user creates remote)

> **Mission:** Everything a user is authorized to access on their own computer should be discoverable, with transparent coverage, continuous change tracking, and optional AI answers. The application must remain useful without an LLM or a network connection.

## 0. Decisions and non-goals

**Fixed decisions**

1. **Rust-first:** application runtime, scanner, storage, query engine, GUI, and packaging are Rust. Native GUI: `egui/eframe` as starting assumption; validate accessibility, UI quality, packaging before locking it in. No required Electron/browser server.
2. **Local by default:** enumerate files, parse documents, generate embeddings, store vectors, perform search, image matching, hash integrity records, and produce previews locally.
3. **Optional full LLM:** can call an OpenAI-compatible endpoint (e.g. on-prem vLLM) or an optional local provider for explanations. The LLM NEVER scans local disk, receives direct filesystem capabilities, or becomes a dependency of ordinary search.
4. **Source and binaries:** publish source, reproducible build instructions, and signed/checksummed release artifacts to GitHub Releases when available.
5. **Modularity and staged delivery:** every module has explicit contracts; unfinished modules may be disabled without breaking the core.
6. **Least privilege:** default to indexing only paths the signed-in user selects or explicitly approves. Do not require administrator rights for normal operation.
7. **Privacy first:** files and local index remain on device unless the user explicitly enables a model endpoint and approves the relevant disclosure policy.

**Not in MVP:** internet-wide reverse image search, cloud-sync, automatic file deletion, antivirus/EDR claims, guaranteed forensic tamper evidence, face identity recognition, general-purpose autonomous agents, full disk backup/version restoration, enterprise multi-user administration, cross-device sync, every proprietary file format, perfect semantic search.

**Terminology:** a deterministic background scanner or workflow is **not** called an AI agent. Independent coding agents are used only for development workstreams. Runtime AI assistance is explicitly optional.

## 1. Use cases and user journeys

| ID | User request | Required behavior | Phase |
|---|---|---|---|
| UC-01 | "Find `budget_final2.xlsx`" | Filename/path lookup with correct folder and open/reveal | 1 |
| UC-02 | "Find files mentioning SCADA pressure telemetry" | Full-text content matches and excerpts | 2 |
| UC-03 | "Find that spreadsheet about database licensing I worked on last year" | Metadata filters + semantic retrieval | 3 |
| UC-04 | "What changed under this folder yesterday?" | Metadata change timeline, clearly scoped to recorded history | 2 |
| UC-05 | "Alert if this approved template changes" | Baseline/hash change monitoring | 4 |
| UC-06 | "Show exact copies of this photo" | Byte hashes, then perceptual near-duplicates | 5 |
| UC-07 | "Find photos containing this cropped picture" | Candidate generation + verified crop/local feature matches | 6 |
| UC-08 | "Where does this diagram appear in my PDF or PowerPoint?" | Embedded-image extraction and parent-document location | 6 |
| UC-09 | "Explain the migration recommendation in these files" | Local retrieval -> explicit permission gate -> LLM answer with evidence | 7 |
| UC-10 | "How complete is your index?" | Dashboard: queued, indexed, skipped, failed, stale, inaccessible | 1 |

User can use keyboard, select directories, pause/resume indexing, exclude folders, delete index, open a file, reveal it in Explorer, and request a rescan without an LLM.

## 2. Product behavior and semantics

### 2.1 Discovery

- Index selected roots recursively; support explicit excludes, glob patterns, extension policies, max content size, hidden/system-file policy, symlink/reparse-point policy.
- Add filename/path and metadata records for every *enumerated eligible file*, even if parsing/embedding is impossible. Record reasons for skipped/unreadable files rather than silently dropping them.
- Standard metadata: normalized path, display path, path bytes/UTF-16 representation as applicable, stable file ID where supported, volume ID, timestamps, logical size, file type, scan generation, extractor status, content hash state.
- Search filename/path instantly; content search progressively improves as backlog completes.
- Mark removed/disconnected files distinctly rather than incorrectly showing them as live.
- Default exclusion candidates: application cache, temp, browser cache, package managers/build output, secrets/credential stores, OS directories; require explicit opt-in for sensitive roots. Never silently index every user folder.
- Avoid scanning network drives by default. If enabled, throttle and reconcile differently; filesystem notification guarantees may not apply.

### 2.2 History and integrity

- Distinguish *observed events* (watcher notifications) from *verified changes* (stat/hash) and *historical snapshots* (not included by default).
- Keep configurable metadata/tombstone history. Do not promise prior file content recovery unless content versioning is separately enabled.
- Integrity baseline is opt-in per protected root/file, not identical to ordinary indexing.
- SHA-256 hash content incrementally with low priority and configurable resource budgets. Record before/after hash when available, timestamp, source, verification confidence, and baseline version.
- Local administrator or malware may tamper with the SQLite database. Do not claim robust tamperproof audit without off-device anchoring, OS protections, or signed append-only records.

### 2.3 Visual retrieval

Search modes must be visibly distinct:

1. **Identical file:** byte-for-byte SHA-256 match.
2. **Near-identical image:** perceptual-hash similarity (e.g. rotation/crop limitations declared).
3. **Similar scene:** image vector similarity; explicitly not proof of same image.
4. **Contained region / crop:** local-feature, region, or image-matching verification; show confidence and optionally bounding box. False positives must be handled.

Support image paths first; later extract embedded images from PDF/DOCX/PPTX and link child image back to parent document/page/slide. Thumbnails are stored locally with bounded cache size. Avoid automatic biometric identification.

### 2.4 Ask AI

- Search and rerank locally, assemble a **minimal** evidence packet from user-authorized index entries.
- Always show endpoint category (local/on-prem/external), model name if known, and a content-sharing indicator. First-use and policy-change consent required.
- Restrict evidence by allowed roots, sensitivity labels/exclusions, and maximum excerpt/file size. If no relevant evidence, answer that retrieval was insufficient.
- Require grounded citations: `file_id`, path or display reference, page/slide/chunk offsets where supported; GUI resolves citations to local results. LLM outputs are untrusted text, never commands.
- No remote embeddings or whole-document upload by default. Allow optional explicit advanced settings later, off by default.
- Prompt-injection in local files cannot authorize network access, file modifications, extra tool calls, or bypass privacy policy.

## 3. Reference architecture

```text
                           +-------------------------+
                           |  trantor-desktop (egui) |
                           | Search / Timeline / UI  |
                           +------------+------------+
                                        |
                              typed application API
                                        |
+---------------+    +------------------v--------------------+    +---------------+
| trantor-cli   +--->|  trantor-app (orchestrator / commands)|<---+ app settings  |
+---------------+    +----+---------+-------+--------+-------+    +---------------+
                          |         |       |        |
               +----------v+  +----v----+  |  +-----v---------+
               | trantor-fs|  | extract |  |  | trantor-vision|
               | scan/watch|  | formats |  |  | images/crops  |
               +-----+-----+  +----+----+  |  +-------+-------+
                     |             |       |          |
               +-----v-------------v-------v----------v-----+
               | trantor-jobs + trantor-storage (SQLite)    |
               | FTS5 / vector adapter / metadata / events  |
               +-----+-------------+------------------------+
                     |             |
             +-------v----+   +----v--------------+
             | embeddings |   | trantor-integrity |
             | ONNX local |   | hashes / baselines|
             +------------+   +-------------------+
                                        
              local search results ---> trantor-llm adapter
                                    (optional endpoint only)
```

Use single desktop executable for initial distribution, with core functionality surfaced via an optional CLI binary. The GUI and CLI use the same Rust libraries. Avoid a long-running privileged Windows service in early phases. Background tasks run in the current user session. Service/tray architecture can be a later decision after measurements; if introduced, use a versioned authenticated local IPC contract.

## 4. Rust workspace / module boundaries

```
trantor/
├── Cargo.toml                  # workspace; rust-version pinned
├── Cargo.lock                  # committed for application workspace
├── LICENSE / NOTICE / README.md / SPEC.md / AGENTS.md / ROADMAP.md
├── crates/
│   ├── trantor-domain/        # shared IDs, config schemas, errors, events
│   ├── trantor-app/           # use-case orchestration, scheduling, resource budgets
│   ├── trantor-fs/            # enumerators, directory watches, USN optional backend
│   ├── trantor-storage/       # SQLite, migrations, FTS5, vector adapters
│   ├── trantor-extract/       # format plugins and chunk extraction
│   ├── trantor-embed/         # local embedding models and model registry
│   ├── trantor-search/        # query parser, hybrid ranker, filters
│   ├── trantor-integrity/     # hashing, baseline/policy/verification
│   ├── trantor-vision/        # pHash, image embeddings, crop verifier
│   ├── trantor-llm/           # optional OpenAI-compatible completion adapter
│   ├── trantor-desktop/       # Rust GUI binary
│   └── trantor-cli/           # Rust CLI binary, diagnostics, fixtures
├── tests/
│   ├── fixtures/              # synthetic docs/images, no private files
│   └── integration/           # end-to-end black box scenarios
├── docs/                      # ADRs, privacy, index schema, test plan
├── packaging/                 # icons, version manifests, installer setup
└── .github/workflows/         # lint, test, security, build, release
```

**Boundary rules**

- `domain` depends on no application crates. `storage` implements repositories from `domain` or `app` ports; `search` depends on abstract `SearchRepository`, not GUI.
- `fs`, `extract`, `embed`, `vision`, `integrity`, `llm` each expose task-specific interfaces and do not directly update UI state.
- All persistence passes through `storage` transactions and migrations; no independently constructed database schema in feature crates.
- Core must compile and run with `--no-default-features` / embeddings disabled, where practical.
- AI, vision, OCR, and USN are capability flags; unsupported functionality produces meaningful states rather than panic.
- Dependency cycles prohibited. Put protocol/event DTOs in `domain`; no giant "utils" crate.

### 4.1 Initial Rust interfaces (conceptual, adapt during implementation)

```rust
pub struct RootId(pub uuid::Uuid);
pub struct FileId(pub uuid::Uuid);
pub enum FileState { Present, Missing, Offline, Excluded, Unreadable }
pub enum IndexStage { Discovered, Metadata, Extracted, Embedded, Complete, Failed }

pub trait FileEnumerator: Send + Sync {
    fn walk(&self, root: &ScanRoot, sink: &dyn DiscoverySink) -> anyhow::Result<ScanSummary>;
}
pub trait ChangeSource: Send + Sync {
    fn start(&self, root: &ScanRoot, sink: &dyn ChangeSink) -> anyhow::Result<()>;
}
pub trait ContentExtractor: Send + Sync {
    fn supports(&self, input: &FileDescriptor) -> bool;
    fn extract(&self, input: &FileDescriptor) -> anyhow::Result<ExtractedDocument>;
}
pub trait Embedder: Send + Sync {
    fn model_id(&self) -> &str;
    fn dimension(&self) -> usize;
    fn embed_batch(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>>;
}
pub trait SearchRepository: Send + Sync {
    fn find(&self, query: &SearchRequest) -> anyhow::Result<SearchPage>;
}
pub trait CompletionProvider: Send + Sync {
    fn generate(&self, request: &GroundedAnswerRequest) -> anyhow::Result<GroundedAnswer>;
}
```

These signatures are design examples, **not** finalized compile-ready APIs. Agent implementing the integration skeleton should lock DTOs and provide contract tests before parallel agents build against them. Prefer async APIs where I/O cancellation or long-lived tasks demand it; don't use `async` universally.

## 5. Data model and storage

**Default:** one per-user SQLite DB under OS application-data directory (e.g. `%LOCALAPPDATA%/Trantor/data/trantor.sqlite3`); WAL mode, transactional migrations, foreign keys, `busy_timeout`, single writer / bounded read pool. Index and caches are disposable/rebuildable; users' source files must never be modified by indexing.

**Minimum logical tables** (exact SQL designed in ADR-002):

| Table | Key fields / purpose |
|---|---|
| `roots` | root ID, path, include/exclude policy, state, last scan checkpoint |
| `files` | file ID, stable volume/file identity, path, size, mtime, state, last seen scan, extractor status |
| `file_locations` | path history / rename handling where identities available |
| `chunks` | chunk ID, file ID, extraction version, ordinal, text, offsets/page/slide provenance |
| `fts_chunks` | FTS5 external content or content table; migration-managed |
| `embeddings` | vector key, source key, model_id, dimension, text/image modality, version |
| `job_queue` | id, job kind, dedupe key, priority, attempts, lease, checkpoint, status |
| `change_events` | event ID, file ID, time, source, observed/verified type, confidence |
| `integrity_baselines` | protected file/root, policy version, SHA-256, verified_at |
| `integrity_verifications` | hash result / baseline comparison / alert status |
| `image_assets` | image ID, parent file ID, page/slide, dimensions, pHash, cache key |
| `image_matches` | optional cached verified match and bounding box |
| `settings` | schema-versioned app settings, no API credentials in plaintext |
| `model_registry` | model ID/version, checksum, modality, dimension, local location |

**Critical invariants:**

- Every entry has a durable status: discovered, indexed, skipped with reason, failed with reason, or queued.
- Embeddings are keyed to **content hash + extraction/chunk version + model ID**. When model/dimension changes, use separate vector namespace, re-embed incrementally, do not compare incompatible spaces.
- Rename path without content change should not trigger re-embedding when stable identity/content hash proves equivalence.
- Deduplicate jobs by stable identity+stage+version; at-least-once processing with idempotent writes.
- Set migrations with rollback/backup strategy; test upgrade from every supported schema version.
- Foreign-key and corruption checks on startup; allow repair/rebuild with explicit user consent.

**Vector approach:** start with SQLite and a `VectorStore` trait. Assess `sqlite-vec` integration and brute-force/ANN behavior at realistic scale before locking in; verify availability, licensing, dimensions, Windows packaging and performance. FTS5 remains independent of vector search.

## 6. Index lifecycle and scheduler

### 6.1 Backlog algorithm

1. User approves one or more scan roots and exclusions.
2. Enumerator emits metadata entries in bounded batches; persist immediately.
3. Enqueue prioritized metadata -> extraction -> chunking -> embedding jobs.
4. Process jobs with resource limits, file size limits, retries/backoff, and cancellation tokens.
5. Report coverage and per-stage progress; don't claim 100% while unreadable/unknown files remain.
6. Store root scan generation; mark absent files missing **only when the scan completed successfully**. If a volume is offline, mark root offline rather than deleting records.
7. Reconcile missed notifications periodically and on resume; preserve progress across reboot.

### 6.2 Real-time updates

- First implementation: `notify`-style native directory watcher; debounce bursts, confirm changes by `stat`/hash, reconcile missed/overflow events.
- Windows optimized backend later: NTFS USN Journal using a dedicated adapter with capability detection; USN access/retention/security assumptions must be verified on target Windows editions and privilege levels. Never rely on USN alone.
- Handle rename chains, atomic-save temporary files, hardlinks, reparse loops, Unicode/case-insensitive paths, daylight-saving/timezone conversion, files locked during writing, network/offline roots.
- Coalesce repeated changes by stable file identity with generation counters, and verify file stabilized before expensive extraction.

### 6.3 Resource policy

Defaults are **targets pending benchmark**, not claims:

- Low-priority background worker pool, user-configurable CPU threads and indexing hours.
- Process in bounded queues; no unbounded in-memory paths or image tensors.
- Pause intensive extract/embedding/hashing on battery saver or elevated I/O; always honor manual pause.
- Target search p95 <= 300 ms for filename/FTS on 100k synthetic files under specified hardware; semantic query p95 <= 1.5s when model loaded on benchmark machine. Define exact reference hardware before acceptance.
- Measure app idle memory, CPU and battery impact; record metrics transparently. No universal 0% overhead claims.

## 7. Content extraction subsystem

**Strategy:** extractor registry: feature-gated handlers selected by MIME/magic bytes (not extension alone). Extractors return text plus provenance, warnings, and status.

**Phased formats**

- P1: filenames, metadata, plain text, Markdown, JSON, CSV, logs.
- P2: PDF text layer, DOCX, PPTX, XLSX, HTML; include page/slide/sheet anchors where possible. Do not execute Office macros.
- P3: scanned PDF OCR behind explicit opt-in + language model packages; images as separate visual artifacts. OCR is not required for first usable release.
- Later: PST/email, archives, EPUB, source-code language plugins, exotic proprietary formats.

Security: parsers run under resource/time/memory limits where possible; consider subprocess isolation for untrusted PDF/Office/image decoders. ZIP bombs, oversized pages, malformed inputs and encrypted documents produce explicit failures. Never execute embedded scripts. Extraction can be retried after parser updates.

Chunking: deterministic and source-aware; maintain byte/character offsets, page/slide/sheet provenance, chunker version; cap chunk sizes, overlap where appropriate, protect against duplicate snippets.

## 8. Search and ranking subsystem

**Query modes:** quick filename, keyword/full text, semantic, hybrid (default when vectors ready), filtered history, duplicate/image, optional Ask AI.

- Normalize UTF-8, Unicode, locale considerations; support Windows path matching, extensions, file types, root filters, date ranges, size, modified/extracted status.
- Hybrid results: fuse FTS5 and vector ranks (e.g. reciprocal rank fusion), apply explicit metadata filters and exact filename boosts; benchmark, do not hardcode opaque relevance weights.
- Display explainable evidence: file title, path, modified time, matching text excerpt, source page/slide and match type.
- Strong lexical priority for precise IDs, filenames, IPs, filenames with punctuation, account numbers. Avoid embeddings-only retrieval for codes.
- Deterministic stable pagination, duplicate suppression, cancelable queries, no network required.
- Golden query evaluation set from synthetic fixture corpus with expected top-k matches. Measure recall@k, MRR, latency, indexed coverage.

## 9. Image indexing and reverse-image search

**Phase 5:** hash original image bytes; decode defensively; normalize orientation; create small thumbnails and perceptual hashes; image embedding via *local* model (candidate: CLIP/SigLIP model exported to ONNX). Support JPEG/PNG/WebP first; HEIC subject to codec/licensing/packaging. Index EXIF selectively; default strip location from UI/LLM evidence unless explicitly relevant.

**Phase 6:** region/crop matching pipeline: (1) find candidates with pHash, visual vector retrieval, and/or downscaled tiled vectors; (2) verify with local feature correspondences, geometric consistency and threshold; (3) return verified matches with candidate confidence and optional bounding region. Crops, rotations, overlays, screenshots and different aspect ratios require a test matrix. A similarity score is NOT proof of containment.

Extract media from PDF/DOCX/PPTX through the extract subsystem, record parent-child relation and exact page/slide. Some diagrams are vector drawings rather than embedded images; rasterization is a later optional feature.

## 10. Integrity engine

- Distinct from search index; protected roots opt-in. User defines watch rules: verify on modification, daily/weekly verification, size threshold, ignored paths and whether to alert.
- Persist baseline hash SHA-256 and verification history. Hash file in chunks, confirm stable metadata before/after hashing, retry if changed during read.
- Classify events: created/changed/deleted/renamed/offline/unverifiable; verification levels: metadata-only, hash-confirmed, gap/reconcile.
- Deduplicate alerts; display root, path, old/new hash (if known), timestamp, watcher source, recommended action. No automatic quarantine/deletion.
- Optional signed append-only audit exports and remote anchoring are later enterprise features, not MVP.

## 11. Optional LLM connector

- `CompletionProvider` adapter for OpenAI-compatible Chat Completions (or explicit provider-specific adapter), TLS verification, timeout, bounded context, backoff, cancellation; credentials from OS credential vault, never config/SQLite plaintext.
- Endpoint profile: display name, URL, model, external/on-prem/local classification, max tokens, consent policy. No provider is pre-enabled.
- The desktop performs retrieval, safe snippet selection and citations. LLM receives only `source_ref`, excerpt, minimal metadata and user question as allowed.
- LLM must not receive unrestricted path list or file content simply to answer a general question. Provide per-request indicator and optional evidence preview; support "search locally only" mode.
- Answers reference numbered local excerpts. Validate citations against actual sent evidence; reject/annotate hallucinated references. Never make unsupported assertions that all results were found.
- Logs must redact keys, content snippets, paths where possible; opt-in diagnostics exclude document text by default.

## 12. Desktop UX / accessibility

**Views:** Home search, results, file inspector/preview, watched roots, indexing health, visual search, change timeline, integrity alerts, AI panel, settings/privacy, diagnostics.

**Search result actions:** open file with default OS application; reveal in Explorer; copy path; preview permitted text; find duplicates; show file history; visually compare where supported. Never modify file on open/preview.

**Key interactions:** Ctrl+K/Ctrl+F search focus, Esc cancel, Enter open selected, filter chips, keyboard selection. High contrast, scaling and accessible descriptions should be tested using Windows tools; verify egui suitability before release. Provide indexing/trust status plainly: `Not scanned`, `In progress`, `Indexed`, `Unsupported`, `Failed`, `Offline`, `Excluded`.

**UI safety:** no silent access outside included roots; explain whether LLM provider is enabled; no AI feature can be mistaken for local-only processing when sending snippets externally.

## 13. Security, privacy and threat model

**Threats:** malicious files/parser exploits, symlink escapes, ACL bypass, prompt injection, secrets indexed unintentionally, endpoint exfiltration, malicious dependencies, compromised release pipeline, corrupt databases, local tampering, thumbnail leaks, DoS from huge/recursive files.

**Controls:**

- User-mode privileges, no automatic privilege escalation, paths canonicalized carefully without expanding scope; ACL checks at indexing and at query/open time where applicable.
- Root allowlist + exclude patterns and explicit sensitive folder opt-in; filters enforced in both keyword and vector retrieval, not just UI.
- Treat extracted content as untrusted data; never execute instructions from it.
- App-owned data stored in a per-user protected directory; optional at-rest encryption is a future policy decision, especially for confidential environments. Document threat model: ACLs alone do not protect from malware running as same user.
- Avoid world-readable local IPC/network listeners. No open HTTP server in MVP; if needed later, use OS-local authenticated IPC.
- Credentials in Windows Credential Manager/DPAPI-backed mechanism; redact application logs.
- Dependency pinning, license audit, SBOM, `cargo audit`/`cargo deny` as appropriate, artifact hashes, signed tags/releases when available.
- Keep a documented model download and license policy; no undeclared telemetry or automatic network calls.
- Provide user-facing "Delete Trantor index and models" with confirmation and clear distinction between deleting index and deleting originals.

## 14. Reliability, observability, migrations

- App restarts preserve job queue, scan checkpoints and consent settings.
- Unexpected shutdown: SQLite transaction recovery; incomplete job leases expire and jobs requeue idempotently.
- GUI never blocks on scanning, parsing or embedding; bounded channels and cancellation.
- Logs via `tracing` (structured, rotating, redacted); health panel counters and last-success timestamps per root/stage.
- Export a sanitized diagnostic bundle with logs, versions, feature state, parser failures, no file text or API secrets by default.
- Database backup before destructive migrations; test migrate and rebuild; document schema compatibility and index regeneration.

## 15. Performance and scale test plan

Benchmark datasets (synthetic/public only):

- 10k / 100k / 1M file metadata entries, with diverse path lengths, Unicode and duplicate names.
- 10k / 100k text chunks; later 1M chunks and 100k images to evaluate vector index strategy.
- Large/deep directory trees, 10k changes within 1 minute, rename storms, repeated saves, interrupted scans, unplugged drives, file ACL changes.
- Realistic mixed PDFs/Office/images including corrupt, encrypted, very large and scanned-only files.

**Release gates:** benchmark reports describe machine specs and workload, not unqualified universal promises. Critical quality gates are correctness, index coverage, event reconciliation, integrity accuracy, secret non-disclosure, and restart resilience.

## 16. Milestones and exit gates

| Phase | Scope | Exit / demo | Dependency |
|---|---|---|---|
| **0 — Foundation** | Workspace, design contracts, migration framework, CLI skeleton, CI and fixtures | `cargo fmt`, clippy, tests, windows build; version/help | none |
| **1 — Discover** | Roots, safe backlog scanner, metadata DB, filename search, basic native GUI | 100k-file fixture search; pause/resume; coverage view | 0 |
| **2 — Contents & change** | Text/doc parsers, FTS5, event watcher, reconciliation, timeline | Search PDF/DOCX text; changes seen and persisted | 1 |
| **3 — Semantic** | Local text embeddings, vector adapter, hybrid ranking, model registry | Natural-language discovery offline, citation to excerpts | 2 |
| **4 — Integrity** | Hash engine, opt-in baselines, alerts and verification log | Create/change/delete/reconcile tests and traceable alerts | 1/2 |
| **5 — Visual basics** | Image decode/thumbnail/pHash/image embeddings, duplicates | Search original, compressed, resized and similar photos | 1/3 |
| **6 — Visual containment** | Crop match + parent PDF/PPTX media mapping | Cropped reference found within images/docs with region | 5/2 |
| **7 — Ask AI** | Optional LLM adapter, consent, evidence packet, cited answers | Search offline; separately opt-in answer from configured LLM | 3 |
| **8 — Public release** | Accessibility, installers, code signing, license/SBOM, docs | Tagged GitHub source+checksums+release binary; clean machine smoke | all chosen release scope |

**Release strategy:** `v0.1` after phases 0–1 (useful file finder); `v0.2` after phase 2; `v0.3` after phase 3; `v0.4` integrity; `v0.5` visual; `v0.6` LLM; `v1.0` when tested and hardened. These are planning labels, not calendar commitments. Visual containment can ship after initial v1 if needed.

**Non-negotiable exit gate per phase:** demo recording or reproducible CLI commands; passing unit+integration tests; no blocking critical security issues; metrics for coverage/failures; updated CHANGELOG/docs; package builds on Windows CI.

## 17. GitHub source and release engineering

- Repo should publish `Cargo.lock`, standard `LICENSE`, `CONTRIBUTING.md`, `SECURITY.md`, `CODE_OF_CONDUCT.md`, public feature roadmap.
- Suggested OSS license: **Apache-2.0 OR MIT** for project-owned code, contingent on dependency/model licensing audit. Do not copy protected source or ship redistribution-restricted model weights.
- Required CI: format, clippy (`-D warnings` policy introduced carefully), unit/integration tests, workspace build, license/security checks, Windows GUI smoke build, model-adapter mocked tests.
- Release workflow on protected `v*` tag: Windows x64 portable ZIP containing `trantor.exe` and optionally `trantor-cli.exe`; optional installer later; SHA-256 `checksums.txt`; release notes; SBOM; source archive via GitHub; separate model packages/download manifest and integrity hashes. Do not download models unexpectedly during first run.
- Use official GitHub Actions, pin third-party actions by commit SHA, limit token permissions, provenance/attestation where supported. Maintain unsigned development artifacts clearly labeled; implement Authenticode signing once credentials/infrastructure provided.
- Build without embedding API keys, developer filesystem paths, or environment-specific endpoints.
- CI release validation: clean Windows VM launch, index sample directory, search, modify, exit, relaunch, verify persistence; test both ZIP and installer when offered.
- Default diagnostics disabled for telemetry. Disclose external calls when configured LLM is used.

## 18. Acceptance tests — minimum cross-module contract

| Test | Expected result |
|---|---|
| Initial scan stopped at 40% and restarted | Resumes, no lost/duplicate file records |
| File renamed without content change | Search finds new path; old path history optional; no unnecessary embedding |
| Directory disappears because removable drive unplugged | Root becomes offline, not mass deletion |
| Watcher queue overflow | Reconciliation rescan is triggered and visible |
| Password-protected PDF | Metadata searchable, extraction status `Encrypted/Unsupported` |
| Office document with malformed zip | Error isolated, other jobs continue |
| User excludes secret directory | No results, vector results or LLM excerpts from that directory |
| No network, no LLM | Filename/FTS/semantic (if model available) remain functional |
| User searches screenshot of compressed original | Near-duplicate candidate provided with match classification |
| Crop from larger photo | Geometrically verified region or explicit "unverified similar" label |
| Protected file silently changed | Scheduled verification detects hash mismatch, including gap handling |
| LLM invents a source reference | Reference rejected/flagged; cannot open unrelated file |
| Installation on fresh Windows user profile | Launch and clean uninstall without admin for portable package |

## 19. Open design decisions (must be recorded in ADRs before implementation)

1. `egui` vs another **Rust native** GUI if accessibility/product quality tests expose blockers.
2. Scope of Windows 10 support and minimum CPU/RAM/storage baseline.
3. SQLite vector extension details; full-vector scans vs ANN at tested scale; model choice/dimensions/license.
4. Exact extraction libraries and subprocess sandboxing policy.
5. NTFS journal access feasibility under standard user security and fallback algorithm.
6. GPU acceleration opt-in for local embedding; CPU-only must remain supported.
7. HEIC, OCR, PDF renderers and native codec redistribution licensing.
8. Index encryption, data retention and model download consent strategy.
9. How to package optional ONNX Runtime / model files with a Rust binary cleanly.
10. Image region verifier algorithm and confidence calibration.

A decision must be backed by a short ADR including alternatives, rationale, impact and rollback plan; avoid silent architectural drift.

## 20. Definitions of done

A work item is **done** only when code builds on Windows, tests pass, API contracts are documented, behavior is shown with fixtures, errors are surfaced, security/privacy implications are reviewed, and a follow-up agent can integrate the module without reading private chat history.

A release is **done** only when downloadable binary and source correspond to the same tagged commit, release hashes are published, licenses and model redistribution are audited, and a clean-machine smoke test passes.

## 21. Technical sources / implementation references

Reference links to validate at implementation time (not mandated dependencies):

- Rust native filesystem notifications: https://docs.rs/notify/latest/notify/
- USN journal feasibility reference: https://docs.rs/usn-journal-rs/latest/usn_journal_rs/
- SQLite vector Rust integration: https://github.com/asg017/sqlite-vec/blob/main/site/using/rust.md
- ONNX inference in Rust: https://docs.rs/ort/latest/ort/
- GitHub release tooling: https://docs.github.com/en/repositories/releasing-projects-on-github

