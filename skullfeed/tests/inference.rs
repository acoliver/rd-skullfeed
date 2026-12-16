use reader_core::Store;
use skullfeed::inference::{
    infer, ExtractiveProvider, InferenceCapabilities, InferenceGuard, InferenceLimits,
    InferenceOutcome, InferenceProvider, InferenceRequest, InferenceResponse, InferenceSelection,
    InferenceStatus, InferenceTarget, LimitViolation, ObsoleteReason, ProposedExcerpt,
    RejectionReason,
};
use skullfeed::research::{retrieve, Attribution, ProviderSelection};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const SYNTHETIC_EDITION: &str = "# Inference Edition 1\n\n## 1. Rainfall station\n\nLocal notes describe a rainfall station.\n\n### Daily record\n\nField notes record daily rainfall measurements at the station, including the 2025 annual total. Café gauges provide another measurement.\n";

struct CurrentTarget(Arc<Mutex<InferenceTarget>>);

impl CurrentTarget {
    fn current() -> Self {
        Self(Arc::new(Mutex::new(InferenceTarget {
            occurrence_id: "inference:1/rainfall-station".to_owned(),
            revision: 1,
        })))
    }
}

impl InferenceGuard for CurrentTarget {
    fn current_target(&self) -> InferenceTarget {
        self.0.lock().expect("target lock").clone()
    }
}

struct ReplayProvider {
    response: InferenceResponse,
    capabilities: InferenceCapabilities,
    calls: AtomicUsize,
    cancel_after_reply: Option<Arc<AtomicBool>>,
    obsolete_after_reply: Option<(Arc<Mutex<InferenceTarget>>, ObsoleteReason)>,
}

