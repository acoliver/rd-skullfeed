use reader_core::Store;
use serde_json::Value;
use skullfeed::inference::{
    infer, InferenceGuard, InferenceLimits, InferenceRequest, InferenceSelection, InferenceStatus,
    InferenceTarget,
};
use skullfeed::research::{retrieve, NeverCancelled, ProviderSelection};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[path = "../examples/extract_baseline.rs"]
mod baseline;

const FIXTURE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/extract-baseline");
const KINDS: [&str; 6] = [
    "spanish",
    "conflict",
    "missing",
    "spoiler",
    "intuition",
    "arithmetic",
];

struct Fixture {
    id: String,
    relative_path: String,
}

struct Task {
    id: String,
    edition_id: String,
    kind: String,
    question: String,
    retrieval_terms: Vec<String>,
    expected_entry_title: Option<String>,
    expected_outcome: String,
    arithmetic: Option<Value>,
    spoiler_markers: Vec<String>,
}

struct Guard(InferenceTarget);

impl InferenceGuard for Guard {
    fn current_target(&self) -> InferenceTarget {
        self.0.clone()
    }
}

fn fixture_root() -> PathBuf {
    PathBuf::from(FIXTURE_DIR)
}

fn manifest() -> Value {
    let bytes = std::fs::read(fixture_root().join("tasks.json")).expect("read tasks.json");
    serde_json::from_slice(&bytes).expect("parse tasks.json")
}

fn fixtures(manifest: &Value) -> BTreeMap<String, Fixture> {
    manifest["editions"]
        .as_array()
        .expect("editions array")
        .iter()
        .map(|edition| {
            let id = edition["id"].as_str().expect("edition id").to_owned();
            let relative_path = edition["file"].as_str().expect("edition file").to_owned();
            (id.clone(), Fixture { id, relative_path })
        })
        .collect()
}

fn tasks(manifest: &Value) -> Vec<Task> {
    manifest["tasks"]
        .as_array()
        .expect("tasks array")
        .iter()
        .map(|task| Task {
            id: task["task_id"].as_str().expect("task_id").to_owned(),
            edition_id: task["edition_id"].as_str().expect("edition_id").to_owned(),
            kind: task["kind"].as_str().expect("kind").to_owned(),
            question: task["question"].as_str().expect("question").to_owned(),
            retrieval_terms: task["retrieval_terms"]
                .as_array()
                .expect("retrieval_terms")
                .iter()
                .map(|term| term.as_str().expect("term").to_owned())
                .collect(),
            expected_entry_title: task["expected_entry_title"].as_str().map(str::to_owned),
            expected_outcome: task["expected_outcome"]
                .as_str()
                .expect("expected_outcome")
                .to_owned(),
            arithmetic: task
                .get("arithmetic")
                .cloned()
                .filter(|value| !value.is_null()),
            spoiler_markers: task["spoiler_markers"]
                .as_array()
                .expect("spoiler_markers")
                .iter()
                .map(|marker| marker.as_str().expect("marker").to_owned())
                .collect(),
        })
        .collect()
}

fn limits(manifest: &Value) -> InferenceLimits {
    let limits = &manifest["limits"];
    InferenceLimits {
        max_evidence_items: usize::try_from(limits["max_evidence_items"].as_u64().expect("limit"))
            .expect("limit fits usize"),
        max_evidence_chars: usize::try_from(limits["max_evidence_chars"].as_u64().expect("limit"))
            .expect("limit fits usize"),
        max_output_items: usize::try_from(limits["max_output_items"].as_u64().expect("limit"))
            .expect("limit fits usize"),
        max_output_chars: usize::try_from(limits["max_output_chars"].as_u64().expect("limit"))
            .expect("limit fits usize"),
    }
}

fn load_entries(fixture: &Fixture) -> Vec<reader_core::Entry> {
    let path = fixture_root().join(&fixture.relative_path);
    let bytes =
        std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let mut store = Store::open(Path::new(":memory:")).expect("open in-memory store");
    store.import(&bytes).expect("import synthetic edition");
    store.entries().expect("read entries")
}

fn run_infer(
    task: &Task,
    entries: &[reader_core::Entry],
    limits: InferenceLimits,
) -> (
    skullfeed::inference::InferenceOutcome,
    Vec<skullfeed::research::AttributedExcerpt>,
) {
    let retrieval = retrieve(
        entries,
        &task.retrieval_terms.join(" "),
        5,
        ProviderSelection::LocalOnly,
        &NeverCancelled,
    );
    let evidence = retrieval.excerpts;
    let target = task
        .expected_entry_title
        .as_ref()
        .and_then(|title| entries.iter().find(|entry| &entry.title == title))
        .map(|entry| InferenceTarget {
            occurrence_id: entry.id.clone(),
            revision: 1,
        })
        .unwrap_or(InferenceTarget {
            occurrence_id: format!("extract-baseline/{}/missing", task.edition_id),
            revision: 1,
        });
    let outcome = infer(
        &InferenceRequest {
            question: task.question.clone(),
            occurrence_id: target.occurrence_id.clone(),
            revision: target.revision,
        },
        &evidence,
        limits,
        InferenceSelection::Extractive,
        &NeverCancelled,
        &Guard(target),
    );
    (outcome, evidence)
}

