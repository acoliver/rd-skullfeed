use crate::hosted_search::{
    McpTransport, McpTransportError, McpTransportResponse, EXA_MCP_ENDPOINT, MAX_MCP_RESPONSE_BYTES,
};
use crate::research::Cancellation;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DEFAULT_DEADLINE: Duration = Duration::from_secs(25);
const CURL_MAX_TIME_SECONDS: &str = "20";
const CURL_CONNECT_TIMEOUT_SECONDS: &str = "5";
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const MAX_REQUEST_BYTES: usize = 16_384;
const WRITE_OUT_LIMIT: usize = 1_024;
const STDERR_BUFFER_LIMIT: usize = 4_096;
const RESPONSE_MARKER: &[u8] = b"\n__SKULLFEED_CURL_META_V1__\n";
const WRITE_OUT_FORMAT: &str = "\\n__SKULLFEED_CURL_META_V1__\\n%{http_code}\\n%{content_type}\\n%header{date}\\n%header{retry-after}\\n";

/// A desktop-only anonymous transport using the system `curl` executable.
pub struct CurlMcpTransport {
    executable: PathBuf,
    deadline: Duration,
}

impl Default for CurlMcpTransport {
    fn default() -> Self {
        Self {
            executable: PathBuf::from("curl"),
            deadline: DEFAULT_DEADLINE,
        }
    }
}

impl CurlMcpTransport {
    /// Uses `curl` from `PATH` with the production deadline.
    pub fn new() -> Self {
        Self::default()
    }

    /// Selects an executable, primarily for deterministic offline transport fixtures.
    pub fn with_executable(executable: impl AsRef<Path>) -> Self {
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

    fn command(&self, max_response_bytes: usize) -> Command {
        let max_response_bytes = max_response_bytes.to_string();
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
                "=https",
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
                "--header",
                "Accept: application/json, text/event-stream",
                "--header",
                "Content-Type: application/json",
                "--data-binary",
                "@-",
                "--write-out",
                WRITE_OUT_FORMAT,
                "--url",
                EXA_MCP_ENDPOINT,
            ])
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }
}

impl McpTransport for CurlMcpTransport {
    fn post(
        &self,
        endpoint: &str,
        body: &[u8],
        max_response_bytes: usize,
        cancellation: &dyn Cancellation,
    ) -> Result<McpTransportResponse, McpTransportError> {
        if cancellation.is_cancelled() {
            return Err(McpTransportError::Cancelled);
        }
        if endpoint != EXA_MCP_ENDPOINT || body.len() > MAX_REQUEST_BYTES {
            return Err(McpTransportError::Unavailable);
        }
        let response_limit = max_response_bytes.min(MAX_MCP_RESPONSE_BYTES);
        let output_limit = response_limit
            .checked_add(WRITE_OUT_LIMIT)
            .ok_or(McpTransportError::Unavailable)?;
        let deadline = Instant::now()
            .checked_add(self.deadline)
            .ok_or(McpTransportError::Unavailable)?;
        let mut child = ChildGuard::spawn(self.command(response_limit))?;
        let stdin = child
            .child
            .stdin
            .take()
            .ok_or(McpTransportError::Unavailable)?;
        let stdout = child
            .child
            .stdout
            .take()
            .ok_or(McpTransportError::Unavailable)?;
        let stderr = child
            .child
            .stderr
            .take()
            .ok_or(McpTransportError::Unavailable)?;

        let response_too_large = Arc::new(AtomicBool::new(false));
        let stdout_too_large = Arc::clone(&response_too_large);
        let stdout_reader =
            thread::spawn(move || read_bounded(stdout, output_limit, &stdout_too_large));
        let stderr_reader = thread::spawn(move || drain_bounded(stderr, STDERR_BUFFER_LIMIT));
        let request = body.to_vec();
        let stdin_writer = thread::spawn(move || {
            let mut stdin = stdin;
            stdin.write_all(&request)
        });

        let status = loop {
            if cancellation.is_cancelled() {
                child.stop();
                break Err(McpTransportError::Cancelled);
            }
            if response_too_large.load(Ordering::SeqCst) {
                child.stop();
                break Err(McpTransportError::ResponseTooLarge);
            }
            if Instant::now() >= deadline {
                child.stop();
                break Err(McpTransportError::Unavailable);
            }
            match child.child.try_wait() {
                Ok(Some(status)) => {
                    child.reaped = true;
                    break Ok(status);
                }
                Ok(None) => thread::sleep(POLL_INTERVAL),
                Err(_) => {
                    child.stop();
                    break Err(McpTransportError::Unavailable);
                }
            }
        };

        let output = stdout_reader
            .join()
            .map_err(|_| McpTransportError::Unavailable)?
            .map_err(|_| McpTransportError::Unavailable)?;
        let _diagnostic = stderr_reader
            .join()
            .map_err(|_| McpTransportError::Unavailable)?
            .map_err(|_| McpTransportError::Unavailable)?;
        let write_result = stdin_writer
            .join()
            .map_err(|_| McpTransportError::Unavailable)?;
        if cancellation.is_cancelled() {
            return Err(McpTransportError::Cancelled);
        }
        let status = status?;
        if response_too_large.load(Ordering::SeqCst) {
            return Err(McpTransportError::ResponseTooLarge);
        }
        if !status.success() {
            return Err(if status.code() == Some(63) {
                McpTransportError::ResponseTooLarge
            } else {
                McpTransportError::Unavailable
            });
        }
        if write_result.is_err() {
            return Err(McpTransportError::Unavailable);
        }
        parse_wire_response(&output, response_limit)
    }
}

