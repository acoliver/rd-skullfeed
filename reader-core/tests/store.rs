use reader_core::{Action, EventKind, Store};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_DB: AtomicUsize = AtomicUsize::new(0);
const SAMPLE_EDITION: &str = include_str!("../../dev-docs/sample-edition.md");

const EDITION: &str = "# Sample edition 15\n\n## 1. First Idea — A. Author (2024)\n\nA concise first summary.\n\n### A deeper example\n\nDetailed first explanation.\n\n## 2. Second Idea — B. Author (2025)\n\nA concise second summary.\n\nMore detail for the second idea.\n\n## 3. Third Idea — C. Author (2023)\n\nA concise third summary.\n\nMore detail for the third idea.\n\n## 4. Fourth Idea — D. Author (2022)\n\nA concise fourth summary.\n\nMore detail for the fourth idea.\n\n## 5. Fifth Idea — E. Author (2021)\n\nA concise fifth summary.\n\nMore detail for the fifth idea.\n\n## 6. Sixth Idea — F. Author (2020)\n\nA concise sixth summary.\n\nMore detail for the sixth idea.\n\n## What connects these six?\n\nConcluding essay.\n";

struct TestDb {
    path: PathBuf,
}

impl TestDb {
    fn new() -> Self {
        let id = NEXT_DB.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("reader-core-{}-{id}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(format!("{}-shm", self.path.display()));
        let _ = std::fs::remove_file(format!("{}-wal", self.path.display()));
    }
}

fn imported_store(db: &TestDb) -> Store {
    let mut store = Store::open(db.path()).expect("open store");
    store.import(EDITION.as_bytes()).expect("import edition");
    store
}

#[test]
fn import_preserves_edition_order_and_card_content() {
    let db = TestDb::new();
    let store = imported_store(&db);
    let entries = store.entries().expect("entries");

    assert_eq!(entries.len(), 6);
    assert_eq!(entries[0].title, "First Idea — A. Author (2024)");
    assert_eq!(entries[0].summary, "A concise first summary.");
    assert!(entries[0].more.contains("### A deeper example"));
    assert!(entries.iter().all(|entry| entry.queued));
    assert!(entries.iter().all(|entry| !entry.saved && !entry.read));
}

#[test]
fn imports_the_real_sample_without_normalizing_its_punctuation_or_content() {
    let db = TestDb::new();
    let mut store = Store::open(db.path()).expect("open store");

    store
        .import(SAMPLE_EDITION.as_bytes())
        .expect("import real sample edition");

    let entries = store.entries().expect("sample entries");
    assert_eq!(entries.len(), 6);
    assert_eq!(entries[0].title, "Cadillac Desert - Marc Reisner (1986)");
    assert_eq!(
        entries[0].summary,
        "If taxpayers cover the dam and growers pay only for delivery, thirsty crops can make perfect sense on a farm ledger while losing money for the region."
    );
    assert!(entries[0].more.contains("### A second ledger"));
    assert_eq!(entries[5].title, "Dropout - Srivastava et al. (2014)");
    assert!(!entries.iter().any(|entry| entry.title.contains("connects")));
    assert_eq!(
        store.export().expect("export sample"),
        SAMPLE_EDITION.as_bytes()
    );
}

#[test]
fn imports_are_idempotent_and_exports_are_the_exact_original_bytes() {
    let db = TestDb::new();
    let mut store = Store::open(db.path()).expect("open store");

    store.import(EDITION.as_bytes()).expect("first import");
    let first_ids = store
        .entries()
        .unwrap()
        .into_iter()
        .map(|entry| entry.id)
        .collect::<Vec<_>>();
    store.import(EDITION.as_bytes()).expect("duplicate import");

    assert_eq!(store.entries().unwrap().len(), 6);
    assert_eq!(
        store
            .entries()
            .unwrap()
            .iter()
            .map(|entry| entry.id.clone())
            .collect::<Vec<_>>(),
        first_ids
    );
    assert_eq!(store.export().unwrap(), EDITION.as_bytes());
    assert_eq!(store.revision_count("sample:15").unwrap(), 1);
}

#[test]
fn actions_update_only_their_documented_fields_and_emit_stable_events() {
    let db = TestDb::new();
    let mut store = imported_store(&db);
    let entries = store.entries().unwrap();
    let first = entries[0].id.clone();
    let second = entries[1].id.clone();

    store.apply(&first, Action::Save).unwrap();
    store.apply(&first, Action::Read).unwrap();
    store.apply(&second, Action::Skip).unwrap();
    store.apply(&first, Action::More).unwrap();

    let entries = store.entries().unwrap();
    assert!(entries[0].saved);
    assert!(entries[0].read);
    assert!(!entries[0].queued);
    assert!(!entries[1].queued);
    assert!(!entries[1].saved && !entries[1].read);

    let events = store.events().unwrap();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0].id, "event-00000000000000000001");
    assert_eq!(events[0].kind, EventKind::Action(Action::Save));
    assert_eq!(events[1].id, "event-00000000000000000002");
}

