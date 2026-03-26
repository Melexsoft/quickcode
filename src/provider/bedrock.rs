use async_trait::async_trait;
use futures::StreamExt;
use tokio_stream::Stream;

use crate::errors::{QuickcodeError, Result};
use crate::models::FinishReason;

use super::{LlmProvider, ModelInfo, StreamEvent, StreamInput};

pub struct BedrockProvider {
    access_key_id: Option<String>,
    secret_access_key: Option<String>,
    region: Option<String>,
}

impl BedrockProvider {
    pub fn new(_config: &crate::config::Config) -> Self {
        let access_key_id = std::env::var("AWS_ACCESS_KEY_ID").ok();
        let secret_access_key = std::env::var("AWS_SECRET_ACCESS_KEY").ok();
        let region = std::env::var("AWS_REGION")
            .ok()
            .or_else(|| std::env::var("AWS_DEFAULT_REGION").ok());

        Self {
            access_key_id,
            secret_access_key,
            region,
        }
    }

    /// Determine the cross-region inference prefix for a given AWS region.
    fn region_prefix(region: &str) -> &'static str {
        if region.starts_with("us-") {
            "us."
        } else if region.starts_with("eu-") {
            "eu."
        } else if region.starts_with("ap-northeast-") {
            "jp."
        } else {
            ""
        }
    }
}

#[async_trait]
impl LlmProvider for BedrockProvider {
    fn id(&self) -> &str {
        "bedrock"
    }

    fn name(&self) -> &str {
        "Amazon Bedrock"
    }

    fn is_authenticated(&self) -> bool {
        let has_key = self.access_key_id.as_deref().map(|k| !k.is_empty()).unwrap_or(false);
        let has_secret = self.secret_access_key.as_deref().map(|s| !s.is_empty()).unwrap_or(false);
        let has_region = self.region.as_deref().map(|r| !r.is_empty()).unwrap_or(false);
        has_key && has_secret && has_region
    }

    async fn models(&self) -> Result<Vec<ModelInfo>> {
        let region = self.region.as_deref().unwrap_or("us-east-1");
        let prefix = Self::region_prefix(region);

        Ok(vec![
            ModelInfo {
                id: format!("{}anthropic.claude-3-5-sonnet-20241022-v2:0", prefix),
                name: "Claude 3.5 Sonnet (Bedrock)".to_string(),
                context_length: Some(200_000),
                max_tokens: Some(8_192),
                input_cost: Some(3.0),
                output_cost: Some(15.0),
                cache_read_cost: None,
                cache_write_cost: None,
                reasoning: Some(false),
                supports_images: Some(true),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: format!("{}anthropic.claude-3-haiku-20240307-v1:0", prefix),
                name: "Claude 3 Haiku (Bedrock)".to_string(),
                context_length: Some(200_000),
                max_tokens: Some(4_096),
                input_cost: Some(0.25),
                output_cost: Some(1.25),
                cache_read_cost: None,
                cache_write_cost: None,
                reasoning: Some(false),
                supports_images: Some(true),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: format!("{}meta.llama3-70b-instruct-v1:0", prefix),
                name: "Llama 3 70B Instruct (Bedrock)".to_string(),
                context_length: Some(8_192),
                max_tokens: Some(4_096),
                input_cost: Some(0.99),
                output_cost: Some(0.99),
                cache_read_cost: None,
                cache_write_cost: None,
                reasoning: Some(false),
                supports_images: Some(false),
                supports_tools: Some(false),
                variants: None,
            },
            ModelInfo {
                id: format!("{}amazon.titan-text-express-v1", prefix),
                name: "Titan Text Express (Bedrock)".to_string(),
                context_length: Some(8_192),
                max_tokens: Some(8_192),
                input_cost: Some(0.2),
                output_cost: Some(0.65),
                cache_read_cost: None,
                cache_write_cost: None,
                reasoning: Some(false),
                supports_images: Some(false),
                supports_tools: Some(false),
                variants: None,
            },
        ])
    }

