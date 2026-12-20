use reader_core::{ResearchJob, ResearchJobStatus, Store, StoreError};
use skullfeed::research::{retrieve, Attribution, NeverCancelled, ProviderSelection};
use skullfeed::worker::{
    run_research_worker_step, Clock, OutputSink, ProviderSelections, StageReceipt, WorkerStatus,
};
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(all(feature = "desktop", not(target_os = "android")))]
use skullfeed::curl_transport::CurlMcpTransport;
#[cfg(all(feature = "desktop", not(target_os = "android")))]
use skullfeed::hosted_search::ExaMcpSearchProvider;
#[cfg(all(feature = "desktop", not(target_os = "android")))]
use skullfeed::local_drafts::{run_draft, write_draft, CurlDraftTransport, ModelConfig};
#[cfg(all(feature = "desktop", not(target_os = "android")))]
use skullfeed::research::{ProviderResponse, SearchProvider, MAX_RESULTS};

const USAGE: &str = "Usage:\n  skullfeed --import FILE\n  skullfeed --export FILE\n  skullfeed --inbox DIR\n  skullfeed --research QUERY\n  skullfeed --web-search QUERY\n  skullfeed --draft QUERY\n  skullfeed --help";
const JOB_LEASE_MILLIS: i64 = 60_000;
const JOB_MAX_ATTEMPTS: u32 = 3;
static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn run(arguments: &[OsString]) -> Result<(), Box<dyn Error>> {
    let Some(command) = arguments.first().and_then(|argument| argument.to_str()) else {
        return Err(usage_error());
    };
    if matches!(command, "--help" | "-h") && arguments.len() == 1 {
        println!("{USAGE}");
        return Ok(());
    }
    if matches!(command, "--research" | "--web-search" | "--draft") {
        if arguments.len() != 2 {
            return Err(usage_error());
        }
        let query = arguments[1]
            .to_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "query must be UTF-8"))?;
        if command == "--web-search" {
            #[cfg(all(feature = "desktop", not(target_os = "android")))]
            return web_search(
                query,
                &ExaMcpSearchProvider::new(&CurlMcpTransport::new()),
                io::stdout().lock(),
            );
            #[cfg(not(all(feature = "desktop", not(target_os = "android"))))]
            return Err(io::Error::other("web search requires the desktop build").into());
        }
        if command == "--draft" {
            #[cfg(all(feature = "desktop", not(target_os = "android")))]
            return run_draft_cli(query);
            #[cfg(not(all(feature = "desktop", not(target_os = "android"))))]
            return Err(io::Error::other("drafts require the desktop build").into());
        }
        return run_research(query);
    }
    if arguments.len() != 2 || !matches!(command, "--import" | "--export" | "--inbox") {
        return Err(usage_error());
    }

    let path = Path::new(&arguments[1]);
    let mut store = open_store()?;
    match command {
        "--import" => import_file(&mut store, path),
        "--export" => export_file(&store, path),
        "--inbox" => import_inbox(&mut store, path),
        _ => Err(usage_error()),
    }
}

#[cfg(all(feature = "desktop", not(target_os = "android")))]
fn web_search(
    query: &str,
    provider: &dyn SearchProvider,
    mut output: impl Write,
) -> Result<(), Box<dyn Error>> {
    use serde_json::json;
    let query = query.trim();
    if query.is_empty() || query.chars().count() > 1000 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "web query must contain 1 to 1000 characters",
        )
        .into());
    }
    let response = match provider.search(query, MAX_RESULTS.min(5), &NeverCancelled) {
        ProviderResponse::Results(items) => {
            let excerpts: Vec<_> = items.into_iter().take(5).map(|item| json!({
                "provider": item.provider, "canonical_url": item.canonical_url,
                "retrieved_at": item.retrieved_at, "excerpt": item.excerpt.chars().take(skullfeed::research::MAX_EXCERPT_CHARS).collect::<String>()
            })).collect();
            json!({"status":"results", "excerpts":excerpts})
        }
        ProviderResponse::Empty => json!({"status":"no_evidence", "excerpts":[]}),
        ProviderResponse::Throttled { retry_after } => {
            let delay = retry_after.map_or_else(String::new, |d| {
                format!("; retry after {} seconds", d.as_secs())
            });
            return Err(io::Error::other(format!("web search throttled{delay}")).into());
        }
        ProviderResponse::Cancelled => return Err(io::Error::other("web search cancelled").into()),
        ProviderResponse::Unavailable => {
            return Err(io::Error::other("web search unavailable").into())
        }
    };
    writeln!(output, "{response}")?;
    Ok(())
}