#[test]
fn targeted_undo_preserves_later_unrelated_events() {
    let db = TestDb::new();
    let mut store = imported_store(&db);
    let entries = store.entries().unwrap();
    let first = entries[0].id.clone();
    let second = entries[1].id.clone();

    store.apply(&first, Action::Save).unwrap();
    let save_id = store.events().unwrap()[0].id.clone();
    store.apply(&second, Action::Skip).unwrap();
    store.undo_event(&save_id).unwrap();

    let entries = store.entries().unwrap();
    assert!(!entries[0].saved);
    assert!(entries[0].queued);
    assert!(!entries[1].queued);
    let events = store.events().unwrap();
    assert_eq!(
        events[2].kind,
        EventKind::Undo {
            target_event_id: save_id
        }
    );
}

#[test]
fn revision_import_keeps_prior_bytes_and_preserves_occurrence_identity() {
    let db = TestDb::new();
    let mut store = imported_store(&db);
    let first_id = store.entries().unwrap()[0].id.clone();
    store.apply(&first_id, Action::Save).unwrap();
    let revised = EDITION.replace("A concise first summary.", "A revised first summary.");

    store.import(revised.as_bytes()).expect("import revision");

    assert_eq!(store.revision_count("sample:15").unwrap(), 2);
    let current = store.entries().unwrap();
    assert_eq!(current[0].id, first_id);
    assert_eq!(current[0].summary, "A revised first summary.");
    assert!(current[0].saved);
    assert_eq!(
        store.export_revision("sample:15", 1).unwrap(),
        EDITION.as_bytes()
    );
    assert_eq!(
        store.export_revision("sample:15", 2).unwrap(),
        revised.as_bytes()
    );
    assert_eq!(
        store.export_edition("sample:15").unwrap(),
        revised.as_bytes()
    );
    assert_eq!(store.export().unwrap(), revised.as_bytes());
    assert_eq!(store.events().unwrap()[0].revision, 1);
}

#[test]
fn invalid_reimport_does_not_replace_the_last_good_revision() {
    let db = TestDb::new();
    let mut store = imported_store(&db);
    let malformed = EDITION.replace("## 3. Third Idea", "## 7. Third Idea");

    assert!(store.import(malformed.as_bytes()).is_err());
    assert_eq!(store.export().unwrap(), EDITION.as_bytes());
    assert_eq!(store.revision_count("sample:15").unwrap(), 1);
    assert_eq!(store.entries().unwrap().len(), 6);
}

#[test]
fn undo_targets_the_latest_not_yet_undone_action() {
    let db = TestDb::new();
    let mut store = imported_store(&db);
    let first = store.entries().unwrap()[0].id.clone();

    store.apply(&first, Action::Save).unwrap();
    store.apply(&first, Action::Read).unwrap();
    store.undo().unwrap();

    let entry = &store.entries().unwrap()[0];
    assert!(entry.saved);
    assert!(!entry.read);
}

#[test]
fn targeted_undo_reverts_only_its_action_and_preserves_later_actions_on_the_entry() {
    let db = TestDb::new();
    let mut store = imported_store(&db);
    let id = store.entries().unwrap()[0].id.clone();

    store.apply(&id, Action::Save).unwrap();
    let save_id = store.events().unwrap()[0].id.clone();
    store.apply(&id, Action::Read).unwrap();
    store.undo_event(&save_id).unwrap();

    let entry = &store.entries().unwrap()[0];
    assert!(!entry.saved);
    assert!(entry.read);
    assert_eq!(store.events().unwrap().len(), 3);
}

#[test]
fn undo_reports_when_no_undoable_action_remains() {
    let db = TestDb::new();
    let mut store = imported_store(&db);

    assert!(matches!(
        store.undo(),
        Err(reader_core::StoreError::NothingToUndo)
    ));

    let id = store.entries().unwrap()[0].id.clone();
    store.apply(&id, Action::Skip).unwrap();
    store.undo().unwrap();
    assert!(matches!(
        store.undo(),
        Err(reader_core::StoreError::NothingToUndo)
    ));
}

#[test]
fn seventh_numbered_work_is_not_lost_and_the_conclusion_is_not_an_entry() {
    let db = TestDb::new();
    let mut store = Store::open(db.path()).unwrap();
    let extended = EDITION.replace(
        "## What connects these six?",
        "## 7. Seventh Idea — G. Author (2019)\n\nA seventh summary.\n\nSeventh detail.\n\n## What connects these six?",
    );

    store.import(extended.as_bytes()).unwrap();

    let entries = store.entries().unwrap();
    assert_eq!(entries.len(), 7);
    assert_eq!(entries[6].title, "Seventh Idea — G. Author (2019)");
    assert!(!entries.iter().any(|entry| entry.title.contains("connects")));
}

