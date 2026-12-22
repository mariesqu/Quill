# Quill: cross-platform, faster, fewer bugs

Make Quill run on macOS, Linux and Windows, with bug fixes and performance first.
Branch: `feat/cross-platform-performance`. Base: `b1af4fa`.

## Specs

- **S1** "performance and bugfixes are priority"
- **S2** "make it work in Mac, Linux and Windows"
- **S3** "lightning fast and smooth for users"
- **S4** "take it to the next level"
- **S5** "I would like a clean UI, so use the designer to propose at least 3 improved designs to make it better and cleaner."
- **S6** "Also check if the font and the font are legible enough"
- **S7** Design chosen by the user: "Quiet card + changes view for Fix grammar"

## Tasks

- [x] **T1** (S2) Platform seam: OS-specific code lives behind `src/platform/`, the crate compiles and its tests run on macOS, and Windows still type-checks. Route: writer, independent verifier. Commit: 6e3230d
- [x] **T2** (S1) Engine correctness: a superseded stream can never cancel its successor, cancel works while the provider is still connecting, chain steps do not append to each other's buffer, compare failures clear the streaming state. Route: test-first. Commit: 4518324
- [x] **T3** (S1) Provider correctness: a connection dropped mid-stream or an in-stream error is reported instead of being finalised as a result, `data:` without a space parses, `claude` CLI input starting with `-` is not read as a flag. Route: test-first. Commit: 9cfd511
- [ ] **T4** (S1, S3) Streaming performance: coalesce chunks into at most one UI update per frame, no full-buffer copy per token. Route: test-first plus measurement. Commit: -
- [x] **T5** (S1, S3) Storage: reuse the SQLite connection, stable ordering for entries saved in the same second, `user.yaml` never readable by other users while being written. Route: test-first. Commit: bfa7315
- [ ] **T6** (S2, S3) macOS backend: selection capture, paste-back, focus restore, active app, window placement, permission guidance. Design in L6. Route: writer after T1. Commit: -
- [ ] **T7** (S2, S3) Linux backend: X11 capture, paste and focus, with an explicit, honest fallback on Wayland. Design in L7. Route: writer after T1. Commit: -
- [ ] **T8** (S2) CI on the three systems, packaging, README and default config text. Route: inline. Commit: -
- [ ] **T9** (S5, S6) Design proposals: at least three cleaner directions in `design/cleaner-quill/`, each fixing the measured legibility problems. The user picks one. Route: gentle-design. Commit: -
- [ ] **T10** (S5, S6, S7) Implement Quiet card (`design/cleaner-quill/01-quiet-card.html`) in Slint, with the changes view of `03-inline-review.html` for Fix grammar only. Route: writer after T4 and T6, together with T11. Commit: -
- [ ] **T11** (S1, S3) UI defects independent of the chosen design: text fields keep updating after the user has typed in them, long compare results scroll, history rows are virtualised and carry a preview instead of the full output, no Windows-only glyph font, and a failed Replace or unsupported capture is shown to the user. Route: test-first after T1. Commit: -

## Log

- **L1** (user, verbatim) "So, lets improve this project overall, performance and bugfixes are priority, the idea is to make it work in Mac, Linux and Windows, lightning fast and smooth for users. So, use your opus 5.6 creativity and brain power to take it to the next level"
- **L2** Defects found by reading the source, not yet reproduced by a test:
  - `src/engine/streaming.rs`: the cancel sender is installed only after the provider connects, so an older stream that connects late fires the newer stream's sender.
  - `src/engine/mod.rs` `execute_chain`: `stream_buffer` is cleared once per chain, so step 2 renders after step 1's text.
  - `src/providers/mod.rs` `openai_sse_stream`: read errors and timeouts end the stream like a normal completion, so truncated text is saved and offered for Replace.
  - `src/ui/bridge.rs` `StreamChunk`: clones the whole buffer for every token.
  - `src/core/config.rs` `save_user_config`: permissions are restricted only after the file holding the API key is already in place.
  - `src/core/history.rs`: opens a new connection per call and orders by a one-second timestamp only.
