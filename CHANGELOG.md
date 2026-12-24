# Changelog

All notable changes to Quill are documented here.
Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

---

## [1.1.0] — 2026-12-24

### Security — replace your OpenAI key if you used it with 1.0.0

- With the provider set to OpenAI or Ollama and no `base_url`, 1.0.0 used the address of OpenRouter from the default settings. Texts, and the OpenAI key, went to OpenRouter instead. Now every provider has its own address, and a saved key is sent only to the provider it was saved for.

### Added

- **macOS 12 or later:** selection, replacing, menu bar and permission guidance. The download is one app for Apple chips and Intel.
- **Linux with X11:** selection, replacing, tray and shortcut, as a `.deb` and a `.tar.gz`. On Wayland only the window works, and Quill says so.
- **Fix Grammar shows every change.** Each one can be undone before replacing.
- A new, quieter design in light and dark, with larger and more legible type. The history can be searched, and the voice has its own page.
- Saved settings count at once, without a restart. Opening Quill again shows its window, and never starts a second copy.
- SHA-256 sums of all downloads.

### Changed

- The command palette and its shortcut are gone; the card has one list with all actions. `hotkey_palette` in `user.yaml` does nothing any more.
- Results of the workspace are copied, not pasted.
- On Windows, Quill is nearly asleep while nothing happens. The hidden pencil woke it about 60 times a second; now it is once every two seconds.
- On Windows, Quill never reads a password field.
- The Windows installer closes a running Quill, brings the C++ runtime that Quill needs, and shows Quill's licence instead of a sample text.

### Fixed

- A new request could be cancelled by the one before it, and steps of a chain could mix their texts. Stop had no effect until the provider answered.
- An answer that broke off in the middle was shown as complete.
- A failed Replace or an unreadable selection was not reported.
- Replace dropped the spaces around the selected text.
- Long answers slowed the window down.
- On Windows, the pencil never came in Notepad and other simple text fields, and in some others it came with nothing selected.
- With the Claude CLI, a text that starts with `-` or is very long failed.

## [1.0.0] — 2026-04-17

First stable release of the Slint rewrite. The Tauri + Python-sidecar
stack is gone; Quill is now a single native `quill.exe` built on Rust +
Slint with a warm-editorial three-tier window model (Overlay / Palette /
Workspace). Engine and cancel protocol verified across 15 rounds of
adversarial judgment-day review on Opus 4.7.

### Added — Windows installer pipeline

- Multi-size `quill.ico` (16/24/32/48/64/128/256 px) generated at build time from `resources/icons/plume.svg` via `resvg` + `ico` crates, then embedded into `quill.exe` via `winresource`. Explorer, taskbar, Alt-Tab, and the MSI installer chrome all show the Quill plume.
- `wix/main.wxs` — minimal WiX 3.x installer source. Installs `quill.exe` to Program Files\Quill, creates a Start Menu shortcut, registers Add/Remove Programs entry with uninstaller. `WixUI_Minimal` one-click wizard.
- `.github/workflows/release.yml` — on `v*` tag push, builds release exe, installs cargo-wix, runs `cargo wix --no-build` to produce `target/wix/quill-<version>-x86_64.msi`, and attaches it to a GitHub Release. Manual re-run via workflow_dispatch uploads as an artifact.
- `npm install`/Node NOT required for the base app — only the `claude-cli` provider needs those; default providers (OpenRouter, Ollama, OpenAI, generic) install + run zero-dependency on Windows 10/11.

### Fixed — clippy::unnecessary_sort_by on Rust 1.95+

- `core/modes.rs` — replaced `sort_by(|(a,_),(b,_)| a.cmp(b))` with `sort_by_key(|(a,_)| *a)` in `modes_list` and `chains_list`. Surfaced by Rust 1.95's new clippy lint.

### Added — Claude Code CLI provider

- New `claude-cli` provider (`src/providers/claude_cli.rs`) — shells out to the local `claude` binary so users can ride their Claude Max / Pro subscription directly without an API key or OpenRouter hop.
- Spawned in pure-completion shape: `--system-prompt <quill>` replaces Claude Code's agentic system prompt, `--tools ""` disables tool use, `--permission-mode bypassPermissions` skips approval prompts, `current_dir(temp_dir)` isolates from any cwd-level `CLAUDE.md`.
- Streams stdout in 256-byte bursts with UTF-8 boundary safety; `kill_on_drop(true)` so user cancel tears down the child immediately.
- Model aliases (`haiku` / `sonnet` / `opus`) and full IDs both supported via the MODEL field. Windows `.cmd` shim from npm installs is detected automatically.
- Settings UI: API KEY field hidden for `claude-cli` (same pattern as `ollama`); MODEL label hints at the alias set.

### Fixed — Palette → mode dispatch left overlay hidden

- The overlay's PALETTE button previously hid the overlay before showing the palette. When the user picked a mode/chain, the palette hid itself and dispatched `ExecuteMode` — but the overlay was already gone, so the stream result had no surface to render on.
- Fixed by NOT hiding the overlay on palette-open (palette is `always-on-top` + opaque, it covers visually) AND having the palette's `item_activated` re-summon the overlay on mode/chain so it also works when the palette was summoned from the tray or Ctrl+Shift+P without the overlay already being up.