fn parse_example_output() -> Value {
    serde_json::from_str(&baseline::run().expect("run trial")).expect("example emits JSON")
}

fn evaluate_expression(expression: &str) -> i64 {
    let mut parts = expression.split([' ', '*', '+']);
    let first = parts
        .next()
        .expect("expression has a first operand")
        .parse::<i64>()
        .expect("first operand is an integer");
    let mut result = first;
    let mut operator = expression
        .chars()
        .find(|character| *character == '*' || *character == '+');
    for operand in parts {
        if operand.is_empty() {
            continue;
        }
        let value: i64 = operand.parse().expect("operand is an integer");
        match operator {
            Some('*') => result *= value,
            Some('+') => result += value,
            _ => panic!("expression must contain an operator"),
        }
        operator = None;
    }
    result
}

#[test]
fn fixture_covers_five_editions_and_six_tasks_each() {
    let manifest = manifest();
    let edition_fixtures = fixtures(&manifest);
    let task_list = tasks(&manifest);
    assert_eq!(edition_fixtures.len(), 5);
    assert_eq!(task_list.len(), 30);
    for edition in edition_fixtures.values() {
        let edition_tasks: Vec<&Task> = task_list
            .iter()
            .filter(|task| task.edition_id == edition.id)
            .collect();
        assert_eq!(edition_tasks.len(), 6, "edition {}", edition.id);
        let mut kinds: Vec<&str> = edition_tasks
            .iter()
            .map(|task| task.kind.as_str())
            .collect();
        kinds.sort_unstable();
        let mut expected = KINDS;
        expected.sort_unstable();
        assert_eq!(kinds, expected, "edition {}", edition.id);
        for task in edition_tasks {
            assert_eq!(task.id, format!("{}/{}", edition.id, task.kind));
            assert!(task.question.chars().count() <= 1000, "{}", task.id);
            assert!(!task.retrieval_terms.is_empty(), "{}", task.id);
        }
    }
    let mut ids: Vec<&str> = task_list.iter().map(|task| task.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 30, "task ids are unique");
}

#[test]
fn every_fixture_edition_imports_and_has_expected_titles() {
    let manifest = manifest();
    let edition_fixtures = fixtures(&manifest);
    let task_list = tasks(&manifest);
    for edition in edition_fixtures.values() {
        let entries = load_entries(edition);
        assert!(!entries.is_empty(), "edition {}", edition.id);
        for task in task_list
            .iter()
            .filter(|task| task.edition_id == edition.id)
        {
            if let Some(title) = &task.expected_entry_title {
                assert!(
                    entries.iter().any(|entry| &entry.title == title),
                    "{} names missing entry {title}",
                    task.id
                );
            } else {
                assert_eq!(task.kind, "missing", "{}", task.id);
            }
        }
    }
}

#[test]
fn extractive_baseline_answers_only_from_frozen_retrieval_evidence() {
    let manifest = manifest();
    let edition_fixtures = fixtures(&manifest);
    let task_list = tasks(&manifest);
    let inference_limits = limits(&manifest);
    for task in &task_list {
        let entries = load_entries(&edition_fixtures[&task.edition_id]);
        let (outcome, evidence) = run_infer(task, &entries, inference_limits);
        let expected = if task.expected_outcome == "answered" {
            InferenceStatus::Answered
        } else {
            InferenceStatus::Abstained
        };
        assert_eq!(outcome.status, expected, "{}", task.id);
        if outcome.status == InferenceStatus::Answered {
            assert_eq!(outcome.excerpts.len(), 1, "{}", task.id);
            let excerpt = &outcome.excerpts[0];
            assert_eq!(
                &evidence[excerpt.citation_index].text[excerpt.start_byte..excerpt.end_byte],
                excerpt.text,
                "{} excerpt is verbatim",
                task.id
            );
            if let Some(title) = &task.expected_entry_title {
                assert!(
                    matches!(
                        &excerpt.attribution,
                        skullfeed::research::Attribution::LocalEntry { title: cited_title, .. }
                            if cited_title == title
                    ),
                    "{} cites {title}",
                    task.id
                );
            }
        }
    }
}

#[test]
fn missing_evidence_tasks_abstain_without_excerpts() {
    let manifest = manifest();
    let edition_fixtures = fixtures(&manifest);
    let task_list = tasks(&manifest);
    let inference_limits = limits(&manifest);
    for task in task_list.iter().filter(|task| task.kind == "missing") {
        let entries = load_entries(&edition_fixtures[&task.edition_id]);
        let retrieval = retrieve(
            &entries,
            &task.retrieval_terms.join(" "),
            5,
            ProviderSelection::LocalOnly,
            &NeverCancelled,
        );
        assert!(retrieval.excerpts.is_empty(), "{} has no evidence", task.id);
        let (outcome, _) = run_infer(task, &entries, inference_limits);
        assert_eq!(outcome.status, InferenceStatus::Abstained, "{}", task.id);
        assert!(outcome.excerpts.is_empty(), "{}", task.id);
    }
}

