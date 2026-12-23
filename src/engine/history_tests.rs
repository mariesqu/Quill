//! The history commands, on a real database in a temporary directory.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::mpsc::{self, UnboundedReceiver};

use super::Engine;
use crate::core::config::Config;
use crate::core::history::{self, test_store};
use crate::platform::context::AppContext;
use crate::platform::traits::{CaptureResult, ContextProbe, TextCapture, TextReplace};
use crate::providers::{ChunkStream, Provider};
use crate::state::{AppState, FocusSnapshot, Source, ToastKind, UiCommand, UiEvent};

/// Answers every prompt with "answer".
struct Fake;

#[async_trait]
impl TextCapture for Fake {
    async fn capture(&self) -> CaptureResult {
        CaptureResult::default()
    }
}
#[async_trait]
impl TextReplace for Fake {
    async fn paste(&self, _: &str, _: Option<FocusSnapshot>) -> anyhow::Result<()> {
        Ok(())
    }
}
impl ContextProbe for Fake {
    fn active_context(&self) -> AppContext {
        AppContext::default()
    }
}
#[async_trait]
impl Provider for Fake {
    async fn stream_completion(&self, _: &str, _: &str) -> Result<ChunkStream, String> {
        let chunks = [Ok("answer".to_string())];
        Ok(Box::pin(futures_util::stream::iter(chunks)))
    }
}

fn engine(config: Config) -> (Engine, UnboundedReceiver<UiEvent>) {
    let (modes, chains) = crate::core::modes::load_modes(&config);
    let (tx, rx) = mpsc::unbounded_channel();
    let (state, fake) = (Arc::new(Mutex::new(AppState::new())), Arc::new(Fake));
    let engine = Engine::new(
        config,
        modes,
        chains,
        state,
        tx,
        fake.clone(),
        fake.clone(),
        fake.clone(),
        fake,
    );
    (engine, rx)
}

fn find(request: u64, query: &str) -> UiCommand {
    UiCommand::SearchHistory {
        request,
        query: query.into(),
        limit: 2,
    }
}

/// The previews of a page, and whether it replaces the list or adds to it.
fn page(rx: &mut UnboundedReceiver<UiEvent>) -> (Vec<String>, bool, bool) {
    match rx.try_recv() {
        Ok(UiEvent::HistoryPage { rows, more, append }) => {
            (rows.into_iter().map(|r| r.preview).collect(), more, append)
        }
        other => panic!("expected a page, got {other:?}"),
    }
}

#[tokio::test]
async fn a_search_is_answered_page_by_page() {
    let db = test_store::open();
    for text in ["one 1", "two", "one 2", "one 3"] {
        db.save(text);
    }
    let (engine, mut rx) = engine(Config::default());
    engine.handle_command(find(1, "one")).await;
    let text = |t: &str| t.to_string();
    let first = (vec![text("one 3"), text("one 2")], true, false);
    assert_eq!(page(&mut rx), first);
    engine.handle_command(UiCommand::MoreHistory).await;
    assert_eq!(page(&mut rx), (vec![text("one 1")], false, true));
    engine.handle_command(UiCommand::MoreHistory).await;
    assert!(rx.try_recv().is_err(), "there is no third page");
    engine.handle_command(find(2, "nothing like it")).await;
    assert_eq!(page(&mut rx), (vec![], false, false));
}

#[tokio::test]
async fn a_page_that_could_not_be_read_is_asked_for_again() {
    let db = test_store::open();
    for text in ["1", "2", "3"] {
        db.save(text);
    }
    let (engine, mut rx) = engine(Config::default());
    engine.handle_command(find(1, "")).await;
    page(&mut rx);
    db.set_broken(true);
    for _ in 0..2 {
        engine.handle_command(UiCommand::MoreHistory).await;
        let event = rx.try_recv();
        assert!(
            matches!(event, Ok(UiEvent::HistoryPageFailed { .. })),
            "{event:?}"
        );
    }
    db.set_broken(false);
    engine.handle_command(UiCommand::MoreHistory).await;
    assert_eq!(page(&mut rx), (vec!["1".to_string()], false, true));
}