### Changed — Full Rust migration

- **Architecture** — Eliminated the Python sidecar entirely. All core logic (config loading, modes, prompt building, history, tutor, providers, platform capture/replace/context) now lives inside the Tauri binary as native Rust modules. No more stdio JSON IPC, no Python runtime, no PyInstaller bundles.
- **Backend** — New Rust modules under `ui/src-tauri/src/`:
  - `core/{config,modes,prompt,history,tutor,clipboard}.rs`
  - `providers/{openrouter,openai,ollama,generic}.rs` — all with real SSE streaming via `reqwest` + `futures-util`
  - `platform/{capture,replace,context}.rs` — Win32 / osascript / xdotool backends
  - `engine.rs` — orchestrator (capture → stream → history)
  - `commands.rs` — `#[tauri::command]` handlers exposed to React
- **UI** — New two-window layout:
  - `windows/MiniOverlay.jsx` — compact 380×560 quick-access pill
  - `windows/FullPanel.jsx` — 4-tab studio (Write / History / Tutor / Settings)
  - New "Obsidian Glass" design system with violet/coral/mint accents, spring animations, streaming-pulse glow
- **IPC** — `useQuillBridge.js` rewritten for direct `invoke()` + `listen()`. All `send_to_python` calls replaced with typed commands.
- **Storage** — SQLite history now via bundled `rusqlite` (no system `libsqlite3` dependency).
- **Binary size** — Single Tauri binary; no Python interpreter, no `httpx`/`pynput`/`keyboard` dependencies.

### Removed

- `core/`, `platform_/`, `providers/` (Python packages)
- `pyproject.toml`, `quill.egg-info/`, `scripts/install-*.{sh,ps1}`, `scripts/build.sh`
- `tests/` (pytest)
- Dead React components: `Overlay.jsx`, `Settings.jsx`, `TutorPanel.jsx`, `PermissionPrompt.jsx`
- Stale CI workflow (was still building Python matrix)

### Fixed

- `capabilities/default.json` — was targeting a nonexistent `"overlay"` window, and requesting `shell:allow-execute` without the plugin installed. Now targets `["mini", "full"]` with correct `global-shortcut:default` + `clipboard-manager:default` permissions.
- `platform/context.rs` — added missing `windows` crate for Win32 FFI.
- `engine.rs` — missing `tauri::Manager` trait import; immutable binding was calling mutable method.
- `main.rs` — illegal `"a"..="z"` range pattern on `&str` in hotkey parser.
- `core/history.rs` — rusqlite `Statement` lifetime issue in `get_recent()`.
- Missing `ui/src-tauri/icons/` — icons referenced in `tauri.conf.json` were never created.

## [0.1.0] — 2026-04-04

### Added

- **Core engine** — Python 3.11+ async sidecar, YAML config with deep merge, env var overrides *(replaced by native Rust in 0.2.0)*
- **Platform abstraction** — text capture, active app detection, hotkey, paste-back for Windows / macOS / Linux
- **Provider backends** — OpenRouter (default), Ollama (local), OpenAI, any generic OpenAI-compatible endpoint
- **Seven built-in modes** — Rewrite, Translate, Coach, Shorter, Formal, Fix Grammar, Expand
- **Language picker** — output any mode in any of 11 languages (or a custom one); persisted across sessions
- **My Voice / Persona** — tone presets, style notes, avoid list injected into every prompt
- **Diff view** — pure-JS LCS word-level diff with added/removed highlights and word-count stats
- **Mode chaining** — sequential mode execution (Fix → Formal, Fix → Translate, Polish → Short)
- **Custom modes & chains** — define your own in `config/user.yaml`, hot-reloaded without restart
- **AI Tutor** — per-transformation explain, daily/weekly personalised lessons anchored to actual usage
- **Local history** — opt-in SQLite store at `~/.quill/history.db`; expandable entries with diff and tutor explain
- **Smart mode suggestion** — heuristic pre-analysis of selected text suggests the best mode
- **One-off instruction field** — prepend a custom prompt to any mode invocation
- **Retry** — re-run the last mode with a new generation (`r` key or ↻ button)
- **Keyboard shortcuts** — `1`–`7` trigger modes, `r` retries, `Esc` dismisses
- **Word count badge** — `before→after (±delta)` after every transformation
- **First-run wizard** — guided setup for provider + API key on first launch
- **System tray** — Show, AI Tutor, Settings, Quit; left-click shows overlay
- **Settings UI** — tabbed: AI Provider, Behaviour, My Voice, AI Tutor, About
- **Dark glassmorphism UI** — Tauri v2 + React, custom CSS, ~8MB binary

### Fixed

- API errors now surface a human-readable message (bad key, model not found, rate limit, etc.) instead of a raw HTTP status code

[1.1.0]: https://github.com/mariesqu/Quill/releases/tag/v1.1.0
[1.0.0]: https://github.com/mariesqu/Quill/releases/tag/v1.0.0
[0.1.0]: https://github.com/mariesqu/Quill/releases/tag/v0.1.0
