#![cfg(all(feature = "desktop", unix, not(target_os = "android")))]

use reader_core::Store;
use serde_json::{json, Value};
use skullfeed::local_drafts::{
    build_request, parse_response, run_draft, write_draft, CurlDraftTransport, DraftStatus,
    DraftTransportError, ModelConfig,
};
use skullfeed::research::{
    AttributedExcerpt, Attribution, Cancellation, EntrySection, NeverCancelled,
};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const SYNTHETIC_EDITION: &str = "# Draft Edition 1\n\n## 1. Rainfall station\n\nLocal notes describe a rainfall station.\n\n### Daily record\n\nField notes record daily rainfall measurements at the station, including the 2025 annual total. Café gauges provide another measurement.\n";

/// A minimal loopback HTTP server that records one request and replies once.
///
/// The listener is bound and one connection is accepted before `start`
/// returns, so tests that expect no request can drop the server immediately
/// without blocking on an accept that never happens.
struct FixtureServer {
    port: u16,
    request: Arc<Mutex<Option<Vec<u8>>>>,
    expected_auth: Option<String>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FixtureServer {
    fn start(status: u16, body: Vec<u8>, expected_auth: Option<String>, delay: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback fixture");
        listener
            .set_nonblocking(true)
            .expect("nonblocking fixture listener");
        let port = listener.local_addr().expect("fixture address").port();
        let request = Arc::new(Mutex::new(None));
        let captured = Arc::clone(&request);
        let expected = expected_auth.clone();
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if Instant::now() >= deadline {
                            return;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buffer = Vec::new();
            let mut chunk = [0_u8; 4_096];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        buffer.extend_from_slice(&chunk[..count]);
                        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            *captured.lock().expect("request lock") = Some(buffer.clone());
            if let Some(expected) = expected {
                let text = String::from_utf8_lossy(&buffer);
                assert!(
                    text.contains(&format!("Authorization: {expected}")),
                    "fixture expected the configured token header"
                );
            }
            if !delay.is_zero() {
                thread::sleep(delay);
            }
            let response = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        });
        Self {
            port,
            request,
            expected_auth,
            handle: Some(handle),
        }
    }

    fn config(&self, model: &str) -> ModelConfig {
        ModelConfig {
            port: self.port,
            model: model.to_owned(),
            token: self
                .expected_auth
                .as_ref()
                .map(|value| value.strip_prefix("Bearer ").unwrap_or(value).to_owned()),
        }
    }

    fn request(&self) -> Vec<u8> {
        self.request
            .lock()
            .expect("request lock")
            .clone()
            .expect("fixture received a request")
    }

