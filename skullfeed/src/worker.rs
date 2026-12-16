use crate::inference::{
    infer, InferenceCapabilities, InferenceGuard, InferenceLimits, InferenceOutcome,
    InferenceProvider, InferenceRequest, InferenceResponse, InferenceSelection, InferenceStatus,
    InferenceTarget,
};
use crate::research::{
    retrieve, Attribution, Cancellation, EntrySection, LocalStatus, ProviderResponse,
    ProviderSelection, ProviderStatus, SearchProvider,
};
use reader_core::{ResearchJob, ResearchJobStatus, Store, StoreError};
use std::cell::RefCell;
use std::fmt;

#[derive(Clone, Copy)]
pub struct ProviderSelections<'a> {
    pub retrieval: ProviderSelection<'a>,
    pub inference: InferenceSelection<'a>,
}

impl Default for ProviderSelections<'_> {
    fn default() -> Self {
        Self {
            retrieval: ProviderSelection::LocalOnly,
            inference: InferenceSelection::Extractive,
        }
    }
}

pub trait Clock {
    fn now_millis(&self) -> i64;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageReceipt {
    pub digest: String,
}

/// Stage locally and idempotently: replaying a job ID, output, and digest must
/// return the same receipt, while conflicting output for a job must be rejected.
pub trait OutputSink {
    fn stage(&self, job: &ResearchJob, output: &[u8], digest: &str)
        -> Result<StageReceipt, String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryDisposition {
    Queued,
    Exhausted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerStatus {
    Completed { digest: String },
    Retried(RetryDisposition),
    Interrupted(RetryDisposition),
    Abstained(RetryDisposition),
    Stale,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerOutcome {
    pub status: WorkerStatus,
}

#[derive(Debug)]
pub enum WorkerError {
    Store(StoreError),
    OutputSink(String),
    DigestMismatch { expected: String, actual: String },
}

impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => write!(f, "research worker store error: {error}"),
            Self::OutputSink(message) => write!(f, "research output sink error: {message}"),
            Self::DigestMismatch { expected, actual } => write!(
                f,
                "research output sink digest mismatch: expected {expected}, got {actual}"
            ),
        }
    }
}

impl std::error::Error for WorkerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(error) => Some(error),
            Self::OutputSink(_) | Self::DigestMismatch { .. } => None,
        }
    }
}

impl From<StoreError> for WorkerError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// Runs one fenced attempt. External retrieval and inference are used only when
/// their corresponding selections explicitly opt in; defaults are local-only.
pub fn run_research_worker_step(
    store: &mut Store,
    dispatched: &ResearchJob,
    query: &str,
    providers: ProviderSelections<'_>,
    cancellation: &dyn Cancellation,
    clock: &dyn Clock,
    sink: &dyn OutputSink,
) -> Result<WorkerOutcome, WorkerError> {
    if let Some(status) = start_status(store, dispatched, clock.now_millis())? {
        return Ok(WorkerOutcome { status });
    }
    if cancellation.is_cancelled() {
        return cancel_live_job(store, dispatched, clock, cancellation);
    }

    let target_entries = store
        .entries()?
        .into_iter()
        .filter(|entry| entry.id == dispatched.content_id)
        .collect::<Vec<_>>();
    let store = RefCell::new(store);
    let failure = RefCell::new(None);
    let validator = LeaseValidator {
        store: &store,
        dispatched,
        clock,
        failure: &failure,
    };
    let retrieval = retrieve_evidence(
        &target_entries,
        query,
        providers.retrieval,
        cancellation,
        &validator,
    );
    if let Some(error) = failure.borrow_mut().take() {
        return finish_validation_error(error);
    }
    if cancellation.is_cancelled() {
        return cancel_live_job_with_validator(&validator, dispatched, cancellation);
    }
    if retrieval.local == LocalStatus::Cancelled || retrieval.provider == ProviderStatus::Cancelled
    {
        return retry_status(&store, dispatched, clock, WorkerStatus::Interrupted);
    }
    if !validator.validate() {
        let error = failure
            .borrow_mut()
            .take()
            .expect("failed validation stores an error");
        return finish_validation_error(error);
    }

    let inference = infer_research(
        dispatched,
        query,
        &retrieval.excerpts,
        providers.inference,
        cancellation,
        &validator,
    );
    if let Some(error) = failure.borrow_mut().take() {
        return finish_validation_error(error);
    }
    if cancellation.is_cancelled() {
        return cancel_live_job_with_validator(&validator, dispatched, cancellation);
    }
    if inference.status == InferenceStatus::Cancelled {
        return retry_status(&store, dispatched, clock, WorkerStatus::Interrupted);
    }

    match inference.status {
        InferenceStatus::Answered => {
            let runtime = WorkerRuntime {
                store: &store,
                validator: &validator,
                cancellation,
                clock,
            };
            stage_and_complete(&runtime, dispatched, query, &inference, sink)
        }
        InferenceStatus::Abstained => {
            retry_status(&store, dispatched, clock, WorkerStatus::Abstained)
        }
        InferenceStatus::Obsolete(_) => Ok(WorkerOutcome {
            status: WorkerStatus::Stale,
        }),
        InferenceStatus::Unavailable
        | InferenceStatus::LimitExceeded(_)
        | InferenceStatus::Rejected(_) => {
            retry_status(&store, dispatched, clock, WorkerStatus::Retried)
        }
        InferenceStatus::Cancelled => unreachable!("handled above"),
    }
}

