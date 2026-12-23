//! Side-by-side comparison of two modes. Emits a single
//! `UiEvent::ComparisonResult` once BOTH arms complete.
//!
//! To the UI a compare is a stream without chunks: `StreamStart`, then either
//! `StreamError`, or `ComparisonResult` followed by `StreamDone` for the text
//! that Replace will paste.

use crate::state::{Source, UiEvent};

use super::{streaming, Engine};

pub async fn compare_modes(
    engine: Engine,
    mode_a: String,
    mode_b: String,
    language: String,
    source: Source,
) {
    let settings = engine.settings();
    let op = engine.start_primary("compare", &language, &source);
    let work = async {
        let ctx = engine.resolve_context().await;
        let selected = engine.if_current(&op, |s| s.selected_text.clone())?;
        let prompt = |mode: &str| {
            crate::core::prompt::build_prompt(
                &selected,
                mode,
                engine.modes(),
                &ctx,
                &language,
                &settings.config.persona,
                None,
            )
        };

        // Any failing arm fails the compare. A half-filled result would show
        // a blank panel that looks like success.
        let ((sys_a, usr_a), (sys_b, usr_b)) =
            both(&mode_a, prompt(&mode_a), &mode_b, prompt(&mode_b))?;
        let (result_a, result_b) = tokio::join!(
            streaming::run_silent_stream(&settings, &sys_a, &usr_a),
            streaming::run_silent_stream(&settings, &sys_b, &usr_b),
        );
        let (result_a, result_b) = both(&mode_a, result_a, &mode_b, result_b)?;

        engine.if_current(&op, |s| {
            // Seed Replace with mode A's output; an empty one keeps the
            // previous result.
            let (full_text, entry_id) = if result_a.is_empty() {
                (s.last_result.clone(), s.last_entry_id)
            } else {
                (result_a.clone(), None)
            };
            s.finish_stream(&full_text, entry_id);
            engine.emit(UiEvent::ComparisonResult {
                mode_a: mode_a.clone(),
                result_a,
                mode_b: mode_b.clone(),
                result_b,
            });
            engine.emit(UiEvent::StreamDone {
                full_text,
                entry_id,
            });
        })
    };
    engine.run_primary(&op, work).await;
}

/// Both values, or one message naming every arm that failed.
fn both<T>(
    mode_a: &str,
    a: Result<T, String>,
    mode_b: &str,
    b: Result<T, String>,
) -> Result<(T, T), String> {
    match (a, b) {
        (Ok(a), Ok(b)) => Ok((a, b)),
        (Err(a), Err(b)) => Err(format!("Compare failed: A: {a}; B: {b}")),
        (Err(e), _) => Err(format!("Mode '{mode_a}' failed: {e}")),
        (_, Err(e)) => Err(format!("Mode '{mode_b}' failed: {e}")),
    }
}
