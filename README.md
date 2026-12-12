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

## Building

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

Semantic search compiles `tract-linalg`, whose build script also needs
`lib.exe` and `ml64.exe` and finds them only through the Visual Studio
installer registry. On such an unregistered install, build from the
"x64 Native Tools Command Prompt" (or after running `vcvars64.bat`).

Try it:

```powershell
cargo run -p trantor-cli -- --version
cargo run -p trantor-cli -- doctor                   # offline self-checks
cargo run -p trantor-cli -- doctor --check-database  # also creates/migrates the per-user DB
cargo run -p trantor-desktop                         # the app: pick folders, browse, search
cargo run -p trantor-cli -- roots add D:\Work        # approve a folder (no scan yet)
cargo run -p trantor-cli -- scan                     # scan all approved folders, then read document text
cargo run -p trantor-cli -- search "pump pressure"   # search names, paths and document text
cargo run -p trantor-cli -- search --names-only budget  # file names and paths only
cargo run -p trantor-cli -- model download           # optional: fetch the English model (~134 MB) for meaning-based search
cargo run -p trantor-cli -- model use D:\Models\my-model  # or use your own ONNX embedding model folder
cargo run -p trantor-cli -- roots list               # folders and their state
cargo run -p trantor-cli -- roots remove 1           # forget a folder (files untouched)
```

The desktop app opens on a "Choose what to index" screen with your
Documents, Desktop, Pictures and Downloads pre-ticked; nothing is read until
you press **Start indexing**. After that it shows a colorful dashboard of
file counts by type (Docs, Sheets, PDFs, Images, Videos, Others); click a
tile to list those files with a preview pane. Scanning runs in the
background and can be paused; a pause is remembered when you close Trantor,
so it opens paused with a **Resume indexing** button. The footer shows what
it is doing and how many files it has seen.

**Search** (left pane, or Ctrl+K) is its own panel that works like a chat:
type in the box at the bottom and press Enter. Each search is answered with
cards in three groups: file name matches, exact words inside files, and
close matches by meaning (files about the same thing), each its own list and
split by type ("11 Docs, 3 Sheets, 4 Images"); a file can be in more than one
list. Click a card to open a tab with those files and a preview pane (for
exact words, the preview says how many times they occur in the file and on
which pages); right-click a file to open
it with its default app, choose another app (Windows), show it in Explorer
or copy its path.

After a scan, the same background worker reads the text of documents (Word
`.docx`/`.odt`, Excel `.xlsx`/`.xls`/`.ods`, PowerPoint `.pptx`/`.odp`, PDF,
plain text, Markdown, CSV, HTML, `.eml`) so a search also finds words inside
them, with a short excerpt and the page, slide or sheet it came from.
Password-protected, damaged, scanned (image-only) and legacy `.doc`/`.ppt`
files are still found by name and are counted as "could not be read".

Semantic (meaning-based) search is optional and off until you download the
built-in English model (BGE small, about 134 MB, from Hugging Face; model
downloads are Trantor's only network access and happen only when you ask) or point
Trantor at your own ONNX embedding model folder. Everything then runs
offline: documents are embedded in the background and a search for "pump
pressure problems" also finds a report that only says "the reservoir pump
lost pressure". File-name matches always come first. If the model is already
on disk (an earlier download, even one interrupted just before it finished
installing), a new Trantor build uses it without downloading again.

Files are grouped as Docs, Sheets, PDFs, Images, Videos, Code (split by
language: "5 TypeScript, 4 Java...") and Programs (exe, dll, msi and other
programs and installers). Besides the extension, Trantor reads the first
bytes of every file, so a program renamed to `.txt` still counts as a
program, a `#!` script without extension counts as code, and an MPEG video
named `.ts` is not taken for TypeScript. Optionally, Settings > File types
offers Google's [Magika](https://github.com/google/magika) file-type model
(Apache-2.0, about 3 MB, pinned to a fixed commit and checked against its
SHA-256). It is never bundled or downloaded by itself; once you press
Download, files whose name says nothing useful (no extension, or one Trantor
does not group) are identified from their content, offline.

Updates are on request only: Help > About Trantor > "Check for updates" asks
`https://utils.hrvertica.com/latest/trantor.json` for the newest version and,
after you confirm, replaces `trantor.exe` with the release's exe once its
SHA-256 matches (ADR-0012). Nothing is checked or downloaded otherwise.

The database lives at `%LOCALAPPDATA%\Trantor\data\trantor.sqlite3` on Windows
(override with `TRANTOR_DATA_DIR`). Models, settings and the index all live in
that data folder, so a new version picks them up as they are and upgrades the
index in place; Settings > Indexing has "Reindex everything", and each model
can be downloaded again from its tab. The core builds without optional
capabilities via `cargo build -p trantor-app --no-default-features`.

### Crates

| Crate | Role | Status |
|---|---|---|
| `trantor-domain` | Shared IDs, DTOs, errors, events, port traits | Phase 0 contract |
| `trantor-app` | Command API (`LocalApp` over the real index, `MockApp` for UI tests), background indexer, first-run suggestions | Phase 1 |
| `trantor-storage` | SQLite schema, repositories, filename and content (FTS5) search, browse queries (schema owner) | Phase 2 content index |
| `trantor-extract` | Text extraction with provenance: txt/md/csv/html/eml, docx/odt, pptx/odp, xlsx/xls/ods, PDF | Phase 2 |
| `trantor-cli` | `trantor-cli` binary | `doctor`, `roots`, `scan`, `search` |
| `trantor-desktop` | `trantor` GUI binary (egui) | Explorer-style window: folders, file-type dashboard, list + preview, search, pause/resume |
| `trantor-fs` | Folder scanner (ADR-0007 rules, resumable batches) | Phase 1 |
| `trantor-embed` | Offline ONNX text embeddings (tract), built-in model catalog and verified download, own-model folders | Phase 3 |
| `trantor-search` | Hybrid ranking (names first, then keyword + semantic fused with RRF) | Phase 3 |
| `trantor-llm` | Optional OpenAI-compatible service: connection test, summaries, Ask AI with checked citations; key in Windows Credential Manager (ADR-0008) | Phase 7 |
| `trantor-integrity`, `-vision` | Feature crates | Stubs |

See [`docs/adr/0011-phase0-contracts.md`](docs/adr/0011-phase0-contracts.md) for the contract decisions.

## Privacy and security promise (design objective)

No indexing outside explicitly approved roots. No remote data processing without explicit consent. No telemetry by default. Neither a full LLM nor administrator privileges are prerequisites for filename and local index search.

## Licensing

Trantor is licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE) for the copyright line and credit for the origin of the idea.

The optional search-by-meaning model is not part of this repository or the release download; it is fetched only on request and keeps its own licence.