    async fn stream(
        &self,
        input: StreamInput,
    ) -> Result<Box<dyn Stream<Item = Result<StreamEvent>> + Send + Unpin>> {
        let access_key = self.access_key_id.as_deref()
            .ok_or_else(|| QuickcodeError::Provider("AWS_ACCESS_KEY_ID not set".into()))?;
        let secret_key = self.secret_access_key.as_deref()
            .ok_or_else(|| QuickcodeError::Provider("AWS_SECRET_ACCESS_KEY not set".into()))?;
        let region = self.region.as_deref().unwrap_or("us-east-1");

        // Strip "bedrock/" prefix if present
        let model_id = input.model_id.trim_start_matches("bedrock/");
        let prefix = Self::region_prefix(region);
        let url = format!(
            "https://bedrock-runtime.{}.amazonaws.com/model/{}{}/converse-stream",
            region,
            prefix,
            urlencoding::encode(model_id)
        );

        // Build request body — Bedrock ConverseStream uses a specific format
        let llm_messages = crate::provider::message_convert::messages_to_llm(&[]);
        // Use the input messages directly (already LlmMessage format)
        let messages_json: Vec<serde_json::Value> = input.messages.iter()
            .map(|m| serde_json::to_value(m).unwrap_or(serde_json::Value::Null))
            .collect();
        let _ = llm_messages; // suppress unused warning

        // Convert LlmMessages to Bedrock converse format
        let bedrock_messages: Vec<serde_json::Value> = input.messages.iter()
            .map(|m| {
                let content: Vec<serde_json::Value> = m.content.iter().filter_map(|c| {
                    match c {
                        super::LlmContent::Text { text } => {
                            Some(serde_json::json!({"text": text}))
                        }
                        _ => None, // skip images/tool calls for simplicity
                    }
                }).collect();
                serde_json::json!({
                    "role": m.role,
                    "content": content,
                })
            })
            .collect();
        let _ = messages_json; // suppress unused warning

        let system_content: Vec<serde_json::Value> = input.system_prompts.iter()
            .map(|s| serde_json::json!({"text": s}))
            .collect();

        let body = serde_json::json!({
            "messages": bedrock_messages,
            "inferenceConfig": {
                "maxTokens": input.max_tokens.unwrap_or(4096),
            },
            "system": system_content,
        });
        let body_bytes = serde_json::to_vec(&body).unwrap();

        // Sign the request with SigV4
        let auth_headers = sign_request_v4(
            "POST", &url, region, "bedrock",
            access_key, secret_key, &body_bytes,
        );

        let client = reqwest::Client::new();
        let mut req = client.post(&url).body(body_bytes);
        for (k, v) in &auth_headers {
            req = req.header(k, v);
        }

        let resp = req.send().await
            .map_err(|e| QuickcodeError::Provider(format!("Bedrock request failed: {}", e)))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body_text = resp.text().await.unwrap_or_default();
            return Err(QuickcodeError::Http(format!(
                "Bedrock error {}: {}", status, body_text
            )));
        }

        Ok(Box::new(Box::pin(parse_bedrock_event_stream(resp, input.cancel))))
    }
}

/// Minimal AWS SigV4 request signing.
/// Returns a HashMap of headers to add to the request.
fn sign_request_v4(
    method: &str,
    url_str: &str,
    region: &str,
    service: &str,
    access_key: &str,
    secret_key: &str,
    body: &[u8],
) -> std::collections::HashMap<String, String> {
    use hmac::{Hmac, Mac};
    use sha2::{Digest, Sha256};

    let now = chrono::Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();

    // Hash body
    let body_hash = hex::encode(Sha256::digest(body));

    // Parse URL
    let parsed_url = url_str.parse::<url::Url>().unwrap();
    let host = parsed_url.host_str().unwrap_or("").to_string();
    let path = parsed_url.path().to_string();
    let query = parsed_url.query().unwrap_or("").to_string();

    // Canonical headers (must be sorted)
    let canonical_headers = format!(
        "content-type:application/json\nhost:{}\nx-amz-date:{}\n",
        host, amz_date
    );
    let signed_headers = "content-type;host;x-amz-date";

    let canonical_request = format!(
        "{method}\n{path}\n{query}\n{canonical_headers}\n{signed_headers}\n{body_hash}",
        method = method,
        path = path,
        query = query,
        canonical_headers = canonical_headers,
        signed_headers = signed_headers,
        body_hash = body_hash,
    );

    let credential_scope = format!("{}/{}/{}/aws4_request", date_stamp, region, service);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{canonical_hash}",
        amz_date = amz_date,
        credential_scope = credential_scope,
        canonical_hash = hex::encode(Sha256::digest(canonical_request.as_bytes())),
    );

    // Derive signing key
    fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
        type HmacSha256 = Hmac<Sha256>;
        let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
        mac.update(data);
        mac.finalize().into_bytes().to_vec()
    }

    let k_date = hmac_sha256(format!("AWS4{}", secret_key).as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    let signing_key = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes()));

    let auth_header = format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{credential_scope},SignedHeaders={signed_headers},Signature={signature}",
        access_key = access_key,
        credential_scope = credential_scope,
        signed_headers = signed_headers,
        signature = signature,
    );

    let mut headers = std::collections::HashMap::new();
    headers.insert("Authorization".to_string(), auth_header);
    headers.insert("x-amz-date".to_string(), amz_date);
    headers.insert("content-type".to_string(), "application/json".to_string());
    headers
}

