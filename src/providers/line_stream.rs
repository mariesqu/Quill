//! Turns a streaming HTTP body made of lines (SSE or NDJSON) into a
//! `ChunkStream`. The providers only supply the parser for one line.

use std::time::Duration;

use futures_util::stream;
use reqwest::Response;
use serde_json::Value;

use super::ChunkStream;

/// How long to wait for a server that sends nothing. Shorter in tests.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    /// From sending the request to the response headers.
    pub headers: Duration,
    /// Between two reads of the answer.
    pub idle: Duration,
    /// The same, once the answer is known to be finished.
    pub finished: Duration,
}

pub(super) const LIMITS: Limits = Limits {
    // Ollama sends its headers with the first token, so this covers loading the
    // model and reading the prompt, which takes minutes for a large model on a
    // slow disk. Ollama gives up on a stalled load after five minutes and then
    // says why; ten minutes leaves room for that and for the prompt. Only a
    // server that accepts requests and never answers gets this far, and the
    // user can cancel at any time.
    headers: Duration::from_secs(600),
    // Catches providers that open a connection then stall. Generous: models may
    // pause mid-generation for reasoning or rate-limit retries, but never
    // silently for two minutes.
    idle: Duration::from_secs(120),
    // For servers that neither say that nothing follows nor close the
    // connection.
    finished: Duration::from_secs(10),
};

/// Send `request` and wait for the response headers. Dropping the future
/// closes the connection.
pub(super) async fn send(
    request: reqwest::RequestBuilder,
    limits: Limits,
    describe: impl FnOnce(reqwest::Error) -> String,
) -> Result<Response, String> {
    match tokio::time::timeout(limits.headers, request.send()).await {
        Ok(response) => response.map_err(describe),
        Err(_) => Err(format!(
            "The provider accepted the request but did not start to answer within {:?}. \
             It may be overloaded or still loading the model — try again.",
            limits.headers
        )),
    }
}

/// How long to wait in the background for the end of a finished body.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// The body of an error response, or as much of it as arrives: the status is
/// already known, so a server that stalls here must not keep it from the user.
pub(super) async fn error_body(mut response: Response, limits: Limits) -> String {
    /// More than any message worth showing.
    const MAX: usize = 64 * 1024;

    let mut body = Vec::new();
    while body.len() < MAX {
        match tokio::time::timeout(limits.finished, response.chunk()).await {
            Ok(Ok(Some(bytes))) => body.extend_from_slice(&bytes),
            _ => break,
        }
    }
    String::from_utf8_lossy(&body).into_owned()
}

/// What one line of the body means.
#[derive(Default)]
pub(super) struct Line {
    /// Text to show, possibly empty. Comes before `end`.
    pub text: String,
    pub end: Option<End>,
}

pub(super) enum End {
    /// The answer is complete if the body ends here, but more may follow. See
    /// `Silence` for what it means if nothing at all follows.
    Finished,
    /// Nothing follows.
    Done,
    /// The answer is unusable; the message is for the user.
    Failed(String),
}

impl End {
    pub fn failed(message: &str) -> Self {
        Self::Failed(message.into())
    }

    pub fn length_limit() -> Self {
        Self::failed("The answer was cut off: the model reached its length limit.")
    }
}

/// What it means if the server now stops sending, or the connection is lost.
///
/// Some servers put a finish reason on every chunk, so a reason proves nothing
/// by itself. Partial text must not pass for an answer, so when in doubt the
/// answer is cut off.
#[derive(Clone, Copy, PartialEq)]
enum Silence {
    /// The answer is cut off: no reason yet, or only reasons that came with
    /// text from a server that may put one on every chunk.
    CutOff,
    /// The answer is complete. The reason came with text, but the text before
    /// it had none, so this server gives a reason only at the end. Still not
    /// worth a shorter wait.
    Complete,
    /// The answer is complete: after the text, a reason came on its own.
    CompleteSoon,
}

/// The message of an `error` field, which is an object or a plain string.
pub(super) fn stream_error(json: &Value) -> Option<End> {
    let error = json.get("error").filter(|e| !e.is_null())?;
    let message = error["message"].as_str().or(error.as_str());
    Some(End::failed(
        message.unwrap_or("Unexpected error from provider"),
    ))
}

/// Stream the text of `response`. Fails unless the body says that the answer
/// is complete.
pub(super) fn line_stream(
    response: Response,
    parse: fn(&[u8]) -> Line,
    limits: Limits,
) -> ChunkStream {
    let reader = Reader {
        body: response,
        body_ended: false,
        lines: LineBuffer::default(),
        parse,
        limits,
        any_text: false,
        text_without_reason: false,
        finished: false,
        silence: Silence::CutOff,
        end: None,
    };
    Box::pin(stream::unfold(Some(reader), |reader| async {
        reader?.next().await
    }))
}

