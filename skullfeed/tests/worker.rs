use reader_core::{ResearchJob, ResearchJobStatus, Store};
use skullfeed::inference::{
    InferenceCapabilities, InferenceLimits, InferenceProvider, InferenceRequest, InferenceResponse,
    InferenceSelection, ProposedExcerpt,
};
use skullfeed::research::{
    Cancellation, ProviderExcerpt, ProviderResponse, ProviderSelection, SearchProvider,
};
use skullfeed::worker::{
    run_research_worker_step, Clock, OutputSink, ProviderSelections, RetryDisposition,
    StageReceipt, WorkerStatus,
};
use std::cell::{Cell, RefCell};
use std::path::Path;

const EDITION: &str = "# Worker Edition 1\n\n## 1. Rainfall station\n\nLocal notes describe rainfall measurements at the station.\n";

struct FixedClock(i64);

impl Clock for FixedClock {
    fn now_millis(&self) -> i64 {
        self.0
    }
}

struct ExpiringClock {
    reads: Cell<usize>,
    valid_reads: usize,
}

impl Clock for ExpiringClock {
    fn now_millis(&self) -> i64 {
        let read = self.reads.get();
        self.reads.set(read + 1);
        if read < self.valid_reads {
            101
        } else {
            200
        }
    }
}

struct NeverCancelled;

impl Cancellation for NeverCancelled {
    fn is_cancelled(&self) -> bool {
        false
    }
}

#[derive(Default)]
struct MemorySink {
    staged: RefCell<Vec<(String, Vec<u8>, String)>>,
    receipt_digest: Cell<Option<String>>,
}

impl OutputSink for MemorySink {
    fn stage(
        &self,
        job: &ResearchJob,
        output: &[u8],
        digest: &str,
    ) -> Result<StageReceipt, String> {
        let mut staged = self.staged.borrow_mut();
        if let Some(existing) = staged.iter().find(|(job_id, _, _)| job_id == &job.id) {
            if existing.1 != output || existing.2 != digest {
                return Err("conflicting output for an already staged job".to_owned());
            }
        } else {
            staged.push((job.id.clone(), output.to_vec(), digest.to_owned()));
        }
        Ok(StageReceipt {
            digest: self
                .receipt_digest
                .take()
                .unwrap_or_else(|| digest.to_owned()),
        })
    }
}

#[derive(Default)]
struct CountingSearch(Cell<usize>);

impl SearchProvider for CountingSearch {
    fn search(
        &self,
        _query: &str,
        _limit: usize,
        _cancellation: &dyn Cancellation,
    ) -> ProviderResponse {
        self.0.set(self.0.get() + 1);
        ProviderResponse::Results(vec![ProviderExcerpt {
            excerpt: "Remote rainfall evidence.".to_owned(),
            provider: "test-provider".to_owned(),
            canonical_url: "https://example.test/rainfall".to_owned(),
            retrieved_at: None,
        }])
    }
}

struct FixedSearch {
    calls: Cell<usize>,
    response: ProviderResponse,
}

impl SearchProvider for FixedSearch {
    fn search(
        &self,
        _query: &str,
        _limit: usize,
        _cancellation: &dyn Cancellation,
    ) -> ProviderResponse {
        self.calls.set(self.calls.get() + 1);
        self.response.clone()
    }
}

struct MutableCancellation {
    cancelled: Cell<bool>,
}

impl Cancellation for MutableCancellation {
    fn is_cancelled(&self) -> bool {
        self.cancelled.get()
    }
}

struct CancelOnSearch<'a>(&'a MutableCancellation);

impl SearchProvider for CancelOnSearch<'_> {
    fn search(
        &self,
        _query: &str,
        _limit: usize,
        _cancellation: &dyn Cancellation,
    ) -> ProviderResponse {
        self.0.cancelled.set(true);
        ProviderResponse::Results(vec![ProviderExcerpt {
            excerpt: "Late result must be discarded.".to_owned(),
            provider: "test-provider".to_owned(),
            canonical_url: "https://example.test/late".to_owned(),
            retrieved_at: None,
        }])
    }
}

struct CountingInference(Cell<usize>);

impl InferenceProvider for CountingInference {
    fn capabilities(&self) -> InferenceCapabilities {
        InferenceCapabilities::default()
    }

    fn generate(
        &self,
        _request: &InferenceRequest,
        evidence: &[skullfeed::research::AttributedExcerpt],
        _limits: InferenceLimits,
        _cancellation: &dyn Cancellation,
    ) -> InferenceResponse {
        self.0.set(self.0.get() + 1);
        InferenceResponse::Answer(vec![ProposedExcerpt {
            citation_index: 0,
            start_byte: 0,
            end_byte: evidence[0].text.len(),
            excerpt: evidence[0].text.clone(),
        }])
    }
}

fn dispatched_job() -> (Store, ResearchJob) {
    let mut store = Store::open(Path::new(":memory:")).expect("open store");
    store
        .import(EDITION.as_bytes())
        .expect("import local edition");
    let entry = store.entries().expect("read entries").remove(0);
    store
        .enqueue_research_job("job-1", "answer", &entry.id, 1, 3)
        .expect("enqueue research job");
    let job = store
        .dispatch_research_job("worker-a", 100, 100)
        .expect("dispatch job")
        .expect("job is available");
    (store, job)
}

