//! In-memory platform + provider fakes used by Tier 2 engine integration tests.

use std::sync::Mutex;

use async_trait::async_trait;
use futures_util::stream;
use tokio::sync::{mpsc, oneshot};

use quill::platform::context::AppContext;
use quill::platform::traits::{
    CaptureResult, CaptureSource, ContextProbe, ScreenRect, TextCapture, TextReplace,
};
use quill::providers::{ChunkStream, Provider};
use quill::state::FocusSnapshot;

// ── FakeCapture ───────────────────────────────────────────────────────────

#[derive(Default)]
pub struct FakeCapture {
    queue: Mutex<Vec<CaptureResult>>,
}

impl FakeCapture {
    pub fn with_text(text: &str) -> Self {
        Self {
            queue: Mutex::new(vec![CaptureResult {
                text: text.to_string(),
                anchor: Some(ScreenRect {
                    left: 100,
                    top: 200,
                    right: 400,
                    bottom: 240,
                }),
                source: CaptureSource::Uia,
                ..CaptureResult::default()
            }]),
        }
    }

    pub fn failing(why: &str) -> Self {
        Self {
            queue: Mutex::new(vec![CaptureResult {
                failure: Some(why.into()),
                ..CaptureResult::default()
            }]),
        }
    }

    pub fn returning(result: CaptureResult) -> Self {
        Self {
            queue: Mutex::new(vec![result]),
        }
    }

    pub fn empty() -> Self {
        Self {
            queue: Mutex::new(vec![CaptureResult::default()]),
        }
    }
}

#[async_trait]
impl TextCapture for FakeCapture {
    async fn capture(&self) -> CaptureResult {
        self.queue.lock().unwrap().pop().unwrap_or_default()
    }
}

// ── FakeReplace ───────────────────────────────────────────────────────────

#[derive(Default)]
pub struct FakeReplace {
    pub pasted: Mutex<Vec<String>>,
    /// The target of every paste, also of failed ones.
    pub targets: Mutex<Vec<Option<FocusSnapshot>>>,
    /// Makes every paste fail with this message.
    pub failure: Mutex<Option<String>>,
}

impl FakeReplace {
    pub fn fail_with(&self, message: &str) {
        *self.failure.lock().unwrap() = Some(message.into());
    }

    pub fn last(&self) -> Option<String> {
        self.pasted.lock().unwrap().last().cloned()
    }
}

#[async_trait]
impl TextReplace for FakeReplace {
    async fn paste(&self, text: &str, target: Option<FocusSnapshot>) -> anyhow::Result<()> {
        self.targets.lock().unwrap().push(target);
        if let Some(message) = &*self.failure.lock().unwrap() {
            anyhow::bail!("{message}");
        }
        self.pasted.lock().unwrap().push(text.to_string());
        Ok(())
    }
}

// ── FakeContext ───────────────────────────────────────────────────────────

#[derive(Default)]
pub struct FakeContext {
    pub ctx: AppContext,
}

impl FakeContext {
    pub fn with_app(app: &str, tone: &str, hint: &str) -> Self {
        Self {
            ctx: AppContext {
                app: app.into(),
                tone: tone.into(),
                hint: hint.into(),
            },
        }
    }
}

impl ContextProbe for FakeContext {
    fn active_context(&self) -> AppContext {
        self.ctx.clone()
    }
}

/// Context probe that blocks (like slow FFI would) until the test lets it go.
/// Dropping the `ContextGate` releases every blocked probe.
pub struct GatedContext {
    entered: mpsc::UnboundedSender<()>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

pub struct ContextGate {
    pub entered: mpsc::UnboundedReceiver<()>,
    pub release: std::sync::mpsc::Sender<()>,
}

impl GatedContext {
    pub fn new() -> (Self, ContextGate) {
        let (entered_tx, entered) = mpsc::unbounded_channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        (
            Self {
                entered: entered_tx,
                release: Mutex::new(release_rx),
            },
            ContextGate { entered, release },
        )
    }
}

impl ContextProbe for GatedContext {
    fn active_context(&self) -> AppContext {
        let _ = self.entered.send(());
        let _ = self.release.lock().unwrap().recv();
        AppContext::default()
    }
}

// ── FakeProvider ──────────────────────────────────────────────────────────

pub struct FakeProvider {
    chunks: Vec<Result<String, String>>,
    err: Option<String>,
}

impl FakeProvider {
    pub fn with_chunks(chunks: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            chunks: chunks.into_iter().map(|c| Ok(c.into())).collect(),
            err: None,
        }
    }

    pub fn failing(message: impl Into<String>) -> Self {
        Self {
            chunks: vec![],
            err: Some(message.into()),
        }
    }
}

#[async_trait]
impl Provider for FakeProvider {
    async fn stream_completion(&self, _system: &str, _user: &str) -> Result<ChunkStream, String> {
        if let Some(err) = &self.err {
            return Err(err.clone());
        }
        let chunks = self.chunks.clone();
        Ok(Box::pin(stream::iter(chunks)))
    }
}

// ── ControlledProvider ────────────────────────────────────────────────────

/// Provider whose connect step and chunks are driven by the test. Every
/// `stream_completion` call hands the test a `ProviderCall`.
pub struct ControlledProvider {
    calls: mpsc::UnboundedSender<ProviderCall>,
}

pub struct ProviderCall {
    pub system: String,
    pub user: String,
    connect: Option<oneshot::Sender<Result<(), String>>>,
    chunks: mpsc::UnboundedSender<Result<String, String>>,
}

impl ControlledProvider {
    pub fn new() -> (Self, mpsc::UnboundedReceiver<ProviderCall>) {
        let (calls, rx) = mpsc::unbounded_channel();
        (Self { calls }, rx)
    }
}

impl ProviderCall {
    /// Finish connecting. Harmless when the engine already gave up.
    pub fn connect(&mut self) {
        let _ = self.connect.take().expect("connected once").send(Ok(()));
    }

    pub fn fail(&mut self, message: &str) {
        let connect = self.connect.take().expect("connected once");
        let _ = connect.send(Err(message.into()));
    }

    pub fn chunk(&self, text: &str) {
        let _ = self.chunks.send(Ok(text.into()));
    }

    /// Connect, stream `text` and then break the stream with an error.
    pub fn break_off(mut self, text: &str, message: &str) {
        self.connect();
        self.chunk(text);
        let _ = self.chunks.send(Err(message.into()));
    }

    /// Resolves once the engine has dropped the still-connecting future.
    pub async fn connect_dropped(&mut self) {
        self.connect.as_mut().expect("not connected").closed().await;
    }

    /// Connect, stream `text` as one chunk and end the stream.
    pub fn complete(mut self, text: &str) {
        self.connect();
        self.chunk(text);
    }
}

#[async_trait]
impl Provider for ControlledProvider {
    async fn stream_completion(&self, system: &str, user: &str) -> Result<ChunkStream, String> {
        let (connect, connected) = oneshot::channel();
        let (chunks, chunk_rx) = mpsc::unbounded_channel();
        let _ = self.calls.send(ProviderCall {
            system: system.to_string(),
            user: user.to_string(),
            connect: Some(connect),
            chunks,
        });
        connected
            .await
            .unwrap_or_else(|_| Err("test dropped the call".into()))?;
        Ok(Box::pin(stream::unfold(chunk_rx, |mut rx| async move {
            rx.recv().await.map(|chunk| (chunk, rx))
        })))
    }
}
