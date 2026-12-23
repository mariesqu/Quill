//! Tutor flows: explain a single history entry and generate a daily/weekly
//! lesson from history stats.
//!
//! A tutor request runs next to a finished primary result, so it has its own
//! operation slot and never touches the primary stream's state.

use std::future::Future;

use crate::core::{history, tutor};
use crate::state::app_state::{Operation, ToastKind};
use crate::state::UiEvent;

use super::{streaming, until_stopped, Engine, Settings};

/// Start a tutor request, silently replacing the running one.
fn start_tutor(engine: &Engine) -> Operation {
    engine.state().lock().unwrap().tutor.start()
}

/// Drive a tutor request and emit the event it produced, unless it was
/// stopped. Whoever stopped it has already told the user, if needed.
pub(super) async fn run_tutor(
    engine: &Engine,
    op: Operation,
    work: impl Future<Output = Option<UiEvent>>,
) {
    let event = until_stopped(&op, work).await.flatten();
    let mut s = engine.state().lock().unwrap();
    if s.tutor.is_current(&op) {
        s.tutor.stop();
        if let Some(event) = event {
            engine.emit(event);
        }
    }
}

fn tutor_disabled() -> UiEvent {
    UiEvent::Toast {
        kind: ToastKind::Warning,
        message: "Enable tutor.enabled in user.yaml to use this feature".into(),
    }
}

/// Explain a result the caller already has in hand.
///
/// `#[allow(dead_code)]` because only `tests/engine_integration.rs` calls it,
/// to drive the tutor without a history database; the app itself goes through
/// `explain_stored_entry` or the auto-explain in `finalize_result`.
#[allow(dead_code)]
pub async fn explain_entry(
    engine: Engine,
    entry_id: i64,
    original: String,
    output: String,
    mode: String,
    language: String,
) {
    let op = start_tutor(&engine);
    let settings = engine.settings();
    let work = explanation(&settings, entry_id, &original, &output, &mode, &language);
    run_tutor(&engine, op, work).await;
}

/// Explain an entry that is looked up in history first.
pub(super) async fn explain_stored_entry(engine: &Engine, entry_id: i64) {
    let settings = engine.settings();
    let op = start_tutor(engine);
    let work = async {
        // rusqlite calls are blocking, here and below. Hop them onto the
        // blocking pool so we don't stall a tokio worker on disk I/O.
        let entry = tokio::task::spawn_blocking(move || history::get_entry(entry_id))
            .await
            .map_err(anyhow::Error::from)
            .and_then(|entry| entry);
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                return Some(UiEvent::Error {
                    message: format!("This entry could not be read from history: {e}"),
                })
            }
        };
        explanation(
            &settings,
            entry.id,
            &entry.original_text,
            &entry.output_text,
            &entry.mode.unwrap_or_default(),
            &entry.language.unwrap_or_default(),
        )
        .await
    };
    run_tutor(engine, op, work).await;
}

/// The work of an explanation. `entry_id` 0 means "do not store it".
pub(super) async fn explanation(
    settings: &Settings,
    entry_id: i64,
    original: &str,
    output: &str,
    mode: &str,
    language: &str,
) -> Option<UiEvent> {
    if !settings.tutor_enabled() {
        return Some(tutor_disabled());
    }
    let user = tutor::build_explain_prompt(original, output, mode, language);
    let text = match streaming::run_silent_stream(settings, tutor::EXPLAIN_SYSTEM, &user).await {
        Ok(text) => text,
        Err(message) => return Some(UiEvent::Error { message }),
    };

    if entry_id > 0 {
        let for_db = text.clone();
        let saved =
            tokio::task::spawn_blocking(move || history::save_tutor_explanation(entry_id, &for_db))
                .await;
        match saved {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!("failed to save tutor explanation: {e}"),
            Err(e) => tracing::warn!("tutor explanation save task failed: {e}"),
        }
    }
    Some(UiEvent::TutorExplanation { entry_id, text })
}

pub async fn generate_lesson(engine: Engine, period: String) {
    let op = start_tutor(&engine);
    run_tutor(&engine, op, lesson(&engine.settings(), period)).await;
}

async fn lesson(settings: &Settings, period: String) -> Option<UiEvent> {
    if !settings.tutor_enabled() {
        return Some(tutor_disabled());
    }
    let days = if period == "daily" { 1 } else { 7 };
    let stats = match tokio::task::spawn_blocking(move || history::get_stats(days)).await {
        Ok(Ok(stats)) => stats,
        Ok(Err(e)) => {
            return Some(UiEvent::Error {
                message: format!("History error: {e}"),
            })
        }
        Err(e) => {
            return Some(UiEvent::Error {
                message: format!("History task failed: {e}"),
            })
        }
    };

    let user = tutor::build_lesson_prompt(&stats, &period);
    let text = match streaming::run_silent_stream(settings, tutor::LESSON_SYSTEM, &user).await {
        Ok(text) => text,
        Err(message) => return Some(UiEvent::Error { message }),
    };

    let lang = settings.config.tutor.lesson_language.clone();
    let period_for_db = period.clone();
    let for_db = text.clone();
    let saved =
        tokio::task::spawn_blocking(move || history::save_lesson(&period_for_db, &for_db, &lang))
            .await;
    match saved {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!("failed to save tutor lesson: {e}"),
        Err(e) => tracing::warn!("tutor lesson save task failed: {e}"),
    }
    Some(UiEvent::TutorLesson { period, text })
}