/// Explicit local draft generation: retrieve locally, then make at most one
/// loopback model call with bounded retrieved passages only.
///
/// No model call happens when retrieval finds nothing, the query is invalid,
/// or the required model configuration is missing. Drafts are printed only,
/// never published or staged.
#[cfg(all(feature = "desktop", not(target_os = "android")))]
fn run_draft_cli(query: &str) -> Result<(), Box<dyn Error>> {
    let config = ModelConfig::from_env()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    let store = open_store()?;
    let entries = store.entries()?;
    let status = run_draft(
        query,
        &entries,
        &config,
        &CurlDraftTransport::new(),
        &NeverCancelled,
    )
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    write_draft(query, status, io::stdout().lock())?;
    Ok(())
}

fn usage_error() -> Box<dyn Error> {
    Box::new(io::Error::new(io::ErrorKind::InvalidInput, USAGE))
}

fn data_directory() -> Result<PathBuf, Box<dyn Error>> {
    let directory = std::env::var_os("SKULLFEED_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_DATA_HOME").map(|path| Path::new(&path).join("skullfeed"))
        })
        .or_else(|| {
            std::env::var_os("HOME").map(|path| Path::new(&path).join(".local/share/skullfeed"))
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No local storage directory"))?;
    fs::create_dir_all(&directory)?;
    Ok(directory)
}

fn open_store() -> Result<Store, Box<dyn Error>> {
    Ok(Store::open(&data_directory()?.join("reader.sqlite3"))?)
}

fn import_file(store: &mut Store, path: &Path) -> Result<(), Box<dyn Error>> {
    let bytes = fs::read(path).map_err(|error| contextual_io_error(path, &error))?;
    store
        .import(&bytes)
        .map_err(|error| invalid_input(path, error))?;
    println!("Imported {}", path.display());
    Ok(())
}

fn export_file(store: &Store, path: &Path) -> Result<(), Box<dyn Error>> {
    let bytes = store.export()?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| contextual_io_error(path, &error))?;
    if let Err(error) = output.write_all(&bytes) {
        drop(output);
        if let Err(cleanup_error) = fs::remove_file(path) {
            return Err(io::Error::other(format!(
                "{}: failed to write export ({error}) and remove partial file ({cleanup_error})",
                path.display()
            ))
            .into());
        }
        return Err(contextual_io_error(path, &error).into());
    }
    println!("Exported {}", path.display());
    Ok(())
}

fn import_inbox(store: &mut Store, directory: &Path) -> Result<(), Box<dyn Error>> {
    let entries =
        fs::read_dir(directory).map_err(|error| contextual_io_error(directory, &error))?;
    let mut files = Vec::new();
    let mut error_count = 0;
    for result in entries {
        let entry = match result {
            Ok(entry) => entry,
            Err(error) => {
                report_inbox_error(directory, &error);
                error_count += 1;
                continue;
            }
        };
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                report_inbox_error(&path, &error);
                error_count += 1;
                continue;
            }
        };
        if file_type.is_file() && is_markdown_file(&path) {
            files.push(path);
        }
    }

    let is_empty = files.is_empty();
    files.sort();
    for path in files {
        if let Err(error) = import_file(store, &path) {
            eprintln!("{error}");
            error_count += 1;
        }
    }
    if error_count > 0 {
        return Err(io::Error::other(format!(
            "inbox import completed with {error_count} error(s)"
        ))
        .into());
    }
    if is_empty {
        println!("No regular Markdown files in {}", directory.display());
    }
    Ok(())
}

fn is_markdown_file(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

fn report_inbox_error(path: &Path, error: &io::Error) {
    eprintln!("{}: {error}", path.display());
}

fn contextual_io_error(path: &Path, error: &io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

fn invalid_input(path: &Path, error: impl Error) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}: {error}", path.display()),
    )
}

fn run_research(query: &str) -> Result<(), Box<dyn Error>> {
    if query.trim().is_empty() || query.chars().count() > skullfeed::inference::MAX_QUESTION_CHARS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "research query must contain 1 to 1000 characters",
        )
        .into());
    }

    let mut store = open_store()?;
    let entries = store.entries()?;
    let retrieval = retrieve(
        &entries,
        query,
        1,
        ProviderSelection::LocalOnly,
        &NeverCancelled,
    );
    let Some(excerpt) = retrieval.excerpts.first() else {
        return write_no_evidence(query);
    };
    let content_id = match &excerpt.attribution {
        Attribution::LocalEntry { entry_id, .. } => entry_id,
        Attribution::Provider { .. } => {
            return Err(io::Error::other("local retrieval returned provider evidence").into());
        }
    };
    let revision = store.entry_revision(content_id)?;
    let job_id = research_job_id(query, content_id, revision)?;
    let job = get_or_enqueue_research_job(&mut store, &job_id, content_id, revision)?;
    if job.task != "offline-research" || job.content_id != *content_id || job.revision != revision {
        return Err(io::Error::other("deterministic research job identity conflict").into());
    }

    let sink = FileOutputSink::new(data_directory()?.join("research-results"));
    sink.ensure_directory()?;
    if job.status != ResearchJobStatus::Completed {
        let owner = format!("offline-cli-{}", std::process::id());
        if let Some(dispatched) = store.dispatch_research_job_by_id(
            &job_id,
            &owner,
            SystemClock.now_millis(),
            JOB_LEASE_MILLIS,
        )? {
            let outcome = run_research_worker_step(
                &mut store,
                &dispatched,
                query,
                ProviderSelections::default(),
                &NeverCancelled,
                &SystemClock,
                &sink,
            )?;
            if !matches!(outcome.status, WorkerStatus::Completed { .. }) {
                return Err(io::Error::other(format!(
                    "offline research did not complete: {:?}",
                    outcome.status
                ))
                .into());
            }
        }
    }

    let completed = store.research_job(&job_id)?;
    let output = completed_output(&completed, &sink)?;
    io::stdout().write_all(&output)?;
    Ok(())
}