fn retrieve_evidence(
    entries: &[reader_core::Entry],
    query: &str,
    selection: ProviderSelection<'_>,
    cancellation: &dyn Cancellation,
    validator: &LeaseValidator<'_, '_>,
) -> crate::research::ResearchOutcome {
    match selection {
        ProviderSelection::OptIn(provider) => {
            let provider = ValidatingSearchProvider {
                provider,
                validator,
            };
            retrieve(
                entries,
                query,
                crate::research::MAX_RESULTS,
                ProviderSelection::OptIn(&provider),
                cancellation,
            )
        }
        selection => retrieve(
            entries,
            query,
            crate::research::MAX_RESULTS,
            selection,
            cancellation,
        ),
    }
}

fn infer_research(
    job: &ResearchJob,
    query: &str,
    evidence: &[crate::research::AttributedExcerpt],
    selection: InferenceSelection<'_>,
    cancellation: &dyn Cancellation,
    validator: &LeaseValidator<'_, '_>,
) -> InferenceOutcome {
    let request = InferenceRequest {
        question: query.to_owned(),
        occurrence_id: job.content_id.clone(),
        revision: job.revision,
    };
    match selection {
        InferenceSelection::Provider(provider) => {
            let provider = ValidatingInferenceProvider {
                provider,
                validator,
            };
            infer(
                &request,
                evidence,
                InferenceLimits::default(),
                InferenceSelection::Provider(&provider),
                cancellation,
                validator,
            )
        }
        selection => infer(
            &request,
            evidence,
            InferenceLimits::default(),
            selection,
            cancellation,
            validator,
        ),
    }
}

struct WorkerRuntime<'a, 'validator, 'store> {
    store: &'a RefCell<&'store mut Store>,
    validator: &'a LeaseValidator<'validator, 'store>,
    cancellation: &'a dyn Cancellation,
    clock: &'a dyn Clock,
}

