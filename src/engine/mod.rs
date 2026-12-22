use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

// Note on `.lock().unwrap()` throughout this module: release builds set
// `panic = "abort"` in `Cargo.toml`, so a panic inside a handler aborts
// the process before the lock can be poisoned. Debug builds would see
// poisoning, but a panic there is already a "fix the bug" signal — not
// something to recover from. `parking_lot::Mutex` would also work here
// but adds a dependency for a guarantee we already have from the abort
// policy.

use crate::core::config::Config;
use crate::core::modes::{ChainConfig, ModeConfig};

pub mod compare;
pub mod hotkey_flow;
pub mod streaming;
pub mod tutor_flow;

// ── Engine state ──────────────────────────────────────────────────────────────

use tokio::sync::mpsc;

use crate::platform::context::AppContext;
use crate::platform::traits::{ContextProbe, TextCapture, TextReplace};
use crate::providers::Provider;
use crate::state::app_state::{Operation, ToastKind};
use crate::state::{AppState, UiEvent};

/// Cheap-to-clone handle to the running engine. Internally an `Arc<EngineInner>`.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<EngineInner>,
}

pub(crate) struct EngineInner {
    pub config: Config,
    pub modes: HashMap<String, ModeConfig>,
    pub chains: HashMap<String, ChainConfig>,

    pub(crate) state: Arc<Mutex<AppState>>,
    pub(crate) events: mpsc::UnboundedSender<UiEvent>,

    pub(crate) capture: Arc<dyn TextCapture>,
    pub(crate) replace: Arc<dyn TextReplace>,
    pub(crate) context: Arc<dyn ContextProbe>,
    pub(crate) provider: Arc<dyn Provider>,

    /// Serializes disk writes to `user.yaml`. `save_user_config` does a
    /// load → merge → write cycle with no file-level lock, so two concurrent
    /// writers racing on the channel (e.g. SaveConfig + SetLanguage fired
    /// back-to-back) can lose updates. Holding this async lock around the
    /// full load-modify-save sequence eliminates the race.
    pub(crate) config_write_lock: tokio::sync::Mutex<()>,
}