fn write_no_evidence(query: &str) -> Result<(), Box<dyn Error>> {
    let mut json = String::from("{\"status\":\"no_evidence\",\"query\":");
    skullfeed::worker::json_string(&mut json, query);
    json.push_str(",\"evidence\":[]}\n");
    io::stdout().write_all(json.as_bytes())?;
    Ok(())
}

fn research_job_id(query: &str, content_id: &str, revision: i64) -> Result<String, Box<dyn Error>> {
    let mut identity = b"skullfeed-offline-research-v1\0".to_vec();
    for field in [query.as_bytes(), content_id.as_bytes()] {
        let length = u64::try_from(field.len())
            .map_err(|_| io::Error::other("research identity field is too long"))?;
        identity.extend_from_slice(&length.to_le_bytes());
        identity.extend_from_slice(field);
    }
    identity.extend_from_slice(&revision.to_le_bytes());
    Ok(format!(
        "research-{}",
        reader_core::research_output_digest(&identity)
    ))
}

fn get_or_enqueue_research_job(
    store: &mut Store,
    job_id: &str,
    content_id: &str,
    revision: i64,
) -> Result<ResearchJob, Box<dyn Error>> {
    match store.research_job(job_id) {
        Ok(job) => Ok(job),
        Err(StoreError::NotFound(_)) => {
            match store.enqueue_research_job(
                job_id,
                "offline-research",
                content_id,
                revision,
                JOB_MAX_ATTEMPTS,
            ) {
                Ok(()) | Err(StoreError::ResearchJobAlreadyExists(_)) => {}
                Err(error) => return Err(error.into()),
            }
            Ok(store.research_job(job_id)?)
        }
        Err(error) => Err(error.into()),
    }
}

fn completed_output(job: &ResearchJob, sink: &FileOutputSink) -> Result<Vec<u8>, Box<dyn Error>> {
    if job.status != ResearchJobStatus::Completed {
        return Err(io::Error::other(format!(
            "offline research job {} is {:?}",
            job.id, job.status
        ))
        .into());
    }
    let expected_digest = job
        .output_hash
        .as_deref()
        .ok_or_else(|| io::Error::other("completed research job has no output digest"))?;
    let output = sink.read(job)?;
    let actual_digest = reader_core::research_output_digest(&output);
    if actual_digest != expected_digest {
        return Err(io::Error::other(format!(
            "staged research output digest mismatch: expected {expected_digest}, got {actual_digest}"
        ))
        .into());
    }
    Ok(output)
}

struct SystemClock;

impl Clock for SystemClock {
    fn now_millis(&self) -> i64 {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        i64::try_from(millis).unwrap_or(i64::MAX)
    }
}

struct FileOutputSink {
    directory: PathBuf,
}

impl FileOutputSink {
    fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    fn ensure_directory(&self) -> io::Result<()> {
        ensure_private_directory(&self.directory)
    }

    fn result_path(&self, job: &ResearchJob) -> PathBuf {
        self.directory.join(format!("{}.json", job.id))
    }

    fn read(&self, job: &ResearchJob) -> io::Result<Vec<u8>> {
        read_regular_file(&self.result_path(job))
    }

    fn sync_directory(&self) -> io::Result<()> {
        fs::File::open(&self.directory).and_then(|directory| directory.sync_all())
    }
}

