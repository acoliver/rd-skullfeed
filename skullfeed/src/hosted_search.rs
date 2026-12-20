use crate::research::{
    Cancellation, ProviderExcerpt, ProviderResponse, SearchProvider, MAX_RESULTS,
};
use serde_json::{json, Value};
use std::time::Duration;

pub const EXA_MCP_ENDPOINT: &str = "https://mcp.exa.ai/mcp";
pub const MAX_MCP_RESPONSE_BYTES: usize = 1_048_576;
const MAX_QUERY_CHARS: usize = 2_048;
const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const PROVIDER_NAME: &str = "Exa hosted MCP";

struct RpcResult {
    value: Value,
    date: Option<String>,
}

/// An anonymous, bounded HTTP POST boundary for the Exa MCP endpoint.
///
/// Implementations POST JSON with `Accept: application/json, text/event-stream`,
/// attach no credentials, stop reading once `max_response_bytes` is exceeded,
/// and honor cancellation while sending and receiving. This module never
/// performs network I/O itself.
pub trait McpTransport {
    fn post(
        &self,
        endpoint: &str,
        body: &[u8],
        max_response_bytes: usize,
        cancellation: &dyn Cancellation,
    ) -> Result<McpTransportResponse, McpTransportError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpTransportResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    pub date: Option<String>,
    pub retry_after: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpTransportError {
    Unavailable,
    Cancelled,
    ResponseTooLarge,
}

pub struct ExaMcpSearchProvider<'a> {
    transport: &'a dyn McpTransport,
}

impl<'a> ExaMcpSearchProvider<'a> {
    pub const fn new(transport: &'a dyn McpTransport) -> Self {
        Self { transport }
    }

    fn exchange(
        &self,
        request: &Value,
        expected_id: u64,
        cancellation: &dyn Cancellation,
    ) -> Result<RpcResult, ProviderResponse> {
        let body = serde_json::to_vec(request).map_err(|_| ProviderResponse::Unavailable)?;
        let response = self.send(&body, cancellation)?;
        let value = parse_rpc_response(&response, expected_id)?;
        Ok(RpcResult {
            value,
            date: response.date,
        })
    }

    fn notify_initialized(&self, cancellation: &dyn Cancellation) -> Result<(), ProviderResponse> {
        let body = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .map_err(|_| ProviderResponse::Unavailable)?;
        let response = self.send(&body, cancellation)?;
        if (200..300).contains(&response.status) {
            Ok(())
        } else {
            Err(ProviderResponse::Unavailable)
        }
    }

    fn send(
        &self,
        body: &[u8],
        cancellation: &dyn Cancellation,
    ) -> Result<McpTransportResponse, ProviderResponse> {
        if cancellation.is_cancelled() {
            return Err(ProviderResponse::Cancelled);
        }
        let response = self
            .transport
            .post(EXA_MCP_ENDPOINT, body, MAX_MCP_RESPONSE_BYTES, cancellation)
            .map_err(map_transport_error)?;
        if cancellation.is_cancelled() {
            return Err(ProviderResponse::Cancelled);
        }
        if response.status == 429 {
            return Err(ProviderResponse::Throttled {
                retry_after: response.retry_after,
            });
        }
        if !(200..300).contains(&response.status) {
            return Err(ProviderResponse::Unavailable);
        }
        if response.body.len() > MAX_MCP_RESPONSE_BYTES {
            return Err(ProviderResponse::Unavailable);
        }
        Ok(response)
    }
}