impl Engine {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: Config,
        modes: HashMap<String, ModeConfig>,
        chains: HashMap<String, ChainConfig>,
        state: Arc<Mutex<AppState>>,
        events: mpsc::UnboundedSender<UiEvent>,
        capture: Arc<dyn TextCapture>,
        replace: Arc<dyn TextReplace>,
        context: Arc<dyn ContextProbe>,
        provider: Arc<dyn Provider>,
    ) -> Self {
        Self {
            inner: Arc::new(EngineInner {
                config,
                modes,
                chains,
                state,
                events,
                capture,
                replace,
                context,
                provider,
                config_write_lock: tokio::sync::Mutex::new(()),
            }),
        }
    }

    pub fn config(&self) -> &Config {
        &self.inner.config
    }
    pub fn modes(&self) -> &HashMap<String, ModeConfig> {
        &self.inner.modes
    }
    pub fn chains(&self) -> &HashMap<String, ChainConfig> {
        &self.inner.chains
    }

    pub fn history_enabled(&self) -> bool {
        self.inner.config.history.enabled
    }

    pub fn tutor_enabled(&self) -> bool {
        self.inner.config.tutor.enabled && self.history_enabled()
    }

    // ── Operations ────────────────────────────────────────────────────────
    //
    // Every mode, chain, compare and tutor request is an `Operation`, taken
    // before its first await. Whoever starts, cancels or dismisses only
    // updates `AppState` under its lock; that alone makes the old operation
    // stale. A stale operation is harmless in two ways:
    //   - `until_stopped` drops its future at the next await, which also
    //     closes a pending connection;
    //   - `if_current` refuses its state writes and events.
    // Events that belong to a state change are emitted under the lock, so the
    // UI receives them in the order the state changed.

    /// Start a mode, chain or compare. Silently ends whatever was running.
    fn start_primary(&self, mode: &str, language: &str) -> Operation {
        let mut s = self.state().lock().unwrap();
        s.tutor.stop();
        let op = s.begin_stream(mode, language);
        self.emit(UiEvent::StreamStart {
            mode: mode.to_string(),
            language: language.to_string(),
        });
        op
    }

    /// Drive a primary operation, reporting its error if it is still current.
    async fn run_primary(&self, op: &Operation, work: impl Future<Output = Result<(), String>>) {
        if let Some(Err(message)) = until_stopped(op, work).await {
            let _ = self.if_current(op, |s| {
                s.fail_stream(&message);
                self.emit(UiEvent::StreamError {
                    message: message.clone(),
                });
            });
        }
    }

    /// Run `f` on the state only if the primary operation `op` is still
    /// current. The error just unwinds the stale operation: `run_primary`
    /// never shows it.
    pub(crate) fn if_current<R>(
        &self,
        op: &Operation,
        f: impl FnOnce(&mut AppState) -> R,
    ) -> Result<R, String> {
        let mut s = self.state().lock().unwrap();
        if s.primary.is_current(op) {
            Ok(f(&mut s))
        } else {
            Err("superseded".into())
        }
    }

    /// User-initiated cancel (CANCEL button in the overlay). Takes effect
    /// before it returns, whatever the operation is waiting for.
    ///
    /// Cancelling a tutor alone shows only a toast: `StreamCancelled` would
    /// clear the finished primary result the tutor is explaining.
    pub fn cancel_stream_user(&self) {
        let mut s = self.state().lock().unwrap();
        let tutor = s.tutor.stop();
        if s.is_streaming {
            s.stop_stream();
            self.emit(UiEvent::StreamCancelled);
        } else if tutor {
            self.emit(UiEvent::Toast {
                kind: ToastKind::Info,
                message: "Cancelled".into(),
            });
        }
    }

    /// Send a `UiEvent`. Drops silently if the receiver has been closed
    /// (only happens during shutdown).
    pub(crate) fn emit(&self, event: UiEvent) {
        let _ = self.inner.events.send(event);
    }

    pub(crate) fn state(&self) -> &Arc<Mutex<AppState>> {
        &self.inner.state
    }
    pub(crate) fn capture(&self) -> &Arc<dyn TextCapture> {
        &self.inner.capture
    }
    pub(crate) fn replace(&self) -> &Arc<dyn TextReplace> {
        &self.inner.replace
    }
    pub(crate) fn context(&self) -> &Arc<dyn ContextProbe> {
        &self.inner.context
    }
    pub(crate) fn provider(&self) -> &Arc<dyn Provider> {
        &self.inner.provider
    }

    /// Resolve the active app context. The FFI behind it can block for tens
    /// of ms, so never call this with the state locked.
    async fn resolve_context(&self) -> AppContext {
        let probe = self.context().clone();
        tokio::task::spawn_blocking(move || probe.active_context())
            .await
            .unwrap_or_default()
    }

    pub async fn execute_mode(
        &self,
        mode: String,
        language: String,
        extra_instruction: Option<String>,
    ) {
        let op = self.start_primary(&mode, &language);
        self.run_primary(&op, async {
            let ctx = self.resolve_context().await;
            let original = self.if_current(&op, |s| s.selected_text.clone())?;
            let (system, user) = crate::core::prompt::build_prompt(
                &original,
                &mode,
                self.modes(),
                &ctx,
                &language,
                &self.config().persona,
                extra_instruction.as_deref(),
            )?;
            let text = streaming::run_single_stream(self, &op, &system, &user).await?;
            streaming::finalize_result(self, &op, &original, &text, &mode, &language).await
        })
        .await;
    }

    pub async fn execute_chain(
        &self,
        chain_id: String,
        language: String,
        extra_instruction: Option<String>,
    ) {
        let steps = match self.chains().get(&chain_id).map(|c| c.steps.clone()) {
            Some(s) if !s.is_empty() => s,
            _ => {
                let message = format!("Unknown or empty chain: {chain_id}");
                let mut s = self.state().lock().unwrap();
                s.tutor.stop();
                s.fail_stream(&message);
                self.emit(UiEvent::StreamError { message });
                return;
            }
        };

        let total = steps.len();
        let chain_mode = format!("chain:{chain_id}");
        let op = self.start_primary(&chain_mode, &language);
        self.run_primary(&op, async {
            // Resolve context once — the active app doesn't change mid-chain.
            let ctx = self.resolve_context().await;
            // `selected_text` keeps the user's selection for the whole chain;
            // the text passed between steps stays local.
            let original = self.if_current(&op, |s| s.selected_text.clone())?;
            let mut text = original.clone();

            for (idx, step_mode) in steps.iter().enumerate() {
                self.if_current(&op, |s| {
                    if idx > 0 {
                        // The UI clears its own copy of the buffer on
                        // StreamStart.
                        s.stream_buffer.clear();
                        self.emit(UiEvent::StreamStart {
                            mode: chain_mode.clone(),
                            language: language.clone(),
                        });
                    }
                    s.chain_progress = Some(crate::state::ChainProgress {
                        step: idx + 1,
                        total,
                        mode: step_mode.clone(),
                    });
                    self.emit(UiEvent::ChainProgress {
                        step: idx + 1,
                        total,
                        mode: step_mode.clone(),
                    });
                })?;

                let (system, user) = crate::core::prompt::build_prompt(
                    &text,
                    step_mode,
                    self.modes(),
                    &ctx,
                    &language,
                    &self.config().persona,
                    extra_instruction.as_deref().filter(|_| idx == 0),
                )?;
                text = streaming::run_single_stream(self, &op, &system, &user).await?;
            }

            streaming::finalize_result(self, &op, &original, &text, &chain_mode, &language).await
        })
        .await;
    }

    pub async fn handle_command(&self, cmd: crate::state::UiCommand) {
        use crate::state::UiCommand::*;
        match cmd {
            ExecuteMode {
                mode,
                language,
                extra,
            } => {
                self.execute_mode(mode, language, extra).await;
            }
            ExecuteChain {
                chain_id,
                language,
                extra,
            } => {
                self.execute_chain(chain_id, language, extra).await;
            }
            CompareModes {
                mode_a,
                mode_b,
                language,
                extra,
            } => {
                compare::compare_modes(self.clone(), mode_a, mode_b, language, extra).await;
            }
            RequestTutorExplain { entry_id } => {
                // id == 0 is a sentinel meaning "the UI didn't have an id,
                // use whatever was last finalised". This matches the
                // default-zero property on AppBridge.last-entry-id so a
                // click fired before StreamDone has propagated still hits
                // the right entry.
                let resolved_id = if entry_id == 0 {
                    self.state().lock().unwrap().last_entry_id.unwrap_or(0)
                } else {
                    entry_id
                };
                if resolved_id == 0 {
                    // Still nothing — no-op silently (no toast spam; the
                    // pane already shows "No explanation yet" copy).
                    return;
                }
                tutor_flow::explain_stored_entry(self, resolved_id).await;
            }
            GenerateLesson { period } => {
                tutor_flow::generate_lesson(self.clone(), period).await;
            }
            ConfirmReplace => {
                let (text, focus_target) = {
                    let s = self.state().lock().unwrap();
                    (s.last_result.clone(), s.focus_target)
                };
                if !text.is_empty() {
                    // ORDER MATTERS here. SetForegroundWindow is gated by
                    // UIPI — the calling process must already be foreground
                    // (or have been granted permission via
                    // AllowSetForegroundWindow) for it to succeed. If we
                    // restore the foreground target FIRST while the overlay
                    // is still visible and owning foreground, the OS sees
                    // contention and SetForegroundWindow frequently fails
                    // (symptom: Ctrl+V paste lands back inside the overlay).
                    //
                    // The correct sequence is:
                    //   1. Hide the overlay (DismissOverlay). The workspace
                    //      stays open — it's a separate tier.
                    //   2. Let the OS process the visibility change (small
                    //      sleep; winit's hide isn't instantly synchronous
                    //      with DefWindowProc's foreground reassignment).
                    //   3. NOW restore the user's original window as
                    //      foreground — our process no longer has a visible
                    //      window contending, so SetForegroundWindow
                    //      succeeds cleanly.
                    //   4. Another short sleep so the OS has time to deliver
                    //      WM_ACTIVATE to the target before we simulate the
                    //      Ctrl+V keystroke. 60 ms matches Windows' default
                    //      input-queue attachment latency.
                    //   5. Paste.
                    self.emit(crate::state::UiEvent::DismissOverlay);
                    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                    if let Some(snapshot) = focus_target {
                        if let Err(e) = crate::platform::focus::restore(snapshot) {
                            tracing::warn!("{e:#}");
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                    if let Err(e) = self.replace().paste(&text).await {
                        // Under the lock, so that a new capture either comes
                        // first and is seen here, or is shown after this.
                        let s = self.state().lock().unwrap();
                        self.emit(if s.is_done && s.last_result == text {
                            crate::state::UiEvent::ReplaceFailed {
                                result: text,
                                message: e.to_string(),
                            }
                        } else {
                            crate::state::UiEvent::Error {
                                message: format!("Your text was not replaced: {e}"),
                            }
                        });
                    }
                }
            }
            CancelStream => {
                self.cancel_stream_user();
            }
            Dismiss => {
                // Overlay-only dismiss. The workspace has its own close
                // path (window X / Esc call window.hide() directly on the
                // Slint side — no engine round-trip needed).
                let mut s = self.state().lock().unwrap();
                s.tutor.stop();
                s.stop_stream();
                self.emit(crate::state::UiEvent::DismissOverlay);
            }
            DismissWorkspace => {
                // Workspace-only dismiss. No stream cancellation — the
                // workspace can be reopened and the last result is still
                // there. The overlay remains untouched.
                self.emit(crate::state::UiEvent::DismissWorkspace);
            }
            LoadHistory { limit } => {
                // SQLite calls are blocking. Running them directly on a
                // tokio worker stalls the scheduler; spawn_blocking moves
                // them to the dedicated blocking pool.
                let result =
                    tokio::task::spawn_blocking(move || crate::core::history::get_recent(limit))
                        .await;
                match result {
                    Ok(Ok(entries)) => {
                        self.state().lock().unwrap().history_entries = entries.clone();
                        self.emit(crate::state::UiEvent::HistoryLoaded(entries));
                    }
                    Ok(Err(e)) => {
                        self.emit(crate::state::UiEvent::Error {
                            message: format!("History load failed: {e}"),
                        });
                    }
                    Err(e) => {
                        self.emit(crate::state::UiEvent::Error {
                            message: format!("History load task failed: {e}"),
                        });
                    }
                }
            }
            ToggleFavorite { entry_id } => {
                let result = tokio::task::spawn_blocking(move || {
                    crate::core::history::toggle_favorite(entry_id)
                })
                .await;
                match result {
                    Ok(Ok(new_state)) => {
                        // Mirror into AppState so the Slint list can re-render.
                        let mut s = self.state().lock().unwrap();
                        if let Some(entry) = s.history_entries.iter_mut().find(|e| e.id == entry_id)
                        {
                            entry.favorited = new_state;
                        }
                        drop(s);
                        self.emit(crate::state::UiEvent::HistoryEntryUpdated {
                            id: entry_id,
                            favorited: new_state,
                        });
                    }
                    Ok(Err(e)) => {
                        self.emit(crate::state::UiEvent::Error {
                            message: format!("Toggle favorite failed: {e}"),
                        });
                    }
                    Err(e) => {
                        self.emit(crate::state::UiEvent::Error {
                            message: format!("Toggle favorite task failed: {e}"),
                        });
                    }
                }
            }
            ExportHistory { format: fmt, path } => {
                // Export walks the full history table + writes the file —
                // both blocking. Run on the blocking pool.
                let path_for_msg = path.clone();
                let result = tokio::task::spawn_blocking(move || match fmt.as_str() {
                    "json" => export_history_json(&path),
                    "csv" => export_history_csv(&path),
                    "md" => export_history_md(&path),
                    other => Err(anyhow::anyhow!("unknown export format: {other}")),
                })
                .await;
                let msg = match result {
                    Ok(Ok(())) => format!("Exported to {}", path_for_msg.display()),
                    Ok(Err(e)) => format!("Export failed: {e}"),
                    Err(e) => format!("Export task failed: {e}"),
                };
                self.emit(crate::state::UiEvent::Toast {
                    kind: crate::state::app_state::ToastKind::Info,
                    message: msg,
                });
            }
            SaveConfig { updates } => {
                let _w = self.inner.config_write_lock.lock().await;
                // save_user_config does sync file I/O — run on blocking pool.
                let result = tokio::task::spawn_blocking(move || {
                    crate::core::config::save_user_config(updates)
                })
                .await;
                match result {
                    Ok(Ok(())) => {
                        self.emit(crate::state::UiEvent::Toast {
                            kind: crate::state::app_state::ToastKind::Success,
                            message: "Settings saved".into(),
                        });
                    }
                    Ok(Err(e)) => {
                        self.emit(crate::state::UiEvent::Error {
                            message: format!("Save config failed: {e}"),
                        });
                    }
                    Err(e) => {
                        self.emit(crate::state::UiEvent::Error {
                            message: format!("Save config task failed: {e}"),
                        });
                    }
                }
            }
            SetLanguage { code } => {
                // Broadcast to every window's AppBridge — the picker on
                // one window must mirror to the other two. No AppState
                // write needed: ExecuteMode carries the language as an arg
                // (sourced from AppBridge.active-language); AppState no
                // longer tracks an authoritative language of its own.
                self.emit(crate::state::UiEvent::LanguageChanged { code: code.clone() });
                // Persist to user.yaml under the config write lock.
                let _w = self.inner.config_write_lock.lock().await;
                let code_for_task = code;
                let result = tokio::task::spawn_blocking(move || {
                    let updates = serde_json::json!({ "language": code_for_task });
                    crate::core::config::save_user_config(updates)
                })
                .await;
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => self.emit(crate::state::UiEvent::Error {
                        message: format!("Save language failed: {e}"),
                    }),
                    Err(e) => self.emit(crate::state::UiEvent::Error {
                        message: format!("Save language task failed: {e}"),
                    }),
                }
            }
            EmitError { message } => {
                self.emit(crate::state::UiEvent::Error { message });
            }
            EmitInfo { message } => {
                self.emit(crate::state::UiEvent::Toast {
                    kind: crate::state::app_state::ToastKind::Info,
                    message,
                });
            }
            SwitchTab { tab } => {
                // The bridge's local handler has already updated the Slint
                // side (AppBridge.current-tab). Routing through the engine
                // lets tab-switch side effects (e.g. auto-load history on
                // entering the History tab) hook here.
                if tab == "history" {
                    // Inlined rather than re-dispatched as another UiCommand
                    // so the tab switch and the history load are observed
                    // atomically by the UI. SQLite is blocking — run the
                    // get_recent call on the blocking pool so we don't stall
                    // a tokio worker.
                    let result =
                        tokio::task::spawn_blocking(move || crate::core::history::get_recent(100))
                            .await;
                    match result {
                        Ok(Ok(entries)) => {
                            self.state().lock().unwrap().history_entries = entries.clone();
                            self.emit(crate::state::UiEvent::HistoryLoaded(entries));
                        }
                        Ok(Err(e)) => {
                            self.emit(crate::state::UiEvent::Error {
                                message: format!("History load failed: {e}"),
                            });
                        }
                        Err(e) => {
                            self.emit(crate::state::UiEvent::Error {
                                message: format!("History load task failed: {e}"),
                            });
                        }
                    }
                }
            }
        }
    }
}

