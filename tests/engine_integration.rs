//! Tier 2 integration tests: engine orchestration with in-memory fakes.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use tokio::sync::{mpsc, Mutex as TokioMutex};

use common::fakes::{
    ContextGate, ControlledProvider, FakeCapture, FakeContext, FakeProvider, FakeReplace,
    GatedContext, ProviderCall,
};

use quill::core::config::{Config, Store};
use quill::core::modes::{ChainConfig, ModeConfig};
use quill::engine::Engine;
use quill::platform::permission::SettingsPage;
use quill::platform::traits::{CaptureResult, ContextProbe, TextCapture, TextReplace};
use quill::providers::Provider;
use quill::state::{AppState, FocusSnapshot, Form, Source, ToastKind, UiCommand, UiEvent};

/// Process-wide async mutex that serialises all `handle_hotkey` calls across
/// parallel integration tests. `HOTKEY_BUSY` is a process-level static, so
/// concurrent tests racing to reset + call it corrupt each other's state.
/// Uses `tokio::sync::Mutex` so the guard is safely held across `.await`.
static HOTKEY_SERIAL: OnceLock<TokioMutex<()>> = OnceLock::new();

/// Reset HOTKEY_BUSY and call handle_hotkey under the serial lock so parallel
/// tests don't race on the process-wide reentrancy guard.
async fn call_handle_hotkey(engine: quill::engine::Engine) {
    let lock = HOTKEY_SERIAL.get_or_init(|| TokioMutex::new(()));
    let _guard = lock.lock().await;
    quill::engine::hotkey_flow::reset_busy_for_test();
    quill::engine::hotkey_flow::handle_hotkey(engine).await;
}

/// Replace with the result as it is.
const REPLACE: UiCommand = UiCommand::ConfirmReplace { chosen: None };

fn test_modes() -> HashMap<String, ModeConfig> {
    let mut m = HashMap::new();
    m.insert(
        "rewrite".into(),
        ModeConfig {
            label: "Rewrite".into(),
            icon: "✍".into(),
            prompt: "Rewrite the following text: {text}".into(),
        },
    );
    m.insert(
        "translate".into(),
        ModeConfig {
            label: "Translate".into(),
            icon: "🌐".into(),
            prompt: "Translate to {language}: {text}".into(),
        },
    );
    m
}

fn test_chains() -> HashMap<String, ChainConfig> {
    let mut c = HashMap::new();
    c.insert(
        "polish".into(),
        ChainConfig {
            label: "Polish".into(),
            icon: "✨".into(),
            steps: vec!["rewrite".into(), "translate".into()],
            description: "Rewrite then translate".into(),
        },
    );
    c
}

fn test_config() -> Config {
    let mut cfg = Config::default();
    cfg.history.enabled = false;
    cfg.tutor.enabled = false;
    cfg.tutor.auto_explain = false;
    cfg
}

struct Harness {
    engine: Engine,
    state: Arc<Mutex<AppState>>,
    rx: mpsc::UnboundedReceiver<UiEvent>,
    replace: Arc<FakeReplace>,
}

fn build_harness(
    capture: Arc<dyn TextCapture>,
    context: Arc<dyn ContextProbe>,
    provider: Arc<dyn Provider>,
) -> Harness {
    build_harness_with(test_config(), capture, context, provider)
}

fn build_harness_with(
    config: Config,
    capture: Arc<dyn TextCapture>,
    context: Arc<dyn ContextProbe>,
    provider: Arc<dyn Provider>,
) -> Harness {
    // Every history call now fails before touching the disk, so no test can
    // reach the real ~/.quill even with history enabled.
    quill::core::history::HISTORY_USABLE.store(false, std::sync::atomic::Ordering::Release);

    let (tx, rx) = mpsc::unbounded_channel::<UiEvent>();
    let state = Arc::new(Mutex::new(AppState::new()));
    let replace = Arc::new(FakeReplace::default());
    let replace_dyn: Arc<dyn TextReplace> = replace.clone();
    let engine = Engine::new(
        config,
        test_modes(),
        test_chains(),
        state.clone(),
        tx,
        capture,
        replace_dyn,
        context,
        provider,
    );
    Harness {
        engine,
        state,
        rx,
        replace,
    }
}

async fn drain_events(rx: &mut mpsc::UnboundedReceiver<UiEvent>) -> Vec<UiEvent> {
    let mut out = Vec::new();
    // Small sleep to let spawn_blocking tasks complete, then yield.
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    tokio::task::yield_now().await;
    while let Ok(event) = rx.try_recv() {
        out.push(event);
    }
    out
}

#[tokio::test]
async fn hotkey_happy_path_emits_show_overlay_with_selected_text() {
    let capture: Arc<dyn TextCapture> = Arc::new(FakeCapture::with_text("Hello, world!"));
    let context: Arc<dyn ContextProbe> =
        Arc::new(FakeContext::with_app("notepad", "neutral", "general"));
    let provider: Arc<dyn Provider> = Arc::new(FakeProvider::with_chunks(Vec::<String>::new()));

    let mut h = build_harness(capture, context, provider);
    call_handle_hotkey(h.engine.clone()).await;

    let events = drain_events(&mut h.rx).await;
    assert_eq!(
        events.len(),
        1,
        "expected exactly one ShowOverlay, got {events:?}"
    );
    match &events[0] {
        UiEvent::ShowOverlay {
            text,
            context,
            suggestion,
            anchor_rect: _,
        } => {
            assert_eq!(text, "Hello, world!");
            assert_eq!(context.app, "notepad");
            assert!(
                suggestion.is_some(),
                "non-empty selection should carry a suggestion"
            );
        }
        other => panic!("expected ShowOverlay, got {other:?}"),
    }

    let s = h.state.lock().unwrap();
    assert_eq!(s.selected_text, "Hello, world!");
    assert_eq!(s.last_app_hint, "general");
}

#[tokio::test]
async fn hotkey_empty_selection_emits_show_overlay_without_suggestion() {
    let capture: Arc<dyn TextCapture> = Arc::new(FakeCapture::empty());
    let context: Arc<dyn ContextProbe> =
        Arc::new(FakeContext::with_app("explorer", "neutral", "general"));
    let provider: Arc<dyn Provider> = Arc::new(FakeProvider::with_chunks(Vec::<String>::new()));

    let mut h = build_harness(capture, context, provider);
    call_handle_hotkey(h.engine.clone()).await;

    let events = drain_events(&mut h.rx).await;
    assert_eq!(events.len(), 1);
    match &events[0] {
        UiEvent::ShowOverlay {
            text, suggestion, ..
        } => {
            assert!(text.is_empty());
            assert!(suggestion.is_none());
        }
        other => panic!("expected ShowOverlay, got {other:?}"),
    }
}

