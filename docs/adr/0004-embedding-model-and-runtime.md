# ADR-0004: Embedding model, ONNX runtime and model distribution

- **Status:** Accepted (2026-12-06)
- **Owner:** Workstream E (search & embeddings)
- **Date:** 2026-12-06

## Context

Phase 3 adds offline semantic search (SPEC UC-03). We need: a default text
embedding model, a way to run ONNX models from Rust on Windows without a
server, a distribution policy that respects AGENTS.md rule 5 (no automatic
model downloads), and room for users to bring their own model.

The owner chose an **English-only default** "so it is easier to build and
less difficult for people", plus the option to use one's own embedding model
(2026-12-06).

## Decision

1. **Default model: BGE small English v1.5** (`BAAI/bge-small-en-v1.5`, MIT,
   33M parameters, 384 dimensions, CLS pooling, query instruction prefix).
   fp32 ONNX export, pinned to a Hugging Face revision with SHA-256 per file
   in `trantor-embed::catalog`. Other languages still work through keyword
   search; a multilingual model can be added to the catalog later or used as
   a custom model.
2. **Runtime: tract** (`tract-onnx`, pure Rust) rather than ONNX Runtime
   (`ort`). tract needs no native DLL, builds offline (ort's build script
   downloads prebuilt binaries, which fails behind restricted networks and
   complicates reproducible builds), and has no unsafe FFI in our code.
   Dynamic batch/sequence sizes are supported via symbolic dimensions.
3. **Distribution: download on request only.** Semantic search is off until
   the user presses Download (desktop) or runs `trantor-cli model download`.
   The download is a plain HTTPS GET of the pinned files into
   `<data dir>/models/<id>/`, verified by SHA-256, written to a temporary
   folder and renamed into place only when every file matches. It is
   Trantor's only network access and sends no user data. Weights are never
   committed to the repository.
4. **Bring your own model:** any folder with `model.onnx` (BERT-style inputs
   `input_ids`, `attention_mask`, optional `token_type_ids`; output token
   states or a pooled vector) and `tokenizer.json`, plus an optional
   `trantor-model.json` (`id`, `version`, `pooling` cls|mean, `normalize`,
   `max_tokens`, `query_prefix`, `passage_prefix`, `min_similarity`).
5. **Versioning:** vectors live in a namespace keyed by (model id, version)
   (ADR-0002 §7), so vectors from different models are never compared;
   switching models re-embeds in the background and keeps the old vectors
   until garbage-collected.
6. **Ranking:** file-name matches first, then Reciprocal Rank Fusion of
   keyword (BM25) and semantic results (`trantor-search::fuse`), with a
   per-model similarity floor so unrelated documents are not shown.

## Alternatives

- **ort / ONNX Runtime:** faster on CPU (roughly 2-4x for BERT-small) and
  supports more operators, but ships a native DLL or downloads one at build
  time. Can be added later behind a feature flag if indexing speed matters.
- **candle (pure Rust, safetensors):** fine for BERT, but users' own models
  are most often distributed as ONNX.
- **Multilingual E5 small:** briefly chosen, then replaced by the owner with
  the English-only default for simplicity.
- **Quantised INT8 ONNX (~34 MB):** smaller download, but relies on
  quantisation operators whose tract support we have not validated.

## Consequences

- First download is about 134 MB; embedding runs on CPU in the background
  indexer at a few dozen chunks per second on a typical laptop (to be
  measured and recorded here).
- Unicode text in other languages gets weak semantic matches with the
  default model.
- `trantor-storage` relaxes `unsafe_code` from `forbid` to `deny` for the
  single sqlite-vec registration call (ADR-0002 §7).

## Rollback

Turn semantic search off (`trantor-cli model off` or in Settings): search
falls back to keyword mode; vectors stay on disk and can be deleted by
removing `vec_ns_*` tables. Build without the `semantic` feature to remove
the code entirely.

## Amendment (2026-12-08): ONNX Runtime when available

**Measured problem.** On the owner's Dell Latitude E6430 (Intel Core
i5-3340M, Ivy Bridge, 2 cores / 4 threads, AVX but no AVX2/FMA), tract
0.23 embeds one 280-token chunk with BGE small in about 15 s (8.9 s with
`multithread-mm` on 2 threads). tract's fast x86 matrix kernels need FMA,
AVX2 or AVX-512 and otherwise fall back to a generic kernel; neither fixed
shapes nor `target-cpu=native` helped. 28,500 chunks would take days.
ONNX Runtime 1.32 (AVX kernels) took 0.46 s per chunk on 1 thread and
0.31 s on 2 (same machine, same chunks).

**Decision.** `trantor-embed` gains an `ort` feature (on by default) using
the `ort` crate with `load-dynamic`: nothing is downloaded or linked at
build time. At run time Trantor looks for `onnxruntime.dll` next to the
executable (or at `TRANTOR_ORT_DLL`); if it loads, models run on ONNX
Runtime with half the logical processors as intra-op threads, otherwise on
tract exactly as before. A DLL that fails to load (e.g. no Visual C++
runtime) is reported and tract is used. Static linking was rejected for
now: the prebuilt static library needs a newer MSVC toolset than VS2019
and pulls in DirectML.

**Distribution.** The release workflow downloads Microsoft's signed
`onnxruntime-win-x64-1.32.0.zip`, pinned by SHA-256, and ships
`onnxruntime.dll` (about 20 MB, MIT) as its own asset and inside the ZIP,
with its licence and third-party notices. `trantor.exe` alone still works.

**Privacy.** Microsoft's builds send usage telemetry by default. Trantor
creates the ONNX Runtime environment with telemetry disabled
(`DisableTelemetryEvents`). With that setting, a benchmark run on the
owner's PC opened no TCP or UDP connection (polled every 200 ms). This
keeps AGENTS.md rule 5; a build of ONNX Runtime without telemetry
compiled in would remove the dependency on that switch and is the
preferred future source.

**Runtime-language rule.** AGENTS.md rule 2 asks for a Rust runtime; ONNX
Runtime is C++. It is an optional accelerator loaded only from a DLL the
user places next to the program, with the pure-Rust path always available,
which the owner accepted to make search by meaning usable on older PCs.

## Verification

- [x] Tiny synthetic ONNX fixture exercises tokenise → ONNX → pool →
  normalise → store → filtered KNN → fused ranking in CI.
- [ ] BGE small download verifies on Windows; recall checks on a synthetic
  corpus; embedding throughput recorded with hardware.
