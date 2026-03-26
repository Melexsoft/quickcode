use async_trait::async_trait;
use serde_json::Value;
use super::{Tool, ToolContext, ToolOutput};
use crate::errors::*;

pub struct WebFetchTool;

#[async_trait]
impl Tool for WebFetchTool {
    fn name(&self) -> &str { "web_fetch" }

    fn description(&self) -> &str {
        "Fetch the content of a URL and return it as readable text (HTML converted to markdown). Use for reading documentation, GitHub pages, and any public web page."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "The URL to fetch (must start with http:// or https://)"
                },
                "max_length": {
                    "type": "integer",
                    "description": "Maximum characters to return (default: 20000)"
                }
            },
            "required": ["url"]
        })
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let url = args["url"].as_str()
            .ok_or_else(|| QuickcodeError::Tool("url is required".into()))?;

        // Validate URL scheme
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(QuickcodeError::Tool("URL must start with http:// or https://".into()));
        }

        // Block SSRF: reject requests to private/loopback addresses
        block_ssrf(url)?;

        let max_length = args["max_length"].as_u64().unwrap_or(20_000) as usize;

        // Fetch with timeout
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .user_agent("quickcode/0.1.0")
            .build()
            .map_err(|e| QuickcodeError::Http(e.to_string()))?;

        let response = client
            .get(url)
            .send()
            .await
            .map_err(|e| QuickcodeError::Http(format!("Failed to fetch {}: {}", url, e)))?;

        let status = response.status();
        if !status.is_success() {
            return Err(QuickcodeError::Http(format!(
                "HTTP {} for URL: {}", status.as_u16(), url
            )));
        }

        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        // Reject responses larger than 5 MB (spec Appendix B)
        const MAX_BODY_BYTES: u64 = 5 * 1024 * 1024;
        if let Some(len) = response.content_length() {
            if len > MAX_BODY_BYTES {
                return Err(QuickcodeError::Http(format!(
                    "Response too large: {} bytes (limit {} MB)", len, MAX_BODY_BYTES / 1024 / 1024
                )));
            }
        }

        // Stream bytes, enforcing the size cap even without Content-Length
        let mut body_bytes = Vec::new();
        let mut stream = response.bytes_stream();
        use futures::StreamExt as _;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| QuickcodeError::Http(format!("Failed to read response body: {}", e)))?;
            body_bytes.extend_from_slice(&chunk);
            if body_bytes.len() as u64 > MAX_BODY_BYTES {
                return Err(QuickcodeError::Http(format!(
                    "Response body exceeded {} MB limit", MAX_BODY_BYTES / 1024 / 1024
                )));
            }
        }
        let body = String::from_utf8_lossy(&body_bytes).into_owned();

        // Convert HTML to readable text
        let text = if content_type.contains("text/html") {
            html_to_text(&body)
        } else {
            body
        };

        // Truncate
        let text = if text.len() > max_length {
            format!("{}\n\n[... truncated at {} chars]", &text[..max_length], max_length)
        } else {
            text
        };

        Ok(ToolOutput::text(text).with_title(format!("Fetched: {}", url)))
    }
}

/// Reject URLs that resolve to private/loopback addresses to prevent SSRF.
/// Checks the hostname in the URL (literal IPs and well-known loopback names).
fn block_ssrf(url: &str) -> Result<()> {
    // Parse hostname out of the URL
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or("")
        .split('/')
        .next()
        .unwrap_or("")
        .split('@')
        .last()
        .unwrap_or("")
        // strip port
        .rsplit_once(':')
        .map(|(h, _)| h)
        .unwrap_or_else(|| {
            url.split("://")
                .nth(1)
                .unwrap_or("")
                .split('/')
                .next()
                .unwrap_or("")
                .split('@')
                .last()
                .unwrap_or("")
        });

    // Reject loopback / localhost names
    let host_lower = host.to_lowercase();
    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower == "ip6-localhost"
        || host_lower == "ip6-loopback"
    {
        return Err(QuickcodeError::Tool(
            "Requests to localhost are not allowed".into(),
        ));
    }

    // Try to parse as an IP address and reject private/loopback ranges
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        let blocked = match ip {
            std::net::IpAddr::V4(v4) => {
                v4.is_loopback()          // 127.0.0.0/8
                    || v4.is_private()    // 10/8, 172.16/12, 192.168/16
                    || v4.is_link_local() // 169.254/16
                    || v4.is_broadcast()
                    || v4.is_unspecified() // 0.0.0.0
            }
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback()       // ::1
                    || v6.is_unspecified() // ::
                    // fc00::/7 (unique local)
                    || (v6.segments()[0] & 0xfe00) == 0xfc00
                    // fe80::/10 (link-local)
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        };
        if blocked {
            return Err(QuickcodeError::Tool(
                "Requests to private or loopback IP addresses are not allowed".into(),
            ));
        }
    }

    Ok(())
}

/// Convert HTML to plain text — strips tags and decodes common entities
fn html_to_text(html: &str) -> String {
    // Remove script and style blocks entirely
    let re_script = regex::Regex::new(r"(?si)<(script|style)[^>]*>.*?</\1>").unwrap();
    let no_scripts = re_script.replace_all(html, "");

    // Replace block-level elements with newlines
    let re_block = regex::Regex::new(r"(?i)<(br|p|div|h[1-6]|li|tr|blockquote)[^>]*>").unwrap();
    let with_newlines = re_block.replace_all(&no_scripts, "\n");

    // Strip all remaining HTML tags
    let re_tags = regex::Regex::new(r"<[^>]+>").unwrap();
    let plain = re_tags.replace_all(&with_newlines, "");

    // Decode common HTML entities
    let decoded = plain
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&apos;", "'");

    // Collapse excessive whitespace/newlines
    let re_ws = regex::Regex::new(r"\n{3,}").unwrap();
    let collapsed = re_ws.replace_all(&decoded, "\n\n");

    // Trim leading/trailing whitespace on each line
    collapsed
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}
