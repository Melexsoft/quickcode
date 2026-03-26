//! Mock LLM provider for testing — returns pre-configured responses without any network calls.

use std::collections::VecDeque;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Mutex;
use tokio_stream::Stream;

use crate::errors::Result;
use crate::models::{FinishReason, TokenUsage};
use crate::provider::{LlmProvider, ModelInfo, StreamEvent, StreamInput};

pub struct MockProvider {
    pub responses: Arc<Mutex<VecDeque<String>>>,
}

impl MockProvider {
    pub fn new(responses: Vec<String>) -> Self {
        Self {
            responses: Arc::new(Mutex::new(responses.into())),
        }
    }

    /// Single fixed response (convenience constructor).
    pub fn with_response(text: impl Into<String>) -> Self {
        Self::new(vec![text.into()])
    }
}

#[async_trait]
impl LlmProvider for MockProvider {
    fn id(&self) -> &str {
        "mock"
    }

    fn name(&self) -> &str {
        "Mock"
    }

    async fn models(&self) -> Result<Vec<ModelInfo>> {
        Ok(vec![ModelInfo {
            id: "mock-model".to_string(),
            name: "Mock Model".to_string(),
            context_length: Some(100_000),
            max_tokens: Some(4096),
            input_cost: Some(0.0),
            output_cost: Some(0.0),
            cache_read_cost: None,
            cache_write_cost: None,
            reasoning: None,
            supports_images: Some(false),
            supports_tools: Some(true),
            variants: None,
        }])
    }

    fn is_authenticated(&self) -> bool {
        true
    }

    async fn stream(
        &self,
        _input: StreamInput,
    ) -> Result<Box<dyn Stream<Item = Result<StreamEvent>> + Send + Unpin>> {
        let text = {
            let mut lock = self.responses.lock().await;
            lock.pop_front().unwrap_or_else(|| "mock response".to_string())
        };

        let events: Vec<Result<StreamEvent>> = vec![
            Ok(StreamEvent::Start),
            Ok(StreamEvent::StartStep),
            Ok(StreamEvent::TextDelta {
                id: "text_0".to_string(),
                text,
            }),
            Ok(StreamEvent::FinishStep {
                finish_reason: FinishReason::EndTurn,
                usage: TokenUsage {
                    input: 10,
                    output: 5,
                    cache_read: None,
                    cache_write: None,
                    reasoning: None,
                },
            }),
            Ok(StreamEvent::Finish {
                finish_reason: FinishReason::EndTurn,
            }),
        ];
        Ok(Box::new(futures::stream::iter(events)))
    }
}
