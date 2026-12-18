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

**Search** (Ctrl+K) shows three independent lists. Type a query or click an
example, then press Enter. A file can appear in more than one list.

- **Names & paths** finds the query words in file names and folders.
- **Exact text** finds a literal substring in an indexed passage. Paste a
  sentence directly, without adding quotes. Case is ignored. Word order,
  punctuation and internal spaces matter. For example, `INV-42` also finds
  `inv-42` inside a longer reference and skips `INV 42`. Files with more
  occurrences appear first. Open a result to see its count and locations.
- **Similar meaning** finds related passages when a local model is ready.
  Uppercase, lowercase and mixed-case queries produce the same model input.

### Search options

If a single word such as `reciept` has no name or text results, click
**Did you mean** to try a spelling from indexed names or text in the same
scope. Suggestions allow one added, missing, substituted or swapped adjacent
letter in queries of 4–40 letters. The check stops after 50,000 tokens
or 20,000 rows per source, so some alternatives may be missed.

- **Ignore accents** finds `résumé` with `resume` in names and text. It
  removes combining marks on Latin letters only.
- **Flexible spacing** treats spaces, tabs and line breaks within a passage
  as one space. Punctuation still matters.
- **Match case** distinguishes `API` from `api` in names and text. Meaning
  queries stay case-insensitive.
- **Smart filters** interprets supported English phrases locally. Try
  `Excel files about salaries modified last month`, `PDFs modified yesterday`
  or `files modified today`. Supported types include Excel files,
  spreadsheets, Word documents, PDFs, text files, photos and images. Date
  suffixes include today, yesterday, this or last month, and this or last
  year, using the desktop's current UTC offset. With only filters, the
  results list matching files. Turn this option off to find those words
  literally.

Smart filters start on. The other options start off. Result tabs retain
the choices used when searching. These controls apply to local search,
not the separate Ask AI action. Accent and case options can make searches
slower on large indexes because they compare original file names.

By default, exact text and meaning queries use Unicode case folding. For example,
`STRASSE` matches `Straße` in exact text. Accents remain significant in
exact text, so `café` and `cafe` are different. Previews retain the original
spelling. The model still processes indexed passages using its own tokenizer,
so a custom model can use capitalization in documents. Existing vectors
remain valid and no reindex is needed.

Select a file type to narrow a list. Right-click a result to open it,
choose another app (Windows), show it in Explorer or copy its path.

Extraction can change formatting. A string split across indexed passages
will not match. Try a shorter fragment if a sentence is missing. Queries
without a usable word after a space can scan all indexed text in scope.
CLI keyword and hybrid search retain their word-based matching.

**Duplicates** groups byte-identical files by copy count, highest first,
then by file size. Counts apply within the selected folder and type.
Review the paths before recycling any copies.

After a scan, the same background worker reads the text of documents (Word
`.docx`/`.odt`, Excel `.xlsx`/`.xls`/`.ods`, PowerPoint `.pptx`/`.odp`, PDF,
plain text, Markdown, CSV, HTML, `.eml`) so a search also finds words inside
them, with a short excerpt and the page, slide or sheet it came from.
Password-protected, damaged and legacy `.doc`/`.ppt` files can still be
found by name when text extraction fails.

### Highlighted previews and optional OCR

Open an **Exact text** result. In the preview, **F3** moves to the next
match and **Shift+F3** goes back. The active occurrence is orange and
other visible matches are yellow. The surrounding text keeps the original
spelling. Indexed page, slide or sheet locations appear when available.
Meaning results show their related excerpt in blue. Very frequent matches
are limited to the first 10,000 in the preview.

Select **Show PDF page** to render one page locally. Use the page arrows
and zoom slider. **Locate text on page with OCR** draws approximate word
boxes for exact text matches. **Show image matches** does this on supported
photos and screenshots. These actions process the selected page or image
on demand, even if background OCR is off. A text preview still works if
Windows cannot render or recognize the page.

In **Settings → Indexing → Document previews & recognition**, choose
whether to render PDFs automatically or index scanned PDFs and images.
All three start off. Text highlights and Quiet OCR start on. No separate
model download or API key is needed for these features.

- **Windows OCR** is the default. To try English PP-OCRv5 Mobile, use
  **OCR engine → Download PaddleOCR English** in the same settings.
  The standalone Windows x64 EXE is sufficient. English models use 12.7 MB.
  If ONNX Runtime is missing, the same button downloads its pinned DLL and
  notices from GitHub (another 20.9 MB). The runtime stays in the local
  models folder and loads without a restart. A working bundled runtime
  is reused. No administrator installation is needed.
  Downloading fetches the [detector](https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_det_onnx)
  and [English recognizer and dictionary](https://huggingface.co/PaddlePaddle/en_PP-OCRv5_mobile_rec_onnx)
  from Hugging Face. Cancel and resume with the same button. Files are
  verified against pinned SHA-256 digests. Only the download needs the network.
  Select **PaddleOCR · English**, then enable photos or scans as needed.
  The new engine applies to future OCR and on-demand overlays. It keeps
  earlier results, so a new overlay can differ from existing indexed text.
  PaddleOCR marks lines and works best on upright printed text. It runs
  one inference at a time with one CPU thread per session. Switch back to
  Windows OCR at any time. If an engine fails, use **Retry failed OCR files**
  after switching or repairing it.
- Windows OCR uses an installed recognition language from your profile.
  It reads PNG, JPEG, BMP and TIFF files and PDFs with no indexed text.
  Mixed PDFs with an existing text layer are skipped. Large images can
  exceed the Windows recognition limit. Each PDF is limited to 100 pages
  and about 4 MiB of recognized text. The folder size limit still applies,
  with a 64 MiB ceiling for native reads.
- The indexer handles one OCR file at a time after other work. Quiet mode
  aims to rest for three times each page's processing time (at least 500 ms).
  Balanced mode rests for the same time (at least 100 ms). These are
  pacing targets. Windows controls threads during a recognition call.
- **Pause indexing** stops OCR between pages. An interrupted file starts
  over on resume. Failed items are recorded. Correct the issue and choose
  **Retry failed OCR files**. Disabling recognition keeps the indexed
  text. Removing a folder from the index removes its indexed text.
- OCR runs on your computer. Recognized text becomes ordinary searchable
  content, including for any separately enabled embedding and AI features.
  Existing indexes need no migration.

### Local multilingual search

In Settings, open Search by meaning and choose English BGE small (134 MB),
[Multilingual E5 small](https://huggingface.co/intfloat/multilingual-e5-small)
(487 MB, MIT) or your own compatible ONNX folder. E5 supports queries
in a different language from the document. For example, try `پانی کا دباؤ`
against an English report on water pressure. Quality varies by language.

Model downloads require a click and use pinned Hugging Face revisions.
Both E5 files are checked against SHA-256 before installation. Queries,
documents and embeddings stay local during search. Each model builds
its own vectors in the background. Switching back reuses existing vectors.
Until indexing catches up, meaning results can be incomplete. If a download
fails, check free space and connectivity, then retry. Names and text
remain available without a model. No database migration is required.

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
