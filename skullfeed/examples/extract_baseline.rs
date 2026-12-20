use reader_core::Store;
use serde_json::{json, Value};
use skullfeed::inference::{
    infer, InferenceGuard, InferenceLimits, InferenceRequest, InferenceSelection, InferenceStatus,
    InferenceTarget,
};
use skullfeed::research::{retrieve, Attribution, EntrySection, NeverCancelled, ProviderSelection};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(not(test))]
use std::process::ExitCode;

const FIXTURE_DIR: &str = "fixtures/extract-baseline";
const MAX_RETRIEVAL_ITEMS: usize = 5;

struct EditionFixture {
    relative_path: String,
}

struct TaskFixture {
    task_id: String,
    edition_id: String,
    kind: String,
    question: String,
    retrieval_terms: Vec<String>,
    expected_entry_title: Option<String>,
    expected_outcome: String,
    arithmetic: Option<Value>,
    spoiler_markers: Vec<String>,
}

struct FixedTarget(InferenceTarget);

impl InferenceGuard for FixedTarget {
    fn current_target(&self) -> InferenceTarget {
        self.0.clone()
    }
}

#[cfg(not(test))]
fn main() -> ExitCode {
    match run() {
        Ok(output) => {
            print!("{output}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("extract-baseline: {error}");
            ExitCode::FAILURE
        }
    }
}

pub fn run() -> Result<String, String> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fixture_root = manifest_dir.join(FIXTURE_DIR);
    let manifest = read_manifest(&fixture_root)?;
    let limits = parse_limits(&manifest)?;

    let mut editions: BTreeMap<String, EditionFixture> = BTreeMap::new();
    for edition in manifest["editions"]
        .as_array()
        .ok_or("manifest editions missing")?
    {
        let id = edition["id"]
            .as_str()
            .ok_or("edition id missing")?
            .to_owned();
        let relative_path = edition["file"]
            .as_str()
            .ok_or("edition file missing")?
            .to_owned();
        editions.insert(id, EditionFixture { relative_path });
    }

    let mut records = Vec::new();
    for task in parse_tasks(&manifest)? {
        let edition = editions
            .get(&task.edition_id)
            .ok_or_else(|| format!("unknown edition {}", task.edition_id))?;
        let path = fixture_root.join(&edition.relative_path);
        let bytes = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let mut store = Store::open(Path::new(":memory:")).map_err(|error| error.to_string())?;
        store.import(&bytes).map_err(|error| error.to_string())?;
        let entries = store.entries().map_err(|error| error.to_string())?;
        records.push(run_task(
            &task,
            &entries,
            limits,
            &manifest["prompt_version"],
        )?);
    }

    let output = json!({
        "baseline": "extract-only",
        "prompt_version": manifest["prompt_version"].clone(),
        "tasks": records,
    });
    serde_json::to_string_pretty(&output)
        .map(|text| format!("{text}\n"))
        .map_err(|error| error.to_string())
}

fn read_manifest(fixture_root: &Path) -> Result<Value, String> {
    let path = fixture_root.join("tasks.json");
    let bytes = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("invalid tasks.json: {error}"))
}

fn parse_limits(manifest: &Value) -> Result<InferenceLimits, String> {
    let limits = &manifest["limits"];
    Ok(InferenceLimits {
        max_evidence_items: number_field(limits, "max_evidence_items")?,
        max_evidence_chars: number_field(limits, "max_evidence_chars")?,
        max_output_items: number_field(limits, "max_output_items")?,
        max_output_chars: number_field(limits, "max_output_chars")?,
    })
}

fn number_field(value: &Value, field: &str) -> Result<usize, String> {
    value[field]
        .as_u64()
        .ok_or_else(|| format!("limits.{field} missing"))
        .and_then(|value| {
            usize::try_from(value).map_err(|_| format!("limits.{field} out of range"))
        })
}

fn parse_tasks(manifest: &Value) -> Result<Vec<TaskFixture>, String> {
    let mut tasks = Vec::new();
    for task in manifest["tasks"]
        .as_array()
        .ok_or("manifest tasks missing")?
    {
        tasks.push(TaskFixture {
            task_id: string_field(task, "task_id")?,
            edition_id: string_field(task, "edition_id")?,
            kind: string_field(task, "kind")?,
            question: string_field(task, "question")?,
            retrieval_terms: string_array_field(task, "retrieval_terms")?,
            expected_entry_title: task["expected_entry_title"].as_str().map(str::to_owned),
            expected_outcome: string_field(task, "expected_outcome")?,
            arithmetic: task
                .get("arithmetic")
                .cloned()
                .filter(|value| !value.is_null()),
            spoiler_markers: string_array_field(task, "spoiler_markers")?,
        });
    }
    Ok(tasks)
}

