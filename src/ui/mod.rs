//! Slint UI layer: bridge between `AppState`/`UiEvent`/`UiCommand` and the
//! generated Slint components.
//!
//! The `slint::include_modules!()` macro pulls in the Rust code that
//! `slint-build` emits from `src/ui/slint/*.slint`. Do NOT hand-edit the
//! generated output — change the `.slint` sources instead.
//!
//! - `overlay_window` — the floating card, summoned by the hotkey next to the
//!   selected text. `card` decides what it shows.
//! - `workspace_window` — persistent tabbed workspace.
//! - `pencil_window` — the pencil that floats next to a selection.

slint::include_modules!();

pub mod bridge;
mod card;
mod event_pump;
#[cfg(test)]
mod headless;
#[cfg(test)]
mod overlay_tests;
pub mod overlay_window;
pub mod pencil_controller;
pub mod pencil_window;
mod review;
mod settings;
mod workspace;
#[cfg(test)]
mod workspace_tests;
pub mod workspace_window;