/// Every command runs in a task of its own, so they may overtake each other.
#[tokio::test]
async fn an_older_search_never_follows_a_newer_one() {
    let db = test_store::open();
    db.save("old query");
    db.save("new query");
    let (engine, mut rx) = engine(Config::default());
    engine.handle_command(find(2, "new")).await;
    engine.handle_command(find(1, "old")).await;
    assert_eq!(page(&mut rx).0, ["new query"]);
    assert!(rx.try_recv().is_err(), "it came too late");
    engine.handle_command(UiCommand::MoreHistory).await;
    assert!(rx.try_recv().is_err());
}

/// The blocking pool has one thread, so the test decides when a search runs.
#[test]
fn a_search_replaced_while_it_waits_or_runs_is_not_answered() {
    let db = test_store::open();
    db.save("old query");
    db.save("new query");
    let rt = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    rt.block_on(async {
        let (engine, mut rx) = engine(Config::default());
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        tokio::task::spawn_blocking(move || blocked.recv());
        let run = |command| {
            let engine = engine.clone();
            tokio::spawn(async move { engine.handle_command(command).await })
        };
        let old = run(find(1, "old"));
        tokio::task::yield_now().await;
        let new = run(find(2, "new"));
        tokio::task::yield_now().await;
        drop(release);
        old.await.unwrap();
        new.await.unwrap();
        assert_eq!(page(&mut rx).0, ["new query"]);
        assert!(rx.try_recv().is_err());
    });
}

#[tokio::test]
async fn a_history_that_cannot_be_read_says_why() {
    let _none = test_store::none();
    let mut config = Config::default();
    config.history.enabled = false;
    let (engine_off, mut rx) = engine(config);
    engine_off.handle_command(find(1, "")).await;
    let event = rx.try_recv();
    let Ok(UiEvent::HistoryFailed { message }) = event else {
        panic!("{event:?}");
    };
    assert_eq!(message, "History is turned off in user.yaml.");

    let (engine, mut rx) = engine(Config::default());
    engine.handle_command(find(1, "")).await;
    assert!(matches!(rx.try_recv(), Ok(UiEvent::HistoryFailed { .. })));
}

#[tokio::test]
async fn an_entry_opens_in_full_and_only_a_toggle_changes_its_favourite() {
    let db = test_store::open();
    let text = "line\n".repeat(500);
    let id = db.save(&text);
    let (engine, mut rx) = engine(Config::default());
    engine
        .handle_command(UiCommand::OpenHistoryEntry { entry_id: id })
        .await;
    let event = rx.try_recv();
    let Ok(UiEvent::HistoryEntryOpened { entry: Ok(e), .. }) = event else {
        panic!("{event:?}");
    };
    assert_eq!((e.id, &e.output_text, e.favorited), (id, &text, false));
    assert!(!history::get_entry(id).unwrap().favorited);

    let toggle = UiCommand::ToggleFavorite { entry_id: id };
    engine.handle_command(toggle).await;
    assert!(history::get_entry(id).unwrap().favorited);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiEvent::HistoryEntryUpdated {
            favorited: true,
            ..
        })
    ));

    engine
        .handle_command(UiCommand::OpenHistoryEntry { entry_id: 999 })
        .await;
    assert!(matches!(
        rx.try_recv(),
        Ok(UiEvent::HistoryEntryOpened { id: 999, entry: Err(e) }) if e == "It was deleted."
    ));
}

