use reader_core::{Entry, Store};
use skullfeed::research::{
    retrieve, Attribution, Cancellation, EntrySection, LocalStatus, ProviderExcerpt,
    ProviderResponse, ProviderSelection, ProviderStatus, SearchProvider, MAX_EXCERPT_CHARS,
    MAX_RESULTS,
};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const SAMPLE_EDITION: &str = include_str!("../../dev-docs/sample-edition.md");
const SYNTHETIC_EDITION: &str = "# Replay Edition 1\n\n## 1. Rainfall station\n\nLocal notes describe a rainfall station.\n\n### Daily record\n\nField notes record daily rainfall measurements at the station.\n";

struct ReplayProvider {
    response: ProviderResponse,
    calls: AtomicUsize,
    last_limit: AtomicUsize,
}

impl ReplayProvider {
    fn new(response: ProviderResponse) -> Self {
        Self {
            response,
            calls: AtomicUsize::new(0),
            last_limit: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn last_limit(&self) -> usize {
        self.last_limit.load(Ordering::SeqCst)
    }
}

impl SearchProvider for ReplayProvider {
    fn search(
        &self,
        _query: &str,
        limit: usize,
        _cancellation: &dyn Cancellation,
    ) -> ProviderResponse {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.last_limit.store(limit, Ordering::SeqCst);
        self.response.clone()
    }
}

struct Cancelled;

impl Cancellation for Cancelled {
    fn is_cancelled(&self) -> bool {
        true
    }
}

fn store_with(contents: &str) -> Store {
    let mut store = Store::open(Path::new(":memory:")).expect("open in-memory store");
    store
        .import(contents.as_bytes())
        .expect("import validated edition");
    store
}

fn provider_excerpt(index: usize) -> ProviderExcerpt {
    ProviderExcerpt {
        excerpt: if index == 0 {
            "x".repeat(MAX_EXCERPT_CHARS + 5)
        } else {
            format!("Provider evidence {index}")
        },
        provider: "replay".to_owned(),
        canonical_url: format!("https://example.test/evidence/{index}"),
        retrieved_at: Some("2026-12-16T00:00:00Z".to_owned()),
    }
}

#[test]
fn spanish_question_retains_accents_and_source_text() {
    let store = store_with("# Trial Edition 1\n\n## 1. La cesta\n\nLa cesta cuesta diez monedas.\n\nEl café cuesta cuatro monedas.\n");
    let entries = store.entries().unwrap();
    let result = retrieve(
        &entries,
        "¿Cuánto cuesta el café?",
        5,
        ProviderSelection::LocalOnly,
        &skullfeed::research::NeverCancelled,
    );
    assert_eq!(result.excerpts.len(), 1);
    assert_eq!(result.excerpts[0].text, "El café cuesta cuatro monedas.");
}

#[test]
fn questions_match_content_terms_without_losing_units_or_negation() {
    let store = store_with("# Trial Edition 1\n\n## 1. Water wheel\n\nThe water wheel makes 12 turns in 3 minutes.\n\nThe water wheel makes four turns per minute.\n");
    let entries = store.entries().unwrap();
    let lookup = |query| {
        retrieve(
            &entries,
            query,
            5,
            ProviderSelection::LocalOnly,
            &skullfeed::research::NeverCancelled,
        )
    };
    let answer = lookup("How many turns per minute does the water wheel make?");
    assert_eq!(answer.excerpts.len(), 1);
    assert_eq!(
        answer.excerpts[0].text,
        "The water wheel makes four turns per minute."
    );
    for query in [
        "How many turns per hour does the water wheel make?",
        "What does the water wheel not make?",
        "How many?",
        "water wheel hour",
    ] {
        assert_eq!(lookup(query).local, LocalStatus::Empty, "{query}");
    }
}

#[test]
fn searches_validated_local_entries_and_attributes_each_excerpt() {
    let store = store_with(SYNTHETIC_EDITION);
    let entries = store.entries().expect("read validated entries");

    let result = retrieve(
        &entries,
        "daily rainfall",
        5,
        ProviderSelection::LocalOnly,
        &skullfeed::research::NeverCancelled,
    );

    assert_eq!(result.local, LocalStatus::Results);
    assert_eq!(result.provider, ProviderStatus::NotRequested);
    assert_eq!(result.excerpts.len(), 1);
    assert!(result.excerpts[0]
        .text
        .contains("daily rainfall measurements"));
    assert_eq!(
        result.excerpts[0].attribution,
        Attribution::LocalEntry {
            entry_id: entries[0].id.clone(),
            title: "Rainfall station".to_owned(),
            section: EntrySection::Details,
        }
    );
}

#[test]
fn provider_is_never_called_without_opt_in_and_opted_in_results_are_bounded() {
    let entry = Entry {
        id: "entry/local".to_owned(),
        title: "Local result".to_owned(),
        summary: "Evidence from the local validated edition.".to_owned(),
        more: String::new(),
        saved: false,
        read: false,
        queued: true,
    };
    let provider = ReplayProvider::new(ProviderResponse::Results(
        (0..MAX_RESULTS + 5).map(provider_excerpt).collect(),
    ));

    let local_only = retrieve(
        &[],
        "remote evidence",
        MAX_RESULTS,
        ProviderSelection::LocalOnly,
        &skullfeed::research::NeverCancelled,
    );
    assert_eq!(local_only.local, LocalStatus::Empty);
    assert_eq!(local_only.provider, ProviderStatus::NotRequested);
    assert_eq!(provider.calls(), 0);

    let opted_in = retrieve(
        &[entry],
        "remote evidence",
        MAX_RESULTS + 100,
        ProviderSelection::OptIn(&provider),
        &skullfeed::research::NeverCancelled,
    );
    assert_eq!(opted_in.local, LocalStatus::Empty);
    assert_eq!(opted_in.provider, ProviderStatus::Results);
    assert_eq!(opted_in.excerpts.len(), MAX_RESULTS);
    assert!(opted_in
        .excerpts
        .iter()
        .all(|excerpt| excerpt.text.chars().count() <= MAX_EXCERPT_CHARS));
    assert_eq!(provider.calls(), 1);
    assert_eq!(provider.last_limit(), MAX_RESULTS);
    assert_eq!(opted_in.excerpts[0].text.chars().count(), MAX_EXCERPT_CHARS);
    assert!(opted_in.excerpts[0].text.ends_with('…'));
    assert_eq!(
        opted_in.excerpts[0].attribution,
        Attribution::Provider {
            provider: "replay".to_owned(),
            canonical_url: "https://example.test/evidence/0".to_owned(),
            retrieved_at: Some("2026-12-16T00:00:00Z".to_owned()),
        }
    );
}

#[test]
fn opted_in_provider_receives_only_the_remaining_result_budget() {
    let store = store_with(SYNTHETIC_EDITION);
    let entries = store.entries().expect("read validated entries");
    let provider = ReplayProvider::new(ProviderResponse::Results(
        (0..5).map(provider_excerpt).collect(),
    ));

    let result = retrieve(
        &entries,
        "daily rainfall",
        3,
        ProviderSelection::OptIn(&provider),
        &skullfeed::research::NeverCancelled,
    );

    assert_eq!(result.local, LocalStatus::Results);
    assert_eq!(result.provider, ProviderStatus::Results);
    assert_eq!(result.excerpts.len(), 3);
    assert_eq!(provider.last_limit(), 2);
    assert!(matches!(
        result.excerpts[0].attribution,
        Attribution::LocalEntry { .. }
    ));
    assert!(matches!(
        result.excerpts[1].attribution,
        Attribution::Provider { .. }
    ));
}

#[test]
fn provider_failures_and_cancellation_are_explicit() {
    let store = store_with(SYNTHETIC_EDITION);
    let entries = store.entries().expect("read validated entries");
    let unavailable = retrieve(
        &entries,
        "not in the edition",
        3,
        ProviderSelection::OptInUnavailable,
        &skullfeed::research::NeverCancelled,
    );
    assert_eq!(unavailable.local, LocalStatus::Empty);
    assert_eq!(unavailable.provider, ProviderStatus::Unavailable);

    let empty_provider = ReplayProvider::new(ProviderResponse::Empty);
    let empty = retrieve(
        &entries,
        "not in the edition",
        3,
        ProviderSelection::OptIn(&empty_provider),
        &skullfeed::research::NeverCancelled,
    );
    assert_eq!(empty.provider, ProviderStatus::Empty);

    let throttled_provider = ReplayProvider::new(ProviderResponse::Throttled {
        retry_after: Some(Duration::from_secs(30)),
    });
    let throttled = retrieve(
        &entries,
        "not in the edition",
        3,
        ProviderSelection::OptIn(&throttled_provider),
        &skullfeed::research::NeverCancelled,
    );
    assert_eq!(
        throttled.provider,
        ProviderStatus::Throttled {
            retry_after: Some(Duration::from_secs(30)),
        }
    );

    let cancelled_provider = ReplayProvider::new(ProviderResponse::Unavailable);
    let cancelled = retrieve(
        &entries,
        "not in the edition",
        3,
        ProviderSelection::OptIn(&cancelled_provider),
        &Cancelled,
    );
    assert_eq!(cancelled.local, LocalStatus::Cancelled);
    assert_eq!(cancelled.provider, ProviderStatus::Cancelled);
    assert_eq!(cancelled_provider.calls(), 0);
}

#[test]
fn searches_the_real_sample_with_a_precise_local_source_attribution() {
    let store = store_with(SAMPLE_EDITION);
    let entries = store.entries().expect("read sample entries");

    let result = retrieve(
        &entries,
        "public benefit project",
        5,
        ProviderSelection::LocalOnly,
        &skullfeed::research::NeverCancelled,
    );

    assert_eq!(result.local, LocalStatus::Results);
    assert_eq!(result.excerpts.len(), 1);
    assert!(result.excerpts[0]
        .text
        .contains("public benefit of the project"));
    assert_eq!(
        result.excerpts[0].attribution,
        Attribution::LocalEntry {
            entry_id: entries[0].id.clone(),
            title: "Cadillac Desert - Marc Reisner (1986)".to_owned(),
            section: EntrySection::Details,
        }
    );
}

#[test]
fn cancellation_during_provider_call_discards_late_evidence() {
    struct CancelOnReply(AtomicUsize);
    impl Cancellation for CancelOnReply {
        fn is_cancelled(&self) -> bool {
            self.0.load(Ordering::SeqCst) > 0
        }
    }
    impl SearchProvider for CancelOnReply {
        fn search(&self, _: &str, _: usize, _: &dyn Cancellation) -> ProviderResponse {
            self.0.store(1, Ordering::SeqCst);
            ProviderResponse::Results(vec![provider_excerpt(1)])
        }
    }
    let replay = CancelOnReply(AtomicUsize::new(0));
    let outcome = retrieve(
        &[],
        "rainfall",
        3,
        ProviderSelection::OptIn(&replay),
        &replay,
    );
    assert_eq!(outcome.provider, ProviderStatus::Cancelled);
    assert_eq!(outcome.excerpts.len(), 0);
}