impl OutputSink for FileOutputSink {
    fn stage(
        &self,
        job: &ResearchJob,
        output: &[u8],
        digest: &str,
    ) -> Result<StageReceipt, String> {
        self.ensure_directory().map_err(|error| error.to_string())?;
        let actual_digest = reader_core::research_output_digest(output);
        if actual_digest != digest {
            return Err(format!(
                "output digest mismatch: expected {digest}, got {actual_digest}"
            ));
        }

        let result_path = self.result_path(job);
        if result_path.exists() {
            let receipt = verify_staged_output(&result_path, output, digest)?;
            self.sync_directory().map_err(|error| error.to_string())?;
            return Ok(receipt);
        }
        let temporary_path = self.directory.join(format!(
            ".{}.{}-{}.tmp",
            job.id,
            std::process::id(),
            NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut temporary = options
            .open(&temporary_path)
            .map_err(|error| format!("{}: {error}", temporary_path.display()))?;
        if let Err(error) = temporary
            .write_all(output)
            .and_then(|()| temporary.sync_all())
        {
            drop(temporary);
            let cleanup = fs::remove_file(&temporary_path);
            return match cleanup {
                Ok(()) => Err(error.to_string()),
                Err(cleanup_error) => Err(format!(
                    "failed to stage output ({error}) and remove temporary file ({cleanup_error})"
                )),
            };
        }
        drop(temporary);

        let result = match fs::hard_link(&temporary_path, &result_path) {
            Ok(()) => verify_staged_output(&result_path, output, digest),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                verify_staged_output(&result_path, output, digest)
            }
            Err(error) => Err(format!("{}: {error}", result_path.display())),
        };
        let cleanup = fs::remove_file(&temporary_path).map_err(|error| error.to_string());
        match (result, cleanup) {
            (Ok(receipt), Ok(())) => {
                self.sync_directory().map_err(|error| error.to_string())?;
                Ok(receipt)
            }
            (Err(error), Ok(())) | (Ok(_), Err(error)) => Err(error),
            (Err(error), Err(cleanup_error)) => Err(format!(
                "{error}; temporary-file cleanup failed: {cleanup_error}"
            )),
        }
    }
}

fn verify_staged_output(path: &Path, output: &[u8], digest: &str) -> Result<StageReceipt, String> {
    let staged = read_regular_file(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let actual_digest = reader_core::research_output_digest(&staged);
    if staged != output || actual_digest != digest {
        return Err(format!(
            "conflicting output already staged at {}",
            path.display()
        ));
    }
    Ok(StageReceipt {
        digest: actual_digest,
    })
}

fn read_regular_file(path: &Path) -> io::Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(io::Error::other(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    fs::read(path)
}

fn ensure_private_directory(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_dir() {
        return Err(io::Error::other(format!(
            "{} is not a private directory",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(all(test, feature = "desktop", not(target_os = "android")))]
mod web_tests {
    use super::{web_search, ProviderResponse, SearchProvider};
    use skullfeed::research::{Cancellation, ProviderExcerpt};
    use std::time::Duration;

    struct Replay(ProviderResponse);
    impl SearchProvider for Replay {
        fn search(&self, query: &str, limit: usize, _: &dyn Cancellation) -> ProviderResponse {
            assert_eq!(query, "focused question");
            assert_eq!(limit, 5);
            self.0.clone()
        }
    }

    #[test]
    fn web_output_preserves_attribution_and_bounds_unicode() {
        let item = ProviderExcerpt {
            excerpt: "ñ".repeat(400),
            canonical_url: "https://example.test/report".into(),
            retrieved_at: None,
            provider: "fixture".into(),
        };
        let mut out = Vec::new();
        web_search(
            " focused question ",
            &Replay(ProviderResponse::Results(vec![item; 6])),
            &mut out,
        )
        .unwrap();
        let result: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(result["status"], "results");
        let items = result["excerpts"].as_array().unwrap();
        assert_eq!(items.len(), 5);
        assert_eq!(items[0]["excerpt"], "ñ".repeat(360));
        assert_eq!(items[0]["canonical_url"], "https://example.test/report");
        assert_eq!(items[0]["provider"], "fixture");
    }

    #[test]
    fn empty_evidence_is_distinct_from_invalid_input_and_provider_failure() {
        let mut out = Vec::new();
        let empty = Replay(ProviderResponse::Empty);
        assert!(web_search(" ", &empty, &mut out).is_err());
        assert!(web_search(&"a".repeat(1001), &empty, &mut out).is_err());
        for (response, message) in [
            (ProviderResponse::Unavailable, "unavailable"),
            (
                ProviderResponse::Throttled {
                    retry_after: Some(Duration::from_secs(13)),
                },
                "retry after 13 seconds",
            ),
            (ProviderResponse::Cancelled, "cancelled"),
        ] {
            let err = web_search("focused question", &Replay(response), &mut out).unwrap_err();
            assert!(err.to_string().contains(message));
        }
        assert_eq!(out, Vec::<u8>::new());
        web_search("focused question", &empty, &mut out).unwrap();
        let result: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(result["status"], "no_evidence");
    }
}
