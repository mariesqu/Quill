use async_trait::async_trait;
use serde_json::json;

use super::line_stream::LIMITS;
use super::{openai_answer, openai_request, ChunkStream, Provider};
use crate::core::config::Config;

pub struct OpenAIProvider {
    model: String,
    api_key: String,
    base_url: String,
}

impl OpenAIProvider {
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
        openai_request(&url, body, Some(&self.api_key), &[])
    }
}

#[async_trait]
impl Provider for OpenAIProvider {
    async fn stream_completion(&self, system: &str, user: &str) -> Result<ChunkStream, String> {
        openai_answer(self.request(system, user), LIMITS).await
    }
}
