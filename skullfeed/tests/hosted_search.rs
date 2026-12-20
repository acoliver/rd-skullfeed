use serde_json::{json, Value};
use skullfeed::hosted_search::{
    ExaMcpSearchProvider, McpTransport, McpTransportError, McpTransportResponse,
    MAX_MCP_RESPONSE_BYTES,
};
use skullfeed::research::{Cancellation, ProviderResponse, SearchProvider, MAX_RESULTS};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct ReplayTransport {
    replies: Mutex<VecDeque<Result<McpTransportResponse, McpTransportError>>>,
    requests: Mutex<Vec<Vec<u8>>>,
    response_limits: Mutex<Vec<usize>>,
    cancel_after_response: Option<Arc<AtomicBool>>,
}

impl ReplayTransport {
    fn new(replies: Vec<McpTransportResponse>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().map(Ok).collect()),
            requests: Mutex::new(Vec::new()),
            response_limits: Mutex::new(Vec::new()),
            cancel_after_response: None,
        }
    }

    fn cancelling_after_first_response(
        flag: Arc<AtomicBool>,
        replies: Vec<McpTransportResponse>,
    ) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().map(Ok).collect()),
            requests: Mutex::new(Vec::new()),
            response_limits: Mutex::new(Vec::new()),
            cancel_after_response: Some(flag),
        }
    }

    fn with_errors(replies: Vec<Result<McpTransportResponse, McpTransportError>>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
            response_limits: Mutex::new(Vec::new()),
            cancel_after_response: None,
        }
    }

    fn requests(&self) -> Vec<Vec<u8>> {
        self.requests.lock().expect("requests lock").clone()
    }

    fn response_limits(&self) -> Vec<usize> {
        self.response_limits.lock().expect("limits lock").clone()
    }
}

impl McpTransport for ReplayTransport {
    fn post(
        &self,
        endpoint: &str,
        body: &[u8],
        max_response_bytes: usize,
        cancellation: &dyn Cancellation,
    ) -> Result<McpTransportResponse, McpTransportError> {
        assert_eq!(endpoint, "https://mcp.exa.ai/mcp");
        assert!(!cancellation.is_cancelled());
        self.requests
            .lock()
            .expect("requests lock")
            .push(body.to_vec());
        self.response_limits
            .lock()
            .expect("limits lock")
            .push(max_response_bytes);
        let reply = self
            .replies
            .lock()
            .expect("replies lock")
            .pop_front()
            .expect("scripted response");
        if let Some(flag) = &self.cancel_after_response {
            flag.store(true, Ordering::SeqCst);
        }
        reply
    }
}

struct ReplayCancellation(Arc<AtomicBool>);

impl Cancellation for ReplayCancellation {
    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

struct NeverCancelled;

impl Cancellation for NeverCancelled {
    fn is_cancelled(&self) -> bool {
        false
    }
}

fn json_response(id: u64, result: &Value) -> McpTransportResponse {
    response(
        200,
        "application/json",
        json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
        Some("Wed, 16 Dec 2026 15:04:00 GMT"),
        None,
    )
}

fn response(
    status: u16,
    content_type: &str,
    body: impl Into<String>,
    date: Option<&str>,
    retry_after: Option<Duration>,
) -> McpTransportResponse {
    McpTransportResponse {
        status,
        content_type: content_type.to_owned(),
        body: body.into().into_bytes(),
        date: date.map(str::to_owned),
        retry_after,
    }
}

fn initialize_reply() -> McpTransportResponse {
    json_response(
        1,
        &json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "serverInfo": {"name": "exa", "version": "replay"}
        }),
    )
}

fn tools_reply(tools: &Value) -> McpTransportResponse {
    json_response(2, &json!({"tools": tools}))
}

fn enabled_tool() -> Value {
    json!({"name": "web_search_exa", "inputSchema": {"type": "object"}})
}

fn initialized_notification_reply() -> McpTransportResponse {
    response(202, "application/json", "", None, None)
}

fn sse_response(id: u64, result: &Value, date: Option<&str>) -> McpTransportResponse {
    let event = json!({"jsonrpc": "2.0", "id": id, "result": result});
    response(
        200,
        "text/event-stream; charset=utf-8",
        format!("event: message\ndata: {event}\n\n"),
        date,
        None,
    )
}

