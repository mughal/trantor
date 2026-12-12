# Architecture decision register

Each nontrivial decision gets `docs/adr/NNNN-short-name.md` with: Status / Context / Decision / Alternatives / Consequences / Rollback / Verification.

| ADR | Status | Decision required |
|---|---|---|
| [0001](adr/0001-native-gui-toolkit.md) | Accepted | Rust native UI (`egui/eframe`) and accessibility check |
| [0002](adr/0002-sqlite-schema-and-vector-adapter.md) | Accepted | SQLite schema, transaction pattern and vector adapter |
| [0003](adr/0003-windows-change-detection.md) | Proposed | Windows change detection: watcher + reconcile, USN journal later |
| [0004](adr/0004-embedding-model-and-runtime.md) | Accepted | Embedding model (BGE small English), tract ONNX runtime, download-on-request, bring-your-own model |
| 0005 | Proposed | File parser isolation and supported formats |
| 0006 | Proposed | Privacy classifications and outbound LLM evidence consent |
| [0007](adr/0007-roots-exclusions-offline-volumes.md) | Accepted | Default roots/exclusions/symlink and offline-volume semantics |
| 0008 | Proposed | Windows portable ZIP vs optional installer and signing |
| 0009 | Proposed | OCR and optional model distribution policy |
| 0010 | Proposed | Reverse-image match classification and threshold calibration |
| [0011](adr/0011-phase0-contracts.md) | Accepted | Phase 0 public contracts, crate boundaries, migration ownership |
| [0013](adr/0013-file-hashes-and-removing-copies.md) | Accepted | Show file hashes, search by SHA-256, move duplicate copies to the Recycle Bin after re-checking |
