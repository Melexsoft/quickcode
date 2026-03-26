use async_trait::async_trait;
use serde_json::Value;
use super::{Tool, ToolContext, ToolOutput};
use crate::errors::*;

pub struct WebSearchTool;

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &str { "web_search" }

    fn description(&self) -> &str {
        "Search the web for information. Returns a list of results with titles, URLs, and snippets. Use for finding documentation, current information, or answers to questions."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "The search query"
                },
                "num_results": {
                    "type": "integer",
                    "description": "Number of results to return (default: 5, max: 10)"
                }
            },
            "required": ["query"]
        })
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let query = args["query"].as_str()
            .ok_or_else(|| QuickcodeError::Tool("query is required".into()))?;
        let num_results = args["num_results"].as_u64().unwrap_or(5).min(10) as usize;

        let results = search_duckduckgo(query, num_results).await?;

        if results.is_empty() {
            return Ok(ToolOutput::text(format!("No results found for: {}", query))
                .with_title(format!("Search: {}", query)));
        }

        let formatted = results
            .iter()
            .enumerate()
            .map(|(i, r)| format!("{}. **{}**\n   URL: {}\n   {}\n", i + 1, r.title, r.url, r.snippet))
            .collect::<Vec<_>>()
            .join("\n");

        Ok(ToolOutput::text(formatted).with_title(format!("Search: {} ({} results)", query, results.len())))
    }
}

#[derive(Debug)]
struct SearchResult {
    title: String,
    url: String,
    snippet: String,
}

async fn search_duckduckgo(query: &str, _num: usize) -> Result<Vec<SearchResult>> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .user_agent("Mozilla/5.0 (compatible; quickcode/0.1.0)")
        .build()
        .map_err(|e| QuickcodeError::Http(e.to_string()))?;

    // DuckDuckGo HTML search
    let url = format!(
        "https://html.duckduckgo.com/html/?q={}",
        urlencoding::encode(query)
    );

    let resp = client
        .get(&url)
        .header("Accept", "text/html")
        .send()
        .await
        .map_err(|e| QuickcodeError::Http(format!("Search request failed: {}", e)))?;

    if !resp.status().is_success() {
        return Err(QuickcodeError::Http(format!("Search returned HTTP {}", resp.status())));
    }

    let body = resp.text().await
        .map_err(|e| QuickcodeError::Http(e.to_string()))?;

    Ok(parse_duckduckgo_results(&body))
}

fn parse_duckduckgo_results(html: &str) -> Vec<SearchResult> {
    let mut results = Vec::new();

    // Simple HTML parsing — extract result blocks
    // DuckDuckGo HTML results have a consistent structure
    let re_result = regex::Regex::new(
        r#"(?s)<a[^>]+class="[^"]*result__a[^"]*"[^>]+href="([^"]+)"[^>]*>(.*?)</a>.*?<a[^>]+class="[^"]*result__snippet[^"]*"[^>]*>(.*?)</a>"#
    ).unwrap_or_else(|_| regex::Regex::new(r"x^").unwrap());

    for cap in re_result.captures_iter(html).take(10) {
        let url = cap.get(1).map(|m| m.as_str()).unwrap_or("").to_string();
        let title_html = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        let snippet_html = cap.get(3).map(|m| m.as_str()).unwrap_or("");

        let title = strip_tags(title_html);
        let snippet = strip_tags(snippet_html);

        // Skip DDG internal links
        if url.is_empty() || url.starts_with("//duckduckgo.com") {
            continue;
        }

        results.push(SearchResult { title, url, snippet });
    }

    results
}

fn strip_tags(s: &str) -> String {
    let re = regex::Regex::new(r"<[^>]+>").unwrap_or_else(|_| regex::Regex::new(r"x^").unwrap());
    let plain = re.replace_all(s, "");
    plain
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .trim()
        .to_string()
}