#[test]
fn performs_anonymous_mcp_handshake_discovery_and_focused_search() {
    let search_result = json!({
        "content": [{
            "type": "text",
            "text": "Title: Rainfall station\nURL: https://example.test/report?source=exa#section\nPublished Date: 2026-01-01\n\nContent: The station recorded rainfall."
        }]
    });
    let transport = ReplayTransport::new(vec![
        initialize_reply(),
        initialized_notification_reply(),
        tools_reply(&json!([enabled_tool()])),
        json_response(3, &search_result),
    ]);
    let provider = ExaMcpSearchProvider::new(&transport);

    let response = provider.search("  rainfall station  ", 5, &NeverCancelled);

    assert_eq!(
        response,
        ProviderResponse::Results(vec![skullfeed::research::ProviderExcerpt {
            excerpt: "The station recorded rainfall.".to_owned(),
            provider: "Exa hosted MCP".to_owned(),
            canonical_url: "https://example.test/report?source=exa".to_owned(),
            retrieved_at: Some("Wed, 16 Dec 2026 15:04:00 GMT".to_owned()),
        }])
    );
    let requests = transport
        .requests()
        .into_iter()
        .map(|request| serde_json::from_slice::<Value>(&request).expect("JSON-RPC request"))
        .collect::<Vec<_>>();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0]["method"], "initialize");
    assert_eq!(requests[0]["params"]["clientInfo"]["name"], "skullfeed");
    assert_eq!(requests[1]["method"], "notifications/initialized");
    assert!(requests[1].get("id").is_none());
    assert_eq!(requests[2]["method"], "tools/list");
    assert_eq!(requests[3]["method"], "tools/call");
    assert_eq!(requests[3]["params"]["name"], "web_search_exa");
    assert_eq!(
        requests[3]["params"]["arguments"]["query"],
        "rainfall station"
    );
    assert_eq!(requests[3]["params"]["arguments"]["numResults"], 5);
    assert_eq!(
        requests[3]["params"]["arguments"]
            .as_object()
            .unwrap()
            .len(),
        2
    );
    assert!(requests
        .iter()
        .all(|request| !request.to_string().contains("apiKey")));
    assert!(transport
        .response_limits()
        .iter()
        .all(|limit| *limit == MAX_MCP_RESPONSE_BYTES));
}

#[test]
fn accepts_sse_replies_and_preserves_only_returned_source_evidence() {
    let transport = ReplayTransport::new(vec![
        initialize_reply(),
        initialized_notification_reply(),
        sse_response(2, &json!({"tools": [enabled_tool()]}), None),
        sse_response(
            3,
            &json!({
                "content": [{
                    "type": "text",
                    "text": "{\"results\":[{\"url\":\"https://source.test/paper\",\"text\":\"Observed values were reported.\"},{\"url\":\"javascript:alert(1)\",\"text\":\"unsafe\"}]}"
                }]
            }),
            None,
        ),
    ]);
    let provider = ExaMcpSearchProvider::new(&transport);

    let response = provider.search("reported values", 2, &NeverCancelled);

    assert_eq!(
        response,
        ProviderResponse::Results(vec![skullfeed::research::ProviderExcerpt {
            excerpt: "Observed values were reported.".to_owned(),
            provider: "Exa hosted MCP".to_owned(),
            canonical_url: "https://source.test/paper".to_owned(),
            retrieved_at: None,
        }])
    );
}

#[test]
fn discovers_missing_search_as_unavailable_without_attempting_a_call() {
    let transport = ReplayTransport::new(vec![
        initialize_reply(),
        initialized_notification_reply(),
        tools_reply(&json!([{ "name": "web_fetch_exa" }])),
    ]);
    let provider = ExaMcpSearchProvider::new(&transport);

    assert_eq!(
        provider.search("focused question", 2, &NeverCancelled),
        ProviderResponse::Unavailable
    );
    assert_eq!(transport.requests().len(), 3);
}