#[tokio::test]
async fn execute_mode_streams_and_emits_stream_done() {
    let capture: Arc<dyn TextCapture> = Arc::new(FakeCapture::with_text("Hello"));
    let context: Arc<dyn ContextProbe> = Arc::new(FakeContext::default());
    let provider: Arc<dyn Provider> =
        Arc::new(FakeProvider::with_chunks(vec!["Hola", " ", "mundo"]));

    let mut h = build_harness(capture, context, provider);

    // Simulate the hotkey path first so selected_text is populated.
    call_handle_hotkey(h.engine.clone()).await;
    // Drain the ShowOverlay.
    let _ = drain_events(&mut h.rx).await;

    h.engine
        .execute_mode("rewrite".into(), "auto".into(), Source::Card)
        .await;

    let events = drain_events(&mut h.rx).await;
    let kinds: Vec<_> = events
        .iter()
        .map(|e| match e {
            UiEvent::StreamStart { .. } => "start",
            UiEvent::StreamChunk { .. } => "chunk",
            UiEvent::StreamDone { .. } => "done",
            UiEvent::StreamError { .. } => "error",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds.first(), Some(&"start"));
    assert!(kinds.contains(&"chunk"));
    assert_eq!(kinds.last(), Some(&"done"));

    let s = h.state.lock().unwrap();
    assert!(s.is_done);
    assert!(!s.is_streaming);
    assert_eq!(s.last_result, "Hola mundo");
}

#[tokio::test]
async fn execute_mode_reports_provider_error() {
    let capture: Arc<dyn TextCapture> = Arc::new(FakeCapture::with_text("Hello"));
    let context: Arc<dyn ContextProbe> = Arc::new(FakeContext::default());
    let provider: Arc<dyn Provider> = Arc::new(FakeProvider::failing("network down"));

    let mut h = build_harness(capture, context, provider);
    call_handle_hotkey(h.engine.clone()).await;
    let _ = drain_events(&mut h.rx).await;

    h.engine
        .execute_mode("rewrite".into(), "auto".into(), Source::Card)
        .await;

    let events = drain_events(&mut h.rx).await;
    assert!(
        events.iter().any(
            |e| matches!(e, UiEvent::StreamError { message } if message.contains("network down"))
        ),
        "expected StreamError, got {events:?}"
    );
    assert!(!h.state.lock().unwrap().is_streaming);
}

#[tokio::test]
async fn execute_chain_emits_progress_per_step() {
    let capture: Arc<dyn TextCapture> = Arc::new(FakeCapture::with_text("Hello"));
    let context: Arc<dyn ContextProbe> = Arc::new(FakeContext::default());
    let provider: Arc<dyn Provider> = Arc::new(FakeProvider::with_chunks(vec!["ok"]));

    let mut h = build_harness(capture, context, provider);
    call_handle_hotkey(h.engine.clone()).await;
    let _ = drain_events(&mut h.rx).await;

    h.engine
        .execute_chain("polish".into(), "auto".into(), Source::Card)
        .await;

    let events = drain_events(&mut h.rx).await;
    let progress_events: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            UiEvent::ChainProgress { step, total, mode } => Some((*step, *total, mode.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        progress_events.len(),
        2,
        "two-step chain should emit 2 progress events"
    );
    assert_eq!(progress_events[0], (1, 2, "rewrite".to_string()));
    assert_eq!(progress_events[1], (2, 2, "translate".to_string()));

    assert!(events
        .iter()
        .any(|e| matches!(e, UiEvent::StreamDone { .. })));
}

#[tokio::test]
async fn compare_modes_emits_comparison_result() {
    let capture: Arc<dyn TextCapture> = Arc::new(FakeCapture::with_text("Hello"));
    let context: Arc<dyn ContextProbe> = Arc::new(FakeContext::default());
    let provider: Arc<dyn Provider> = Arc::new(FakeProvider::with_chunks(vec!["A-out"]));

    let mut h = build_harness(capture, context, provider);
    call_handle_hotkey(h.engine.clone()).await;
    let _ = drain_events(&mut h.rx).await;

    h.engine
        .handle_command(UiCommand::CompareModes {
            mode_a: "rewrite".into(),
            mode_b: "translate".into(),
            language: "auto".into(),
            source: Source::Card,
        })
        .await;

    let events = drain_events(&mut h.rx).await;
    let cmp = events.iter().find_map(|e| match e {
        UiEvent::ComparisonResult {
            mode_a,
            result_a,
            mode_b,
            result_b,
        } => Some((
            mode_a.clone(),
            result_a.clone(),
            mode_b.clone(),
            result_b.clone(),
        )),
        _ => None,
    });
    let (mode_a, result_a, mode_b, result_b) = cmp.expect("expected ComparisonResult");
    assert_eq!(mode_a, "rewrite");
    assert_eq!(mode_b, "translate");
    assert_eq!(result_a, "A-out");
    assert_eq!(result_b, "A-out"); // same fake provider for both arms

    let s = h.state.lock().unwrap();
    assert_eq!(s.last_result, "A-out");
}

#[tokio::test]
async fn confirm_replace_pastes_last_result() {
    let capture: Arc<dyn TextCapture> = Arc::new(FakeCapture::with_text("Hello"));
    let context: Arc<dyn ContextProbe> = Arc::new(FakeContext::default());
    let provider: Arc<dyn Provider> = Arc::new(FakeProvider::with_chunks(vec!["Hola mundo"]));

    let mut h = build_harness(capture, context, provider);
    call_handle_hotkey(h.engine.clone()).await;
    let _ = drain_events(&mut h.rx).await;

    h.engine
        .execute_mode("rewrite".into(), "auto".into(), Source::Card)
        .await;
    let _ = drain_events(&mut h.rx).await;

    h.engine.handle_command(REPLACE).await;

    assert_eq!(h.replace.last().as_deref(), Some("Hola mundo"));
}

/// Only Replace needs the whitespace around the selection: without it, the
/// result would touch the next word.
#[tokio::test]
async fn the_whitespace_around_a_selection_comes_back_only_with_replace() {
    for (before, after) in [("", " "), ("\t", "\r\n"), (" \u{a0}", "\n\n"), ("", "")] {
        let (provider, mut calls) = ControlledProvider::new();
        let mut h = build_harness(
            Arc::new(FakeCapture::with_text(&format!("{before}two words{after}"))),
            Arc::new(FakeContext::default()),
            Arc::new(provider),
        );
        call_handle_hotkey(h.engine.clone()).await;
        let events = drain_events(&mut h.rx).await;
        assert!(
            matches!(&events[..], [UiEvent::ShowOverlay { text, .. }] if text == "two words"),
            "{events:?}"
        );
        let run = tokio::spawn({
            let engine = h.engine.clone();
            async move { engine.handle_command(mode("rewrite")).await }
        });
        let call = within("a provider call", calls.recv()).await.unwrap();
        assert!(call.user.ends_with("\n---\ntwo words"), "{:?}", call.user);
        call.complete("result");
        run.await.unwrap();
        // Copy takes this text.
        let done = drain_events(&mut h.rx).await.pop();
        assert!(
            matches!(&done, Some(UiEvent::StreamDone { full_text, .. }) if full_text == "result"),
            "{done:?}"
        );
        h.engine.handle_command(REPLACE).await;
        let whole = |text: &str| Some(format!("{before}{text}{after}"));
        assert_eq!(h.replace.last(), whole("result"));
        h.engine.handle_command(replace_with("chosen")).await;
        assert_eq!(h.replace.last(), whole("chosen"));

        // The next text has nothing of it.
        call_handle_hotkey(h.engine.clone()).await;
        assert_eq!(h.state.lock().unwrap().margins, ["", ""]);
    }
}

#[tokio::test]
async fn a_selection_of_only_whitespace_is_no_selection() {
    let mut h = build_harness(
        Arc::new(FakeCapture::with_text(" \r\n\t")),
        Arc::new(FakeContext::default()),
        Arc::new(FakeProvider::with_chunks(Vec::<String>::new())),
    );
    call_handle_hotkey(h.engine.clone()).await;
    let events = drain_events(&mut h.rx).await;
    assert!(
        matches!(
            &events[..],
            [UiEvent::ShowOverlay { text, suggestion: None, .. }] if text.is_empty()
        ),
        "{events:?}"
    );
    assert_eq!(h.state.lock().unwrap().margins, ["", ""]);
}

/// The reason travels with its capture, so no other one can take it.
#[tokio::test]
async fn a_failed_capture_says_why_on_the_card() {
    let mut h = build_harness(
        Arc::new(FakeCapture::failing("no permission")),
        Arc::new(FakeContext::default()),
        Arc::new(FakeProvider::with_chunks(Vec::<String>::new())),
    );
    for (reasons, why) in [(1, "it failed"), (0, "nothing was selected")] {
        call_handle_hotkey(h.engine.clone()).await;
        let events = drain_events(&mut h.rx).await;
        assert!(matches!(events[0], UiEvent::ShowOverlay { .. }));
        let is_reason =
            |e: &&UiEvent| matches!(e, UiEvent::Error { message } if message == "no permission");
        assert_eq!(events.iter().filter(is_reason).count(), reasons, "{why}");
        assert_eq!(events.len(), 1 + reasons);
    }
}

/// The first time, macOS asks for the permission itself. The card would cover
/// the question; it follows with the next press.
#[tokio::test]
async fn the_card_never_covers_the_question_of_the_system() {
    let asked = CaptureResult {
        system_asks: true,
        ..CaptureResult::default()
    };
    let refused = CaptureResult {
        failure: Some("turn on Quill".into()),
        page: Some(SettingsPage::Accessibility),
        ..CaptureResult::default()
    };
    for (capture, cards) in [(asked, 0), (refused, 1)] {
        let mut h = build_harness(
            Arc::new(FakeCapture::returning(capture)),
            Arc::new(FakeContext::default()),
            Arc::new(FakeProvider::with_chunks(Vec::<String>::new())),
        );
        call_handle_hotkey(h.engine.clone()).await;
        let events = drain_events(&mut h.rx).await;
        assert_eq!(events.len(), 2 * cards, "{events:?}");
        if let Some(event) = events.last() {
            let page = SettingsPage::Accessibility;
            assert!(matches!(
                event,
                UiEvent::PermissionMissing { message, page: p } if message == "turn on Quill" && *p == page
            ));
        }
    }
}

/// A Replace with only some of the changes of the result.
fn replace_with(chosen: &str) -> UiCommand {
    let chosen = Some(chosen.into());
    UiCommand::ConfirmReplace { chosen }
}

#[tokio::test]
async fn replace_pastes_what_the_user_chose_and_keeps_the_result() {
    let mut h = harness_with_failing_replace().await;
    h.engine.handle_command(replace_with("Hello mundo")).await;
    let events = drain_events(&mut h.rx).await;
    assert!(
        matches!(
            &events[..],
            [UiEvent::DismissOverlay, UiEvent::ReplaceFailed { result, .. }]
                if result == "Hello mundo"
        ),
        "{events:?}"
    );

    *h.replace.failure.lock().unwrap() = None;
    h.engine.handle_command(replace_with("Hello mundo")).await;
    assert_eq!(h.replace.last().as_deref(), Some("Hello mundo"));
    assert_eq!(h.state.lock().unwrap().last_result, "Hola mundo");

    // There is nothing to choose from before there is a result.
    h.state.lock().unwrap().reset_session();
    h.engine.handle_command(replace_with("other")).await;
    assert_eq!(h.replace.pasted.lock().unwrap().len(), 1);
}

/// The palette window is gone, but the setting is still in many user.yaml files.
#[test]
fn a_config_with_the_old_palette_hotkey_still_loads() {
    for value in ["\"Ctrl+Shift+P\"", "\"\"", "null", "not-a-hotkey"] {
        let yaml = format!("hotkey: Ctrl+Alt+Q\nhotkey_palette: {value}\nlanguage: fr\n");
        let config: Config = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(config.hotkey.as_deref(), Some("Ctrl+Alt+Q"), "{value}");
        assert_eq!(config.language, "fr", "{value}");
    }
}

/// A finished "Hola mundo" whose Replace is going to fail.
async fn harness_with_failing_replace() -> Harness {
    let mut h = build_harness(
        Arc::new(FakeCapture::with_text("Hello")),
        Arc::new(FakeContext::default()),
        Arc::new(FakeProvider::with_chunks(vec!["Hola mundo"])),
    );
    call_handle_hotkey(h.engine.clone()).await;
    h.engine
        .execute_mode("rewrite".into(), "auto".into(), Source::Card)
        .await;
    let _ = drain_events(&mut h.rx).await;
    h.replace.fail_with("the app you were using has quit");
    h
}

#[tokio::test]
async fn replace_goes_to_the_window_the_text_came_from() {
    let h = harness_with_failing_replace().await;
    let target = FocusSnapshot { window: 7 };
    h.state.lock().unwrap().focus_target = Some(target);

    // Also after a failure: a second attempt must not guess.
    h.engine.handle_command(REPLACE).await;
    h.engine.handle_command(REPLACE).await;

    let targets = h.replace.targets.lock().unwrap();
    let windows: Vec<_> = targets.iter().map(|t| t.map(|t| t.window)).collect();
    assert_eq!(windows, [Some(7), Some(7)]);
}

#[tokio::test]
async fn an_entry_that_cannot_be_explained_is_reported() {
    // No history database is open in tests, so the lookup fails.
    quill::core::history::HISTORY_USABLE.store(false, std::sync::atomic::Ordering::Release);
    let mut h = harness_with_failing_replace().await;

    h.engine
        .handle_command(UiCommand::RequestTutorExplain { entry_id: 42 })
        .await;

    let events = drain_events(&mut h.rx).await;
    assert!(
        matches!(
            &events[..],
            [UiEvent::Error { message }] if message.contains("could not be read from history")
        ),
        "{events:?}"
    );
}

#[tokio::test]
async fn failed_replace_returns_the_result_with_the_reason() {
    let mut h = harness_with_failing_replace().await;

    h.engine.handle_command(REPLACE).await;

    let events = drain_events(&mut h.rx).await;
    assert!(
        matches!(
            &events[..],
            [
                UiEvent::DismissOverlay,
                UiEvent::ReplaceFailed { result, message, page: None, is_unsure: false },
            ] if result == "Hola mundo" && message == "the app you were using has quit"
        ),
        "{events:?}"
    );

    // The result is still there, so a second Replace can succeed.
    *h.replace.failure.lock().unwrap() = None;
    h.engine.handle_command(REPLACE).await;
    assert_eq!(h.replace.last().as_deref(), Some("Hola mundo"));
}

#[tokio::test]
async fn failed_replace_does_not_bring_an_old_result_into_a_new_capture() {
    let mut h = harness_with_failing_replace().await;
    let replacing = {
        let engine = h.engine.clone();
        tokio::spawn(async move { engine.handle_command(REPLACE).await })
    };
    settle().await; // the card is hidden, the paste not yet tried
    call_handle_hotkey(h.engine.clone()).await;
    replacing.await.unwrap();

    let events = drain_events(&mut h.rx).await;
    assert!(
        matches!(
            &events[..],
            [
                UiEvent::DismissOverlay,
                UiEvent::ShowOverlay { .. },
                UiEvent::Error { message },
            ] if message == "Your text was not replaced: the app you were using has quit"
        ),
        "{events:?}"
    );
}

// ── Cancellation and supersession ─────────────────────────────────────────

/// Await something the engine must do. The timeout only bounds a failure.
async fn within<T>(what: &str, fut: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(5), fut)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// Let every runnable task run until it waits for something. Enough because
/// `#[tokio::test]` is single-threaded and the fakes never use timers.
async fn settle() {
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
}

/// What the UI shows, following the rules of `ui::bridge`.
#[derive(Default)]
struct Ui {
    streaming: bool,
    done: bool,
    buffer: String,
    result: String,
}

/// Harness with a `ControlledProvider`, "Hello" selected, and commands
/// running as separate tasks like in `main.rs`.
struct Live {
    h: Harness,
    calls: mpsc::UnboundedReceiver<ProviderCall>,
    ui: Ui,
}

impl Live {
    fn new() -> Self {
        Self::with(test_config(), Arc::new(FakeContext::default()))
    }

    fn gated() -> (Self, ContextGate) {
        let (context, gate) = GatedContext::new();
        (Self::with(test_config(), Arc::new(context)), gate)
    }

    fn with(config: Config, context: Arc<dyn ContextProbe>) -> Self {
        let (provider, calls) = ControlledProvider::new();
        let h = build_harness_with(
            config,
            Arc::new(FakeCapture::with_text("Captured")),
            context,
            Arc::new(provider),
        );
        h.state.lock().unwrap().selected_text = "Hello".into();
        Self {
            h,
            calls,
            ui: Ui::default(),
        }
    }

    fn spawn(&self, cmd: UiCommand) -> tokio::task::JoinHandle<()> {
        let engine = self.h.engine.clone();
        tokio::spawn(async move { engine.handle_command(cmd).await })
    }

    async fn call(&mut self) -> ProviderCall {
        within("a provider call", self.calls.recv()).await.unwrap()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, AppState> {
        self.h.state.lock().unwrap()
    }

    /// Settle, apply all pending events to `ui` and return them.
    async fn events(&mut self) -> Vec<UiEvent> {
        settle().await;
        let mut out = Vec::new();
        while let Ok(event) = self.h.rx.try_recv() {
            match &event {
                UiEvent::StreamStart { .. } => {
                    self.ui.streaming = true;
                    self.ui.done = false;
                    self.ui.buffer.clear();
                }
                UiEvent::StreamChunk { .. } => {
                    let buffer = self.state().stream_buffer.clone();
                    self.ui.buffer = buffer;
                }
                UiEvent::StreamDone { full_text, .. } => {
                    self.ui.streaming = false;
                    self.ui.done = true;
                    self.ui.buffer = full_text.clone();
                    self.ui.result = full_text.clone();
                }
                UiEvent::StreamError { .. } => {
                    self.ui.streaming = false;
                    self.ui.done = false;
                }
                UiEvent::StreamCancelled | UiEvent::DismissOverlay => {
                    self.ui.streaming = false;
                    self.ui.done = false;
                    self.ui.buffer.clear();
                }
                _ => {}
            }
            out.push(event);
        }
        out
    }

    /// Finish the next provider call, if there is one.
    async fn call_or_end(&mut self) {
        settle().await;
        if let Ok(call) = self.calls.try_recv() {
            call.complete("two");
        }
    }

    async fn no_provider_call(&mut self) {
        settle().await;
        if let Ok(call) = self.calls.try_recv() {
            panic!("unexpected provider call: {}", call.user);
        }
    }
}

fn mode(id: &str) -> UiCommand {
    UiCommand::ExecuteMode {
        mode: id.into(),
        language: "auto".into(),
        source: Source::Card,
    }
}

fn chain() -> UiCommand {
    UiCommand::ExecuteChain {
        chain_id: "polish".into(),
        language: "auto".into(),
        source: Source::Card,
    }
}

fn compare(a: &str, b: &str) -> UiCommand {
    UiCommand::CompareModes {
        mode_a: a.into(),
        mode_b: b.into(),
        language: "auto".into(),
        source: Source::Card,
    }
}

/// Short names for the events of one stream, with their text.
fn trace(events: &[UiEvent]) -> Vec<String> {
    events
        .iter()
        .map(|e| match e {
            UiEvent::StreamStart { mode, .. } => format!("start {mode}"),
            UiEvent::StreamChunk { text } => format!("chunk {text}"),
            UiEvent::StreamDone { full_text, .. } => format!("done {full_text}"),
            UiEvent::StreamError { message } => format!("error {message}"),
            UiEvent::StreamCancelled => "cancelled".into(),
            UiEvent::DismissOverlay => "dismiss".into(),
            UiEvent::ChainProgress { step, total, mode } => {
                format!("step {step}/{total} {mode}")
            }
            UiEvent::ComparisonResult {
                result_a, result_b, ..
            } => format!("compared {result_a} | {result_b}"),
            UiEvent::Toast { kind, message } => format!("toast {kind:?} {message}"),
            UiEvent::ShowOverlay { text, .. } => format!("show {text}"),
            other => format!("{other:?}"),
        })
        .collect()
}

// Defect 1

#[tokio::test]
async fn predecessor_connecting_after_its_successor_stays_silent() {
    let mut t = Live::new();
    let a_task = t.spawn(mode("rewrite"));
    let mut a = t.call().await;
    let b_task = t.spawn(mode("translate"));
    let mut b = t.call().await;
    b.connect();
    b.chunk("b1 ");
    settle().await;

    a.connect();
    a.chunk("A TEXT");
    settle().await;
    b.chunk("b2");
    drop((a, b));
    within("both streams", async { (a_task.await, b_task.await) })
        .await
        .0
        .unwrap();

    let events = t.events().await;
    assert_eq!(
        trace(&events),
        [
            "start rewrite",
            "start translate",
            "chunk b1 ",
            "chunk b2",
            "done b1 b2"
        ]
    );
    let s = t.state();
    assert_eq!(s.last_result, "b1 b2");
    assert_eq!(s.stream_buffer, "b1 b2");
    assert!(s.is_done && !s.is_streaming);
}

#[tokio::test]
async fn predecessor_connecting_before_its_successor_stays_silent() {
    let mut t = Live::new();
    t.spawn(mode("rewrite"));
    let mut a = t.call().await;
    t.spawn(mode("translate"));
    let b = t.call().await;
    a.connect();
    a.chunk("A TEXT");
    settle().await;
    assert!(t.state().is_streaming);
    assert_eq!(t.state().stream_buffer, "");

    b.complete("b");
    let events = t.events().await;
    assert_eq!(
        trace(&events),
        ["start rewrite", "start translate", "chunk b", "done b"]
    );
}

#[tokio::test]
async fn predecessor_failing_to_connect_does_not_fail_its_successor() {
    let mut t = Live::new();
    t.spawn(mode("rewrite"));
    let mut a = t.call().await;
    t.spawn(mode("translate"));
    let b = t.call().await;
    a.fail("network down");
    settle().await;
    assert!(t.state().is_streaming);

    b.complete("b");
    let events = t.events().await;
    assert_eq!(
        trace(&events),
        ["start rewrite", "start translate", "chunk b", "done b"]
    );
}

#[tokio::test]
async fn replacing_a_running_stream_shows_no_cancelled_toast() {
    let mut t = Live::new();
    t.spawn(mode("rewrite"));
    let mut a = t.call().await;
    a.connect();
    a.chunk("a");
    settle().await;
    t.spawn(mode("translate"));
    t.call().await.complete("b");
    let events = t.events().await;
    assert_eq!(
        trace(&events),
        [
            "start rewrite",
            "chunk a",
            "start translate",
            "chunk b",
            "done b"
        ]
    );
}

// Defect 2

#[tokio::test]
async fn user_cancel_while_connecting_takes_effect_immediately() {
    let mut t = Live::new();
    let task = t.spawn(mode("rewrite"));
    let mut call = t.call().await;

    t.h.engine.handle_command(UiCommand::CancelStream).await;
    assert!(!t.state().is_streaming);
    within("the connect future to be dropped", call.connect_dropped()).await;
    within("the operation to end", task).await.unwrap();

    t.h.engine.handle_command(UiCommand::CancelStream).await;
    let events = t.events().await;
    assert_eq!(trace(&events), ["start rewrite", "cancelled"]);
}

#[tokio::test]
async fn user_cancel_while_resolving_context_takes_effect_immediately() {
    for cmd in [mode("rewrite"), chain(), compare("rewrite", "translate")] {
        let (mut t, mut gate) = Live::gated();
        let task = t.spawn(cmd);
        within("the context probe", gate.entered.recv()).await;

        t.h.engine.handle_command(UiCommand::CancelStream).await;
        assert!(!t.state().is_streaming);
        let events = t.events().await;
        assert_eq!(trace(&events)[1..], ["cancelled"]);

        gate.release.send(()).unwrap();
        within("the operation to end", task).await.unwrap();
        t.no_provider_call().await;
        assert!(t.events().await.is_empty());
        assert!(!t.state().is_streaming);
    }
}

#[tokio::test]
async fn user_cancel_mid_stream_emits_one_cancelled() {
    let mut t = Live::new();
    let task = t.spawn(mode("rewrite"));
    let mut call = t.call().await;
    call.connect();
    call.chunk("partial");
    settle().await;
    t.h.engine.handle_command(UiCommand::CancelStream).await;
    call.chunk("late");
    within("the operation to end", task).await.unwrap();
    let events = t.events().await;
    assert_eq!(
        trace(&events),
        ["start rewrite", "chunk partial", "cancelled"]
    );
    assert!(!t.state().is_streaming && !t.state().is_done);
}

#[tokio::test]
async fn cancel_with_nothing_running_does_not_affect_the_next_stream() {
    let mut t = Live::new();
    t.h.engine.handle_command(UiCommand::CancelStream).await;
    t.spawn(mode("rewrite"));
    t.call().await.complete("ok");
    let events = t.events().await;
    assert_eq!(trace(&events), ["start rewrite", "chunk ok", "done ok"]);
}

// Defect 3

#[tokio::test]
async fn each_chain_step_starts_from_an_empty_buffer() {
    let mut t = Live::new();
    t.spawn(chain());
    t.call().await.complete("first");
    let mut second = t.call().await;
    assert!(second.user.ends_with("first"));
    t.events().await;
    assert_eq!(t.state().stream_buffer, "");
    assert_eq!(t.ui.buffer, "", "step 1's text must leave the UI");
    assert!(t.ui.streaming);

    second.connect();
    second.chunk("sec");
    t.events().await;
    assert_eq!(t.ui.buffer, "sec");

    second.chunk("ond");
    drop(second);
    t.events().await;
    assert_eq!(t.ui.result, "second");
    let s = t.state();
    assert_eq!(s.stream_buffer, "second");
    assert_eq!(s.last_result, "second");
    assert_eq!(s.selected_text, "Hello");
    assert!(s.chain_progress.is_none());
}

// Defect 4

#[tokio::test]
async fn superseded_chain_does_not_start_its_next_step() {
    let mut t = Live::new();
    t.spawn(chain());
    let a = t.call().await;
    t.spawn(mode("translate"));
    let b = t.call().await;
    a.complete("first");
    t.no_provider_call().await;

    b.complete("b");
    let events = t.events().await;
    assert_eq!(
        trace(&events),
        [
            "start chain:polish",
            "step 1/2 rewrite",
            "start translate",
            "chunk b",
            "done b"
        ]
    );
}

#[tokio::test]
async fn chain_superseded_while_resolving_context_never_calls_the_provider() {
    let (mut t, mut gate) = Live::gated();
    let a_task = t.spawn(chain());
    within("the chain's probe", gate.entered.recv()).await;
    t.spawn(mode("translate"));
    settle().await;
    gate.release.send(()).unwrap();
    within("the chain to end", a_task).await.unwrap();

    within("the mode's probe", gate.entered.recv()).await;
    gate.release.send(()).unwrap();
    let b = t.call().await;
    t.no_provider_call().await;
    b.complete("b");
    let events = t.events().await;
    assert_eq!(
        trace(&events)[1..],
        ["start translate", "chunk b", "done b"]
    );
}

#[tokio::test]
async fn superseded_chain_keeps_its_hands_off_the_successors_session() {
    let mut t = Live::new();
    t.spawn(chain());
    let mut a = t.call().await;
    // The overlay writes the edited text right before it sends the command.
    t.state().selected_text = "Edited".into();
    t.spawn(chain());
    let b = t.call().await;
    a.fail("network down");
    settle().await;
    {
        let s = t.state();
        assert_eq!(s.selected_text, "Edited");
        assert_eq!(s.chain_progress.as_ref().map(|p| p.step), Some(1));
        assert!(s.is_streaming);
    }
    b.complete("b1");
    t.call().await.complete("b2");
    t.events().await;
    assert_eq!(t.state().last_result, "b2");
    assert_eq!(t.state().selected_text, "Edited");
}

#[tokio::test]
async fn successor_of_a_chain_works_on_the_original_selection() {
    let mut t = Live::new();
    t.spawn(chain());
    t.call().await.complete("intermediate");
    let _second = t.call().await;
    t.spawn(mode("translate"));
    let b = t.call().await;
    assert!(b.user.ends_with("Hello"), "prompt was {:?}", b.user);
    assert!(t.state().chain_progress.is_none());
}

#[tokio::test]
async fn cancelled_chain_restores_the_selection_and_stops() {
    let mut t = Live::new();
    t.spawn(chain());
    t.call().await.complete("intermediate");
    let mut second = t.call().await;
    second.connect();
    settle().await;
    t.h.engine.handle_command(UiCommand::CancelStream).await;
    drop(second);
    t.no_provider_call().await;
    let events = t.events().await;
    assert_eq!(trace(&events).last().unwrap(), "cancelled");
    let s = t.state();
    assert_eq!(s.selected_text, "Hello");
    assert!(s.chain_progress.is_none());
    assert!(!s.is_streaming);
}

#[tokio::test]
async fn new_capture_silences_the_running_chain() {
    let mut t = Live::new();
    t.spawn(chain());
    t.call().await.complete("intermediate");
    let second = t.call().await;
    t.events().await;

    call_handle_hotkey(t.h.engine.clone()).await;
    second.complete("late");
    let events = t.events().await;
    assert_eq!(trace(&events), ["show Captured"]);
    let s = t.state();
    assert_eq!(s.selected_text, "Captured");
    assert_eq!(s.last_result, "");
    assert!(!s.is_streaming && !s.is_done);
}

// Defect 5

#[tokio::test]
async fn compare_tells_the_ui_when_it_starts_and_ends() {
    let mut t = Live::new();
    t.spawn(compare("rewrite", "translate"));
    let a = t.call().await;
    let b = t.call().await;
    t.events().await;
    assert!(t.ui.streaming && t.state().is_streaming);

    a.complete("A");
    b.complete("B");
    let events = t.events().await;
    assert_eq!(trace(&events), ["compared A | B", "done A"]);
    assert!(!t.ui.streaming && t.ui.done);
    assert_eq!(t.ui.result, "A");
    let s = t.state();
    assert!(!s.is_streaming && s.is_done);
    assert_eq!(s.last_result, "A");
}

#[tokio::test]
async fn compare_prompt_error_ends_the_streaming_state() {
    for (a, b, message) in [
        ("nope", "rewrite", "Mode 'nope' failed: Unknown mode: nope"),
        ("rewrite", "nope", "Mode 'nope' failed: Unknown mode: nope"),
        (
            "x",
            "y",
            "Compare failed: A: Unknown mode: x; B: Unknown mode: y",
        ),
    ] {
        let mut t = Live::new();
        within("compare", t.spawn(compare(a, b))).await.unwrap();
        let events = t.events().await;
        assert_eq!(
            trace(&events),
            ["start compare".to_string(), format!("error {message}")]
        );
        assert!(!t.ui.streaming && !t.state().is_streaming);
        t.no_provider_call().await;
    }
}

#[tokio::test]
async fn compare_provider_error_ends_the_streaming_state() {
    let mut t = Live::new();
    t.spawn(compare("rewrite", "translate"));
    let a = t.call().await;
    let mut b = t.call().await;
    a.complete("A");
    b.fail("network down");
    let events = t.events().await;
    assert_eq!(
        trace(&events),
        [
            "start compare",
            "error Mode 'translate' failed: network down"
        ]
    );
    assert!(!t.ui.streaming && !t.state().is_streaming);
}

#[tokio::test]
async fn user_cancel_stops_both_compare_arms() {
    let mut t = Live::new();
    let task = t.spawn(compare("rewrite", "translate"));
    let mut a = t.call().await;
    let mut b = t.call().await;
    a.connect();
    t.h.engine.handle_command(UiCommand::CancelStream).await;
    within("arm B to be dropped", b.connect_dropped()).await;
    within("compare to end", task).await.unwrap();
    let events = t.events().await;
    assert_eq!(trace(&events).last().unwrap(), "cancelled");
    assert_eq!(
        trace(&events).iter().filter(|e| *e == "cancelled").count(),
        1
    );
    assert!(!t.state().is_streaming);
}

// Defect 6

/// One blocking thread, so the test controls when A's history save finishes.
#[test]
fn result_superseded_while_being_saved_is_not_published() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    rt.block_on(async {
        let mut config = test_config();
        config.history.enabled = true;
        let mut t = Live::with(config, Arc::new(FakeContext::default()));
        t.spawn(mode("rewrite"));
        let a = t.call().await;

        let (release, blocked) = std::sync::mpsc::channel::<()>();
        tokio::task::spawn_blocking(move || blocked.recv());
        a.complete("a");
        settle().await; // A's save now waits for the blocking thread
        t.spawn(mode("translate"));
        settle().await;
        drop(release);

        let b = t.call().await;
        settle().await;
        assert!(t.state().is_streaming && !t.state().is_done);
        assert_eq!(t.state().last_result, "");
        b.complete("b");
        within("B's result", async {
            while !t.state().is_done {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let events = t.events().await;
        assert_eq!(
            trace(&events),
            [
                "start rewrite",
                "chunk a",
                "start translate",
                "chunk b",
                "done b"
            ]
        );
    });
}

#[tokio::test]
async fn dismiss_stops_a_stream_that_is_still_connecting() {
    let mut t = Live::new();
    let task = t.spawn(mode("rewrite"));
    let mut call = t.call().await;
    t.h.engine.handle_command(UiCommand::Dismiss).await;
    within("the connect future to be dropped", call.connect_dropped()).await;
    within("the operation to end", task).await.unwrap();
    let events = t.events().await;
    assert_eq!(trace(&events), ["start rewrite", "dismiss"]);
    assert!(!t.state().is_streaming && !t.state().is_done);
}

#[tokio::test]
async fn a_run_in_the_workspace_uses_its_own_text_and_says_where_it_is() {
    let text = "typed in the workspace".to_string();
    for command in [
        UiCommand::ExecuteMode {
            mode: "rewrite".into(),
            language: "auto".into(),
            source: Source::Workspace { text: text.clone() },
        },
        UiCommand::ExecuteChain {
            chain_id: "polish".into(),
            language: "auto".into(),
            source: Source::Workspace { text: text.clone() },
        },
        UiCommand::CompareModes {
            mode_a: "rewrite".into(),
            mode_b: "translate".into(),
            language: "auto".into(),
            source: Source::Workspace { text: text.clone() },
        },
    ] {
        let mut t = Live::new();
        t.state().focus_target = Some(FocusSnapshot { window: 7 });
        t.spawn(command);
        let first = t.call().await;
        assert!(first.user.ends_with(&text), "{}", first.user);
        first.complete("one");
        t.call_or_end().await;
        let events = t.events().await;
        let places: Vec<bool> = events
            .iter()
            .filter_map(|e| match e {
                UiEvent::StreamStart { in_workspace, .. } => Some(*in_workspace),
                _ => None,
            })
            .collect();
        assert!(
            !places.is_empty() && places.iter().all(|p| *p),
            "{events:?}"
        );
        assert!(
            t.state().focus_target.is_none(),
            "the result must not replace what was captured elsewhere"
        );
    }
    let mut t = Live::new();
    t.spawn(mode("rewrite"));
    assert!(t.call().await.user.ends_with("Hello"));
    assert!(matches!(
        t.events().await[0],
        UiEvent::StreamStart {
            in_workspace: false,
            ..
        }
    ));
}

// Tutor contract

/// A finished primary result plus a tutor explanation waiting to connect.
async fn tutor_over_a_result() -> (Live, tokio::task::JoinHandle<()>, ProviderCall) {
    let mut config = test_config();
    config.history.enabled = true;
    config.tutor.enabled = true;
    let mut t = Live::with(config, Arc::new(FakeContext::default()));
    let primary = t.spawn(mode("rewrite"));
    t.call().await.complete("primary");
    within("the primary stream", primary).await.unwrap();
    t.events().await;
    // Entry id 0 means "do not store the explanation".
    let tutor = tokio::spawn(quill::engine::tutor_flow::explain_entry(
        t.h.engine.clone(),
        0,
        "Hello".into(),
        "primary".into(),
        "rewrite".into(),
        "auto".into(),
    ));
    let call = t.call().await;
    (t, tutor, call)
}

#[tokio::test]
async fn tutor_explanation_is_published() {
    let (mut t, _tutor, call) = tutor_over_a_result().await;
    call.complete("because");
    let events = t.events().await;
    assert!(
        matches!(&events[..], [UiEvent::TutorExplanation { entry_id: 0, text }] if text == "because"),
        "got {events:?}"
    );
    // The tutor is over: a cancel has nothing left to report.
    t.h.engine.handle_command(UiCommand::CancelStream).await;
    assert!(t.events().await.is_empty());
}

#[tokio::test]
async fn user_cancel_of_a_tutor_keeps_the_primary_result() {
    let (mut t, tutor, mut call) = tutor_over_a_result().await;
    t.h.engine.handle_command(UiCommand::CancelStream).await;
    within("the tutor call to be dropped", call.connect_dropped()).await;
    within("the tutor to end", tutor).await.unwrap();
    let events = t.events().await;
    assert!(
        matches!(&events[..], [UiEvent::Toast { kind: ToastKind::Info, message }] if message == "Cancelled"),
        "got {events:?}"
    );
    assert!(t.ui.done && t.state().is_done);
    assert_eq!(t.state().last_result, "primary");
}

#[tokio::test]
async fn new_stream_stops_the_tutor_silently() {
    let (mut t, tutor, mut call) = tutor_over_a_result().await;
    t.spawn(mode("translate"));
    within("the tutor call to be dropped", call.connect_dropped()).await;
    within("the tutor to end", tutor).await.unwrap();
    t.call().await.complete("next");
    within("B's result", async {
        while t.state().last_result != "next" {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let events = t.events().await;
    assert_eq!(
        trace(&events),
        ["start translate", "chunk next", "done next"]
    );
}

#[tokio::test]
async fn newer_tutor_replaces_the_older_one_silently() {
    let (mut t, tutor, mut call) = tutor_over_a_result().await;
    tokio::spawn(quill::engine::tutor_flow::explain_entry(
        t.h.engine.clone(),
        0,
        "Hello".into(),
        "primary".into(),
        "rewrite".into(),
        "auto".into(),
    ));
    let newer = t.call().await;
    within("the older tutor to be dropped", call.connect_dropped()).await;
    within("the older tutor to end", tutor).await.unwrap();
    newer.complete("newer");
    let events = t.events().await;
    assert!(
        matches!(&events[..], [UiEvent::TutorExplanation { text, .. }] if text == "newer"),
        "got {events:?}"
    );
}

// Streams that break off

#[tokio::test]
async fn broken_stream_is_an_error_and_leaves_nothing_to_replace() {
    let mut config = test_config();
    config.history.enabled = true;
    config.tutor.enabled = true;
    config.tutor.auto_explain = true;
    let mut t = Live::with(config, Arc::new(FakeContext::default()));
    t.spawn(mode("rewrite"));
    t.call().await.break_off("partial", "cut off");
    let events = t.events().await;
    assert_eq!(
        trace(&events),
        ["start rewrite", "chunk partial", "error cut off"]
    );
    assert!(!t.ui.streaming && !t.ui.done);
    assert_eq!(t.ui.buffer, "partial", "text already shown stays visible");
    {
        let s = t.state();
        assert!(!s.is_streaming && !s.is_done);
        assert_eq!(s.last_result, "");
        assert_eq!(s.last_entry_id, None);
    }
    t.no_provider_call().await;
    t.h.engine.handle_command(REPLACE).await;
    assert_eq!(t.h.replace.last(), None);
}

#[tokio::test]
async fn broken_chain_step_stops_the_chain() {
    let mut t = Live::new();
    t.spawn(chain());
    t.call().await.break_off("partial", "cut off");
    let events = t.events().await;
    assert_eq!(
        trace(&events),
        [
            "start chain:polish",
            "step 1/2 rewrite",
            "chunk partial",
            "error cut off"
        ]
    );
    t.no_provider_call().await;
    assert_eq!(t.state().last_result, "");
}

#[tokio::test]
async fn compare_with_a_broken_arm_reports_the_error() {
    let mut t = Live::new();
    t.spawn(compare("rewrite", "translate"));
    let a = t.call().await;
    let b = t.call().await;
    a.complete("A");
    b.break_off("partial", "cut off");
    let events = t.events().await;
    assert_eq!(
        trace(&events),
        ["start compare", "error Mode 'translate' failed: cut off"]
    );
    assert!(!t.ui.streaming && !t.state().is_done);
    assert_eq!(t.state().last_result, "");
}

#[tokio::test]
async fn broken_tutor_stream_is_reported_and_keeps_the_primary_result() {
    let (mut t, _tutor, call) = tutor_over_a_result().await;
    call.break_off("partial", "cut off");
    let events = t.events().await;
    assert!(
        matches!(&events[..], [UiEvent::Error { message }] if message == "cut off"),
        "got {events:?}"
    );
    assert!(t.ui.done && t.state().is_done);
    assert_eq!(t.state().last_result, "primary");
}

// ── Saved settings ──────────────────────────────────────────────────────────

/// A directory for `user.yaml`, removed on drop.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!("quill-settings-{}-{n}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn no_env(_: &str) -> Option<String> {
    None
}

/// What a provider that was made for `config` sends, and where.
fn describe(config: &Config) -> String {
    let key = config.api_key.as_deref().unwrap_or("no key");
    format!(
        "{} {} {key} {}",
        config.provider,
        config.model,
        config.address()
    )
}

const OPENROUTER: &str = "provider: openrouter\nmodel: one\napi_key: sk-or\n";

/// A `Live` that was started with this user.yaml. The providers of settings
/// that are saved later answer with their description, and at once.
fn started_with(yaml: &str, env: fn(&str) -> Option<String>) -> (Live, TempDir) {
    let dir = TempDir::new();
    std::fs::write(dir.0.join("user.yaml"), yaml).unwrap();
    (started_in(&dir, env), dir)
}

fn started_in(dir: &TempDir, env: fn(&str) -> Option<String>) -> Live {
    let store = Store {
        dir: dir.0.clone(),
        env,
    };
    let (mut config, problem) = store.read();
    assert_eq!(problem, None);
    config.history.enabled = false;
    let mut t = Live::with(config, Arc::new(FakeContext::default()));
    t.h.engine = t.h.engine.stored_in(store, |config| {
        Arc::new(FakeProvider::with_chunks([describe(config)]))
    });
    t
}

impl Live {
    async fn save(&mut self, form: Form, updates: serde_json::Value) -> Vec<UiEvent> {
        let command = UiCommand::SaveConfig { form, updates };
        within("the save", self.h.engine.handle_command(command)).await;
        self.events().await
    }

    /// Run a mode, and return its answer.
    async fn answer(&mut self) -> String {
        within("the run", self.h.engine.handle_command(mode("rewrite"))).await;
        self.events().await;
        std::mem::take(&mut self.ui.result)
    }
}

fn is_saved(events: &[UiEvent]) -> bool {
    let saved = |e: &UiEvent| matches!(e, UiEvent::ConfigSaved { error: None, .. });
    events.iter().any(saved)
}

#[tokio::test]
async fn a_running_answer_keeps_its_provider_and_the_next_one_has_the_new() {
    let (mut t, _dir) = started_with(OPENROUTER, no_env);
    let running = t.spawn(chain());
    let first = t.call().await;
    let updates = serde_json::json!({
        "provider": "openai", "model": "two", "api_key": "sk-ai",
        "ui": { "overlay": { "pinned_translate": { "a": "ja" } } },
    });
    let events = t.save(Form::Settings, updates).await;
    assert!(is_saved(&events), "{events:?}");
    let has_pinned = |e: &UiEvent| matches!(e, UiEvent::SettingsChanged { pinned } if (&*pinned.a, &*pinned.b) == ("ja", "fr"));
    assert!(events.iter().any(has_pinned));

    // Both steps go to the provider that the text was sent to first.
    first.complete("step");
    t.call().await.complete("from the old one");
    running.await.unwrap();
    t.events().await;
    assert_eq!(t.ui.result, "from the old one");

    let new = "openai two sk-ai https://api.openai.com/v1";
    assert_eq!(t.answer().await, new);
    t.no_provider_call().await;
    // Both sides of a comparison.
    t.h.engine
        .handle_command(compare("rewrite", "translate"))
        .await;
    let events = t.events().await;
    let compared = format!("compared {new} | {new}");
    assert!(trace(&events).contains(&compared), "{events:?}");
}

#[tokio::test]
async fn a_key_is_used_at_once_and_only_for_its_owner() {
    let (mut t, dir) = started_with(OPENROUTER, no_env);
    for (updates, answer) in [
        (
            serde_json::json!({ "provider": "openai" }),
            "openai one no key https://api.openai.com/v1",
        ),
        (
            serde_json::json!({ "provider": "openrouter" }),
            "openrouter one sk-or https://openrouter.ai/api/v1",
        ),
        (
            serde_json::json!({ "base_url": "https://proxy.example/v1" }),
            "openrouter one no key https://proxy.example/v1",
        ),
        (
            serde_json::json!({ "api_key": "sk-proxy" }),
            "openrouter one sk-proxy https://proxy.example/v1",
        ),
    ] {
        t.save(Form::Settings, updates).await;
        assert_eq!(t.answer().await, answer);
    }
    let file = std::fs::read_to_string(dir.0.join("user.yaml")).unwrap();
    assert!(file.contains("api_key_for: openrouter https://proxy.example"));
}

#[tokio::test]
async fn the_environment_wins_over_what_is_saved() {
    let env = |name: &str| match name {
        "QUILL_MODEL" => Some("from-env".to_string()),
        "QUILL_API_KEY" => Some("env-key".to_string()),
        _ => None,
    };
    let (mut t, _dir) = started_with(OPENROUTER, env);
    let updates = serde_json::json!({ "provider": "openai", "model": "two" });
    let events = t.save(Form::Settings, updates).await;
    assert!(is_saved(&events));
    let warned: Vec<String> = trace(&events)
        .into_iter()
        .filter(|e| e.starts_with("toast Warning"))
        .collect();
    assert_eq!(warned.len(), 1, "{events:?}");
    assert!(
        warned[0].contains("QUILL_MODEL is set"),
        "and not its value"
    );
    let answer = "openai from-env env-key https://api.openai.com/v1";
    assert_eq!(t.answer().await, answer);
}

#[tokio::test]
async fn voice_and_tutor_work_from_the_next_run_on() {
    let dir = TempDir::new();
    let store = Store {
        dir: dir.0.clone(),
        env: no_env,
    };
    let mut config = test_config();
    config.history.enabled = true;
    let mut t = Live::with(config, Arc::new(FakeContext::default()));
    let (provider, calls) = ControlledProvider::new();
    let provider: Arc<dyn Provider> = Arc::new(provider);
    t.h.engine = t.h.engine.stored_in(store, move |_| provider.clone());
    t.calls = calls;

    let voice = serde_json::json!({ "persona": { "enabled": true, "style": "Like a pirate" } });
    t.save(Form::Voice, voice).await;
    let run = t.spawn(mode("rewrite"));
    let call = t.call().await;
    assert!(call.system.contains("Like a pirate"), "{}", call.system);
    call.complete("Arr");
    run.await.unwrap();

    let explain = |engine: Engine| {
        let text = || "text".to_string();
        let work = quill::engine::tutor_flow::explain_entry;
        tokio::spawn(work(engine, 0, text(), text(), text(), text()))
    };
    explain(t.h.engine.clone()).await.unwrap();
    t.no_provider_call().await;
    let on = serde_json::json!({ "tutor": { "enabled": true } });
    t.save(Form::Tutor, on).await;
    let explained = explain(t.h.engine.clone());
    t.call().await.complete("Because");
    explained.await.unwrap();
    let events = t.events().await;
    let is_text =
        |e: &UiEvent| matches!(e, UiEvent::TutorExplanation { text, .. } if text == "Because");
    assert!(events.iter().any(is_text), "{events:?}");
}

/// The built-in settings, which a start would use, have another provider.
#[tokio::test]
async fn a_mistake_in_the_file_never_sends_a_text_elsewhere() {
    let (mut t, dir) = started_with("provider: ollama\nmodel: local\n", no_env);
    t.save(Form::Settings, serde_json::json!({ "model": "mine" }))
        .await;
    let mine = "ollama mine no key http://localhost:11434";
    assert_eq!(t.answer().await, mine);
    let path = dir.0.join("user.yaml");
    let file = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{file}stream: [oops]\n")).unwrap();
    let events = t
        .save(Form::Settings, serde_json::json!({ "model": "x" }))
        .await;
    let says_why = |e: &UiEvent| matches!(e, UiEvent::Error { message } if message.contains("user.yaml has a mistake"));
    assert!(events.iter().any(says_why), "{events:?}");
    assert_eq!(t.answer().await, mine);
}

#[tokio::test]
async fn the_user_is_told_once_that_quill_is_ready() {
    let (mut t, dir) = started_with("provider: openai\n", no_env);
    let is_ready = |events: &[UiEvent]| events.iter().any(|e| matches!(e, UiEvent::Ready));
    let model = |name: &str| serde_json::json!({ "model": name });
    assert!(!t.h.engine.welcome_is_due(), "a key is missing");
    assert!(!is_ready(&t.save(Form::Settings, model("a")).await));
    let key = serde_json::json!({ "api_key": "sk" });
    let events = t.save(Form::Settings, key).await;
    let last = events.last();
    assert!(
        matches!(last, Some(UiEvent::Ready)),
        "after the answer: {events:?}"
    );
    // Until a window has shown it.
    assert!(is_ready(&t.save(Form::Settings, model("b")).await));
    t.h.engine.handle_command(UiCommand::Welcomed).await;
    assert!(!is_ready(&t.save(Form::Settings, model("c")).await));

    // Also after the next start.
    assert!(!started_in(&dir, no_env).h.engine.welcome_is_due());
    std::fs::remove_file(dir.0.join("welcomed")).unwrap();
    assert!(started_in(&dir, no_env).h.engine.welcome_is_due());
}