struct Reader {
    body: Response,
    body_ended: bool,
    lines: LineBuffer,
    parse: fn(&[u8]) -> Line,
    limits: Limits,
    /// Whether an `End::Finished` was seen.
    finished: bool,
    any_text: bool,
    /// Whether some text came without an `End::Finished`.
    text_without_reason: bool,
    silence: Silence,
    /// The end that came with text that had to be delivered first.
    end: Option<End>,
}

impl Reader {
    /// The next item, with `None` as the reader when it is the last one.
    async fn next(mut self) -> Option<(Result<String, String>, Option<Self>)> {
        loop {
            match self.end.take() {
                Some(End::Done) => {
                    self.drain();
                    return None;
                }
                Some(End::Failed(message)) => return Some((Err(message), None)),
                Some(End::Finished) | None => {}
            }
            if let Some(line) = self.lines.next_line(self.body_ended) {
                let Line { text, end } = (self.parse)(line);
                self.note(!text.is_empty(), matches!(end, Some(End::Finished)));
                self.end = end;
                if !text.is_empty() {
                    return Some((Ok(text), Some(self)));
                }
            } else if let Err(reason) = self.read().await {
                let complete = self.body_ended && self.finished;
                if complete || self.silence != Silence::CutOff {
                    return None;
                }
                return Some((Err(format!("The answer was cut off: {reason}.")), None));
            }
        }
    }

    /// Update what is known about the answer from one line.
    fn note(&mut self, text: bool, reason: bool) {
        self.silence = match (text, reason) {
            (false, false) => return,
            (false, true) if self.any_text => Silence::CompleteSoon,
            (true, true) if self.text_without_reason && !self.finished => Silence::Complete,
            _ => Silence::CutOff,
        };
        self.any_text |= text;
        self.text_without_reason |= text && !reason;
        self.finished |= reason;
    }

    /// Read more of the body, or say why there is no more. The end of the body
    /// is reported only once the lines before it have been used up.
    async fn read(&mut self) -> Result<(), String> {
        if self.body_ended {
            return Err("the connection closed before the model finished".into());
        }
        let limit = if self.silence == Silence::CompleteSoon {
            self.limits.finished
        } else {
            self.limits.idle
        };
        match tokio::time::timeout(limit, self.body.chunk()).await {
            Ok(Ok(Some(bytes))) => self.lines.push(&bytes),
            Ok(Ok(None)) => self.body_ended = true,
            Ok(Err(e)) => return Err(format!("the connection was lost ({})", e.without_url())),
            Err(_) => return Err("the provider sent nothing for too long".into()),
        }
        Ok(())
    }

    /// Read the end of a finished body in the background. A connection can
    /// only be reused once its previous body has been read completely.
    fn drain(self) {
        if self.body_ended {
            return;
        }
        let mut body = self.body;
        tokio::spawn(tokio::time::timeout(DRAIN_TIMEOUT, async move {
            while let Ok(Some(_)) = body.chunk().await {}
        }));
    }
}

/// Splits a byte stream into lines. It works on bytes, because a multi-byte
/// character may be split across reads but never contains a `\n` byte.
#[derive(Default)]
struct LineBuffer {
    bytes: Vec<u8>,
    /// Start of the first line not returned yet.
    start: usize,
    /// Everything before this is known to hold no further `\n`.
    searched: usize,
}

impl LineBuffer {
    fn push(&mut self, bytes: &[u8]) {
        // Only here, so the buffer is shifted once per read and not per line.
        self.bytes.drain(..self.start);
        self.searched -= self.start;
        self.start = 0;
        self.bytes.extend_from_slice(bytes);
    }

    /// The next line without its line ending. An unterminated last line is
    /// returned only if `at_end`.
    fn next_line(&mut self, at_end: bool) -> Option<&[u8]> {
        let newline = self.bytes[self.searched..].iter().position(|b| *b == b'\n');
        let (end, next) = match newline {
            Some(i) => (self.searched + i, self.searched + i + 1),
            None => {
                self.searched = self.bytes.len();
                if !at_end || self.start == self.bytes.len() {
                    return None;
                }
                (self.bytes.len(), self.bytes.len())
            }
        };
        let line = &self.bytes[self.start..end];
        self.start = next;
        self.searched = next;
        Some(line.strip_suffix(b"\r").unwrap_or(line))
    }
}
