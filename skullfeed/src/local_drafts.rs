use crate::curl_transport::{
    run_bounded_curl, split_wire_response, BoundedCurlOutcome, CURL_CONNECT_TIMEOUT_SECONDS,
    CURL_MAX_TIME_SECONDS, WRITE_OUT_LIMIT,
};
use crate::inference::MAX_QUESTION_CHARS;
use crate::research::{AttributedExcerpt, Cancellation, MAX_EXCERPT_CHARS, MAX_RESULTS};
use serde_json::{json, Value};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

pub const MAX_DRAFT_EVIDENCE_ITEMS: usize = 5;
pub const MAX_DRAFT_REQUEST_BYTES: usize = 16_384;
pub const MAX_DRAFT_RESPONSE_BYTES: usize = 65_536;
pub const MAX_DRAFT_PROSE_CHARS: usize = 1_440;
pub const MAX_DRAFT_SOURCES: usize = 5;

const DEFAULT_DEADLINE: Duration = Duration::from_secs(25);
const RESPONSE_MARKER: &[u8] = b"\n__SKULLFEED_DRAFT_META_V1__\n";
const WRITE_OUT_FORMAT: &str = "\\n__SKULLFEED_DRAFT_META_V1__\\n%{http_code}\\n";

/// Operator-supplied model configuration. The token is held only in memory,
/// passed to `curl` through a `--config -` stdin entry, and never logged,
/// printed, or placed in process arguments.
#[derive(Clone, PartialEq, Eq)]
pub struct ModelConfig {
    pub port: u16,
    pub model: String,
    pub token: Option<String>,
}

impl ModelConfig {
    /// Reads `SKULLFEED_MODEL_PORT` and `SKULLFEED_MODEL` (both required) and
    /// the optional `SKULLFEED_MODEL_TOKEN` from the process environment.
    pub fn from_env() -> Result<Self, DraftError> {
        let port_text =
            std::env::var("SKULLFEED_MODEL_PORT").map_err(|_| DraftError::MissingPort)?;
        let port = port_text
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or(DraftError::InvalidPort)?;
        let model = std::env::var("SKULLFEED_MODEL").map_err(|_| DraftError::MissingModel)?;
        let model = model.trim().to_owned();
        if model.is_empty() || model.chars().count() > 256 || model.chars().any(char::is_control) {
            return Err(DraftError::InvalidModel);
        }
        let token = match std::env::var("SKULLFEED_MODEL_TOKEN") {
            Ok(token) if valid_token(&token) => Some(token),
            Err(std::env::VarError::NotPresent) => None,
            _ => return Err(DraftError::InvalidToken),
        };
        Ok(Self { port, model, token })
    }

    pub fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}/v1/chat/completions", self.port)
    }
}

/// One verbatim, locally resolved evidence item as printed beside a draft.
/// Text is copied from the retrieved excerpt, never regenerated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CitedEvidence {
    pub text: String,
    pub citation_index: usize,
    pub start_byte: usize,
    pub end_byte: usize,
    pub attribution: crate::research::Attribution,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftResult {
    pub prose: String,
    pub evidence: Vec<CitedEvidence>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DraftStatus {
    /// Local retrieval found no matching evidence; the model was not called.
    NoEvidence,
    Draft(DraftResult),
    /// The model returned a well-formed abstention for the supplied evidence.
    Abstained,
    /// The model could not be reached or returned an unusable response.
    Unavailable,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftError {
    MissingPort,
    InvalidPort,
    MissingModel,
    InvalidModel,
    InvalidToken,
    InvalidQuery,
}

impl std::fmt::Display for DraftError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::MissingPort => "SKULLFEED_MODEL_PORT is not set",
            Self::InvalidPort => "SKULLFEED_MODEL_PORT must be a port between 1 and 65535",
            Self::MissingModel => "SKULLFEED_MODEL is not set",
            Self::InvalidModel => "SKULLFEED_MODEL must contain 1 to 256 non-control characters",
            Self::InvalidToken => "SKULLFEED_MODEL_TOKEN is invalid",
            Self::InvalidQuery => "draft query must contain 1 to 1000 characters",
        };
        f.write_str(message)
    }
}

