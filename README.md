# Trantor

**Find what you know is somewhere on your computer.**

Trantor is a planned Windows-first, open-source, Rust-native desktop application that continuously indexes user-approved directories, supports fast filename and content search, local semantic and reverse-image discovery, change history and optional file-integrity verification. An optional LLM can explain locally retrieved results; core search and indexing do not require the network.

> **Status: Phase 0 (skeleton and contracts).** The workspace builds and the CLI and desktop window run, but only over synthetic mock data. No real indexing or search exists yet. Do not advertise features as available until corresponding phase gates pass.

## Start here

- [`SPEC.md`](SPEC.md) — full product/engineering requirements, interfaces, data model, acceptance tests, release plan.
- [`ROADMAP.md`](ROADMAP.md) — staged implementation, gates and dependencies.
- [`AGENTS.md`](AGENTS.md) — coding-agent roles and copy-paste development prompts.
- [`docs/DECISIONS.md`](docs/DECISIONS.md) — architecture decisions to resolve before implementations diverge.

## Initial technical direction

- Rust Cargo workspace and a native GUI (`egui/eframe` candidate)
- Local SQLite/FTS5 metadata and text index; pluggable vector adapter
- Local ONNX embeddings, optional models
- User-approved paths, incremental scanning, filesystem reconciliation
- Optional OpenAI-compatible LLM endpoint, including privately hosted vLLM
- Windows portable binary ZIP via GitHub Releases, source on GitHub

## Naming

**Trantor** is a working project name inspired by the planet in Isaac Asimov's *Foundation*. Project naming does not imply affiliation with the author or rights holders. Verify naming/trademark conflicts before public branding.

## Repository setup

1. Create a GitHub repo named `trantor` (or appropriate available variant).
2. Copy these files into repo root, commit, and publish.
3. Assign Phase 0 from `AGENTS.md` to the first development model.
4. After it produces the workspace, have an integration owner review and merge contracts before running agents in parallel.

## Building (Phase 0)

Requires Rust 1.95 or newer.

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace --release
```

**Windows build note:** if `cargo build` cannot find `link.exe` or the C
compiler (for example with an unregistered Visual Studio 2019 Build Tools
install), copy [`.cargo/config.toml.example`](.cargo/config.toml.example) to
`.cargo/config.toml` (git-ignored) and adjust the paths. Machines with current
Build Tools and CI do not need it.

Try it:

```powershell
cargo run -p trantor-cli -- --version
cargo run -p trantor-cli -- doctor                   # offline self-checks
cargo run -p trantor-cli -- doctor --check-database  # also creates/migrates the per-user DB
cargo run -p trantor-cli -- search budget            # synthetic mock data only
cargo run -p trantor-desktop                         # native window over mock data
```

The database lives at `%LOCALAPPDATA%\Trantor\data\trantor.sqlite3` on Windows
(override with `TRANTOR_DATA_DIR`). The core builds without optional
capabilities via `cargo build -p trantor-app --no-default-features`.

### Crates

| Crate | Role | Status |
|---|---|---|
| `trantor-domain` | Shared IDs, DTOs, errors, events, port traits | Phase 0 contract |
| `trantor-app` | Command API, mock app, capability report | Mock |
| `trantor-storage` | SQLite setup and migrations (schema owner) | Migration framework only |
| `trantor-cli` | `trantor-cli` binary | `--version`, `doctor`, mock `search` |
| `trantor-desktop` | `trantor` GUI binary (egui) | Mock search window |
| `trantor-fs`, `-extract`, `-search`, `-embed`, `-integrity`, `-vision`, `-llm` | Feature crates | Stubs |

See [`docs/adr/0011-phase0-contracts.md`](docs/adr/0011-phase0-contracts.md) for the contract decisions.

## Privacy and security promise (design objective)

No indexing outside explicitly approved roots. No remote data processing without explicit consent. No telemetry by default. Neither a full LLM nor administrator privileges are prerequisites for filename and local index search.

## Licensing

License choice is pending dependency and model redistribution review. The spec proposes a permissive Rust code license (MIT OR Apache-2.0), but **do not represent the repository as licensed until a LICENSE file is committed**.