/// Parse an AWS EventStream binary framing from Bedrock's converse-stream response.
/// Yields StreamEvents extracted from the JSON payloads.
fn parse_bedrock_event_stream(
    resp: reqwest::Response,
    cancel: tokio_util::sync::CancellationToken,
) -> impl tokio_stream::Stream<Item = Result<StreamEvent>> + Send {
    async_stream::stream! {
        let mut byte_stream = resp.bytes_stream();
        let mut buffer: Vec<u8> = Vec::new();

        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                chunk = byte_stream.next() => {
                    match chunk {
                        None => break,
                        Some(Err(e)) => {
                            yield Err(QuickcodeError::Provider(format!("Bedrock stream error: {}", e)));
                            break;
                        }
                        Some(Ok(bytes)) => {
                            buffer.extend_from_slice(&bytes);

                            // Parse as many complete frames as possible
                            loop {
                                // Each frame: 4-byte total_len, 4-byte headers_len, 4-byte prelude_crc,
                                //             headers, payload, 4-byte message_crc
                                if buffer.len() < 12 { break; }
                                let total_len = u32::from_be_bytes(
                                    buffer[0..4].try_into().unwrap()
                                ) as usize;
                                if total_len < 16 || buffer.len() < total_len { break; }

                                let headers_len = u32::from_be_bytes(
                                    buffer[4..8].try_into().unwrap()
                                ) as usize;

                                // headers start at offset 12 (after prelude + prelude CRC)
                                let headers_end = 12 + headers_len;
                                // payload ends 4 bytes before the frame end (message CRC)
                                let payload_end = total_len.saturating_sub(4);

                                if headers_end > payload_end || payload_end > total_len {
                                    // Malformed frame — skip it
                                    buffer.drain(..total_len);
                                    break;
                                }

                                let payload = &buffer[headers_end..payload_end];

                                // Try to parse payload as JSON event
                                if let Ok(event) = serde_json::from_slice::<serde_json::Value>(payload) {
                                    // contentBlockDelta — text chunk
                                    if let Some(text) = event
                                        .pointer("/contentBlockDelta/delta/text")
                                        .and_then(|v| v.as_str())
                                    {
                                        yield Ok(StreamEvent::TextDelta {
                                            id: String::new(),
                                            text: text.to_string(),
                                        });
                                    }
                                    // metadata — token usage (marks end of stream)
                                    if let Some(usage) = event.pointer("/metadata/usage") {
                                        let input_tokens = usage["inputTokens"].as_i64().unwrap_or(0);
                                        let output_tokens = usage["outputTokens"].as_i64().unwrap_or(0);
                                        yield Ok(StreamEvent::FinishStep {
                                            finish_reason: FinishReason::EndTurn,
                                            usage: crate::models::TokenUsage {
                                                input: input_tokens,
                                                output: output_tokens,
                                                cache_read: None,
                                                cache_write: None,
                                                reasoning: None,
                                            },
                                        });
                                    }
                                }

                                buffer.drain(..total_len);
                            }
                        }
                    }
                }
            }
        }
    }
}