fn string_field(value: &Value, field: &str) -> Result<String, String> {
    value[field]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{field} missing"))
}

fn string_array_field(value: &Value, field: &str) -> Result<Vec<String>, String> {
    value[field]
        .as_array()
        .ok_or_else(|| format!("{field} missing"))?
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{field} must contain strings"))
        })
        .collect()
}

fn run_task(
    task: &TaskFixture,
    entries: &[reader_core::Entry],
    limits: InferenceLimits,
    prompt_version: &Value,
) -> Result<Value, String> {
    let retrieval_query = task.retrieval_terms.join(" ");
    let retrieval = retrieve(
        entries,
        &retrieval_query,
        MAX_RETRIEVAL_ITEMS,
        ProviderSelection::LocalOnly,
        &NeverCancelled,
    );
    let evidence = retrieval.excerpts;
    let frozen: Vec<_> = evidence
        .iter()
        .map(|item| {
            json!({
                "text": item.text, "attribution": attribution_value(&item.attribution)
            })
        })
        .collect();
    let evidence_digest = reader_core::research_output_digest(
        &serde_json::to_vec(&frozen).map_err(|error| error.to_string())?,
    );
    let input_digest = reader_core::research_output_digest(
        &serde_json::to_vec(&json!({
            "prompt_version": prompt_version,
            "task_id": task.task_id,
            "question": task.question,
            "retrieval_terms": task.retrieval_terms,
            "evidence_digest": evidence_digest,
            "limits": {
                "max_evidence_items": limits.max_evidence_items,
                "max_evidence_chars": limits.max_evidence_chars,
                "max_output_items": limits.max_output_items,
                "max_output_chars": limits.max_output_chars,
            },
        }))
        .map_err(|error| error.to_string())?,
    );

    let target = expected_target(task, entries);
    let request = InferenceRequest {
        question: task.question.clone(),
        occurrence_id: target.occurrence_id.clone(),
        revision: target.revision,
    };
    let outcome = infer(
        &request,
        &evidence,
        limits,
        InferenceSelection::Extractive,
        &NeverCancelled,
        &FixedTarget(target),
    );

    let citations: Vec<Value> = outcome.excerpts.iter().map(citation_value).collect();
    let outcome_name = outcome_name(&outcome.status);
    Ok(json!({
        "task_id": task.task_id,
        "edition_id": task.edition_id,
        "kind": task.kind,
        "question": task.question,
        "input_digest": input_digest,
        "evidence_digest": evidence_digest,
        "evidence_count": evidence.len(),
        "evidence": frozen,
        "outcome": outcome_name,
        "citations": citations,
        "expected_outcome": task.expected_outcome,
        "expected_entry_title": task.expected_entry_title,
        "arithmetic": task.arithmetic,
        "spoiler_markers": task.spoiler_markers,
    }))
}

fn expected_target(task: &TaskFixture, entries: &[reader_core::Entry]) -> InferenceTarget {
    let Some(title) = &task.expected_entry_title else {
        return InferenceTarget {
            occurrence_id: format!("extract-baseline/{}/missing", task.edition_id),
            revision: 1,
        };
    };
    let entry = entries
        .iter()
        .find(|entry| &entry.title == title)
        .expect("fixture task names an entry in its edition");
    InferenceTarget {
        occurrence_id: entry.id.clone(),
        revision: 1,
    }
}

fn attribution_value(source: &Attribution) -> Value {
    match source {
        Attribution::LocalEntry {
            entry_id,
            title,
            section,
        } => json!({
            "kind": "local_entry",
            "entry_id": entry_id,
            "title": title,
            "section": match section {
                EntrySection::Summary => "summary",
                EntrySection::Details => "details",
            },
        }),
        Attribution::Provider {
            provider,
            canonical_url,
            retrieved_at,
        } => json!({
            "kind": "provider",
            "provider": provider,
            "canonical_url": canonical_url,
            "retrieved_at": retrieved_at,
        }),
    }
}

fn citation_value(excerpt: &skullfeed::inference::GroundedExcerpt) -> Value {
    let attribution = attribution_value(&excerpt.attribution);
    json!({
        "citation_index": excerpt.citation_index,
        "start_byte": excerpt.start_byte,
        "end_byte": excerpt.end_byte,
        "text": excerpt.text,
        "attribution": attribution,
    })
}

fn outcome_name(status: &InferenceStatus) -> &'static str {
    match status {
        InferenceStatus::Answered => "answered",
        InferenceStatus::Abstained => "abstained",
        InferenceStatus::Cancelled => "cancelled",
        InferenceStatus::Obsolete(_) => "obsolete",
        InferenceStatus::Unavailable => "unavailable",
        InferenceStatus::LimitExceeded(_) => "limit_exceeded",
        InferenceStatus::Rejected(_) => "rejected",
    }
}
