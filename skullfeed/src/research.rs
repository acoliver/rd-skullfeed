use reader_core::Entry;
use std::time::Duration;

pub const MAX_RESULTS: usize = 20;
pub const MAX_EXCERPT_CHARS: usize = 360;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntrySection {
    Summary,
    Details,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attribution {
    LocalEntry {
        entry_id: String,
        title: String,
        section: EntrySection,
    },
    Provider {
        provider: String,
        canonical_url: String,
        retrieved_at: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributedExcerpt {
    pub text: String,
    pub attribution: Attribution,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderExcerpt {
    pub excerpt: String,
    pub provider: String,
    pub canonical_url: String,
    pub retrieved_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderResponse {
    Results(Vec<ProviderExcerpt>),
    Empty,
    Unavailable,
    Throttled { retry_after: Option<Duration> },
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalStatus {
    Results,
    Empty,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderStatus {
    NotRequested,
    Skipped,
    Results,
    Empty,
    Unavailable,
    Throttled { retry_after: Option<Duration> },
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResearchOutcome {
    pub excerpts: Vec<AttributedExcerpt>,
    pub local: LocalStatus,
    pub provider: ProviderStatus,
}

pub trait Cancellation {
    fn is_cancelled(&self) -> bool;
}

pub struct NeverCancelled;

impl Cancellation for NeverCancelled {
    fn is_cancelled(&self) -> bool {
        false
    }
}

pub trait SearchProvider {
    fn search(
        &self,
        query: &str,
        limit: usize,
        cancellation: &dyn Cancellation,
    ) -> ProviderResponse;
}

#[derive(Clone, Copy)]
pub enum ProviderSelection<'a> {
    LocalOnly,
    OptIn(&'a dyn SearchProvider),
    OptInUnavailable,
}

/// Searches local entries first and calls a provider only when explicitly opted in.
/// Local and provider excerpts share the requested, hard-capped result budget.
pub fn retrieve(
    entries: &[Entry],
    query: &str,
    limit: usize,
    provider_selection: ProviderSelection<'_>,
    cancellation: &dyn Cancellation,
) -> ResearchOutcome {
    let limit = limit.min(MAX_RESULTS);
    let terms = query_terms(query);
    let mut excerpts = Vec::with_capacity(limit);

    if limit == 0 || terms.is_empty() {
        return ResearchOutcome {
            excerpts,
            local: LocalStatus::Empty,
            provider: match provider_selection {
                ProviderSelection::LocalOnly => ProviderStatus::NotRequested,
                ProviderSelection::OptIn(_) | ProviderSelection::OptInUnavailable => {
                    ProviderStatus::Skipped
                }
            },
        };
    }

    let local = search_local(entries, &terms, limit, cancellation, &mut excerpts);
    if local == LocalStatus::Cancelled {
        return ResearchOutcome {
            excerpts,
            local,
            provider: match provider_selection {
                ProviderSelection::LocalOnly => ProviderStatus::NotRequested,
                ProviderSelection::OptIn(_) | ProviderSelection::OptInUnavailable => {
                    ProviderStatus::Cancelled
                }
            },
        };
    }

    let remaining = limit.saturating_sub(excerpts.len());
    let provider = match provider_selection {
        ProviderSelection::LocalOnly => ProviderStatus::NotRequested,
        ProviderSelection::OptInUnavailable => ProviderStatus::Unavailable,
        ProviderSelection::OptIn(_) if remaining == 0 => ProviderStatus::Skipped,
        ProviderSelection::OptIn(_) if cancellation.is_cancelled() => ProviderStatus::Cancelled,
        ProviderSelection::OptIn(provider) => {
            let response = provider.search(query.trim(), remaining, cancellation);
            if cancellation.is_cancelled() {
                ProviderStatus::Cancelled
            } else {
                append_provider_results(response, remaining, &mut excerpts)
            }
        }
    };

    ResearchOutcome {
        excerpts,
        local,
        provider,
    }
}

fn search_local(
    entries: &[Entry],
    terms: &[String],
    limit: usize,
    cancellation: &dyn Cancellation,
    excerpts: &mut Vec<AttributedExcerpt>,
) -> LocalStatus {
    for entry in entries {
        for (section, source) in [
            (EntrySection::Summary, entry.summary.as_str()),
            (EntrySection::Details, entry.more.as_str()),
        ] {
            for paragraph in source.split("\n\n") {
                if cancellation.is_cancelled() {
                    return LocalStatus::Cancelled;
                }
                if excerpts.len() >= limit {
                    return LocalStatus::Results;
                }
                let text = clean_paragraph(paragraph);
                if text.is_empty() || !matches_terms(&text, terms) {
                    continue;
                }
                excerpts.push(AttributedExcerpt {
                    text: bound_excerpt(&text),
                    attribution: Attribution::LocalEntry {
                        entry_id: entry.id.clone(),
                        title: entry.title.clone(),
                        section,
                    },
                });
            }
        }
    }

    if excerpts.is_empty() {
        for entry in entries {
            if cancellation.is_cancelled() {
                return LocalStatus::Cancelled;
            }
            if matches_terms(&entry.title, terms) && !entry.summary.trim().is_empty() {
                excerpts.push(AttributedExcerpt {
                    text: bound_excerpt(&entry.summary),
                    attribution: Attribution::LocalEntry {
                        entry_id: entry.id.clone(),
                        title: entry.title.clone(),
                        section: EntrySection::Summary,
                    },
                });
                if excerpts.len() >= limit {
                    break;
                }
            }
        }
    }

    if excerpts.is_empty() {
        LocalStatus::Empty
    } else {
        LocalStatus::Results
    }
}

fn append_provider_results(
    response: ProviderResponse,
    limit: usize,
    excerpts: &mut Vec<AttributedExcerpt>,
) -> ProviderStatus {
    match response {
        ProviderResponse::Results(results) => {
            let starting_len = excerpts.len();
            for result in results.into_iter().take(limit) {
                let provider = result.provider.trim();
                let canonical_url = result.canonical_url.trim();
                let excerpt = result.excerpt.trim();
                if provider.is_empty() || canonical_url.is_empty() || excerpt.is_empty() {
                    continue;
                }
                excerpts.push(AttributedExcerpt {
                    text: bound_excerpt(excerpt),
                    attribution: Attribution::Provider {
                        provider: provider.to_owned(),
                        canonical_url: canonical_url.to_owned(),
                        retrieved_at: result.retrieved_at,
                    },
                });
            }
            if excerpts.len() == starting_len {
                ProviderStatus::Empty
            } else {
                ProviderStatus::Results
            }
        }
        ProviderResponse::Empty => ProviderStatus::Empty,
        ProviderResponse::Unavailable => ProviderStatus::Unavailable,
        ProviderResponse::Throttled { retry_after } => ProviderStatus::Throttled { retry_after },
        ProviderResponse::Cancelled => ProviderStatus::Cancelled,
    }
}

fn query_terms(query: &str) -> Vec<String> {
    // Keep keyword searches literal. Only discard grammatical scaffolding in questions.
    let question = query.trim_end().ends_with('?');
    query
        .split_whitespace()
        .map(|word| {
            if question {
                word.trim_matches(['?', '¿', ','])
            } else {
                word
            }
        })
        .map(str::to_lowercase)
        .filter(|term| !term.is_empty())
        .filter(|term| {
            !question
                || !matches!(
                    term.as_str(),
                    "how"
                        | "many"
                        | "much"
                        | "what"
                        | "which"
                        | "who"
                        | "where"
                        | "when"
                        | "does"
                        | "do"
                        | "did"
                        | "is"
                        | "are"
                        | "was"
                        | "were"
                        | "the"
                        | "a"
                        | "an"
                        | "qué"
                        | "cuánto"
                        | "cuánta"
                        | "cuántos"
                        | "cuántas"
                        | "cómo"
                        | "dónde"
                        | "cuándo"
                        | "el"
                        | "la"
                        | "los"
                        | "las"
                        | "un"
                        | "una"
                        | "es"
                        | "son"
                )
        })
        .collect()
}

fn matches_terms(text: &str, terms: &[String]) -> bool {
    let normalized = text.to_lowercase();
    terms.iter().all(|term| normalized.contains(term))
}

fn clean_paragraph(paragraph: &str) -> String {
    paragraph
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            line.strip_prefix("- ")
                .or_else(|| line.strip_prefix("* "))
                .or_else(|| line.strip_prefix("> "))
                .unwrap_or(line)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn bound_excerpt(excerpt: &str) -> String {
    let excerpt = excerpt.trim();
    let mut characters = excerpt.chars();
    let bounded = characters
        .by_ref()
        .take(MAX_EXCERPT_CHARS)
        .collect::<String>();
    if characters.next().is_some() {
        let mut truncated = bounded
            .chars()
            .take(MAX_EXCERPT_CHARS - 1)
            .collect::<String>();
        truncated.push('…');
        truncated
    } else {
        bounded
    }
}