#[test]
fn reports_empty_throttled_oversized_and_cancelled_responses_explicitly() {
    let empty_transport = ReplayTransport::new(vec![
        initialize_reply(),
        initialized_notification_reply(),
        tools_reply(&json!([enabled_tool()])),
        json_response(3, &json!({"content": []})),
    ]);
    assert_eq!(
        ExaMcpSearchProvider::new(&empty_transport).search("empty", 1, &NeverCancelled),
        ProviderResponse::Empty
    );

    let throttled_transport = ReplayTransport::new(vec![response(
        429,
        "application/json",
        "{}",
        None,
        Some(Duration::from_secs(30)),
    )]);
    assert_eq!(
        ExaMcpSearchProvider::new(&throttled_transport).search("limited", 1, &NeverCancelled),
        ProviderResponse::Throttled {
            retry_after: Some(Duration::from_secs(30))
        }
    );

    let tool_throttled_transport = ReplayTransport::new(vec![
        initialize_reply(),
        initialized_notification_reply(),
        tools_reply(&json!([enabled_tool()])),
        json_response(
            3,
            &json!({"isError": true, "content": [{"text": "HTTP 429: rate limit exceeded"}]}),
        ),
    ]);
    assert_eq!(
        ExaMcpSearchProvider::new(&tool_throttled_transport).search("limited", 1, &NeverCancelled),
        ProviderResponse::Throttled { retry_after: None }
    );

    let oversized_transport = ReplayTransport::new(vec![response(
        200,
        "application/json",
        "x".repeat(MAX_MCP_RESPONSE_BYTES + 1),
        None,
        None,
    )]);
    assert_eq!(
        ExaMcpSearchProvider::new(&oversized_transport).search("large", 1, &NeverCancelled),
        ProviderResponse::Unavailable
    );

    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel_transport = ReplayTransport::cancelling_after_first_response(
        Arc::clone(&cancelled),
        vec![initialize_reply(), initialized_notification_reply()],
    );
    assert_eq!(
        ExaMcpSearchProvider::new(&cancel_transport).search(
            "cancel this",
            1,
            &ReplayCancellation(cancelled),
        ),
        ProviderResponse::Cancelled
    );
    assert_eq!(cancel_transport.requests().len(), 1);
}

#[test]
fn distinguishes_transport_failure_and_zero_budget_without_sending_requests() {
    let unavailable = ReplayTransport::with_errors(vec![Err(McpTransportError::Unavailable)]);
    assert_eq!(
        ExaMcpSearchProvider::new(&unavailable).search("question", 2, &NeverCancelled),
        ProviderResponse::Unavailable
    );

    let transport = ReplayTransport::new(Vec::new());
    assert_eq!(
        ExaMcpSearchProvider::new(&transport).search("question", 0, &NeverCancelled),
        ProviderResponse::Empty
    );
    assert_eq!(transport.requests(), Vec::<Vec<u8>>::new());
}

#[test]
fn caps_requested_and_returned_result_counts() {
    let results = (0..MAX_RESULTS + 3)
        .map(|index| {
            json!({
                "url": format!("https://source.test/{index}"),
                "text": format!("Source excerpt {index}")
            })
        })
        .collect::<Vec<_>>();
    let tool_text = json!({"results": results}).to_string();
    let transport = ReplayTransport::new(vec![
        initialize_reply(),
        initialized_notification_reply(),
        tools_reply(&json!([enabled_tool()])),
        json_response(
            3,
            &json!({"content": [{"type": "text", "text": tool_text}]}),
        ),
    ]);

    let response = ExaMcpSearchProvider::new(&transport).search(
        "bounded evidence",
        usize::MAX,
        &NeverCancelled,
    );

    let ProviderResponse::Results(results) = response else {
        panic!("expected bounded provider results");
    };
    assert_eq!(results.len(), MAX_RESULTS);
    let requests = transport
        .requests()
        .into_iter()
        .map(|request| serde_json::from_slice::<Value>(&request).expect("JSON-RPC request"))
        .collect::<Vec<_>>();
    assert_eq!(
        requests[3]["params"]["arguments"]["numResults"],
        MAX_RESULTS
    );
}

#[test]
fn hosted_highlights_are_evidence_not_empty_results() {
    let transport = ReplayTransport::new(vec![
        initialize_reply(),
        initialized_notification_reply(),
        tools_reply(&json!([enabled_tool()])),
        json_response(
            3,
            &json!({"content":[{"type":"text","text":"Title: Orbit\nURL: https://example.test/orbit\nPublished: N/A\nAuthor: N/A\nHighlights:\nOne year.\n\n...\n\nNext line."}]}),
        ),
    ]);
    let ProviderResponse::Results(items) =
        ExaMcpSearchProvider::new(&transport).search("orbit", 5, &NeverCancelled)
    else {
        panic!("missing highlights")
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].canonical_url, "https://example.test/orbit");
    assert_eq!(items[0].excerpt, "One year. ... Next line.");
}
