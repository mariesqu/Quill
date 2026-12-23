//! Streaming helpers: pump a provider stream, filter <think> blocks, mirror
//! the text into `AppState` and emit the matching events.
//!
//! Nothing here handles cancellation: callers run these futures inside
//! `until_stopped`, which drops them, and every state write goes through
//! `Engine::if_current` (see "Operations" in `engine/mod.rs`).

use std::sync::Arc;

use futures_util::StreamExt;

use crate::core::history;
use crate::core::think_filter::ThinkFilter;
use crate::state::app_state::Operation;
use crate::state::UiEvent;

use super::{Engine, Settings};

/// Run one provider stream to completion, showing its text as it arrives.
/// Returns the full (filtered) text, or an error if the stream broke off; the
/// text shown until then stays visible but is no result.
pub(crate) async fn run_single_stream(
    engine: &Engine,
    settings: &Settings,
    op: &Operation,
    system: &str,
    user: &str,
) -> Result<String, String> {
    let mut full_text = String::new();
    let mut show = |visible: String| {
        if visible.is_empty() {
            return Ok(());
        }
        full_text.push_str(&visible);
        engine.if_current(op, |s| {
            s.push_chunk(&visible);
            engine.emit(UiEvent::StreamChunk { text: visible });
        })
    };

    let mut stream = settings.provider.stream_completion(system, user).await?;
    let mut filter = ThinkFilter::new();
    while let Some(token) = stream.next().await {
        show(filter.push(&token?))?;
    }
    show(filter.flush())?;
    Ok(full_text)
}

/// Persist a completed stream to history (if enabled), latch it onto
/// AppState, and emit `UiEvent::StreamDone`. If tutor auto-explain is on,
/// spawn the explanation in the background.
pub(crate) async fn finalize_result(
    engine: &Engine,
    settings: &Arc<Settings>,
    op: &Operation,
    original: &str,
    output: &str,
    mode: &str,
    language: &str,
) -> Result<(), String> {
    // Models often prepend blank lines after a stripped <think> block — trim
    // once here so Replace, history, and StreamDone all see the cleaned text.
    let output = output.trim();

    let entry_id = if settings.config.history.enabled {
        let app_hint = engine.if_current(op, |s| s.last_app_hint.clone())?;
        let persona_tone = settings.config.persona.tone.clone();
        let max_entries = settings.config.history.max_entries;
        // history::save_entry is blocking SQLite. Running it directly on
        // the tokio worker would stall the scheduler (tens of ms per
        // commit). Every other history call uses spawn_blocking; this
        // finalize path was the last holdout.
        let original_owned = original.to_string();
        let output_owned = output.to_string();
        let mode_owned = mode.to_string();
        let language_owned = language.to_string();
        tokio::task::spawn_blocking(move || {
            history::save_entry(
                &original_owned,
                &output_owned,
                &mode_owned,
                &language_owned,
                &app_hint,
                &persona_tone,
                max_entries,
            )
        })
        .await
        .ok()
        .and_then(|res| match res {
            Ok(id) => Some(id),
            Err(e) => {
                tracing::warn!("history save failed: {e}");
                None
            }
        })
    } else {
        None
    };

    // Start the tutor under the same lock, so an operation that supersedes
    // this one from here on also stops its explanation. A tutor that runs now
    // was asked for by the user during this run, and goes on.
    let auto_explain = settings.tutor_enabled() && settings.config.tutor.auto_explain;
    let explain = engine.if_current(op, |s| {
        s.finish_stream(output, entry_id);
        engine.emit(UiEvent::StreamDone {
            full_text: output.to_string(),
            entry_id,
        });
        entry_id
            .filter(|_| auto_explain && !s.tutor.is_running())
            .map(|id| (id, s.tutor.start()))
    })?;

    if let Some((entry_id, tutor_op)) = explain {
        let (engine, settings) = (engine.clone(), settings.clone());
        let original = original.to_string();
        let output = output.to_string();
        let mode = mode.to_string();
        let language = language.to_string();
        tokio::spawn(async move {
            let work = super::tutor_flow::explanation(
                &settings, entry_id, &original, &output, &mode, &language,
            );
            super::tutor_flow::run_tutor(&engine, tutor_op, work).await;
        });
    }
    Ok(())
}

/// Collect a whole stream without showing it. Used by compare and the tutor.
/// A stream that breaks off is an error.
pub(crate) async fn run_silent_stream(
    settings: &Settings,
    system: &str,
    user: &str,
) -> Result<String, String> {
    let mut stream = settings.provider.stream_completion(system, user).await?;
    let mut full = String::new();
    let mut filter = ThinkFilter::new();
    while let Some(token) = stream.next().await {
        full.push_str(&filter.push(&token?));
    }
    full.push_str(&filter.flush());
    Ok(full)
}