- **L4** (user, verbatim) "I would like a clean UI, so use the designer to propose at least 3 improved designs to make it better and cleaner. Also check if the font and the font are legible enough"
- **L5** Legibility measured from `src/ui/slint/theme.slint` (WCAG AA needs 4.5:1 for text this size), on base / surface / elevated backgrounds: `text` 14.81 / 14.04 / 13.26; `accent` 9.36 / 8.88 / 8.39; `error` 5.72 / 5.42 / 5.12; `muted` 3.38 / 3.21 / 3.03 (fails, 26 uses); `dim` 1.79 / 1.70 / 1.60 (fails, 5 uses); dark text on `accent-dim` buttons 3.64 (fails). Size token uses: 9px 12, 11px 20, 12px 15, 13px 12, 14px 2, 18px 1. Prose is always Lora Italic (no upright file is vendored), and three glyphs name `Segoe UI Symbol`, which only Windows has.
- **L3** The crate depends on `windows` unconditionally and uses Win32 calls outside `src/platform/`, so no test can run on macOS before T1.
- **L6** macOS design facts (explorer, static read of locked sources): replace enigo with CGEvent posting through objc2-core-graphics, because enigo 0.2.1 looks up keycodes with off-main TIS calls and a 1-byte buffer overwrite. `CGPreflightPostEventAccess` / `CGRequestPostEventAccess` report the permission. Key positions differ on non-QWERTY layouts. Activation policy Accessory comes from `BackendSelector::with_winit_event_loop_builder`; slint needs `unstable-winit-030` and a `~1.15` pin. `show()` calls `makeKeyAndOrderFront`, so the pencil needs a non-activating path. The tray icon must be created once the event loop is running. The hotkey parser lacks `cmd`, `command`, `option` and `opt`.
- **L7** Linux design facts: global-hotkey is X11 only and may crash when no display exists, so check `DISPLAY` first. The tray needs `gtk::init()` and pumping, otherwise it aborts the process. Use enigo with `x11rb` only and tray-icon without default features, which drops libxdo. Wayland ignores window position, always-on-top and focus requests. `paste_text` drops its clipboard owner right after pasting, so slow X11 targets can paste nothing: keep one long-lived clipboard.
- **L8** Further defects: one-way `text:` bindings are removed by the first edit, so later Rust updates never reach that field (compare, and the same pattern in the overlay, palette and settings fields). The compare tab starts with blank mode IDs, has no busy state, and its results do not scroll. History builds every row with the full output text, and a click can only toggle the favourite. `tests/platform_smoke.rs` does not compile, and CI never enables it. README, CONTRIBUTING and SECURITY carry stale Tauri, React and Windows-only text.
- **L9** Baseline: `cargo check --lib` fails on macOS with 37 errors. The Windows target cannot be checked from this Mac as is, because the bundled SQLite needs Windows C headers.
- **L10** Windows can be type-checked from this Mac by stubbing the C compiler (the bundled SQLite C code is never linked by a check). Base `b1af4fa` passes `cargo check --target x86_64-pc-windows-msvc` this way. It proves Windows code compiles, not that it runs: runtime behaviour still needs a Windows machine or CI.
- **L11** T1 evidence, rerun by the parent: `cargo fmt --check` 0; `cargo clippy --all-targets --features smoke -- -D warnings` 0 on macOS and, type-check only, for the Windows target; `cargo test --lib --test engine_integration` 75 + 7 passed. The moved Win32 code was compared with `b1af4fa` by reading the diff: only log messages differ. Not run on Windows, not compiled on Linux. Risk: item 6 (no test would catch a Windows window or focus regression).
- **L12** T1 independent verification: S2 met for the seam. Windows logic equivalent by reading and type-checking only. One claim partly refuted: a failed Replace hides the overlay before the error shows, so the user sees nothing, and an unsupported capture looks like an empty selection. Added to T11. The native review of T1 has not run: START was refused because untracked files changed while it waited for consent.
- **L13** T2 evidence: 18 of 32 engine tests failed on the old engine, all pass now; ten repeats clean. Each request owns an `Operation`; stale ones can neither write state nor emit. Compare now emits `StreamStart`, then `StreamError` or `ComparisonResult` + `StreamDone`. Chains emit `StreamStart` per step. A new capture ends a running stream. Risk: item 4 (concurrency) and item 5 of the writer's report is a UI effect to confirm in the real app.
- **L14** T5 evidence: writer's medians at 10,000 rows, save 744-776 to 93-96 us, get_entry 234 to 4 us, get_recent(100) 379-385 to 101-109 us, toggle 437-462 to 12 us. `synchronous=NORMAL` under WAL can lose the last entries in a power cut, never the database. `history.db` keeps default permissions, so other local users may be able to read it: open question. Parent rerun for T2 + T5: 99 + 32 tests, clippy on macOS and Windows target, all exit 0; `~/.quill` never created.
- **L15** T9: `design/cleaner-quill/` holds `01-quiet-card.html`, `02-command-bar.html` and `03-inline-review.html`. The parent looked at the floating window and History of each. Recommendation: Quiet card with Inter. None of the proposed fonts covers Japanese or Chinese, so the fallback font must be checked in Slint.
- **L16** (user's choice, verbatim option) "Quiet card + changes view for Fix grammar". Handed off with `gentle_design implement`; chosen artboard `01-quiet-card.html`. `02-command-bar.html` stays an alternative; `03-inline-review.html` is the source for the changes view only.
- **L17** T3 evidence: 22 new tests failed on the old behaviour and pass now. Parent rerun in an isolated copy (HEAD plus the T3 files only): 126 + 36 tests, fmt, clippy on macOS and Windows target, all exit 0. Not tried against a real provider or the real `claude` prompt; the CLI's system prompt is still an argument, which may misbehave through a `.cmd` shim on Windows. The writer ran the real `claude` with `--version` and `--help` against instructions; it reports that no prompt was sent. Risk: item 4 (stdin and stdout pipes of the CLI on Windows are untested).