fn offline_providers() -> ProviderSelections<'static> {
    ProviderSelections::default()
}

#[test]
fn default_step_retrieves_local_evidence_and_completes_only_after_staging() {
    let (mut store, job) = dispatched_job();
    let sink = MemorySink::default();
    let result = run_research_worker_step(
        &mut store,
        &job,
        "rainfall measurements",
        offline_providers(),
        &NeverCancelled,
        &FixedClock(101),
        &sink,
    )
    .expect("run worker step");

    let staged = sink.staged.borrow();
    assert_eq!(staged.len(), 1);
    assert_eq!(staged[0].0, job.id);
    assert!(String::from_utf8_lossy(&staged[0].1).contains("local_entry"));
    assert_eq!(staged[0].2, staged[0].2.to_lowercase());
    assert_eq!(
        store.research_job("job-1").unwrap().status,
        ResearchJobStatus::Completed
    );
    assert_eq!(
        store.research_job("job-1").unwrap().output_hash.as_deref(),
        Some(staged[0].2.as_str())
    );
    assert!(matches!(result.status, WorkerStatus::Completed { .. }));
}

#[test]
fn explicit_provider_selections_are_used_but_default_is_offline() {
    let (mut store, job) = dispatched_job();
    let search = CountingSearch::default();
    let inference = CountingInference(Cell::new(0));
    let sink = MemorySink::default();
    let selections = ProviderSelections {
        retrieval: ProviderSelection::OptIn(&search),
        inference: InferenceSelection::Provider(&inference),
    };

    run_research_worker_step(
        &mut store,
        &job,
        "rainfall measurements",
        selections,
        &NeverCancelled,
        &FixedClock(101),
        &sink,
    )
    .expect("run opted-in worker step");

    assert_eq!(search.0.get(), 1);
    assert_eq!(inference.0.get(), 1);
}

#[test]
fn stale_lease_is_rejected_before_any_provider_is_called() {
    let (mut store, old_job) = dispatched_job();
    let replacement = store
        .dispatch_research_job("worker-b", 200, 100)
        .expect("reclaim expired lease")
        .expect("job is available");
    assert_eq!(replacement.attempt, old_job.attempt + 1);
    let search = CountingSearch::default();
    let inference = CountingInference(Cell::new(0));
    let sink = MemorySink::default();
    let selections = ProviderSelections {
        retrieval: ProviderSelection::OptIn(&search),
        inference: InferenceSelection::Provider(&inference),
    };

    let result = run_research_worker_step(
        &mut store,
        &old_job,
        "rainfall measurements",
        selections,
        &NeverCancelled,
        &FixedClock(201),
        &sink,
    )
    .expect("stale attempt is an outcome");

    assert_eq!(result.status, WorkerStatus::Stale);
    assert_eq!(search.0.get(), 0);
    assert_eq!(inference.0.get(), 0);
    assert!(sink.staged.borrow().is_empty());
}

#[test]
fn expired_lease_is_revalidated_before_retrieval_provider_call() {
    let (mut store, job) = dispatched_job();
    let search = CountingSearch::default();
    let inference = CountingInference(Cell::new(0));
    let sink = MemorySink::default();
    let result = run_research_worker_step(
        &mut store,
        &job,
        "rainfall measurements",
        ProviderSelections {
            retrieval: ProviderSelection::OptIn(&search),
            inference: InferenceSelection::Provider(&inference),
        },
        &NeverCancelled,
        &ExpiringClock {
            reads: Cell::new(0),
            valid_reads: 1,
        },
        &sink,
    )
    .expect("expired attempt is stale");

    assert_eq!(result.status, WorkerStatus::Stale);
    assert_eq!(search.0.get(), 0);
    assert_eq!(inference.0.get(), 0);
    assert!(sink.staged.borrow().is_empty());
}

#[test]
fn expired_lease_is_revalidated_before_inference_provider_generation() {
    let (mut store, job) = dispatched_job();
    let inference = CountingInference(Cell::new(0));
    let sink = MemorySink::default();
    let result = run_research_worker_step(
        &mut store,
        &job,
        "rainfall measurements",
        ProviderSelections {
            retrieval: ProviderSelection::LocalOnly,
            inference: InferenceSelection::Provider(&inference),
        },
        &NeverCancelled,
        &ExpiringClock {
            reads: Cell::new(0),
            valid_reads: 4,
        },
        &sink,
    )
    .expect("expired attempt is stale");

    assert_eq!(result.status, WorkerStatus::Stale);
    assert_eq!(inference.0.get(), 0);
    assert!(sink.staged.borrow().is_empty());
}

