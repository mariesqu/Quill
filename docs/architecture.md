# Architecture

One Rust program. The interface, the logic and the system calls share one process and talk through typed messages.

```
        shortcut, tray, selection, paste
                      │
┌─────────────────────▼─────────────────────┐
│ platform   one interface, a part per system│
└─────────────────────┬─────────────────────┘
                      │ traits: TextCapture, TextReplace, ContextProbe
┌─────────────────────▼─────────────────────┐      ┌───────────┐
│ engine     captures, streams, compares     │─────▶│ providers │
└──────▲──────────────┬─────────────────────┘      └───────────┘
       │ UiCommand    │ UiEvent                      core: settings,
┌──────┴──────────────▼─────────────────────┐        prompts, history,
│ ui         card, workspace, pencil (Slint) │        changes
└───────────────────────────────────────────┘
```

## From the shortcut to the pasted text

1. `platform::hotkey` receives the shortcut. `engine::hotkey_flow` remembers the active app and asks `TextCapture` for the selection.
2. The engine sends `UiEvent::ShowOverlay`, and the card opens next to the selection.
3. The chosen action arrives as a `UiCommand`. `core::prompt` builds the prompt and the provider streams the answer.
4. `ui::event_pump` collects the parts of the answer and updates the window at most once per frame.
5. Replace brings the original app back to the front and pastes. The clipboard gets its former content back, unless the user copied something in the meantime.

## Rules

- **Only `src/platform/` calls the operating system.** The rest uses its functions and traits, so the engine is tested with the fakes in `tests/common/fakes.rs`.
- **A run keeps the settings it started with.** Settings that are saved during a run count from the next one on.
- **A newer run never loses to an older one.** Every run has its own cancellation; late parts of an old answer are dropped.
- **A key belongs to a service.** `core::config::key_owner` decides, and a key is not sent to any other service.
- **One copy runs at a time.** A lock file in `~/.quill` decides which. A second copy only asks the first one to show its window (`platform::launch`).

## What each system uses

| | macOS (`src/platform/macos/`) | Windows | Linux, X11 (`src/platform/linux/`) |
|---|---|---|---|
| Reading the selection | Accessibility API, otherwise a simulated Cmd+C | UI Automation, otherwise a simulated Ctrl+C | Simulated Ctrl+C; in a terminal the PRIMARY selection |
| Pasting | Clipboard and Cmd+V | Clipboard and Ctrl+V | Clipboard and Ctrl+V; in a terminal Ctrl+Shift+V |
| Permission | Accessibility | none | none |
| Pencil next to the text field | no, showing it would take the keyboard away | yes | no |

If macOS or Windows can't read the selection directly (often in browsers and Electron apps), Quill copies it and puts the clipboard back afterwards.

On **Linux** one thread owns the connection to the X server and the clipboard, because the clipboard there belongs to a running program and not to the system. The PRIMARY selection is not used outside terminals: an app can keep an old one, and Replace would then overwrite the wrong text. On Wayland none of this is possible, and Quill says so. `src/platform/linux/rules.rs` has the decisions, which are tested on every system.

## Threads

| Thread | Work |
|---|---|
| Main | All windows, the tray, the shortcut. Never waits for the network or the disk |
| Tokio workers | Engine, network, history |
| Windows only: caret hook and UI Automation | Where the text cursor is, for the pencil |

## History of the project

`docs/superpowers/` has the plans of the April 2026 rewrite. They describe that time, not the current state.
