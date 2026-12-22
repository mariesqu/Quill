use async_trait::async_trait;
use futures_util::Stream;
use std::pin::Pin;
use std::sync::LazyLock;

use crate::core::config::Config;

/// The text of an answer as it arrives. An `Err` is the last item and means the
/// text before it is incomplete; a stream that ends without one is complete.
/// Dropping the stream aborts the request.
pub type ChunkStream = Pin<Box<dyn Stream<Item = Result<String, String>> + Send>>;

#[async_trait]
pub trait Provider: Send + Sync {
    async fn stream_completion(&self, system: &str, user: &str) -> Result<ChunkStream, String>;
}

pub mod claude_cli;
pub mod generic;
mod line_stream;
pub mod ollama;
pub mod openai;
pub mod openrouter;

/// Process-wide shared `reqwest::Client`. Reusing one instance gives connection
/// pooling, DNS caching, and TLS session resumption — the first call pays the
/// handshake cost, subsequent calls reuse the pool.
///
/// Only the TCP/TLS connect step is bounded — a 10s ceiling so an unreachable
/// host fails fast instead of parking the streaming future indefinitely.
/// We do NOT set a total request timeout: legitimate streaming responses take
/// minutes, `line_stream` bounds the silence between two reads, and the engine
/// aborts a request by dropping its future or stream (see `until_stopped` in
/// `engine/mod.rs`).
///
/// The wait for the response headers is bounded by `line_stream::send`.
///
/// The HTTP/2 pings are sent only while a request is running; they make one on
/// a dead connection fail instead of hanging. HTTP/1.1 has nothing like it, so
/// see `POOL_IDLE` as well.
pub static HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| http_client(POOL_IDLE));

/// How long an unused connection is kept for the next request.
///
/// Routers and VPNs forget idle connections without telling either end, some
/// after four minutes or less. A request on such a connection gets no reply:
/// it fails after up to 50 s with HTTP/2 pings and later without. A connection
/// opened too often only costs a handshake, a few round trips. 90 s still
/// covers several requests in a row. TCP keepalive (reqwest's default, every
/// 15 s) usually notices a dead connection earlier, but not every network
/// passes it on, and it needs a minute after the network changed.
const POOL_IDLE: std::time::Duration = std::time::Duration::from_secs(90);