fn stage_and_complete(
    runtime: &WorkerRuntime<'_, '_, '_>,
    job: &ResearchJob,
    query: &str,
    inference: &InferenceOutcome,
    sink: &dyn OutputSink,
) -> Result<WorkerOutcome, WorkerError> {
    if !runtime.validator.validate() {
        let error = runtime
            .validator
            .failure
            .borrow_mut()
            .take()
            .expect("failed validation stores an error");
        return finish_validation_error(error);
    }
    if runtime.cancellation.is_cancelled() {
        return cancel_live_job_with_validator(runtime.validator, job, runtime.cancellation);
    }

    let output = attributed_output(job, query, inference);
    let digest = reader_core::research_output_digest(&output);
    let receipt = sink
        .stage(job, &output, &digest)
        .map_err(WorkerError::OutputSink)?;
    if receipt.digest != digest {
        return Err(WorkerError::DigestMismatch {
            expected: digest,
            actual: receipt.digest,
        });
    }
    if !runtime.validator.validate() {
        let error = runtime
            .validator
            .failure
            .borrow_mut()
            .take()
            .expect("failed validation stores an error");
        return finish_validation_error(error);
    }
    if runtime.cancellation.is_cancelled() {
        return cancel_live_job_with_validator(runtime.validator, job, runtime.cancellation);
    }

    let completion = runtime.store.borrow_mut().complete_research_job(
        &job.id,
        job.owner.as_deref().unwrap_or_default(),
        job.attempt,
        &output,
        runtime.clock.now_millis(),
    );
    match completion {
        Ok(completed_digest) if completed_digest == digest => Ok(WorkerOutcome {
            status: WorkerStatus::Completed { digest },
        }),
        Ok(completed_digest) => Err(WorkerError::DigestMismatch {
            expected: digest,
            actual: completed_digest,
        }),
        Err(error) if is_stale_error(&error) => Ok(WorkerOutcome {
            status: WorkerStatus::Stale,
        }),
        Err(error) => Err(WorkerError::Store(error)),
    }
}

fn start_status(
    store: &mut Store,
    dispatched: &ResearchJob,
    now: i64,
) -> Result<Option<WorkerStatus>, WorkerError> {
    let current = match store.research_job(&dispatched.id) {
        Ok(job) => job,
        Err(error) if is_stale_error(&error) => return Ok(Some(WorkerStatus::Stale)),
        Err(error) => return Err(WorkerError::Store(error)),
    };
    if current.status == ResearchJobStatus::Cancelled {
        return Ok(Some(WorkerStatus::Cancelled));
    }
    if current.status == ResearchJobStatus::Completed
        && current.owner == dispatched.owner
        && current.attempt == dispatched.attempt
    {
        if let Some(digest) = current.output_hash {
            return Ok(Some(WorkerStatus::Completed { digest }));
        }
    }
    match validate_live_lease(store, dispatched, now) {
        Ok(()) => Ok(None),
        Err(error) if is_stale_error(&error) => Ok(Some(WorkerStatus::Stale)),
        Err(error) => Err(WorkerError::Store(error)),
    }
}

fn validate_live_lease(
    store: &mut Store,
    dispatched: &ResearchJob,
    now: i64,
) -> Result<(), StoreError> {
    store.validate_research_lease(dispatched, now)
}

struct LeaseValidator<'a, 'store> {
    store: &'a RefCell<&'store mut Store>,
    dispatched: &'a ResearchJob,
    clock: &'a dyn Clock,
    failure: &'a RefCell<Option<StoreError>>,
}

impl LeaseValidator<'_, '_> {
    fn validate(&self) -> bool {
        let result = validate_live_lease(
            &mut self.store.borrow_mut(),
            self.dispatched,
            self.clock.now_millis(),
        );
        match result {
            Ok(()) => true,
            Err(error) => {
                let mut failure = self.failure.borrow_mut();
                if failure.is_none() {
                    *failure = Some(error);
                }
                false
            }
        }
    }
}

impl InferenceGuard for LeaseValidator<'_, '_> {
    fn current_target(&self) -> InferenceTarget {
        if self.validate() {
            InferenceTarget {
                occurrence_id: self.dispatched.content_id.clone(),
                revision: self.dispatched.revision,
            }
        } else {
            InferenceTarget {
                occurrence_id: String::new(),
                revision: 0,
            }
        }
    }
}