impl ReplayProvider {
    fn new(response: InferenceResponse) -> Self {
        Self {
            response,
            capabilities: InferenceCapabilities::default(),
            calls: AtomicUsize::new(0),
            cancel_after_reply: None,
            obsolete_after_reply: None,
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl InferenceProvider for ReplayProvider {
    fn capabilities(&self) -> InferenceCapabilities {
        self.capabilities.clone()
    }

    fn generate(
        &self,
        _request: &InferenceRequest,
        _evidence: &[skullfeed::research::AttributedExcerpt],
        _limits: InferenceLimits,
        _cancellation: &dyn skullfeed::research::Cancellation,
    ) -> InferenceResponse {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(cancelled) = &self.cancel_after_reply {
            cancelled.store(true, Ordering::SeqCst);
        }
        if let Some((current, reason)) = &self.obsolete_after_reply {
            let mut target = current.lock().expect("target lock");
            match reason {
                ObsoleteReason::Occurrence => "work/other".clone_into(&mut target.occurrence_id),
                ObsoleteReason::Revision => target.revision = 2,
            }
        }
        self.response.clone()
    }
}

struct ReplayCancellation(Arc<AtomicBool>);

impl skullfeed::research::Cancellation for ReplayCancellation {
    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

struct NeverCancelled;

impl skullfeed::research::Cancellation for NeverCancelled {
    fn is_cancelled(&self) -> bool {
        false
    }
}

fn real_retrieval() -> (Store, Vec<skullfeed::research::AttributedExcerpt>) {
    let mut store = Store::open(Path::new(":memory:")).expect("open in-memory store");
    store
        .import(SYNTHETIC_EDITION.as_bytes())
        .expect("import validated edition");
    let entries = store.entries().expect("read entries");
    let retrieval = retrieve(
        &entries,
        "daily rainfall",
        5,
        ProviderSelection::LocalOnly,
        &skullfeed::research::NeverCancelled,
    );
    assert_eq!(retrieval.excerpts.len(), 1);
    (store, retrieval.excerpts)
}

fn request() -> InferenceRequest {
    InferenceRequest {
        question: "What does the record contain?".to_owned(),
        occurrence_id: "inference:1/rainfall-station".to_owned(),
        revision: 1,
    }
}

fn answer_from(evidence: &[skullfeed::research::AttributedExcerpt]) -> InferenceResponse {
    let excerpt = "daily rainfall measurements at the station";
    let start_byte = evidence[0]
        .text
        .find(excerpt)
        .expect("retrieved excerpt contains the quoted evidence");
    InferenceResponse::Answer(vec![ProposedExcerpt {
        citation_index: 0,
        start_byte,
        end_byte: start_byte + excerpt.len(),
        excerpt: excerpt.to_owned(),
    }])
}

#[test]
fn deterministic_extractive_baseline_uses_attributed_real_retrieval_evidence() {
    let (_store, evidence) = real_retrieval();
    let outcome = infer(
        &request(),
        &evidence,
        InferenceLimits::default(),
        InferenceSelection::Extractive,
        &NeverCancelled,
        &CurrentTarget::current(),
    );

    assert_eq!(outcome.status, InferenceStatus::Answered);
    assert_eq!(outcome.excerpts.len(), 1);
    assert_eq!(outcome.excerpts[0].citation_index, 0);
    assert_eq!(
        &evidence[0].text[outcome.excerpts[0].start_byte..outcome.excerpts[0].end_byte],
        outcome.excerpts[0].text
    );
    assert!(matches!(
        &outcome.excerpts[0].attribution,
        Attribution::LocalEntry {
            entry_id,
            title,
            section: skullfeed::research::EntrySection::Details,
        } if entry_id == "inference:1/rainfall-station" && title == "Rainfall station"
    ));
}

#[test]
fn fake_provider_replays_verbatim_ranges_against_the_retrieved_evidence() {
    let (_store, evidence) = real_retrieval();
    let provider = ReplayProvider::new(answer_from(&evidence));
    let outcome = infer(
        &request(),
        &evidence,
        InferenceLimits::default(),
        InferenceSelection::Provider(&provider),
        &NeverCancelled,
        &CurrentTarget::current(),
    );

    assert_eq!(outcome.status, InferenceStatus::Answered);
    assert_eq!(
        outcome.excerpts[0].text,
        "daily rainfall measurements at the station"
    );
    assert_eq!(outcome.excerpts[0].citation_index, 0);
    let replay = infer(
        &request(),
        &evidence,
        InferenceLimits::default(),
        InferenceSelection::Provider(&provider),
        &NeverCancelled,
        &CurrentTarget::current(),
    );
    assert_eq!(replay, outcome);
    assert_eq!(provider.calls(), 2);
}

#[test]
fn fabricated_excerpt_invalid_range_and_invalid_citation_are_rejected() {
    let (_store, evidence) = real_retrieval();
    let fabricated = ReplayProvider::new(InferenceResponse::Answer(vec![ProposedExcerpt {
        citation_index: 0,
        start_byte: 0,
        end_byte: 8,
        excerpt: "invented".to_owned(),
    }]));
    let rejected_fabrication = infer(
        &request(),
        &evidence,
        InferenceLimits::default(),
        InferenceSelection::Provider(&fabricated),
        &NeverCancelled,
        &CurrentTarget::current(),
    );
    assert_eq!(
        rejected_fabrication.status,
        InferenceStatus::Rejected(RejectionReason::NonVerbatimExcerpt)
    );
    assert_eq!(rejected_fabrication.excerpts, Vec::new());

    let invalid_range = ReplayProvider::new(InferenceResponse::Answer(vec![ProposedExcerpt {
        citation_index: 0,
        start_byte: 1,
        end_byte: usize::MAX,
        excerpt: "anything".to_owned(),
    }]));
    assert_eq!(
        infer(
            &request(),
            &evidence,
            InferenceLimits::default(),
            InferenceSelection::Provider(&invalid_range),
            &NeverCancelled,
            &CurrentTarget::current(),
        )
        .status,
        InferenceStatus::Rejected(RejectionReason::InvalidRange)
    );

    let invalid_utf8_boundary = evidence[0].text.find("Café").expect("unicode evidence") + 4;
    let invalid_utf8_range =
        ReplayProvider::new(InferenceResponse::Answer(vec![ProposedExcerpt {
            citation_index: 0,
            start_byte: invalid_utf8_boundary,
            end_byte: invalid_utf8_boundary + 1,
            excerpt: "x".to_owned(),
        }]));
    assert_eq!(
        infer(
            &request(),
            &evidence,
            InferenceLimits::default(),
            InferenceSelection::Provider(&invalid_utf8_range),
            &NeverCancelled,
            &CurrentTarget::current(),
        )
        .status,
        InferenceStatus::Rejected(RejectionReason::InvalidRange)
    );

    let invalid_citation = ReplayProvider::new(InferenceResponse::Answer(vec![ProposedExcerpt {
        citation_index: 7,
        start_byte: 0,
        end_byte: 1,
        excerpt: evidence[0].text[..1].to_owned(),
    }]));
    assert_eq!(
        infer(
            &request(),
            &evidence,
            InferenceLimits::default(),
            InferenceSelection::Provider(&invalid_citation),
            &NeverCancelled,
            &CurrentTarget::current(),
        )
        .status,
        InferenceStatus::Rejected(RejectionReason::InvalidCitationIndex)
    );
}

#[test]
fn inference_abstains_without_evidence_and_reports_unavailable_provider() {
    let guard = CurrentTarget::current();
    let request = request();
    assert_eq!(
        infer(
            &request,
            &[],
            InferenceLimits::default(),
            InferenceSelection::ProviderUnavailable,
            &NeverCancelled,
            &guard,
        )
        .status,
        InferenceStatus::Abstained
    );

    let (_store, evidence) = real_retrieval();
    assert_eq!(
        infer(
            &request,
            &evidence,
            InferenceLimits::default(),
            InferenceSelection::ProviderUnavailable,
            &NeverCancelled,
            &guard,
        )
        .status,
        InferenceStatus::Unavailable
    );
}

#[test]
fn cancellation_and_obsolete_occurrence_or_revision_discard_provider_output() {
    let (_store, evidence) = real_retrieval();
    let cancellation_state = Arc::new(AtomicBool::new(false));
    let cancel = ReplayCancellation(Arc::clone(&cancellation_state));
    let cancel_on_reply = ReplayProvider {
        cancel_after_reply: Some(cancellation_state),
        ..ReplayProvider::new(answer_from(&evidence))
    };
    assert_eq!(
        infer(
            &request(),
            &evidence,
            InferenceLimits::default(),
            InferenceSelection::Provider(&cancel_on_reply),
            &cancel,
            &CurrentTarget::current(),
        )
        .status,
        InferenceStatus::Cancelled
    );

    for reason in [ObsoleteReason::Occurrence, ObsoleteReason::Revision] {
        let obsolete = CurrentTarget::current();
        let obsolete_after_reply = ReplayProvider {
            obsolete_after_reply: Some((Arc::clone(&obsolete.0), reason)),
            ..ReplayProvider::new(answer_from(&evidence))
        };
        let outcome = infer(
            &request(),
            &evidence,
            InferenceLimits::default(),
            InferenceSelection::Provider(&obsolete_after_reply),
            &NeverCancelled,
            &obsolete,
        );
        assert_eq!(outcome.status, InferenceStatus::Obsolete(reason));
        assert_eq!(outcome.excerpts, Vec::new());
    }
}

#[test]
fn invalid_limits_and_provider_output_overruns_are_reported() {
    let (_store, evidence) = real_retrieval();
    let limits = InferenceLimits {
        max_output_chars: 1,
        ..InferenceLimits::default()
    };
    let provider = ReplayProvider::new(answer_from(&evidence));
    let outcome: InferenceOutcome = infer(
        &request(),
        &evidence,
        limits,
        InferenceSelection::Provider(&provider),
        &NeverCancelled,
        &CurrentTarget::current(),
    );
    assert_eq!(
        outcome.status,
        InferenceStatus::LimitExceeded(LimitViolation::OutputChars)
    );
    assert_eq!(outcome.excerpts, Vec::new());

    let oversized = InferenceLimits {
        max_evidence_items: usize::MAX,
        ..InferenceLimits::default()
    };
    assert_eq!(
        infer(
            &request(),
            &evidence,
            oversized,
            InferenceSelection::Extractive,
            &NeverCancelled,
            &CurrentTarget::current(),
        )
        .status,
        InferenceStatus::LimitExceeded(LimitViolation::RequestedLimit)
    );
}

#[test]
fn extractive_provider_exposes_stable_capabilities() {
    let provider = ExtractiveProvider;
    assert!(provider.capabilities().structured_output);
}