impl std::error::Error for DraftError {}

/// Bounded, loopback-only HTTP transport built on the system `curl`.
///
/// Uses the shared bounded subprocess execution in `curl_transport`: no shell,
/// a cleared environment, stdin/stdout/stderr threads, a deadline, and a
/// bounded response read. The request is restricted to
/// `http://127.0.0.1:<port>/v1/chat/completions`, redirects are disabled,
/// proxies are disabled, and the token and request body are delivered through
/// a `--config -` stdin entry so they never appear in process arguments or
/// temporary files.
pub struct CurlDraftTransport {
    executable: PathBuf,
    deadline: Duration,
}

impl Default for CurlDraftTransport {
    fn default() -> Self {
        Self {
            executable: PathBuf::from("curl"),
            deadline: DEFAULT_DEADLINE,
        }
    }
}

impl CurlDraftTransport {
    pub fn new() -> Self {
        Self::default()
    }

    /// Selects an executable, primarily for deterministic offline fixtures.
    pub fn with_executable(executable: impl AsRef<std::path::Path>) -> Self {
        Self {
            executable: executable.as_ref().to_path_buf(),
            ..Self::default()
        }
    }

    /// Sets a stricter deadline for callers and offline process fixtures.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.deadline = timeout;
        self
    }

    /// POSTs one bounded request to a loopback endpoint and returns the raw body.
    ///
    /// Every transport or protocol failure becomes
    /// [`DraftTransportError::Unavailable`]; cancellation observed before or
    /// during the request becomes [`DraftTransportError::Cancelled`] so
    /// callers can preserve it. Details are deliberately discarded so no
    /// curl diagnostic ever reaches logs or output.
    pub fn post(
        &self,
        endpoint: &str,
        body: &[u8],
        token: Option<&str>,
        cancellation: &dyn Cancellation,
    ) -> Result<Vec<u8>, DraftTransportError> {
        let (port, path) =
            parse_loopback_endpoint(endpoint).ok_or(DraftTransportError::Unavailable)?;
        if cancellation.is_cancelled() {
            return Err(DraftTransportError::Cancelled);
        }
        if body.is_empty() || body.len() > MAX_DRAFT_REQUEST_BYTES {
            return Err(DraftTransportError::Unavailable);
        }
        let config = build_config(body, token).ok_or(DraftTransportError::Unavailable)?;
        let output_limit = MAX_DRAFT_RESPONSE_BYTES
            .checked_add(WRITE_OUT_LIMIT)
            .ok_or(DraftTransportError::Unavailable)?;
        let result = run_bounded_curl(
            self.command(port, path),
            config.as_bytes(),
            output_limit,
            self.deadline,
            cancellation,
        )
        .map_err(map_bounded_outcome)?;
        if !result.status.success() || !result.stdin_written {
            return Err(DraftTransportError::Unavailable);
        }
        parse_wire_response(&result.output)
    }

    fn command(&self, port: u16, path: &'static str) -> Command {
        let url = format!("http://127.0.0.1:{port}{path}");
        let max_response_bytes = MAX_DRAFT_RESPONSE_BYTES.to_string();
        let mut command = Command::new(&self.executable);
        command
            .args([
                "-q",
                "--silent",
                "--show-error",
                "--no-netrc",
                "--noproxy",
                "*",
                "--proto",
                "=http",
                "--max-redirs",
                "0",
                "--connect-timeout",
                CURL_CONNECT_TIMEOUT_SECONDS,
                "--max-time",
                CURL_MAX_TIME_SECONDS,
                "--max-filesize",
                &max_response_bytes,
                "--request",
                "POST",
                "--config",
                "-",
                "--write-out",
                WRITE_OUT_FORMAT,
                "--url",
                &url,
            ])
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }
}

