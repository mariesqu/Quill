//! Turns a streaming HTTP body made of lines (SSE or NDJSON) into a
//! `ChunkStream`. The providers only supply the parser for one line.

use std::time::Duration;

use futures_util::stream;
use reqwest::Response;
use serde_json::Value;

use super::ChunkStream;

/// Longest silence to accept from a server. Catches providers that open a
/// connection then stall without sending any data. 120 s is generous:
/// legitimate models may pause mid-generation for reasoning or rate-limit
/// retries, but never silently for two minutes.
pub(super) const IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// Longest silence to accept once the answer is known to be finished, from
/// servers that then neither say so nor close the connection.
const FINISHED_TIMEOUT: Duration = Duration::from_secs(10);

/// How long to wait in the background for the end of a finished body.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// What one line of the body means.
#[derive(Default)]
pub(super) struct Line {
    /// Text to show, possibly empty. Comes before `end`.
    pub text: String,
    pub end: Option<End>,
}

pub(super) enum End {
    /// The answer is complete if the body ends here, but more may follow.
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
    idle: Duration,
) -> ChunkStream {
    let reader = Reader {
        body: response,
        body_ended: false,
        lines: LineBuffer::default(),
        parse,
        idle,
        finished: false,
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
    idle: Duration,
    /// Whether an `End::Finished` was seen.
    finished: bool,
    /// The end that came with text that had to be delivered first.
    end: Option<End>,
}

impl Reader {
    /// The next item, with `None` as the reader when it is the last one.
    async fn next(mut self) -> Option<(Result<String, String>, Option<Self>)> {
        loop {
            match self.end.take() {
                Some(End::Finished) => self.finished = true,
                Some(End::Done) => {
                    self.drain();
                    return None;
                }
                Some(End::Failed(message)) => return Some((Err(message), None)),
                None => {}
            }
            if let Some(line) = self.lines.next_line(self.body_ended) {
                let Line { text, end } = (self.parse)(line);
                self.end = end;
                if !text.is_empty() {
                    return Some((Ok(text), Some(self)));
                }
            } else if let Err(reason) = self.read().await {
                if self.finished {
                    return None;
                }
                return Some((Err(format!("The answer was cut off: {reason}.")), None));
            }
        }
    }

    /// Read more of the body, or say why there is no more. The end of the body
    /// is reported only once the lines before it have been used up.
    async fn read(&mut self) -> Result<(), String> {
        if self.body_ended {
            return Err("the connection closed before the model finished".into());
        }
        let limit = if self.finished {
            self.idle.min(FINISHED_TIMEOUT)
        } else {
            self.idle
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