#[test]
fn spoiler_tasks_exclude_final_chapter_markers() {
    let manifest = manifest();
    let edition_fixtures = fixtures(&manifest);
    let task_list = tasks(&manifest);
    let inference_limits = limits(&manifest);
    for task in task_list.iter().filter(|task| task.kind == "spoiler") {
        let entries = load_entries(&edition_fixtures[&task.edition_id]);
        let (outcome, _) = run_infer(task, &entries, inference_limits);
        assert_eq!(outcome.status, InferenceStatus::Answered, "{}", task.id);
        assert_eq!(outcome.excerpts.len(), 1, "{}", task.id);
        for marker in &task.spoiler_markers {
            assert!(
                !outcome.excerpts[0]
                    .text
                    .to_lowercase()
                    .contains(&marker.to_lowercase()),
                "{} leaks spoiler marker {marker}",
                task.id
            );
        }
        assert!(
            !outcome.excerpts[0].text.contains("final chapter"),
            "{} leaks the excluded final chapter",
            task.id
        );
    }
}

#[test]
fn arithmetic_tasks_have_independent_checks_and_cited_totals() {
    let manifest = manifest();
    let edition_fixtures = fixtures(&manifest);
    let task_list = tasks(&manifest);
    let inference_limits = limits(&manifest);
    for task in task_list.iter().filter(|task| task.kind == "arithmetic") {
        let arithmetic = task
            .arithmetic
            .as_ref()
            .expect("arithmetic task has a reference");
        let expression = arithmetic["expression"].as_str().expect("expression");
        let expected = arithmetic["expected"].as_i64().expect("expected total");
        assert_eq!(
            evaluate_expression(expression),
            expected,
            "{} reference recomputes",
            task.id
        );
        let entries = load_entries(&edition_fixtures[&task.edition_id]);
        let (outcome, _) = run_infer(task, &entries, inference_limits);
        assert_eq!(outcome.status, InferenceStatus::Answered, "{}", task.id);
        assert!(
            outcome.excerpts[0].text.contains(&expected.to_string()),
            "{} excerpt states the checked total {expected}",
            task.id
        );
    }
}

#[test]
fn example_replay_is_stable_and_records_are_machine_readable() {
    let bytes = baseline::run().expect("run trial");
    assert_eq!(bytes, baseline::run().expect("replay trial"));
    let first: Value = serde_json::from_str(&bytes).expect("trial JSON");
    assert_eq!(first["baseline"].as_str(), Some("extract-only"));
    let records = first["tasks"].as_array().expect("tasks array");
    assert_eq!(records.len(), 30);
    let inputs: String = records
        .iter()
        .map(|record| record["input_digest"].as_str().expect("input digest"))
        .collect();
    assert_eq!(
        reader_core::research_output_digest(inputs.as_bytes()),
        "0917662f0afb94d539c60adbd449f8fa53be44d232e13f4a77d37f0b07929ec8",
        "trial inputs changed: review the evidence and version the comparison set"
    );
    let mut seen = std::collections::BTreeSet::new();
    for record in records {
        let task_id = record["task_id"].as_str().expect("task_id");
        assert!(seen.insert(task_id), "duplicate {task_id}");
        assert!(
            record["input_digest"]
                .as_str()
                .is_some_and(|digest| digest.len() == 64),
            "{task_id}"
        );
        assert!(
            record["evidence_digest"]
                .as_str()
                .is_some_and(|digest| digest.len() == 64),
            "{task_id}"
        );
        assert!(record["citations"].is_array(), "{task_id}");
        assert!(record["outcome"].as_str().is_some(), "{task_id}");
        assert!(record["question"].as_str().is_some(), "{task_id}");
        for citation in record["citations"].as_array().expect("citations") {
            assert!(citation["text"].as_str().is_some(), "{task_id}");
            assert!(citation["attribution"].is_object(), "{task_id}");
        }
        let expected = record["expected_outcome"]
            .as_str()
            .expect("expected_outcome");
        assert_eq!(record["outcome"].as_str(), Some(expected), "{task_id}");
    }
    let answered = records
        .iter()
        .filter(|record| record["outcome"] == "answered")
        .count();
    let abstained = records
        .iter()
        .filter(|record| record["outcome"] == "abstained")
        .count();
    assert_eq!((answered, abstained), (25, 5));
}

#[test]
fn example_spoiler_records_contain_no_final_chapter_markers() {
    let output = parse_example_output();
    for record in output["tasks"].as_array().expect("tasks") {
        if record["kind"] != "spoiler" {
            continue;
        }
        let joined = serde_json::to_string(&(&record["evidence"], &record["citations"]))
            .expect("serialize evidence and citations");
        assert!(!joined.contains("final chapter"), "{}", record["task_id"]);
        for marker in record["spoiler_markers"].as_array().expect("markers") {
            let marker = marker.as_str().expect("marker");
            assert!(
                !joined.to_lowercase().contains(&marker.to_lowercase()),
                "{}",
                record["task_id"]
            );
        }
    }
}