struct ValidatingSearchProvider<'a, 'validator, 'store> {
    provider: &'a dyn SearchProvider,
    validator: &'validator LeaseValidator<'validator, 'store>,
}

impl SearchProvider for ValidatingSearchProvider<'_, '_, '_> {
    fn search(
        &self,
        query: &str,
        limit: usize,
        cancellation: &dyn Cancellation,
    ) -> ProviderResponse {
        if cancellation.is_cancelled() {
            return ProviderResponse::Cancelled;
        }
        if !self.validator.validate() {
            return ProviderResponse::Unavailable;
        }
        self.provider.search(query, limit, cancellation)
    }
}

struct ValidatingInferenceProvider<'a, 'validator, 'store> {
    provider: &'a dyn InferenceProvider,
    validator: &'validator LeaseValidator<'validator, 'store>,
}

impl InferenceProvider for ValidatingInferenceProvider<'_, '_, '_> {
    fn capabilities(&self) -> InferenceCapabilities {
        if self.validator.validate() {
            self.provider.capabilities()
        } else {
            InferenceCapabilities::default()
        }
    }

    fn generate(
        &self,
        request: &InferenceRequest,
        evidence: &[crate::research::AttributedExcerpt],
        limits: InferenceLimits,
        cancellation: &dyn Cancellation,
    ) -> InferenceResponse {
        if cancellation.is_cancelled() {
            return InferenceResponse::Cancelled;
        }
        if !self.validator.validate() {
            return InferenceResponse::Unavailable;
        }
        self.provider
            .generate(request, evidence, limits, cancellation)
    }
}

fn finish_validation_error(error: StoreError) -> Result<WorkerOutcome, WorkerError> {
    if is_stale_error(&error) {
        Ok(WorkerOutcome {
            status: WorkerStatus::Stale,
        })
    } else {
        Err(WorkerError::Store(error))
    }
}

fn cancel_live_job(
    store: &mut Store,
    dispatched: &ResearchJob,
    clock: &dyn Clock,
    cancellation: &dyn Cancellation,
) -> Result<WorkerOutcome, WorkerError> {
    let store = RefCell::new(store);
    let failure = RefCell::new(None);
    let validator = LeaseValidator {
        store: &store,
        dispatched,
        clock,
        failure: &failure,
    };
    cancel_live_job_with_validator(&validator, dispatched, cancellation)
}

fn cancel_live_job_with_validator(
    validator: &LeaseValidator<'_, '_>,
    dispatched: &ResearchJob,
    cancellation: &dyn Cancellation,
) -> Result<WorkerOutcome, WorkerError> {
    if !cancellation.is_cancelled() {
        return Ok(WorkerOutcome {
            status: WorkerStatus::Interrupted(RetryDisposition::Queued),
        });
    }
    if !validator.validate() {
        let error = validator
            .failure
            .borrow_mut()
            .take()
            .expect("failed validation stores an error");
        let current = validator.store.borrow_mut().research_job(&dispatched.id);
        if matches!(current, Ok(ref job) if job.status == ResearchJobStatus::Cancelled) {
            return Ok(WorkerOutcome {
                status: WorkerStatus::Cancelled,
            });
        }
        return finish_validation_error(error);
    }
    let result = validator
        .store
        .borrow_mut()
        .cancel_research_attempt(dispatched, validator.clock.now_millis());
    match result {
        Ok(()) => Ok(WorkerOutcome {
            status: WorkerStatus::Cancelled,
        }),
        Err(error) if is_stale_error(&error) => Ok(WorkerOutcome {
            status: WorkerStatus::Stale,
        }),
        Err(error) => Err(WorkerError::Store(error)),
    }
}