    /// Joins the fixture thread, waking a server that never got a request
    /// with a probe connection so the accept loop exits promptly.
    fn join(mut self) {
        if self.handle.is_some() {
            let _ = TcpStream::connect(("127.0.0.1", self.port));
        }
        if let Some(handle) = self.handle.take() {
            handle.join().expect("fixture thread");
        }
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        if self.handle.is_some() {
            let _ = TcpStream::connect(("127.0.0.1", self.port));
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct TestDirectory(std::path::PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "skullfeed-draft-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("create test directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn executable(&self, script: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = self.0.join("curl-fixture");
        fs::write(
            &path,
            format!(
                "#!/bin/sh
{script}"
            ),
        )
        .expect("write executable fixture");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
            .expect("make fixture executable");
        path
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn real_entries() -> Vec<reader_core::Entry> {
    let mut store = Store::open(Path::new(":memory:")).expect("open in-memory store");
    store
        .import(SYNTHETIC_EDITION.as_bytes())
        .expect("import validated edition");
    store.entries().expect("read entries")
}

fn evidence() -> Vec<AttributedExcerpt> {
    vec![AttributedExcerpt {
        text: "Field notes record daily rainfall measurements at the station.".to_owned(),
        attribution: Attribution::LocalEntry {
            entry_id: "draft:1/rainfall-station".to_owned(),
            title: "Rainfall station".to_owned(),
            section: EntrySection::Details,
        },
    }]
}

fn completion(content: &Value) -> Vec<u8> {
    json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {
                "role": "assistant",
                "content": content.to_string(),
            }
        }]
    })
    .to_string()
    .into_bytes()
}

struct FlagCancellation(Arc<std::sync::atomic::AtomicBool>);

impl Cancellation for FlagCancellation {
    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

fn draft_transport() -> CurlDraftTransport {
    CurlDraftTransport::with_executable("curl").with_timeout(Duration::from_secs(10))
}

#[test]
fn draft_prints_unverified_prose_separate_from_verbatim_cited_evidence() {
    let server = FixtureServer::start(
        200,
        completion(&json!({
            "answer": "The notes record daily rainfall measurements at the station.",
            "sources": [0],
            "abstain": false,
        })),
        Some("Bearer synthetic-token".to_owned()),
        Duration::ZERO,
    );
    let status = run_draft(
        "daily rainfall",
        &real_entries(),
        &server.config("synthetic-model"),
        &draft_transport(),
        &NeverCancelled,
    )
    .expect("draft succeeds");
    let mut output = Vec::new();
    write_draft("daily rainfall", status, &mut output).expect("write draft");
    let result: Value = serde_json::from_slice(&output).expect("draft JSON");
    assert_eq!(result["status"], "draft");
    assert_eq!(result["verified"], false);
    assert_eq!(
        result["draft"],
        "The notes record daily rainfall measurements at the station."
    );
    let evidence = result["evidence"].as_array().expect("evidence array");
    assert_eq!(evidence.len(), 1);
    assert_eq!(
        evidence[0]["text"],
        "Field notes record daily rainfall measurements at the station, including the 2025 annual total. Café gauges provide another measurement."
    );
    assert_eq!(evidence[0]["citation_index"], 0);
    assert_eq!(
        evidence[0]["attribution"]["entry_id"],
        "draft:1/rainfall-station"
    );

    let request = server.request();
    let text = String::from_utf8(request).expect("fixture request is UTF-8");
    assert!(
        text.starts_with("POST /v1/chat/completions HTTP/1.1"),
        "{text}"
    );
    assert!(text.contains("Authorization: Bearer synthetic-token"));
    let body = text.split("\r\n\r\n").nth(1).expect("request body");
    let payload: Value = serde_json::from_str(body).expect("request JSON");
    assert_eq!(payload["model"], "synthetic-model");
    assert_eq!(payload["stream"], false);
    let user = payload["messages"][1]["content"]
        .as_str()
        .expect("user message");
    let user_payload: Value = serde_json::from_str(user).expect("user JSON");
    assert_eq!(user_payload["question"], "daily rainfall");
    assert_eq!(user_payload["sources"].as_array().unwrap().len(), 1);
    assert!(
        text.contains("2025 annual total"),
        "the retrieved passage itself is sent"
    );
    assert!(
        !text.contains("Local notes describe a rainfall station."),
        "only bounded retrieved passages are sent"
    );
    server.join();
}

#[test]
fn draft_abstains_and_reports_missing_evidence_without_calling_model() {
    let abstaining = FixtureServer::start(
        200,
        completion(&json!({"answer": "", "sources": [], "abstain": true})),
        None,
        Duration::ZERO,
    );
    let status = run_draft(
        "daily rainfall",
        &real_entries(),
        &abstaining.config("synthetic-model"),
        &draft_transport(),
        &NeverCancelled,
    )
    .expect("abstention succeeds");
    assert_eq!(status, DraftStatus::Abstained);
    abstaining.join();

    let missing = FixtureServer::start(
        200,
        completion(&json!({
            "answer": "Should never be used.",
            "sources": [0],
            "abstain": false,
        })),
        None,
        Duration::ZERO,
    );
    let status = run_draft(
        "no such topic",
        &real_entries(),
        &missing.config("synthetic-model"),
        &draft_transport(),
        &NeverCancelled,
    )
    .expect("missing evidence succeeds");
    assert_eq!(status, DraftStatus::NoEvidence);
    // The fixture never accepted a connection, so its request slot is empty.
    assert!(missing.request.lock().expect("request lock").is_none());
    missing.join();
}

#[test]
fn malformed_and_invalid_source_responses_become_unavailable() {
    let evidence = evidence();
    for body in [
        b"not json".to_vec(),
        // Truncated or otherwise unusable finish_reason values.
        json!({"choices": [{"finish_reason": "length", "message": {"content": json!({"answer": "Text", "sources": [0], "abstain": false}).to_string()}}]}).to_string().into_bytes(),
        json!({"choices": [{"message": {"content": json!({"answer": "Text", "sources": [0], "abstain": false}).to_string()}}]}).to_string().into_bytes(),
        json!({"choices": [{"finish_reason": 0, "message": {"content": json!({"answer": "Text", "sources": [0], "abstain": false}).to_string()}}]}).to_string().into_bytes(),
        // Invalid shapes: empty or non-array choices, missing message, non-string content.
        json!({"choices": []}).to_string().into_bytes(),
        json!({"choices": {}}).to_string().into_bytes(),
        json!({"choices": [{"finish_reason": "stop"}]}).to_string().into_bytes(),
        json!({"choices": [{"finish_reason": "stop", "message": {"content": 42}}]}).to_string().into_bytes(),
        completion(&json!({"answer": "Text", "sources": [0]})),
        completion(&json!({"answer": "", "sources": [], "abstain": false})),
        completion(&json!({"answer": "Text", "sources": [1], "abstain": false})),
        completion(&json!({"answer": "Text", "sources": [0, 0], "abstain": false})),
        completion(&json!({"answer": "Text", "sources": [], "abstain": true})),
        completion(&json!({
            "answer": "Text",
            "sources": [0],
            "abstain": true,
        })),
    ] {
        assert_eq!(
            parse_response(&body, &evidence, &NeverCancelled),
            DraftStatus::Unavailable
        );
    }
}

#[test]
fn transport_failures_are_unavailable_and_the_token_stays_out_of_arguments() {
    let server = FixtureServer::start(
        500,
        b"internal error".to_vec(),
        Some("Bearer synthetic-token".to_owned()),
        Duration::ZERO,
    );
    let status = run_draft(
        "daily rainfall",
        &real_entries(),
        &server.config("synthetic-model"),
        &draft_transport(),
        &NeverCancelled,
    )
    .expect("transport failure is reported, not propagated");
    assert_eq!(status, DraftStatus::Unavailable);
    server.join();

    let config = ModelConfig {
        port: 1,
        model: "synthetic-model".to_owned(),
        token: Some("synthetic-token".to_owned()),
    };
    let result = draft_transport().post(
        &config.endpoint(),
        br#"{"model":"synthetic-model"}"#,
        config.token.as_deref(),
        &NeverCancelled,
    );
    assert!(result.is_err(), "closed loopback port is unavailable");

    let mut write = Vec::new();
    let error = write_draft("daily rainfall", DraftStatus::Unavailable, &mut write).unwrap_err();
    assert!(!error.to_string().contains("synthetic-token"));
    assert_eq!(write, Vec::<u8>::new());
}

#[test]
fn request_contains_only_the_question_and_bounded_sources() {
    let config = ModelConfig {
        port: 8330,
        model: "synthetic-model".to_owned(),
        token: None,
    };
    let request = build_request(&config, "daily rainfall", &evidence());
    assert_eq!(request["model"], "synthetic-model");
    assert_eq!(request["stream"], false);
    let user = request["messages"][1]["content"]
        .as_str()
        .expect("user message");
    let user: Value = serde_json::from_str(user).expect("user JSON");
    assert_eq!(user["question"], "daily rainfall");
    assert_eq!(user["sources"][0]["index"], 0);
    assert!(user["sources"][0]["text"]
        .as_str()
        .unwrap()
        .contains("daily rainfall measurements"));
}

#[test]
fn draft_cli_requires_explicit_configuration_and_uses_a_local_fixture() {
    let temporary = TestDirectory::new();
    let data_directory = temporary.path().join("data");
    fs::create_dir_all(&data_directory).expect("create data directory");
    let mut store = Store::open(&data_directory.join("reader.sqlite3")).expect("open store");
    store
        .import(SYNTHETIC_EDITION.as_bytes())
        .expect("import edition");

    let unconfigured = run_cli(
        &data_directory,
        None,
        None,
        None,
        &["--draft", "daily rainfall"],
    );
    assert!(!unconfigured.status.success());
    let stderr = String::from_utf8_lossy(&unconfigured.stderr);
    assert!(stderr.contains("SKULLFEED_MODEL_PORT"), "{stderr}");
    assert!(!stderr.contains("synthetic"));

    let invalid = run_cli(
        &data_directory,
        Some("8330"),
        Some("synthetic-model"),
        Some("invalid token"),
        &["--draft", "no matches"],
    );
    assert!(!invalid.status.success());
    let stderr = String::from_utf8_lossy(&invalid.stderr);
    assert!(stderr.contains("SKULLFEED_MODEL_TOKEN is invalid"));
    assert!(!stderr.contains("invalid token"));

    let server = FixtureServer::start(
        200,
        completion(&json!({
            "answer": "The notes record daily rainfall measurements.",
            "sources": [0],
            "abstain": false,
        })),
        Some("Bearer synthetic-token".to_owned()),
        Duration::ZERO,
    );
    let configured = run_cli(
        &data_directory,
        Some(server.port.to_string().as_str()),
        Some("synthetic-model"),
        Some("synthetic-token"),
        &["--draft", "daily rainfall"],
    );
    assert!(
        configured.status.success(),
        "{}",
        String::from_utf8_lossy(&configured.stderr)
    );
    let result: Value = serde_json::from_slice(&configured.stdout).expect("draft JSON");
    assert_eq!(result["status"], "draft");
    assert_eq!(result["verified"], false);
    assert_eq!(
        result["draft"],
        "The notes record daily rainfall measurements."
    );
    assert!(!String::from_utf8_lossy(&configured.stderr).contains("synthetic-token"));
    assert!(!String::from_utf8_lossy(&configured.stdout).contains("synthetic-token"));
    server.join();
}

fn run_cli(
    data_directory: &Path,
    port: Option<&str>,
    model: Option<&str>,
    token: Option<&str>,
    arguments: &[&str],
) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_skullfeed"));
    command
        .args(arguments)
        .env("SKULLFEED_DATA_DIR", data_directory)
        .env_remove("SKULLFEED_MODEL_PORT")
        .env_remove("SKULLFEED_MODEL")
        .env_remove("SKULLFEED_MODEL_TOKEN");
    if let Some(port) = port {
        command.env("SKULLFEED_MODEL_PORT", port);
    }
    if let Some(model) = model {
        command.env("SKULLFEED_MODEL", model);
    }
    if let Some(token) = token {
        command.env("SKULLFEED_MODEL_TOKEN", token);
    }
    command.output().expect("run skullfeed binary")
}

#[test]
fn cancellation_is_reported_before_any_model_call() {
    struct Cancelled;
    impl skullfeed::research::Cancellation for Cancelled {
        fn is_cancelled(&self) -> bool {
            true
        }
    }
    let server = FixtureServer::start(
        200,
        completion(&json!({"answer": "Unused", "sources": [0], "abstain": false})),
        None,
        Duration::ZERO,
    );
    let status = run_draft(
        "daily rainfall",
        &real_entries(),
        &server.config("synthetic-model"),
        &draft_transport(),
        &Cancelled,
    )
    .expect("cancellation succeeds");
    assert_eq!(status, DraftStatus::Cancelled);
    assert!(server.request.lock().expect("request lock").is_none());
    server.join();
}

#[test]
fn token_is_delivered_via_config_stdin_not_arguments() {
    let directory = TestDirectory::new();
    let stdin_path = directory.path().join("stdin.txt");
    let script = format!(
        r#"
for argument do
  case "$argument" in *synthetic-token*) exit 93 ;; esac
done
case " $* " in *" --config - "*) ;; *) exit 94 ;; esac
cat > {}
printf '%s\n__SKULLFEED_DRAFT_META_V1__\n200\n' '{{"ok":true}}'
"#,
        stdin_path.display()
    );
    let transport = CurlDraftTransport::with_executable(directory.executable(&script))
        .with_timeout(Duration::from_secs(5));
    let response = transport
        .post(
            "http://127.0.0.1:8330/v1/chat/completions",
            br#"{"model":"synthetic-model","prompt":"a \"quoted\" value"}"#,
            Some("synthetic-token"),
            &NeverCancelled,
        )
        .expect("fixture response");
    assert_eq!(response, br#"{"ok":true}"#);
    let config = fs::read_to_string(&stdin_path).expect("captured config stdin");
    assert!(
        config.contains(r#"header = "Authorization: Bearer synthetic-token""#),
        "{config}"
    );
    assert!(
        config.contains(r#"data-binary = "{\"model\":\"synthetic-model\""#),
        "{config}"
    );
    assert!(
        config.contains(r#"a \\\"quoted\\\" value"#),
        "body quotes stay escaped inside the config value: {config}"
    );
}

#[test]
fn invalid_token_characters_are_rejected_without_invoking_curl() {
    let directory = TestDirectory::new();
    let invoked = directory.path().join("invoked");
    let script = format!(
        "touch {}\nprintf '%s\\n__SKULLFEED_DRAFT_META_V1__\\n200\\n' '{{\"ok\":true}}'\n",
        invoked.display()
    );
    let transport = CurlDraftTransport::with_executable(directory.executable(&script))
        .with_timeout(Duration::from_secs(5));
    for token in ["bad token", "bad\ntoken", "bad\"token", "bad\\token", ""] {
        let result = transport.post(
            "http://127.0.0.1:8330/v1/chat/completions",
            br#"{"model":"synthetic-model"}"#,
            Some(token),
            &NeverCancelled,
        );
        assert_eq!(
            result,
            Err(DraftTransportError::Unavailable),
            "token {token:?}"
        );
    }
    assert!(!invoked.exists(), "curl must not run for an invalid token");
}

#[test]
fn midflight_cancellation_is_cancelled_not_unavailable() {
    let server = FixtureServer::start(
        200,
        completion(&json!({
            "answer": "The notes record daily rainfall measurements at the station.",
            "sources": [0],
            "abstain": false,
        })),
        None,
        Duration::from_secs(2),
    );
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&cancelled);
    let cancel_thread = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        flag.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let status = run_draft(
        "daily rainfall",
        &real_entries(),
        &server.config("synthetic-model"),
        &draft_transport(),
        &FlagCancellation(cancelled),
    )
    .expect("cancellation is reported, not propagated");
    cancel_thread.join().expect("cancel signal thread");
    assert_eq!(status, DraftStatus::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(2));
    server.join();

    let server = FixtureServer::start(200, b"{}".to_vec(), None, Duration::from_secs(2));
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&cancelled);
    let cancel_thread = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        flag.store(true, Ordering::SeqCst);
    });
    let result = draft_transport().post(
        &format!("http://127.0.0.1:{}/v1/chat/completions", server.port),
        br#"{"model":"synthetic-model"}"#,
        None,
        &FlagCancellation(cancelled),
    );
    cancel_thread.join().expect("cancel signal thread");
    assert_eq!(result, Err(DraftTransportError::Cancelled));
    server.join();
}
