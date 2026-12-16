use crate::research::{AttributedExcerpt, Cancellation};

pub const MAX_QUESTION_CHARS: usize = 1_000;
pub const MAX_EVIDENCE_ITEMS: usize = 20;
pub const MAX_EVIDENCE_CHARS: usize = MAX_EVIDENCE_ITEMS * crate::research::MAX_EXCERPT_CHARS;
pub const MAX_OUTPUT_ITEMS: usize = 8;
pub const MAX_OUTPUT_CHARS: usize = 1_440;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferenceRequest {
    pub question: String,
    pub occurrence_id: String,
    pub revision: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferenceTarget {
    pub occurrence_id: String,
    pub revision: i64,
}

pub trait InferenceGuard {
    fn current_target(&self) -> InferenceTarget;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InferenceLimits {
    pub max_evidence_items: usize,
    pub max_evidence_chars: usize,
    pub max_output_items: usize,
    pub max_output_chars: usize,
}

impl Default for InferenceLimits {
    fn default() -> Self {
        Self {
            max_evidence_items: MAX_EVIDENCE_ITEMS,
            max_evidence_chars: MAX_EVIDENCE_CHARS,
            max_output_items: MAX_OUTPUT_ITEMS,
            max_output_chars: MAX_OUTPUT_CHARS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferenceCapabilities {
    pub max_evidence_items: usize,
    pub max_evidence_chars: usize,
    pub max_output_items: usize,
    pub max_output_chars: usize,
    /// Empty means the provider does not impose a language restriction.
    pub languages: Vec<String>,
    pub structured_output: bool,
    pub streaming: bool,
}

impl Default for InferenceCapabilities {
    fn default() -> Self {
        Self {
            max_evidence_items: MAX_EVIDENCE_ITEMS,
            max_evidence_chars: MAX_EVIDENCE_CHARS,
            max_output_items: MAX_OUTPUT_ITEMS,
            max_output_chars: MAX_OUTPUT_CHARS,
            languages: Vec::new(),
            structured_output: true,
            streaming: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposedExcerpt {
    pub citation_index: usize,
    pub start_byte: usize,
    pub end_byte: usize,
    pub excerpt: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InferenceResponse {
    Answer(Vec<ProposedExcerpt>),
    Abstain,
    Unavailable,
    Cancelled,
}

pub trait InferenceProvider {
    fn capabilities(&self) -> InferenceCapabilities;

    fn generate(
        &self,
        request: &InferenceRequest,
        evidence: &[AttributedExcerpt],
        limits: InferenceLimits,
        cancellation: &dyn Cancellation,
    ) -> InferenceResponse;

    fn unload(&self) {}
}

#[derive(Clone, Copy)]
pub enum InferenceSelection<'a> {
    Extractive,
    Provider(&'a dyn InferenceProvider),
    ProviderUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObsoleteReason {
    Occurrence,
    Revision,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitViolation {
    RequestedLimit,
    EvidenceItems,
    EvidenceChars,
    ProviderCapacity,
    OutputItems,
    OutputChars,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectionReason {
    EmptyQuestion,
    EmptyOccurrence,
    InvalidRevision,
    QuestionTooLong,
    InvalidCitationIndex,
    InvalidRange,
    NonVerbatimExcerpt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InferenceStatus {
    Answered,
    Abstained,
    Cancelled,
    Obsolete(ObsoleteReason),
    Unavailable,
    LimitExceeded(LimitViolation),
    Rejected(RejectionReason),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroundedExcerpt {
    pub text: String,
    pub citation_index: usize,
    pub start_byte: usize,
    pub end_byte: usize,
    pub attribution: crate::research::Attribution,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferenceOutcome {
    pub status: InferenceStatus,
    pub excerpts: Vec<GroundedExcerpt>,
}

/// Produces a bounded answer and refuses any output not quoted from retrieved evidence.
pub fn infer(
    request: &InferenceRequest,
    evidence: &[AttributedExcerpt],
    limits: InferenceLimits,
    selection: InferenceSelection<'_>,
    cancellation: &dyn Cancellation,
    guard: &dyn InferenceGuard,
) -> InferenceOutcome {
    if cancellation.is_cancelled() {
        return outcome(InferenceStatus::Cancelled);
    }
    if let Some(reason) = validate_request(request) {
        return outcome(InferenceStatus::Rejected(reason));
    }
    if let Some(reason) = obsolete_reason(request, &guard.current_target()) {
        return outcome(InferenceStatus::Obsolete(reason));
    }
    if !valid_limits(limits) {
        return outcome(InferenceStatus::LimitExceeded(
            LimitViolation::RequestedLimit,
        ));
    }
    if evidence.is_empty() || evidence.iter().all(|item| item.text.trim().is_empty()) {
        return outcome(InferenceStatus::Abstained);
    }
    if evidence.len() > limits.max_evidence_items {
        return outcome(InferenceStatus::LimitExceeded(
            LimitViolation::EvidenceItems,
        ));
    }
    let evidence_chars = evidence.iter().fold(0_usize, |total, item| {
        total.saturating_add(item.text.chars().count())
    });
    if evidence_chars > limits.max_evidence_chars {
        return outcome(InferenceStatus::LimitExceeded(
            LimitViolation::EvidenceChars,
        ));
    }

    let (provider, capabilities): (&dyn InferenceProvider, InferenceCapabilities) = match selection
    {
        InferenceSelection::Extractive => {
            let provider = &ExtractiveProvider;
            (provider, provider.capabilities())
        }
        InferenceSelection::Provider(provider) => (provider, provider.capabilities()),
        InferenceSelection::ProviderUnavailable => {
            return outcome(InferenceStatus::Unavailable);
        }
    };
    if !capabilities.structured_output {
        return outcome(InferenceStatus::Unavailable);
    }
    if evidence.len() > capabilities.max_evidence_items
        || evidence_chars > capabilities.max_evidence_chars
    {
        return outcome(InferenceStatus::LimitExceeded(
            LimitViolation::ProviderCapacity,
        ));
    }

    let effective_limits = InferenceLimits {
        max_evidence_items: limits
            .max_evidence_items
            .min(capabilities.max_evidence_items),
        max_evidence_chars: limits
            .max_evidence_chars
            .min(capabilities.max_evidence_chars),
        max_output_items: limits.max_output_items.min(capabilities.max_output_items),
        max_output_chars: limits.max_output_chars.min(capabilities.max_output_chars),
    };
    let response = provider.generate(request, evidence, effective_limits, cancellation);
    if cancellation.is_cancelled() {
        return outcome(InferenceStatus::Cancelled);
    }
    if let Some(reason) = obsolete_reason(request, &guard.current_target()) {
        return outcome(InferenceStatus::Obsolete(reason));
    }

    match response {
        InferenceResponse::Answer(proposals) => {
            validate_answer(proposals, evidence, effective_limits)
        }
        InferenceResponse::Abstain => outcome(InferenceStatus::Abstained),
        InferenceResponse::Unavailable => outcome(InferenceStatus::Unavailable),
        InferenceResponse::Cancelled => outcome(InferenceStatus::Cancelled),
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ExtractiveProvider;

impl InferenceProvider for ExtractiveProvider {
    fn capabilities(&self) -> InferenceCapabilities {
        InferenceCapabilities::default()
    }

    fn generate(
        &self,
        _request: &InferenceRequest,
        evidence: &[AttributedExcerpt],
        _limits: InferenceLimits,
        cancellation: &dyn Cancellation,
    ) -> InferenceResponse {
        if cancellation.is_cancelled() {
            return InferenceResponse::Cancelled;
        }
        evidence
            .iter()
            .enumerate()
            .find(|(_, item)| !item.text.trim().is_empty())
            .map_or(InferenceResponse::Abstain, |(citation_index, item)| {
                InferenceResponse::Answer(vec![ProposedExcerpt {
                    citation_index,
                    start_byte: 0,
                    end_byte: item.text.len(),
                    excerpt: item.text.clone(),
                }])
            })
    }
}

fn validate_request(request: &InferenceRequest) -> Option<RejectionReason> {
    if request.question.trim().is_empty() {
        return Some(RejectionReason::EmptyQuestion);
    }
    if request.question.chars().count() > MAX_QUESTION_CHARS {
        return Some(RejectionReason::QuestionTooLong);
    }
    if request.occurrence_id.trim().is_empty() {
        return Some(RejectionReason::EmptyOccurrence);
    }
    if request.revision <= 0 {
        return Some(RejectionReason::InvalidRevision);
    }
    None
}

fn valid_limits(limits: InferenceLimits) -> bool {
    limits.max_evidence_items > 0
        && limits.max_evidence_items <= MAX_EVIDENCE_ITEMS
        && limits.max_evidence_chars > 0
        && limits.max_evidence_chars <= MAX_EVIDENCE_CHARS
        && limits.max_output_items > 0
        && limits.max_output_items <= MAX_OUTPUT_ITEMS
        && limits.max_output_chars > 0
        && limits.max_output_chars <= MAX_OUTPUT_CHARS
}

fn obsolete_reason(
    request: &InferenceRequest,
    current: &InferenceTarget,
) -> Option<ObsoleteReason> {
    if request.occurrence_id != current.occurrence_id {
        Some(ObsoleteReason::Occurrence)
    } else if request.revision != current.revision {
        Some(ObsoleteReason::Revision)
    } else {
        None
    }
}

fn validate_answer(
    proposals: Vec<ProposedExcerpt>,
    evidence: &[AttributedExcerpt],
    limits: InferenceLimits,
) -> InferenceOutcome {
    if proposals.is_empty() {
        return outcome(InferenceStatus::Abstained);
    }
    if proposals.len() > limits.max_output_items {
        return outcome(InferenceStatus::LimitExceeded(LimitViolation::OutputItems));
    }

    let mut excerpts = Vec::with_capacity(proposals.len());
    let mut output_chars = 0_usize;
    for proposal in proposals {
        let Some(source) = evidence.get(proposal.citation_index) else {
            return outcome(InferenceStatus::Rejected(
                RejectionReason::InvalidCitationIndex,
            ));
        };
        if proposal.start_byte >= proposal.end_byte {
            return outcome(InferenceStatus::Rejected(RejectionReason::InvalidRange));
        }
        let Some(verbatim) = source.text.get(proposal.start_byte..proposal.end_byte) else {
            return outcome(InferenceStatus::Rejected(RejectionReason::InvalidRange));
        };
        if verbatim != proposal.excerpt {
            return outcome(InferenceStatus::Rejected(
                RejectionReason::NonVerbatimExcerpt,
            ));
        }
        if verbatim.trim().is_empty() {
            return outcome(InferenceStatus::Rejected(RejectionReason::InvalidRange));
        }
        output_chars = output_chars.saturating_add(verbatim.chars().count());
        if output_chars > limits.max_output_chars {
            return outcome(InferenceStatus::LimitExceeded(LimitViolation::OutputChars));
        }
        excerpts.push(GroundedExcerpt {
            text: verbatim.to_owned(),
            citation_index: proposal.citation_index,
            start_byte: proposal.start_byte,
            end_byte: proposal.end_byte,
            attribution: source.attribution.clone(),
        });
    }

    InferenceOutcome {
        status: InferenceStatus::Answered,
        excerpts,
    }
}

fn outcome(status: InferenceStatus) -> InferenceOutcome {
    InferenceOutcome {
        status,
        excerpts: Vec::new(),
    }
}