fn retry_status(
    store: &RefCell<&mut Store>,
    dispatched: &ResearchJob,
    clock: &dyn Clock,
    status: fn(RetryDisposition) -> WorkerStatus,
) -> Result<WorkerOutcome, WorkerError> {
    let owner = dispatched.owner.as_deref().ok_or_else(|| {
        WorkerError::Store(StoreError::StaleResearchAttempt(dispatched.id.clone()))
    })?;
    let retry = store.borrow_mut().retry_research_job(
        &dispatched.id,
        owner,
        dispatched.attempt,
        clock.now_millis(),
    );
    if let Err(error) = retry {
        if is_stale_error(&error) {
            return Ok(WorkerOutcome {
                status: WorkerStatus::Stale,
            });
        }
        return Err(WorkerError::Store(error));
    }
    let job = store.borrow_mut().research_job(&dispatched.id)?;
    let disposition = match job.status {
        ResearchJobStatus::Queued => RetryDisposition::Queued,
        ResearchJobStatus::Exhausted => RetryDisposition::Exhausted,
        _ => {
            return Ok(WorkerOutcome {
                status: WorkerStatus::Stale,
            })
        }
    };
    Ok(WorkerOutcome {
        status: status(disposition),
    })
}

fn attributed_output(job: &ResearchJob, query: &str, inference: &InferenceOutcome) -> Vec<u8> {
    let mut output = String::new();
    output.push_str("{\"job_id\":");
    json_string(&mut output, &job.id);
    output.push_str(",\"task\":");
    json_string(&mut output, &job.task);
    output.push_str(",\"content_id\":");
    json_string(&mut output, &job.content_id);
    output.push_str(",\"revision\":");
    output.push_str(&job.revision.to_string());
    output.push_str(",\"question\":");
    json_string(&mut output, query);
    output.push_str(",\"excerpts\":[");
    for (index, excerpt) in inference.excerpts.iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        output.push_str("{\"text\":");
        json_string(&mut output, &excerpt.text);
        output.push_str(",\"citation_index\":");
        output.push_str(&excerpt.citation_index.to_string());
        output.push_str(",\"start_byte\":");
        output.push_str(&excerpt.start_byte.to_string());
        output.push_str(",\"end_byte\":");
        output.push_str(&excerpt.end_byte.to_string());
        output.push_str(",\"attribution\":");
        match &excerpt.attribution {
            Attribution::LocalEntry {
                entry_id,
                title,
                section,
            } => {
                output.push_str("{\"kind\":\"local_entry\",\"entry_id\":");
                json_string(&mut output, entry_id);
                output.push_str(",\"title\":");
                json_string(&mut output, title);
                output.push_str(",\"section\":");
                json_string(
                    &mut output,
                    match section {
                        EntrySection::Summary => "summary",
                        EntrySection::Details => "details",
                    },
                );
                output.push('}');
            }
            Attribution::Provider {
                provider,
                canonical_url,
                retrieved_at,
            } => {
                output.push_str("{\"kind\":\"provider\",\"provider\":");
                json_string(&mut output, provider);
                output.push_str(",\"canonical_url\":");
                json_string(&mut output, canonical_url);
                output.push_str(",\"retrieved_at\":");
                match retrieved_at {
                    Some(value) => json_string(&mut output, value),
                    None => output.push_str("null"),
                }
                output.push('}');
            }
        }
        output.push('}');
    }
    output.push_str("]}");
    output.into_bytes()
}

/// Appends a JSON-escaped string value to an existing JSON document.
pub fn json_string(output: &mut String, value: &str) {
    output.push('"');
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\u{08}' => output.push_str("\\b"),
            '\u{0c}' => output.push_str("\\f"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            character if character <= '\u{1f}' => {
                use fmt::Write as _;
                write!(output, "\\u{:04x}", u32::from(character))
                    .expect("writing to a string cannot fail");
            }
            character => output.push(character),
        }
    }
    output.push('"');
}

fn is_stale_error(error: &StoreError) -> bool {
    matches!(
        error,
        StoreError::StaleResearchAttempt(_)
            | StoreError::RevisedResearchContent(_)
            | StoreError::NotFound(_)
    )
}