/// Drive `work` until it finishes or `op` stops being current, whichever comes
/// first. `None` means stopped; `work` has then been dropped where it stood.
pub(crate) async fn until_stopped<T>(op: &Operation, work: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        _ = op.stopped() => None,
        out = work => Some(out),
    }
}

// ── History export helpers ───────────────────────────────────────────────────

fn export_history_json(dest: &std::path::Path) -> anyhow::Result<()> {
    let entries = crate::core::history::get_all_entries()?;
    let json = serde_json::to_string_pretty(&entries)?;
    std::fs::create_dir_all(dest.parent().unwrap_or(std::path::Path::new(".")))?;
    std::fs::write(dest, json)?;
    Ok(())
}

fn export_history_csv(dest: &std::path::Path) -> anyhow::Result<()> {
    // RFC 4180: CRLF line terminators between records, fields wrapped in
    // double quotes, inner quotes doubled. Literal newlines inside quoted
    // fields are LEGAL — we normalise any `\r\n` inside a field to `\n` so
    // Excel doesn't break the row boundary, but we keep the `\n`s because
    // stripping them would mangle multi-line rewrites.
    let entries = crate::core::history::get_all_entries()?;
    let mut out = String::from("id,timestamp,mode,language,original,output,favorited\r\n");
    for e in entries {
        let original = e.original_text.replace("\r\n", "\n");
        let output = e.output_text.replace("\r\n", "\n");
        let fields = [
            e.id.to_string(),
            e.timestamp,
            e.mode.unwrap_or_default(),
            e.language.unwrap_or_default(),
            original,
            output,
            if e.favorited { "1".into() } else { "0".into() },
        ];
        for (i, f) in fields.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('"');
            out.push_str(&f.replace('"', "\"\""));
            out.push('"');
        }
        out.push_str("\r\n");
    }
    std::fs::create_dir_all(dest.parent().unwrap_or(std::path::Path::new(".")))?;
    std::fs::write(dest, out)?;
    Ok(())
}

fn export_history_md(dest: &std::path::Path) -> anyhow::Result<()> {
    let entries = crate::core::history::get_all_entries()?;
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
    std::fs::create_dir_all(dest.parent().unwrap_or(std::path::Path::new(".")))?;
    std::fs::write(dest, out)?;
    Ok(())
}
