# ADR-0012: Updates only on request, from GitHub releases

- **Status:** Accepted (2026-12-12)
- **Owner:** Workstream H (UI) with J (release)
- **Date:** 2026-12-12

## Context

The owner asked (2026-12-12) for Trantor to update itself, but only when the
user opens About, presses "Check for updates" and then confirms. AGENTS.md
rules out telemetry and unapproved downloads, and Trantor must keep working
with no network. The index, settings and models already live in the data
folder and are reused by every version (migrations run in place).

## Decision

1. **No automatic checks.** Nothing is fetched on start, on a timer or in
   the background. Help > About has a "Check for updates" button; that is
   the only code path that makes the request.
2. **Version file.** The button fetches
   `https://utils.hrvertica.com/latest/trantor.json` (override with
   `TRANTOR_UPDATE_URL` for testing). The Utilities site builds it from the
   newest GitHub release: `{schema, name, version, tag, date, notes, url,
   size, sha256}`. The SHA-256 comes from the release's `trantor.exe.sha256`
   asset, which the release workflow already publishes. The site does not
   count or log these requests. The request carries only a
   `trantor-update/<version>` user agent.
3. **Confirm, then download.** A newer version is shown with its size, date
   and release notes link; only "Update and restart" downloads. The URL must
   start with `https://github.com/mughal/trantor/releases/download/`, the
   file must have exactly the stated size, and its SHA-256 must match, or
   nothing is changed.
4. **Swap.** The download is written next to the exe as `trantor.exe.new`.
   The running exe is renamed to `trantor.exe.old` (Windows allows renaming
   a running exe), the new one takes its name, and the old one is put back if
   that fails. Trantor starts the new exe and closes; the next start deletes
   `trantor.exe.old`. The data folder is not touched.
5. **Scope.** Only `trantor.exe` is replaced. `onnxruntime.dll` from the ZIP
   is left as it is (it changes rarely; a new one comes with the ZIP).

## Consequences

- One outbound request per press of the button, to a host the owner runs,
  plus the GitHub download after confirmation.
- If the exe sits in a folder the user cannot write (such as Program
  Files), the update fails with a clear message and nothing changes.
- The trust anchor is the GitHub release plus the hash it publishes; there is
  no code signing yet (SPEC: do not claim signing until keys exist).