struct ChildGuard {
    child: Child,
    reaped: bool,
}

impl ChildGuard {
    fn spawn(mut command: Command) -> Result<Self, McpTransportError> {
        let child = command
            .spawn()
            .map_err(|_| McpTransportError::Unavailable)?;
        Ok(Self {
            child,
            reaped: false,
        })
    }

    fn stop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.reaped = true;
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

fn read_bounded(
    mut reader: impl Read,
    limit: usize,
    too_large: &AtomicBool,
) -> io::Result<Vec<u8>> {
    let mut output = Vec::with_capacity(limit.min(8_192));
    let mut buffer = [0_u8; 8_192];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            return Ok(output);
        }
        let available = limit.saturating_sub(output.len());
        let copied = count.min(available);
        output.extend_from_slice(&buffer[..copied]);
        if copied != count {
            too_large.store(true, Ordering::SeqCst);
            return Ok(output);
        }
    }
}

fn drain_bounded(mut reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut output = Vec::with_capacity(limit);
    let mut buffer = [0_u8; 2_048];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            return Ok(output);
        }
        let available = limit.saturating_sub(output.len());
        output.extend_from_slice(&buffer[..count.min(available)]);
    }
}

fn parse_wire_response(
    output: &[u8],
    response_limit: usize,
) -> Result<McpTransportResponse, McpTransportError> {
    let marker_index = output
        .windows(RESPONSE_MARKER.len())
        .rposition(|window| window == RESPONSE_MARKER)
        .ok_or({
            if output.len() > response_limit {
                McpTransportError::ResponseTooLarge
            } else {
                McpTransportError::Unavailable
            }
        })?;
    let body = &output[..marker_index];
    if body.len() > response_limit {
        return Err(McpTransportError::ResponseTooLarge);
    }
    let metadata = &output[marker_index + RESPONSE_MARKER.len()..];
    let metadata = std::str::from_utf8(metadata).map_err(|_| McpTransportError::Unavailable)?;
    let fields = metadata.split_terminator('\n').collect::<Vec<_>>();
    if fields.len() != 4 {
        return Err(McpTransportError::Unavailable);
    }
    let status = fields[0]
        .parse::<u16>()
        .ok()
        .filter(|status| (100..=599).contains(status))
        .ok_or(McpTransportError::Unavailable)?;
    let content_type = bounded_header(fields[1], 256)?;
    let date = optional_header(fields[2], 128)?;
    let retry_after = optional_header(fields[3], 128)?
        .as_deref()
        .and_then(|retry| parse_retry_after(retry, date.as_deref()));

    Ok(McpTransportResponse {
        status,
        content_type,
        body: body.to_vec(),
        date,
        retry_after,
    })
}

fn bounded_header(value: &str, max_bytes: usize) -> Result<String, McpTransportError> {
    if value.len() > max_bytes || value.chars().any(char::is_control) {
        return Err(McpTransportError::Unavailable);
    }
    Ok(value.to_owned())
}

fn optional_header(value: &str, max_bytes: usize) -> Result<Option<String>, McpTransportError> {
    if value.is_empty() {
        return Ok(None);
    }
    bounded_header(value, max_bytes).map(Some)
}

fn parse_retry_after(value: &str, date: Option<&str>) -> Option<Duration> {
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let retry_epoch = parse_http_date(value)?;
    let now_epoch = date.and_then(parse_http_date).or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|time| time.as_secs())
    })?;
    Some(Duration::from_secs(retry_epoch.saturating_sub(now_epoch)))
}

fn parse_http_date(value: &str) -> Option<u64> {
    let fields = value.split_ascii_whitespace().collect::<Vec<_>>();
    if fields.len() != 6 || !fields[0].ends_with(',') || fields[5] != "GMT" {
        return None;
    }
    let day = fields[1].parse::<u32>().ok()?;
    let month = match fields[2] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year = fields[3].parse::<i64>().ok()?;
    let mut clock = fields[4].split(':');
    let hour = clock.next()?.parse::<u32>().ok()?;
    let minute = clock.next()?.parse::<u32>().ok()?;
    let second = clock.next()?.parse::<u32>().ok()?;
    if clock.next().is_some()
        || !(0..=9999).contains(&year)
        || hour > 23
        || minute > 59
        || second > 60
        || !valid_month_day(year, month, day)
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second))?;
    u64::try_from(seconds).ok()
}

fn valid_month_day(year: i64, month: u32, day: u32) -> bool {
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let adjusted_year = year - i64::from(month <= 2);
    let era = adjusted_year.div_euclid(400);
    let year_of_era = adjusted_year - era * 400;
    let adjusted_month = i64::from(month) + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * adjusted_month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}
