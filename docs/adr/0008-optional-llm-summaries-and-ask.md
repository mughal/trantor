# ADR-0008: Optional AI service — settings, summaries and "Ask AI"

- **Status:** Accepted (2026-12-06)
- **Owner:** Workstream I (LLM)
- **Date:** 2026-12-06

## Context

The owner asked (2026-12-06) for settings for an OpenAI-style model (URL,
model, optional key) that must pass a connection test before they can be
saved; for Trantor to summarise files that were never sent (the backlog) and
then new files as they arrive; and for "AI search" next to semantic search.
They added that wherever a file or a passage goes to the model, Trantor must
say plainly that the provider can see it. SPEC §11 already fixes the
boundaries: optional, consent-bound, OS credential vault for keys, local
retrieval with bounded evidence, citations checked, model output untrusted.

## Decision

1. **Protocol.** OpenAI Chat Completions (`POST {base}/chat/completions`),
   which OpenAI, Azure OpenAI-compatible gateways, vLLM, Ollama and LM Studio
   all speak. `trantor-llm` uses the existing `ureq` + rustls stack (no new
   HTTP or TLS dependency). Pasted URLs ending in `/chat/completions` are
   normalised. `https://` is required for internet hosts; plain `http://` is
   allowed only for localhost and private addresses. The endpoint is
   classified as *on this computer*, *on your private network* or *an
   internet service* from its host and that label is shown with the host
   wherever content is sent.
2. **Test before save.** "Test connection" sends one fixed "reply OK"
   message and no file content. Save is enabled only while the typed URL,
   model and key equal those of the last passed test; the app enforces the
   same rule, so no other caller can bypass it.
3. **Key storage.** The API key is stored in Windows Credential Manager
   (generic credential `trantor` / `llm-api-key`, crate `keyring` 3 with the
   `windows-native` store). It is never written to SQLite, a settings file
   or a log, and `Debug` output hides it. Non-Windows builds keep the key in
   memory for the session and say so in Settings. URL and model live in
   `app_settings` (`ai.endpoint`).
4. **Summaries.** Scope: documents whose text Trantor extracted (Docs, PDFs,
   Sheets, presentations) and pictures (jpg/png/gif/bmp/webp up to 30 MB).
   Migration `0006_summaries` adds one `summaries` row per file recording the
   size and mtime it describes; the work list is "in scope and no row for
   the current size/mtime", so the backlog and new or changed files share one
   queue with no extra table, ordered newest first. Up to 8,000 characters of
   extracted text are sent; pictures are re-encoded as a JPEG of at most
   1024 px. Summaries are indexed in FTS5 (`fts_summaries`) and the search
   box returns them as `MatchKind::Summary` hits (placed before path-only
   matches). A separate background thread does the work so a slow service
   never holds up indexing; it obeys both "Pause indexing" and its own pause
   (persisted as `ai.paused`). Service problems (network, 401/403/404/429/5xx)
   leave files untouched and retry with back-off (30 s doubling to 10 min);
   input rejections (400/413/422) mark that file failed with the reason.
   Three picture refusals before any picture succeeds stop sending pictures
   for the session (the model likely has no vision).
5. **"Ask AI" (AI search).** Semantic search finds files by meaning; Ask AI
   answers a question from them. The question in the search box is answered
   by retrieval-augmented generation: retrieval runs locally (the hybrid
   keyword + meaning search on the question, then any-word matches of its
   significant words in document text, then matching summaries), at most 8
   files contribute one passage each (≤1,500 characters, plus the file's
   summary). Passages are numbered; the model must cite `[n]` and say when
   the passages do not answer. Citations are checked against what was sent
   and made-up numbers are flagged. When nothing matches locally, nothing is
   sent. The answer lists the sources (click to select the file) and states
   how many passages went to which host.
6. **Prompt injection.** File content is fenced as data and the system
   prompt says never to follow instructions inside it. Model output is shown
   as plain text only; it cannot trigger any action.
7. **Privacy wording** (shared in `trantor_app::ai_copy`): Settings shows a
   boxed notice before anything is saved; each summary says it was written
   by AI after the file's content was sent to *host*, which can read it; a
   file waiting for its summary says it will be sent; the Ask AI tooltip and
   every answer say what was sent where. Filename, word and meaning search
   never use the service.

## Consequences

- `cargo test --workspace` needs no endpoint: tests use a fake
  OpenAI-compatible server on 127.0.0.1.
- Turning the service off deletes the key; "Turn off and delete summaries"
  also clears the `summaries` table. Changing to another service or model
  retries failed files.
- Not yet: streaming answers, per-root opt-out of summaries, a CLI `ask`
  command, sending summaries to the embedding model, TLS with private CAs.