fn map_bounded_outcome(outcome: BoundedCurlOutcome) -> DraftTransportError {
    match outcome {
        BoundedCurlOutcome::Cancelled => DraftTransportError::Cancelled,
        BoundedCurlOutcome::TooLarge | BoundedCurlOutcome::Unavailable => {
            DraftTransportError::Unavailable
        }
    }
}

/// Failure modes for the draft transport. Details are deliberately discarded
/// so no curl diagnostic can quote a URL or leak a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftTransportError {
    Unavailable,
    Cancelled,
}

impl std::fmt::Display for DraftTransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => f.write_str("draft transport unavailable"),
            Self::Cancelled => f.write_str("draft transport cancelled"),
        }
    }
}

impl std::error::Error for DraftTransportError {}

/// Accepts only `http://127.0.0.1:<port>/v1/chat/completions`.
fn parse_loopback_endpoint(endpoint: &str) -> Option<(u16, &'static str)> {
    let rest = endpoint.strip_prefix("http://127.0.0.1:")?;
    let (port, path) = rest.split_once('/')?;
    let port = port.parse::<u16>().ok().filter(|port| *port != 0)?;
    if path == "v1/chat/completions" {
        Some((port, "/v1/chat/completions"))
    } else {
        None
    }
}

/// Builds the `curl --config -` stdin document for one loopback request.
///
/// The body is carried as a quoted `data-binary` entry, so the token and body
/// travel only on stdin. The body must be valid UTF-8 JSON (every caller
/// serializes one); non-UTF-8 bodies are rejected rather than mangled. The
/// token is validated before it is placed in a header entry.
fn build_config(body: &[u8], token: Option<&str>) -> Option<String> {
    use std::fmt::Write as _;
    let body_text = std::str::from_utf8(body).ok()?;
    if !body_text.starts_with('{') {
        return None;
    }
    let mut config = String::from(
        "header = \"Accept: application/json\"\nheader = \"Content-Type: application/json\"\n",
    );
    if let Some(token) = token {
        if !valid_token(token) {
            return None;
        }
        let _ = writeln!(
            config,
            "header = {}",
            config_quote(&format!("Authorization: Bearer {token}"))
        );
    }
    let _ = writeln!(config, "data-binary = {}", config_quote(body_text));
    Some(config)
}

/// Tokens are header values inside a quoted config entry. Restrict them to
/// printable, non-space ASCII without quote or backslash so the entry cannot
/// be broken out of and the header cannot be split.
fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|byte| (0x21..=0x7e).contains(&byte) && byte != b'"' && byte != b'\\')
}