impl SearchProvider for ExaMcpSearchProvider<'_> {
    fn search(
        &self,
        query: &str,
        limit: usize,
        cancellation: &dyn Cancellation,
    ) -> ProviderResponse {
        let query = query.trim();
        if cancellation.is_cancelled() {
            return ProviderResponse::Cancelled;
        }
        if query.is_empty() || limit == 0 {
            return ProviderResponse::Empty;
        }
        if query.chars().count() > MAX_QUERY_CHARS {
            return ProviderResponse::Unavailable;
        }
        let result_limit = limit.min(MAX_RESULTS);

        let initialize = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "skullfeed", "version": env!("CARGO_PKG_VERSION")}
            }
        });
        match self.exchange(&initialize, 1, cancellation) {
            Ok(response) if response.value.is_object() => {}
            Ok(_) => return ProviderResponse::Unavailable,
            Err(error) => return error,
        }

        if let Err(error) = self.notify_initialized(cancellation) {
            return error;
        }

        let tools = match self.exchange(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
            2,
            cancellation,
        ) {
            Ok(response) => response.value,
            Err(error) => return error,
        };
        let has_search_tool = tools
            .get("tools")
            .and_then(Value::as_array)
            .is_some_and(|tools| {
                tools
                    .iter()
                    .any(|tool| tool.get("name").and_then(Value::as_str) == Some("web_search_exa"))
            });
        if !has_search_tool {
            return ProviderResponse::Unavailable;
        }

        let result = match self.exchange(
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "web_search_exa",
                    "arguments": {"query": query, "numResults": result_limit}
                }
            }),
            3,
            cancellation,
        ) {
            Ok(result) => result,
            Err(error) => return error,
        };
        if cancellation.is_cancelled() {
            return ProviderResponse::Cancelled;
        }
        if result.value.get("isError").and_then(Value::as_bool) == Some(true) {
            return classify_tool_error(&result.value);
        }

        let Some(excerpts) = extract_results(&result.value, result.date.as_deref(), result_limit)
        else {
            return ProviderResponse::Unavailable;
        };
        if cancellation.is_cancelled() {
            return ProviderResponse::Cancelled;
        }
        if excerpts.is_empty() {
            ProviderResponse::Empty
        } else {
            ProviderResponse::Results(excerpts)
        }
    }
}

fn map_transport_error(error: McpTransportError) -> ProviderResponse {
    match error {
        McpTransportError::Cancelled => ProviderResponse::Cancelled,
        McpTransportError::Unavailable | McpTransportError::ResponseTooLarge => {
            ProviderResponse::Unavailable
        }
    }
}

fn parse_rpc_response(
    response: &McpTransportResponse,
    expected_id: u64,
) -> Result<Value, ProviderResponse> {
    let content_type = response
        .content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let parsed = match content_type.as_str() {
        "application/json" => serde_json::from_slice::<Value>(&response.body)
            .map_err(|_| ProviderResponse::Unavailable)
            .and_then(|value| parse_rpc_value(&value, expected_id)),
        "text/event-stream" => parse_sse(&response.body, expected_id),
        _ => Err(ProviderResponse::Unavailable),
    }?;
    Ok(parsed)
}

fn parse_sse(body: &[u8], expected_id: u64) -> Result<Value, ProviderResponse> {
    let body = std::str::from_utf8(body).map_err(|_| ProviderResponse::Unavailable)?;
    let mut data = String::new();
    for line in body.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if !data.is_empty() {
                let event_data = data.trim_end_matches('\n');
                if let Ok(value) = serde_json::from_str::<Value>(event_data) {
                    if response_id(&value) == Some(expected_id) {
                        return parse_rpc_value(&value, expected_id);
                    }
                }
                data.clear();
            }
        } else if let Some(value) = line.strip_prefix("data:") {
            data.push_str(value.trim_start());
            data.push('\n');
        }
    }
    Err(ProviderResponse::Unavailable)
}

fn response_id(response: &Value) -> Option<u64> {
    response.get("id").and_then(Value::as_u64)
}

fn parse_rpc_value(response: &Value, expected_id: u64) -> Result<Value, ProviderResponse> {
    if response.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || response_id(response) != Some(expected_id)
    {
        return Err(ProviderResponse::Unavailable);
    }
    if let Some(error) = response.get("error") {
        let message = error.to_string().to_ascii_lowercase();
        if is_throttle_message(&message) {
            return Err(ProviderResponse::Throttled { retry_after: None });
        }
        return Err(ProviderResponse::Unavailable);
    }
    response
        .get("result")
        .cloned()
        .ok_or(ProviderResponse::Unavailable)
}

fn classify_tool_error(result: &Value) -> ProviderResponse {
    let message = result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if is_throttle_message(&message) {
        ProviderResponse::Throttled { retry_after: None }
    } else {
        ProviderResponse::Unavailable
    }
}

fn is_throttle_message(message: &str) -> bool {
    message.contains("429")
        || message.contains("rate limit")
        || message.contains("rate-limit")
        || message.contains("too many requests")
        || message.contains("throttl")
}