#[tokio::test]
async fn one_entry_or_all_of_them_can_be_exported() {
    let db = test_store::open();
    db.save("the first");
    let id = db.save("a \"second\", one");
    let (engine, mut rx) = engine(Config::default());
    for (entry_id, format) in [
        (Some(id), "md"),
        (None, "md"),
        (Some(id), "csv"),
        (None, "json"),
    ] {
        let path = db.dir.0.join("sub").join(format!("export.{format}"));
        let command = UiCommand::ExportHistory {
            entry_id,
            format: format.into(),
            path: path.clone(),
        };
        engine.handle_command(command).await;
        assert!(matches!(
            rx.try_recv(),
            Ok(UiEvent::Toast { kind: ToastKind::Success, message }) if message.contains("export")
        ));
        let text = std::fs::read_to_string(path).unwrap();
        assert_eq!(text.contains("the first"), entry_id.is_none(), "{text}");
        assert!(text.contains("second"));
    }
    let csv = std::fs::read_to_string(db.dir.0.join("sub/export.csv")).unwrap();
    assert!(csv.contains("\"a \"\"second\"\", one\",\"0\"\r\n"), "{csv}");

    let command = UiCommand::ExportHistory {
        entry_id: None,
        format: "md".into(),
        path: db.dir.0.clone(),
    };
    engine.handle_command(command).await;
    let event = rx.try_recv();
    assert!(matches!(event, Ok(UiEvent::Error { .. })), "{event:?}");
}

/// Needs a history, which `tests/engine_integration.rs` does not have.
#[tokio::test]
async fn a_result_is_explained_by_itself_when_the_user_wants_that() {
    let _db = test_store::open();
    let mut config = Config::default();
    config.tutor.enabled = true;
    config.tutor.auto_explain = true;
    let (engine, mut rx) = engine(config);
    engine
        .execute_mode("rewrite".into(), "auto".into(), Source::Card)
        .await;
    let explained = async {
        loop {
            if let Some(UiEvent::TutorExplanation { entry_id, text }) = rx.recv().await {
                return (entry_id, text);
            }
        }
    };
    let limit = std::time::Duration::from_secs(5);
    let (id, text) = tokio::time::timeout(limit, explained).await.unwrap();
    assert_eq!(text, "answer");
    let entry = history::get_entry(id).unwrap();
    assert_eq!(entry.tutor_explanation.as_deref(), Some("answer"));
}

/// The user asked for that one, and waits for it.
#[tokio::test]
async fn an_automatic_explanation_does_not_replace_the_one_the_user_asked_for() {
    let _db = test_store::open();
    let mut config = Config::default();
    config.tutor.enabled = true;
    config.tutor.auto_explain = true;
    let (engine, _rx) = engine(config);
    engine.state().lock().unwrap().selected_text = "question".into();
    let op = engine.start_primary("rewrite", "auto", &Source::Card);
    let asked_for = engine.state().lock().unwrap().tutor.start();
    super::streaming::finalize_result(
        &engine,
        &engine.settings(),
        &op,
        "question",
        "answer",
        "rewrite",
        "auto",
    )
    .await
    .unwrap();
    let state = engine.state().lock().unwrap();
    assert!(state.is_done && state.tutor.is_current(&asked_for));
}

/// What the user undoes in the card is for the other app only.
#[tokio::test]
async fn history_keeps_the_whole_result_when_a_part_of_it_was_chosen() {
    let _db = test_store::open();
    let (engine, mut rx) = engine(Config::default());
    engine.state().lock().unwrap().selected_text = "question".into();
    let (mode, language) = ("fix_grammar".into(), "auto".into());
    engine.execute_mode(mode, language, Source::Card).await;
    let chosen = Some("chosen".into());
    let replace = UiCommand::ConfirmReplace { chosen };
    engine.handle_command(replace).await;
    let events = std::iter::from_fn(|| rx.try_recv().ok());
    let id = events.filter_map(|event| match event {
        UiEvent::StreamDone { entry_id, .. } => entry_id,
        _ => None,
    });
    let entry = history::get_by_id(id.last().unwrap()).unwrap().unwrap();
    assert_eq!(entry.original_text, "question");
    assert_eq!(entry.output_text, "answer");
}