fn http_client(pool_idle: std::time::Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("quill/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(10))
        .pool_idle_timeout(pool_idle)
        .http2_keep_alive_interval(std::time::Duration::from_secs(30))
        .http2_keep_alive_timeout(std::time::Duration::from_secs(20))
        .build()
        .expect("failed to build shared reqwest client")
}

use std::sync::Arc;

pub fn build_provider(cfg: &Config) -> Arc<dyn Provider> {
    match cfg.provider.as_str() {
        "openrouter" => Arc::new(openrouter::OpenRouterProvider::new(cfg)),
        "ollama" => Arc::new(ollama::OllamaProvider::new(cfg)),
        "openai" => Arc::new(openai::OpenAIProvider::new(cfg)),
        // Shell-out to the local Claude Code CLI — uses the user's logged-in
        // Anthropic session, no API key here. See `claude_cli.rs`.
        "claude-cli" | "claude_cli" | "claude" => Arc::new(claude_cli::ClaudeCliProvider::new(cfg)),
        _ => Arc::new(generic::GenericProvider::new(cfg)),
    }
}

// ── OpenAI-compatible streams ─────────────────────────────────────────────────

use reqwest::Response;
use serde_json::Value;

use line_stream::{error_body, line_stream, send, stream_error, End, Limits, Line, LIMITS};

/// Stream the text of an OpenAI-compatible SSE response. The answer is
/// complete at `[DONE]`, or when the server closes after a `finish_reason`.
/// A `finish_reason` alone does not end the stream, because some compatible
/// servers put one on every chunk.
fn openai_sse_stream(response: Response, limits: Limits) -> ChunkStream {
    line_stream(response, parse_openai_line, limits)
}

fn parse_openai_line(line: &[u8]) -> Line {
    // Everything else is a blank line, a comment such as OpenRouter's
    // `: OPENROUTER PROCESSING`, or an SSE field that carries no text.
    let Some(data) = line.strip_prefix(b"data:") else {
        return Line::default();
    };
    if data.trim_ascii() == b"[DONE]" {
        return Line {
            end: Some(End::Done),
            ..Line::default()
        };
    }
    let Ok(json) = serde_json::from_slice::<Value>(data) else {
        return Line::default();
    };
    let choice = &json["choices"][0];
    let end = stream_error(&json).or_else(|| match choice["finish_reason"].as_str()? {
        "" => None,
        "length" => Some(End::length_limit()),
        "content_filter" => Some(End::failed(
            "The answer was cut off by the provider's content filter.",
        )),
        "error" => Some(End::failed("Unexpected error from provider")),
        _ => Some(End::Finished),
    });
    Line {
        text: choice["delta"]["content"].as_str().unwrap_or("").into(),
        end,
    }
}

/// Shared POST helper for OpenAI-compatible chat-completions endpoints.
///
/// Extracts the duplication from the three near-identical providers
/// (openai / openrouter / generic). Caller supplies the URL, JSON body,
/// optional bearer token (some endpoints allow anonymous access — e.g.
/// local LM Studio), and any additional headers (e.g. OpenRouter's
/// HTTP-Referer + X-Title attribution).
///
/// Returns a streaming `ChunkStream` on 2xx, or a friendly error string
/// via `friendly_error` on any other status or network failure.
pub async fn post_openai_chat(
    url: &str,
    body: serde_json::Value,
    bearer: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> Result<ChunkStream, String> {
    post_openai_chat_within(LIMITS, url, body, bearer, extra_headers).await
}

async fn post_openai_chat_within(
    limits: Limits,
    url: &str,
    body: serde_json::Value,
    bearer: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> Result<ChunkStream, String> {
    let mut req = HTTP_CLIENT.post(url).json(&body);
    if let Some(token) = bearer.filter(|t| !t.is_empty()) {
        req = req.bearer_auth(token);
    }
    for (k, v) in extra_headers {
        req = req.header(*k, *v);
    }
    let resp = send(req, limits, |e| format!("Network error: {e}")).await?;
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = error_body(resp, limits).await;
        return Err(friendly_error(status, &body));
    }
    Ok(openai_sse_stream(resp, limits))
}

/// Friendly error from HTTP status + body.
pub fn friendly_error(status: u16, body: &str) -> String {
    let base = match status {
        400 => "Bad request — check your model name or prompt format",
        401 => "Authentication failed — check your API key",
        403 => "Access denied — your API key may not have permission for this model",
        404 => "Model not found — check the model name in Settings",
        429 => "Rate limit exceeded — try again in a moment",
        500 | 502 | 503 => "Provider server error — try again shortly",
        _ => "Unexpected error from provider",
    };
    if body.is_empty() {
        format!("{base} (HTTP {status})")
    } else {
        // Extract message from JSON error bodies
        let msg = serde_json::from_str::<Value>(body).ok().and_then(|v| {
            v["error"]["message"]
                .as_str()
                .or(v["message"].as_str())
                .map(|s| s.to_string())
        });
        match msg {
            Some(m) => format!("{base}: {m}"),
            None => format!("{base} (HTTP {status})"),
        }
    }
}

#[cfg(test)]
mod stream_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_statuses_map_to_human_messages() {
        assert!(friendly_error(401, "").contains("Authentication failed"));
        assert!(friendly_error(403, "").contains("Access denied"));
        assert!(friendly_error(404, "").contains("Model not found"));
        assert!(friendly_error(429, "").contains("Rate limit"));
        assert!(friendly_error(500, "").contains("Provider server error"));
        assert!(friendly_error(502, "").contains("Provider server error"));
        assert!(friendly_error(503, "").contains("Provider server error"));
    }

    #[test]
    fn unknown_status_falls_back_to_generic() {
        let msg = friendly_error(418, "");
        assert!(msg.contains("Unexpected"));
        assert!(msg.contains("418"));
    }

    #[test]
    fn empty_body_appends_status_code() {
        let msg = friendly_error(500, "");
        assert!(msg.contains("(HTTP 500)"));
    }

    #[test]
    fn json_error_object_message_is_extracted() {
        let body = r#"{"error":{"message":"your api key is invalid","type":"auth"}}"#;
        let msg = friendly_error(401, body);
        assert!(msg.contains("Authentication failed"));
        assert!(msg.contains("your api key is invalid"));
    }

    #[test]
    fn json_top_level_message_is_extracted() {
        let body = r#"{"message":"too many requests"}"#;
        let msg = friendly_error(429, body);
        assert!(msg.contains("Rate limit"));
        assert!(msg.contains("too many requests"));
    }

    #[test]
    fn non_json_body_falls_back_to_status_code() {
        let msg = friendly_error(500, "<html>gateway timeout</html>");
        assert!(msg.contains("Provider server error"));
        assert!(msg.contains("(HTTP 500)"));
    }
}
