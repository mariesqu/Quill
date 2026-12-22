use async_trait::async_trait;
use serde_json::{json, Value};

use super::line_stream::{error_body, line_stream, send, stream_error, End, Limits, Line, LIMITS};
use super::{ChunkStream, Provider, HTTP_CLIENT};
use crate::core::config::Config;

pub struct OllamaProvider {
    model: String,
    base_url: String,
    limits: Limits,
}

impl OllamaProvider {
    pub fn new(cfg: &Config) -> Self {
        Self {
            model: cfg.model.clone(),
            base_url: cfg
                .base_url
                .clone()
                .unwrap_or_else(|| "http://localhost:11434".into()),
            limits: LIMITS,
        }
    }
}

#[async_trait]
impl Provider for OllamaProvider {
    async fn stream_completion(&self, system: &str, user: &str) -> Result<ChunkStream, String> {
        let url = format!("{}/api/generate", self.base_url.trim_end_matches('/'));
        let body = json!({
            "model":  self.model,
            "system": system,
            "prompt": user,
            "stream": true,
        });

        let request = HTTP_CLIENT.post(&url).json(&body);
        let resp = send(request, self.limits, |e| {
            format!("Ollama connection error: {e}. Is Ollama running?")
        })
        .await?;

        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body = error_body(resp, self.limits).await;
            return Err(format!("Ollama error (HTTP {status}): {body}"));
        }

        Ok(line_stream(resp, parse_line, self.limits))
    }
}

#[cfg(test)]
pub(super) fn with_limits(cfg: &Config, limits: Limits) -> OllamaProvider {
    OllamaProvider {
        limits,
        ..OllamaProvider::new(cfg)
    }
}

/// One line of Ollama's NDJSON body. The answer is complete at `"done": true`.
fn parse_line(line: &[u8]) -> Line {
    let Ok(json) = serde_json::from_slice::<Value>(line) else {
        return Line::default();
    };
    let done = json["done"].as_bool().unwrap_or(false);
    let end = stream_error(&json).or_else(|| match json["done_reason"].as_str() {
        _ if !done => None,
        Some("length") => Some(End::length_limit()),
        _ => Some(End::Done),
    });
    Line {
        text: json["response"].as_str().unwrap_or("").into(),
        end,
    }
}