#[test]
fn a_sink_receipt_with_a_different_digest_never_completes_the_job() {
    let (mut store, job) = dispatched_job();
    let sink = MemorySink::default();
    sink.receipt_digest.set(Some("bad-digest".to_owned()));

    let result = run_research_worker_step(
        &mut store,
        &job,
        "rainfall measurements",
        offline_providers(),
        &NeverCancelled,
        &FixedClock(101),
        &sink,
    );

    assert!(result.is_err());
    assert_eq!(
        store.research_job("job-1").unwrap().status,
        ResearchJobStatus::Running
    );
    assert_eq!(sink.staged.borrow().len(), 1);
}

#[test]
fn provider_interruption_requeues_without_staging_or_completing() {
    let (mut store, job) = dispatched_job();
    let provider = FixedSearch {
        calls: Cell::new(0),
        response: ProviderResponse::Cancelled,
    };
    let sink = MemorySink::default();
    let result = run_research_worker_step(
        &mut store,
        &job,
        "rainfall measurements",
        ProviderSelections {
            retrieval: ProviderSelection::OptIn(&provider),
            inference: InferenceSelection::Extractive,
        },
        &NeverCancelled,
        &FixedClock(101),
        &sink,
    )
    .expect("interrupted provider is retryable");

    assert_eq!(provider.calls.get(), 1);
    assert_eq!(
        result.status,
        WorkerStatus::Interrupted(RetryDisposition::Queued)
    );
    assert_eq!(
        store.research_job("job-1").unwrap().status,
        ResearchJobStatus::Queued
    );
    assert!(sink.staged.borrow().is_empty());
}

#[test]
fn cancellation_during_retrieval_cancels_job_and_discards_late_results() {
    let (mut store, job) = dispatched_job();
    let cancellation = MutableCancellation {
        cancelled: Cell::new(false),
    };
    let provider = CancelOnSearch(&cancellation);
    let sink = MemorySink::default();
    let result = run_research_worker_step(
        &mut store,
        &job,
        "rainfall measurements",
        ProviderSelections {
            retrieval: ProviderSelection::OptIn(&provider),
            inference: InferenceSelection::Extractive,
        },
        &cancellation,
        &FixedClock(101),
        &sink,
    )
    .expect("cancellation is an outcome");

    assert_eq!(result.status, WorkerStatus::Cancelled);
    assert_eq!(
        store.research_job("job-1").unwrap().status,
        ResearchJobStatus::Cancelled
    );
    assert!(sink.staged.borrow().is_empty());
}

#[test]
fn final_abstention_exhausts_the_retry_budget() {
    let (mut store, first) = dispatched_job();
    store
        .retry_research_job("job-1", "worker-a", first.attempt, 101)
        .expect("retry first attempt");
    let second = store
        .dispatch_research_job("worker-b", 102, 100)
        .unwrap()
        .expect("dispatch second attempt");
    store
        .retry_research_job("job-1", "worker-b", second.attempt, 103)
        .expect("retry second attempt");
    let final_attempt = store
        .dispatch_research_job("worker-c", 104, 100)
        .unwrap()
        .expect("dispatch final attempt");
    let sink = MemorySink::default();

    let result = run_research_worker_step(
        &mut store,
        &final_attempt,
        "no matching local evidence",
        offline_providers(),
        &NeverCancelled,
        &FixedClock(105),
        &sink,
    )
    .expect("final abstention is reported");

    assert_eq!(
        result.status,
        WorkerStatus::Abstained(RetryDisposition::Exhausted)
    );
    assert_eq!(
        store.research_job("job-1").unwrap().status,
        ResearchJobStatus::Exhausted
    );
    assert!(sink.staged.borrow().is_empty());
}

#[test]
fn abstention_retries_without_staging_an_unattributed_output() {
    let (mut store, job) = dispatched_job();
    let sink = MemorySink::default();
    let result = run_research_worker_step(
        &mut store,
        &job,
        "no matching local evidence",
        offline_providers(),
        &NeverCancelled,
        &FixedClock(101),
        &sink,
    )
    .expect("abstention is retryable");

    assert_eq!(
        result.status,
        WorkerStatus::Abstained(RetryDisposition::Queued)
    );
    assert_eq!(
        store.research_job("job-1").unwrap().status,
        ResearchJobStatus::Queued
    );
    assert!(sink.staged.borrow().is_empty());
}

#[test]
fn revision_change_makes_a_running_attempt_stale_before_retrieval() {
    let (mut store, job) = dispatched_job();
    let revised = EDITION.replace("Local notes describe", "Revised notes describe");
    store
        .import(revised.as_bytes())
        .expect("revise local edition");
    let search = CountingSearch::default();
    let inference = CountingInference(Cell::new(0));
    let sink = MemorySink::default();
    let result = run_research_worker_step(
        &mut store,
        &job,
        "rainfall measurements",
        ProviderSelections {
            retrieval: ProviderSelection::OptIn(&search),
            inference: InferenceSelection::Provider(&inference),
        },
        &NeverCancelled,
        &FixedClock(101),
        &sink,
    )
    .expect("revised attempt is reported as stale");

    assert_eq!(result.status, WorkerStatus::Stale);
    assert_eq!(search.0.get(), 0);
    assert_eq!(inference.0.get(), 0);
    assert!(sink.staged.borrow().is_empty());
}
