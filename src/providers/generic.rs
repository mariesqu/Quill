// Generic OpenAI-compatible provider — for LM Studio, Groq, Jan.ai, etc.
use async_trait::async_trait;
use serde_json::json;

use super::line_stream::LIMITS;
use super::{openai_answer, openai_request, ChunkStream, Provider};
use crate::core::config::Config;

pub struct GenericProvider {
    model: String,
    api_key: String,
    base_url: String,
}

impl GenericProvider {
    pub fn new(cfg: &Config) -> Self {
        Self {
            model: cfg.model.clone(),
            api_key: cfg.api_key.clone().unwrap_or_default(),
            base_url: cfg.address().into(),
        }
    }

    pub(super) fn request(&self, system: &str, user: &str) -> reqwest::RequestBuilder {
        let url = format!("{}/chat/completions", self.base_url);
        let body = json!({
            "model": self.model,
            "stream": true,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user",   "content": user},
            ]
        });
        // Pass Some(&api_key) even when empty — openai_request filters
        // empty strings so local endpoints without auth still work.
        openai_request(&url, body, Some(&self.api_key), &[])
    }
}

#[async_trait]
impl Provider for GenericProvider {
    async fn stream_completion(&self, system: &str, user: &str) -> Result<ChunkStream, String> {
        openai_answer(self.request(system, user), LIMITS).await
    }
}