#[test]
fn code_fences_are_not_parsed_as_work_headings_or_active_html() {
    let db = TestDb::new();
    let mut store = Store::open(db.path()).unwrap();
    let with_code = EDITION.replace(
        "More detail for the second idea.",
        "More detail for the second idea.\n\n```html\n## 7. Not an entry\n<script>not active in a code sample</script>\n```",
    );

    store.import(with_code.as_bytes()).unwrap();

    assert_eq!(store.entries().unwrap().len(), 6);
}

#[test]
fn unsafe_markup_and_link_schemes_are_rejected_without_changing_the_store() {
    let db = TestDb::new();
    let mut store = imported_store(&db);
    let unsafe_link = EDITION.replace(
        "A concise first summary.",
        "An unsafe [link](javascript:alert(1)).",
    );
    let active_html = EDITION.replace("A concise first summary.", "<script>alert(1)</script>");
    let unsafe_html_link = EDITION.replace(
        "A concise first summary.",
        r#"<a href="javascript:alert(1)">unsafe</a>"#,
    );

    assert!(store.import(unsafe_link.as_bytes()).is_err());
    assert!(store.import(active_html.as_bytes()).is_err());
    assert!(store.import(unsafe_html_link.as_bytes()).is_err());
    assert_eq!(store.export().unwrap(), EDITION.as_bytes());
    assert_eq!(store.revision_count("sample:15").unwrap(), 1);
}

#[test]
fn open_and_reader_bookmark_toggles_keep_queue_and_progress_independent() {
    let db = TestDb::new();
    let mut store = imported_store(&db);
    let id = store.entries().unwrap()[0].id.clone();

    store.apply(&id, Action::Open).unwrap();
    assert!(store.entries().unwrap()[0].queued);
    store.apply(&id, Action::Save).unwrap();
    store.apply(&id, Action::Read).unwrap();
    store.apply(&id, Action::Unsave).unwrap();
    store.apply(&id, Action::Unread).unwrap();

    let entry = &store.entries().unwrap()[0];
    assert!(!entry.saved);
    assert!(!entry.read);
    assert!(!entry.queued);
}

#[test]
fn event_log_and_projection_survive_reopening_the_database() {
    let db = TestDb::new();
    let (expected_events, entry_id) = {
        let mut store = imported_store(&db);
        let entry_id = store.entries().unwrap()[0].id.clone();
        store.apply(&entry_id, Action::Save).unwrap();
        store.apply(&entry_id, Action::Read).unwrap();
        (store.events().unwrap(), entry_id)
    };

    let reopened = Store::open(db.path()).unwrap();
    assert_eq!(reopened.events().unwrap(), expected_events);
    let entry = reopened
        .entries()
        .unwrap()
        .into_iter()
        .find(|entry| entry.id == entry_id)
        .unwrap();
    assert!(entry.saved);
    assert!(entry.read);
    assert!(!entry.queued);
}

#[test]
fn reordered_work_headings_keep_occurrence_ids_and_follow_edition_ordinals() {
    let db = TestDb::new();
    let mut store = imported_store(&db);
    let initial = store.entries().unwrap();
    let reordered = EDITION
        .replace("## 1. First Idea", "## 2. First Idea")
        .replace("## 2. Second Idea", "## 1. Second Idea");

    store.import(reordered.as_bytes()).unwrap();

    let updated = store.entries().unwrap();
    assert_eq!(updated.len(), 6);
    assert_eq!(updated[0].title, "Second Idea — B. Author (2025)");
    assert_eq!(updated[0].id, initial[1].id);
    assert_eq!(updated[1].title, "First Idea — A. Author (2024)");
    assert_eq!(updated[1].id, initial[0].id);
}

#[test]
fn reimporting_an_older_revision_does_not_roll_back_current_content() {
    let db = TestDb::new();
    let mut store = imported_store(&db);
    let revised = EDITION.replace("A concise first summary.", "A revised first summary.");
    store.import(revised.as_bytes()).unwrap();

    store.import(EDITION.as_bytes()).unwrap();

    assert_eq!(store.revision_count("sample:15").unwrap(), 2);
    assert_eq!(store.export().unwrap(), revised.as_bytes());
    assert_eq!(
        store.entries().unwrap()[0].summary,
        "A revised first summary."
    );
}

#[test]
fn editions_are_returned_in_series_and_number_order_not_import_order() {
    let db = TestDb::new();
    let mut store = Store::open(db.path()).unwrap();
    let edition_16 = EDITION.replace("Sample edition 15", "Sample edition 16");
    store.import(edition_16.as_bytes()).unwrap();
    store.import(EDITION.as_bytes()).unwrap();

    let entries = store.entries().unwrap();
    assert_eq!(entries.len(), 12);
    assert!(entries[0].id.starts_with("sample:15/"));
    assert!(entries[6].id.starts_with("sample:16/"));
}