fn extract_results(
    result: &Value,
    response_date: Option<&str>,
    limit: usize,
) -> Option<Vec<ProviderExcerpt>> {
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let retrieved_at = result
        .get("retrievedAt")
        .or_else(|| result.get("retrieved_at"))
        .or_else(|| result.get("retrievalTime"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| response_date.map(str::to_owned));
    let mut excerpts = Vec::new();

    if let Some(structured) = result.get("structuredContent") {
        append_structured_results(structured, retrieved_at.as_deref(), limit, &mut excerpts);
    }
    if excerpts.is_empty() {
        if let Some(content) = result.get("content").and_then(Value::as_array) {
            for item in content {
                if excerpts.len() >= limit {
                    break;
                }
                let Some(text) = item.get("text").and_then(Value::as_str) else {
                    continue;
                };
                if let Ok(structured) = serde_json::from_str::<Value>(text) {
                    append_structured_results(
                        &structured,
                        retrieved_at.as_deref(),
                        limit,
                        &mut excerpts,
                    );
                } else {
                    append_exa_text(text, retrieved_at.as_deref(), limit, &mut excerpts);
                }
            }
        }
    }
    excerpts.truncate(limit);
    Some(excerpts)
}

fn append_structured_results(
    value: &Value,
    fallback_retrieved_at: Option<&str>,
    limit: usize,
    excerpts: &mut Vec<ProviderExcerpt>,
) {
    let results = value
        .get("results")
        .or_else(|| value.get("webSearchResults"))
        .and_then(Value::as_array);
    let Some(results) = results else {
        return;
    };
    for result in results {
        if excerpts.len() >= limit {
            break;
        }
        let Some(url) = result
            .get("canonical_url")
            .or_else(|| result.get("canonicalUrl"))
            .or_else(|| result.get("url"))
            .and_then(Value::as_str)
            .and_then(canonical_web_url)
        else {
            continue;
        };
        let Some(excerpt) = result
            .get("text")
            .or_else(|| result.get("snippet"))
            .or_else(|| result.get("content"))
            .or_else(|| result.get("excerpt"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            continue;
        };
        let retrieved_at = result
            .get("retrievedAt")
            .or_else(|| result.get("retrieved_at"))
            .or_else(|| result.get("retrievalTime"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| fallback_retrieved_at.map(str::to_owned));
        excerpts.push(ProviderExcerpt {
            excerpt: excerpt.to_owned(),
            provider: PROVIDER_NAME.to_owned(),
            canonical_url: url,
            retrieved_at,
        });
    }
}

fn append_exa_text(
    text: &str,
    retrieved_at: Option<&str>,
    limit: usize,
    excerpts: &mut Vec<ProviderExcerpt>,
) {
    let mut url: Option<String> = None;
    let mut excerpt = String::new();
    let mut collecting_content = false;

    for line in text.lines().chain(std::iter::once("URL:")) {
        let trimmed = line.trim();
        if let Some(value) = trimmed.strip_prefix("URL:") {
            append_text_record(&mut url, &mut excerpt, retrieved_at, excerpts, limit);
            url = canonical_web_url(value.trim());
            collecting_content = false;
        } else if let Some(value) = trimmed
            .strip_prefix("Content:")
            .or_else(|| trimmed.strip_prefix("Highlights:"))
            .or_else(|| trimmed.strip_prefix("Text:"))
        {
            collecting_content = true;
            append_excerpt_line(&mut excerpt, value.trim());
        } else if trimmed.starts_with("Title:") && url.is_some() {
            append_text_record(&mut url, &mut excerpt, retrieved_at, excerpts, limit);
            collecting_content = false;
        } else if collecting_content {
            append_excerpt_line(&mut excerpt, line.trim());
        }
    }
}

fn append_excerpt_line(excerpt: &mut String, line: &str) {
    if !excerpt.is_empty() && !line.is_empty() {
        excerpt.push(' ');
    }
    if !line.is_empty() {
        excerpt.push_str(line);
    }
}

fn append_text_record(
    url: &mut Option<String>,
    excerpt: &mut String,
    retrieved_at: Option<&str>,
    excerpts: &mut Vec<ProviderExcerpt>,
    limit: usize,
) {
    if let Some(canonical_url) = url.take() {
        let excerpt = excerpt.trim();
        if !excerpt.is_empty() && excerpts.len() < limit {
            excerpts.push(ProviderExcerpt {
                excerpt: excerpt.to_owned(),
                provider: PROVIDER_NAME.to_owned(),
                canonical_url,
                retrieved_at: retrieved_at.map(str::to_owned),
            });
        }
    }
    excerpt.clear();
}

fn canonical_web_url(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() || url.chars().any(char::is_whitespace) || url.chars().any(char::is_control) {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let (without_fragment, _) = rest.split_once('#').unwrap_or((rest, ""));
    let authority_end = without_fragment
        .find(['/', '?'])
        .unwrap_or(without_fragment.len());
    let authority = &without_fragment[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let remainder = &without_fragment[authority_end..];
    Some(format!(
        "{scheme}://{}{}",
        authority.to_ascii_lowercase(),
        remainder
    ))
}