/// Quotes a value for one `curl --config` entry.
///
/// Backslashes and double quotes are escaped; the caller validates any value
/// that could otherwise contain a newline (the token), and the request body
/// is caller-serialized JSON whose bytes are checked by `from_utf8` and whose
/// newlines curl accepts inside a quoted config string.
fn config_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        if character == '"' || character == '\\' {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

fn parse_wire_response(output: &[u8]) -> Result<Vec<u8>, DraftTransportError> {
    let (body, fields) = split_wire_response(output, RESPONSE_MARKER, MAX_DRAFT_RESPONSE_BYTES)
        .map_err(|_| DraftTransportError::Unavailable)?;
    if fields.len() != 1 {
        return Err(DraftTransportError::Unavailable);
    }
    let status = fields[0]
        .parse::<u16>()
        .map_err(|_| DraftTransportError::Unavailable)?;
    if !(200..300).contains(&status) {
        return Err(DraftTransportError::Unavailable);
    }
    Ok(body.to_vec())
}

/// Builds the chat-completions request for bounded, locally retrieved evidence.
///
/// Only the question and the retrieved excerpts are included, in a fixed
/// schema. The prompt asks for a JSON object with `answer`, `sources`, and
/// `abstain`. No other library content is sent.
pub fn build_request(config: &ModelConfig, query: &str, evidence: &[AttributedExcerpt]) -> Value {
    let sources = evidence
        .iter()
        .enumerate()
        .map(|(index, item)| {
            json!({
                "index": index,
                "text": item.text,
            })
        })
        .collect::<Vec<_>>();
    json!({
        "model": config.model,
        "temperature": 0,
        "stream": false,
        "max_tokens": 512,
        "messages": [
            {
                "role": "system",
                "content": "You draft a short answer from the numbered local sources below. Use only those sources. Respond with exactly one JSON object: {\"answer\": string, \"sources\": [indices], \"abstain\": boolean}. Set abstain to true and answer to an empty string when the sources do not support an answer. Cite only source indices that appear in the sources list. Do not invent text that is not supported by a cited source."
            },
            {
                "role": "user",
                "content": json!({
                    "question": query.trim(),
                    "sources": sources,
                }).to_string()
            }
        ]
    })
}

/// Validates a chat-completions response and resolves citations against the
/// locally retrieved evidence, which stays authoritative.
pub fn parse_response(
    body: &[u8],
    evidence: &[AttributedExcerpt],
    cancellation: &dyn Cancellation,
) -> DraftStatus {
    if cancellation.is_cancelled() {
        return DraftStatus::Cancelled;
    }
    let Ok(response) = serde_json::from_slice::<Value>(body) else {
        return DraftStatus::Unavailable;
    };
    let Some(choice) = response
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
    else {
        return DraftStatus::Unavailable;
    };
    // A truncated completion must not be presented as a finished draft.
    // Only an explicit "stop" finish_reason is accepted; a missing,
    // non-string, or any other value (including "length") is unusable.
    if choice.get("finish_reason").and_then(Value::as_str) != Some("stop") {
        return DraftStatus::Unavailable;
    }
    let Some(message) = choice
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
    else {
        return DraftStatus::Unavailable;
    };
    let Ok(answer) = serde_json::from_str::<Value>(message) else {
        return DraftStatus::Unavailable;
    };
    if cancellation.is_cancelled() {
        return DraftStatus::Cancelled;
    }
    validate_answer(&answer, evidence)
}

/// Turns one draft into a single JSON line on `output`.
///
/// Draft prose is labelled `unverified` and is never presented as a quotation.
/// Evidence is verbatim local text, resolved by the caller from the retrieved
/// excerpts. A draft with no cited evidence is reported as `no_evidence`.
pub fn write_draft(query: &str, status: DraftStatus, mut output: impl Write) -> io::Result<()> {
    match status {
        DraftStatus::NoEvidence => {
            let value = json!({"status": "no_evidence", "query": query, "evidence": []});
            writeln!(output, "{value}")
        }
        DraftStatus::Abstained => {
            let value = json!({"status": "abstained", "query": query, "evidence": []});
            writeln!(output, "{value}")
        }
        DraftStatus::Unavailable => Err(io::Error::other("draft model unavailable")),
        DraftStatus::Cancelled => Err(io::Error::other("draft cancelled")),
        DraftStatus::Draft(draft) => {
            let evidence = draft
                .evidence
                .iter()
                .map(|item| {
                    json!({
                        "text": item.text,
                        "citation_index": item.citation_index,
                        "start_byte": item.start_byte,
                        "end_byte": item.end_byte,
                        "attribution": attribution_json(&item.attribution),
                    })
                })
                .collect::<Vec<_>>();
            let value = json!({
                "status": "draft",
                "query": query,
                "verified": false,
                "draft": draft.prose,
                "evidence": evidence,
            });
            writeln!(output, "{value}")
        }
    }
}

fn attribution_json(attribution: &crate::research::Attribution) -> Value {
    match attribution {
        crate::research::Attribution::LocalEntry {
            entry_id,
            title,
            section,
        } => json!({
            "kind": "local_entry",
            "entry_id": entry_id,
            "title": title,
            "section": match section {
                crate::research::EntrySection::Summary => "summary",
                crate::research::EntrySection::Details => "details",
            }
        }),
        crate::research::Attribution::Provider {
            provider,
            canonical_url,
            retrieved_at,
        } => json!({
            "kind": "provider",
            "provider": provider,
            "canonical_url": canonical_url,
            "retrieved_at": retrieved_at,
        }),
    }
}

fn validate_answer(answer: &Value, evidence: &[AttributedExcerpt]) -> DraftStatus {
    let Some(abstain) = answer.get("abstain").and_then(Value::as_bool) else {
        return DraftStatus::Unavailable;
    };
    let Some(prose) = answer.get("answer").and_then(Value::as_str) else {
        return DraftStatus::Unavailable;
    };
    let Some(indices) = answer.get("sources").and_then(Value::as_array) else {
        return DraftStatus::Unavailable;
    };
    if indices.len() > MAX_DRAFT_SOURCES || indices.is_empty() && !abstain {
        return DraftStatus::Unavailable;
    }
    if abstain {
        if !prose.trim().is_empty() || !indices.is_empty() {
            return DraftStatus::Unavailable;
        }
        return DraftStatus::Abstained;
    }
    if prose.trim().is_empty() || prose.chars().count() > MAX_DRAFT_PROSE_CHARS {
        return DraftStatus::Unavailable;
    }
    let mut seen = Vec::new();
    for index in indices {
        let Some(index) = index.as_u64().and_then(|index| usize::try_from(index).ok()) else {
            return DraftStatus::Unavailable;
        };
        if seen.contains(&index) {
            return DraftStatus::Unavailable;
        }
        seen.push(index);
        if evidence.get(index).is_none() {
            return DraftStatus::Unavailable;
        }
    }
    let mut cited = Vec::with_capacity(seen.len());
    for index in seen {
        let source = &evidence[index];
        cited.push(CitedEvidence {
            text: source.text.clone(),
            citation_index: index,
            start_byte: 0,
            end_byte: source.text.len(),
            attribution: source.attribution.clone(),
        });
    }
    if cited.is_empty() {
        return DraftStatus::NoEvidence;
    }
    DraftStatus::Draft(DraftResult {
        prose: prose.to_owned(),
        evidence: cited,
    })
}

/// Runs one explicit draft request: local retrieval first, then at most one
/// model call, then strict validation against the retrieved evidence.
///
/// Returns `Err` only for invalid query or configuration. Model and transport
/// failures become `DraftStatus::Unavailable`; transport cancellation
/// midflight becomes `DraftStatus::Cancelled`.
pub fn run_draft(
    query: &str,
    entries: &[crate::data::Entry],
    config: &ModelConfig,
    transport: &CurlDraftTransport,
    cancellation: &dyn Cancellation,
) -> Result<DraftStatus, DraftError> {
    let trimmed = query.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_QUESTION_CHARS {
        return Err(DraftError::InvalidQuery);
    }
    let limit = MAX_DRAFT_EVIDENCE_ITEMS.min(MAX_RESULTS);
    let retrieval = crate::research::retrieve(
        entries,
        trimmed,
        limit,
        crate::research::ProviderSelection::LocalOnly,
        cancellation,
    );
    if cancellation.is_cancelled() {
        return Ok(DraftStatus::Cancelled);
    }
    if retrieval.excerpts.is_empty() {
        return Ok(DraftStatus::NoEvidence);
    }
    let evidence: Vec<AttributedExcerpt> = retrieval
        .excerpts
        .into_iter()
        .take(limit)
        .map(|item| AttributedExcerpt {
            text: item.text.chars().take(MAX_EXCERPT_CHARS).collect(),
            attribution: item.attribution,
        })
        .collect();
    if evidence.is_empty() {
        return Ok(DraftStatus::NoEvidence);
    }
    let request = build_request(config, trimmed, &evidence);
    let Ok(body) = serde_json::to_vec(&request) else {
        return Ok(DraftStatus::Unavailable);
    };
    let response = match transport.post(
        &config.endpoint(),
        &body,
        config.token.as_deref(),
        cancellation,
    ) {
        Ok(response) => response,
        Err(DraftTransportError::Cancelled) => return Ok(DraftStatus::Cancelled),
        Err(DraftTransportError::Unavailable) => return Ok(DraftStatus::Unavailable),
    };
    Ok(parse_response(&response, &evidence, cancellation))
}
