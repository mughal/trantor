# ADR 0001: Native GUI toolkit

- **Status:** Accepted (2026-12-06; Phase 1 accessibility gate still applies)
- **Date:** 2026-12-06
- **Deciders:** Project owner
- **Related:** SPEC §0.1, §3, §12, §19.1; AGENTS.md Agent H

## Context

SPEC fixes a Rust-native desktop GUI with no Electron or browser server, and names `egui/eframe` as the starting assumption "to be validated for accessibility, UI quality and packaging before locking it in". The GUI is owned by `trantor-desktop` and talks to the rest of the system only through typed `trantor-app` commands and events.

What the GUI needs to do in v0.1 to v0.6:

- Search box with instant filename results, a long virtualised result list (10k+ rows), keyboard-first flow (Ctrl+K / Ctrl+F, arrows, Enter, Esc).
- Settings and root management forms, index health dashboard, timeline, integrity alerts, image thumbnails grid, AI panel.
- Must never block on scanning, parsing or embedding (SPEC §14).
- Must be usable with Windows Narrator / NVDA, keyboard only, high contrast and 100–200 % scaling (SPEC §12, Phase 8 gate).
- Ships as a single portable `trantor.exe` with no runtime installer (SPEC §17).

## Options considered

| | egui / eframe | Slint | iced |
|---|---|---|---|
| Model | Immediate mode | Declarative `.slint` markup, retained | Elm-style retained |
| Screen readers on Windows | AccessKit, on by default in eframe (UI Automation adapter) | AccessKit-based, Windows supported | AccessKit integration still incomplete |
| Long lists | `ScrollArea::show_rows` virtualisation, easy | `ListView` virtualised | Manual / lazy widgets |
| Look | Functional, "tool-like"; theming is code | Most polished, native-ish styles incl. Fluent | Clean, custom |
| Licence | MIT OR Apache-2.0 | GPLv3, royalty-free desktop licence, or commercial | MIT |
| Packaging | Single exe, wgpu or glow backend | Single exe, software / Skia / femtovg | Single exe, wgpu |
| Async integration | Poll channels each frame; `request_repaint` from workers | Event-loop callbacks / `invoke_from_event_loop` | Built-in `Task`/subscriptions |
| Testing | `egui_kittest` queries the AccessKit tree by role and name | Slint testing crate | Limited |

Not considered: Tauri/Dioxus-desktop (WebView, conflicts with "no browser"), raw Win32/WinUI via `windows-rs` (Windows-only, far more code, no cross-platform future).

## Decision

Use **egui/eframe** for `trantor-desktop`, behind a hard accessibility gate.

1. `trantor-desktop` depends only on `trantor-app` command/event types. No `rusqlite`, `notify`, model or filesystem code in the GUI crate (enforced by `cargo deny` bans or a workspace dependency check in CI).
2. Workers push `AppEvent`s over a bounded channel; the GUI drains it each frame and calls `ctx.request_repaint()` from the worker side. No `block_on` inside `update()`.
3. Renderer: `wgpu` with automatic fallback to `glow` so the app still starts on machines with broken or old GPU drivers; record the backend in `trantor doctor`.
4. Every custom widget sets `WidgetInfo` (role + name); labels attach to inputs with `labelled_by`.
5. Accessibility spike before Phase 1 exits (see Verification). If it fails, switch to Slint under its royalty-free licence (reassess licence compatibility with MIT OR Apache-2.0 distribution first), and keep the GUI behind the same app-command boundary so the switch touches one crate.

### Why egui

- Licence matches the proposed project licence with no conditions.
- Lowest effort for a data-dense, keyboard-driven tool UI; virtualised result lists are trivial.
- AccessKit is on by default in eframe on Windows, and `egui_kittest` lets CI assert role/name for every important control, which gives us an automated a11y regression check.
- Immediate mode makes "GUI shows whatever the latest app event said" simple and avoids state-sync bugs.

### Known weaknesses we accept

- Not a native look; no OS-native text fields (IME and complex-script input must be tested; CJK input is a known historical rough edge).
- High-contrast mode is not automatic: we must read the Windows high-contrast setting and switch to a high-contrast `Visuals` ourselves.
- Continuous repaint wastes battery if misused; repaint only on input or app events.

## Consequences

- Agent H can start immediately against mocked `trantor-app` commands.
- We own theming code, including a high-contrast theme and DPI testing.
- If the spike fails, only `trantor-desktop` is rewritten.

## Rollback

Swap `trantor-desktop` for a Slint (or other) implementation behind the same `trantor-app` API. Nothing else depends on the GUI crate, so rollback cost is limited to the UI code itself.

## Verification (exit criteria for Accepted)

Spike app with: search box, 10k-row virtualised result list, root settings form, modal confirmation dialog. On Windows 11 x64:

- [ ] Narrator and NVDA read the search box, each result row (name + path), buttons and dialog text; focus order is logical.
- [ ] Everything reachable by keyboard only; Ctrl+K focuses search, Esc cancels, Enter opens.
- [ ] High contrast theme applied when Windows high contrast is on.
- [ ] Correct at 100 %, 150 %, 200 % scaling and on a mixed-DPI two-monitor setup.
- [ ] Japanese / Chinese IME input works in the search box.
- [ ] Release `trantor.exe` starts on a clean Windows 11 VM with no GPU driver (falls back to glow / software).
- [ ] Idle CPU ≈ 0 % with the window open and no app events.
- [ ] `egui_kittest` test asserts role and name of key controls in CI.

Any failure that cannot be fixed within egui triggers the rollback path.
