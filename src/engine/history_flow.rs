//! The History tab: search, one entry in full, favourites and export.
//!
//! SQLite and file access block, so all of it runs on tokio's blocking pool.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::core::history::{self, HistoryEntry, HistoryPage};
use crate::state::app_state::{HistorySearch, ToastKind};
use crate::state::UiEvent;

use super::Engine;

/// Run a blocking `work` elsewhere.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work).await?
}

/// Show the first page for `query`. Commands run side by side, so one with a
/// lower `request` than the latest may only get here now: it is ignored, as is
/// the answer to a search that was replaced while it ran.
pub(super) async fn search(engine: &Engine, request: u64, query: String, limit: usize) {
    {
        let mut s = engine.state().lock().unwrap();
        if request < s.history.request {
            return;
        }
        s.history = HistorySearch {
            request,
            query: query.clone(),
            next: None,
        };
    }
    let page = look_up(engine, request, query, None, limit).await;
    publish(engine, request, page, None, |page| match page {
        Ok(page) => UiEvent::HistoryPage {
            more: page.next.is_some(),
            rows: page.rows,
            append: false,
        },
        Err(e) => UiEvent::HistoryFailed {
            message: e.to_string(),
        },
    });
}

/// Show the next page of the current search, unless it is already on its way.
pub(super) async fn more(engine: &Engine, limit: usize) {
    let (request, query, next) = {
        let mut s = engine.state().lock().unwrap();
        let Some(next) = s.history.next.take() else {
            return;
        };
        (s.history.request, s.history.query.clone(), next)
    };
    let page = look_up(engine, request, query, Some(next.clone()), limit).await;
    publish(engine, request, page, Some(next), |page| match page {
        Ok(page) => UiEvent::HistoryPage {
            more: page.next.is_some(),
            rows: page.rows,
            append: true,
        },
        // What is already in the list stays there.
        Err(e) => UiEvent::HistoryPageFailed {
            message: format!("Older entries could not be read: {e}"),
        },
    });
}

async fn look_up(
    engine: &Engine,
    request: u64,
    query: String,
    after: Option<history::Cursor>,
    limit: usize,
) -> Result<HistoryPage> {
    if !engine.history_enabled() {
        anyhow::bail!("History is turned off in user.yaml.");
    }
    let state = engine.state().clone();
    let wanted = move || state.lock().unwrap().history.request == request;
    blocking(move || history::search(&query, after.as_ref(), limit, &wanted)).await
}

/// Emit the answer to `request` if nothing newer was asked for. After a failure
/// the next page starts at `retry`.
fn publish(
    engine: &Engine,
    request: u64,
    page: Result<HistoryPage>,
    retry: Option<history::Cursor>,
    event: impl FnOnce(Result<HistoryPage>) -> UiEvent,
) {
    let mut s = engine.state().lock().unwrap();
    if s.history.request == request {
        s.history.next = page.as_ref().map_or(retry, |page| page.next.clone());
        engine.emit(event(page));
    }
}

pub(super) async fn open(engine: &Engine, id: i64) {
    let entry = blocking(move || history::get_by_id(id)?.context("It was deleted.")).await;
    engine.emit(UiEvent::HistoryEntryOpened {
        id,
        entry: entry.map(Box::new).map_err(|e| e.to_string()),
    });
}

pub(super) async fn toggle_favorite(engine: &Engine, id: i64) {
    engine.emit(match blocking(move || history::toggle_favorite(id)).await {
        Ok(favorited) => UiEvent::HistoryEntryUpdated { id, favorited },
        Err(e) => UiEvent::Error {
            message: format!("The favourite could not be saved: {e}"),
        },
    });
}

/// Write one entry, or all of them, to `path`.
pub(super) async fn export(engine: &Engine, id: Option<i64>, format: String, path: PathBuf) {
    let to = path.display().to_string();
    let written = blocking(move || {
        let entries = match id {
            Some(id) => vec![history::get_entry(id)?],
            None => history::get_all_entries()?,
        };
        let text = match format.as_str() {
            "json" => serde_json::to_string_pretty(&entries)?,
            "csv" => csv(entries),
            "md" => markdown(entries),
            other => anyhow::bail!("unknown export format: {other}"),
        };
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        Ok(std::fs::write(path, text)?)
    })
    .await;
    engine.emit(match written {
        Ok(()) => UiEvent::Toast {
            kind: ToastKind::Success,
            message: format!("Exported to {to}"),
        },
        Err(e) => UiEvent::Error {
            message: format!("Export failed: {e}"),
        },
    });
}

/// RFC 4180: CRLF line terminators between records, fields wrapped in double
/// quotes, inner quotes doubled. Literal newlines inside quoted fields are
/// LEGAL — we normalise any `\r\n` inside a field to `\n` so Excel doesn't
/// break the row boundary, but we keep the `\n`s because stripping them would
/// mangle multi-line rewrites.
fn csv(entries: Vec<HistoryEntry>) -> String {
    let mut out = String::from("id,timestamp,mode,language,original,output,favorited\r\n");
    for e in entries {
        let fields = [
            e.id.to_string(),
            e.timestamp,
            e.mode.unwrap_or_default(),
            e.language.unwrap_or_default(),
            e.original_text.replace("\r\n", "\n"),
            e.output_text.replace("\r\n", "\n"),
            if e.favorited { "1".into() } else { "0".into() },
        ];
        let quoted = fields.map(|f| format!("\"{}\"", f.replace('"', "\"\"")));
        out.push_str(&quoted.join(","));
        out.push_str("\r\n");
    }
    out
}

fn markdown(entries: Vec<HistoryEntry>) -> String {
    let mut out = String::from("# Quill History Export\n\n");
    for e in entries {
        out.push_str(&format!(
            "## {} — {}\n\n**Mode:** {}  \n**Language:** {}  \n\n### Original\n\n{}\n\n### Output\n\n{}\n\n---\n\n",
            e.timestamp,
            if e.favorited { "★" } else { "" },
            e.mode.as_deref().unwrap_or("—"),
            e.language.as_deref().unwrap_or("—"),
            e.original_text,
            e.output_text,
        ));
    }
    out
}
