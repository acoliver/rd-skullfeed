#![cfg(all(feature = "desktop", unix, not(target_os = "android")))]

use skullfeed::curl_transport::CurlMcpTransport;
use skullfeed::hosted_search::{McpTransport, McpTransportError};
use skullfeed::research::{Cancellation, NeverCancelled};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "skullfeed-curl-{}-{timestamp}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).expect("create fixture directory");
        Self(directory)
    }

    fn executable(&self, script: &str) -> PathBuf {
        let path = self.0.join("curl-fixture");
        fs::write(&path, format!("#!/bin/sh\n{script}")).expect("write executable fixture");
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

struct FlagCancellation(Arc<AtomicBool>);

impl Cancellation for FlagCancellation {
    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[test]
fn curl_is_invoked_anonymously_with_stdin_and_parses_bounded_response_metadata() {
    let directory = TestDirectory::new();
    let executable = directory.executable(
        r#"
[ "$1" = "-q" ] || exit 90
[ "$2" = "--silent" ] || exit 91
[ "$3" = "--show-error" ] || exit 92
for argument do
  case "$argument" in --location|--config|--cookie|--user|--netrc) exit 93 ;; esac
done
[ "${CURL_HOME+x}" != x ] || exit 94
[ "${HTTPS_PROXY+x}" != x ] || exit 95
IFS= read -r request || :
case "$request" in *'"method":"initialize"'*) ;; *) exit 96 ;; esac
printf '%s\n%s\n%s\n%s\n%s\n%s\n' '{"jsonrpc":"2.0","id":1,"result":{}}' '__SKULLFEED_CURL_META_V1__' '429' 'application/json; charset=utf-8' 'Wed, 16 Dec 2026 15:04:00 GMT' 'Wed, 16 Dec 2026 15:05:00 GMT'
"#,
    );
    let transport = CurlMcpTransport::with_executable(&executable);
    let request = br#"{"method":"initialize"}"#;

    let response = transport
        .post("https://mcp.exa.ai/mcp", request, 1024, &NeverCancelled)
        .expect("fixture response");

    assert_eq!(response.status, 429);
    assert_eq!(response.content_type, "application/json; charset=utf-8");
    assert_eq!(response.body, br#"{"jsonrpc":"2.0","id":1,"result":{}}"#);
    assert_eq!(
        response.date.as_deref(),
        Some("Wed, 16 Dec 2026 15:04:00 GMT")
    );
    assert_eq!(response.retry_after, Some(Duration::from_secs(60)));
}

#[test]
fn curl_rejects_response_bytes_over_the_requested_limit() {
    let directory = TestDirectory::new();
    let executable = directory.executable("printf '%1100s' ''\n");
    let transport = CurlMcpTransport::with_executable(&executable);

    let error = transport
        .post("https://mcp.exa.ai/mcp", b"{}", 8, &NeverCancelled)
        .expect_err("oversized fixture must be rejected");

    assert_eq!(error, McpTransportError::ResponseTooLarge);
}

#[test]
fn curl_timeout_kills_and_reaps_the_child_process() {
    let directory = TestDirectory::new();
    let executable = directory.executable("exec /bin/sleep 5\n");
    let transport =
        CurlMcpTransport::with_executable(&executable).with_timeout(Duration::from_millis(100));
    let started = Instant::now();

    let error = transport
        .post("https://mcp.exa.ai/mcp", b"{}", 1024, &NeverCancelled)
        .expect_err("slow fixture must hit its deadline");

    assert_eq!(error, McpTransportError::Unavailable);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn cancellation_kills_and_reaps_the_child_process_promptly() {
    let directory = TestDirectory::new();
    let executable = directory.executable("exec /bin/sleep 5\n");
    let transport =
        CurlMcpTransport::with_executable(&executable).with_timeout(Duration::from_secs(2));
    let cancelled = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&cancelled);
    let cancellation = FlagCancellation(cancelled);
    let cancel_thread = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        signal.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();

    let error = transport
        .post("https://mcp.exa.ai/mcp", b"{}", 1024, &cancellation)
        .expect_err("cancelled fixture must stop");
    cancel_thread.join().expect("cancel signal thread");

    assert_eq!(error, McpTransportError::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn notification_accepts_missing_optional_headers() {
    let directory = TestDirectory::new();
    let executable = directory.executable(
        r"
IFS= read -r request || :
printf '\n__SKULLFEED_CURL_META_V1__\n202\n\n\n\n'
",
    );
    let response = CurlMcpTransport::with_executable(executable)
        .post("https://mcp.exa.ai/mcp", b"{}", 1024, &NeverCancelled)
        .expect("notification accepted without content type, date or retry delay");
    assert_eq!(response.status, 202);
    assert_eq!(response.body, Vec::<u8>::new());
    assert_eq!(response.retry_after, None);
    assert_eq!(response.date, None);
}
