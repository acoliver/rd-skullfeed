use reader_core::{ResearchJobStatus, Store, StoreError};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

static NEXT_DB: AtomicUsize = AtomicUsize::new(0);
const EDITION: &str = include_str!("../../dev-docs/sample-edition.md");

struct TestDb(PathBuf);

impl TestDb {
    fn new() -> Self {
        let id = NEXT_DB.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "reader-core-jobs-{}-{id}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(format!("{}-shm", self.0.display()));
        let _ = std::fs::remove_file(format!("{}-wal", self.0.display()));
    }
}

fn imported_store(db: &TestDb) -> (Store, String) {
    let mut store = Store::open(db.path()).expect("open store");
    store.import(EDITION.as_bytes()).expect("import edition");
    let entry_id = store.entries().expect("read entries")[0].id.clone();
    (store, entry_id)
}

#[test]
fn schema_v4_upgrade_preserves_store_and_installs_job_storage() {
    let db = TestDb::new();
    let (mut store, entry_id) = imported_store(&db);
    store
        .apply(&entry_id, reader_core::Action::Save)
        .expect("save entry");
    drop(store);

    let legacy = Connection::open(db.path()).expect("open v4 database");
    legacy
        .execute_batch("DROP TABLE research_jobs; PRAGMA user_version = 4;")
        .expect("restore v4 schema");
    drop(legacy);

    let mut migrated = Store::open(db.path()).expect("upgrade v4 store");
    assert!(migrated.entries().unwrap()[0].saved);
    migrated
        .enqueue_research_job("job-1", "summarize", &entry_id, 1, 2)
        .expect("enqueue after upgrade");
    assert_eq!(
        migrated.research_job("job-1").unwrap().status,
        ResearchJobStatus::Queued
    );
    let version: i64 = Connection::open(db.path())
        .unwrap()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 5);
}

#[test]
fn checkpoints_resume_after_restart_and_retry_budget_is_enforced() {
    let db = TestDb::new();
    let (mut store, entry_id) = imported_store(&db);
    store
        .enqueue_research_job("job-1", "summarize", &entry_id, 1, 3)
        .expect("enqueue job");
    let first = store
        .dispatch_research_job("worker-a", 100, 10)
        .unwrap()
        .expect("dispatch first attempt");
    assert_eq!(first.task, "summarize");
    assert_eq!(first.content_id, entry_id);
    assert_eq!(first.owner.as_deref(), Some("worker-a"));
    assert_eq!(first.attempt, 1);
    assert_eq!(first.deadline, Some(110));
    store.validate_research_lease(&first, 101).unwrap();
    assert_eq!(store.research_job("job-1").unwrap(), first);
    store
        .checkpoint_research_job("job-1", "worker-a", 1, "section:3", 105)
        .expect("persist checkpoint");
    drop(store);

    let mut store = Store::open(db.path()).expect("reopen store");
    let resumed = store
        .dispatch_research_job("worker-b", 110, 10)
        .unwrap()
        .expect("recover expired job");
    assert_eq!(resumed.attempt, 2);
    assert!(matches!(
        store.cancel_research_attempt(&first, 111),
        Err(StoreError::StaleResearchAttempt(_))
    ));
    assert_eq!(store.research_job("job-1").unwrap(), resumed);
    assert_eq!(resumed.cursor.as_deref(), Some("section:3"));
    assert!(matches!(
        store.checkpoint_research_job("job-1", "worker-a", 1, "stale", 111),
        Err(StoreError::StaleResearchAttempt(_))
    ));

    store
        .retry_research_job("job-1", "worker-b", 2, 111)
        .expect("requeue second attempt");
    let final_attempt = store
        .dispatch_research_job("worker-c", 112, 10)
        .unwrap()
        .expect("dispatch final allowed attempt");
    assert_eq!(final_attempt.attempt, 3);
    store
        .retry_research_job("job-1", "worker-c", 3, 113)
        .expect("exhaust retry budget");
    assert_eq!(
        store.research_job("job-1").unwrap().status,
        ResearchJobStatus::Exhausted
    );
    assert!(store
        .dispatch_research_job("worker-d", 200, 10)
        .unwrap()
        .is_none());
}

#[test]
fn stale_revision_attempts_are_rejected_and_completion_is_idempotent() {
    let db = TestDb::new();
    let (mut store, entry_id) = imported_store(&db);
    store
        .enqueue_research_job("job-1", "summarize", &entry_id, 1, 2)
        .expect("enqueue job");
    let attempt = store
        .dispatch_research_job("worker-a", 100, 60)
        .unwrap()
        .unwrap();

    let hash = store
        .complete_research_job("job-1", "worker-a", attempt.attempt, b"draft", 101)
        .expect("complete job");
    assert_eq!(
        store.research_job("job-1").unwrap().output_hash.as_deref(),
        Some(hash.as_str())
    );
    drop(store);

    let mut store = Store::open(db.path()).expect("reopen completed job");
    assert_eq!(
        store
            .complete_research_job("job-1", "worker-a", attempt.attempt, b"draft", 102)
            .expect("repeat completion after restart"),
        hash
    );
    assert!(matches!(
        store.complete_research_job("job-1", "worker-a", attempt.attempt, b"different", 102),
        Err(StoreError::ResearchJobCompletionConflict(_))
    ));

    let mut revised = EDITION.to_owned();
    revised = revised.replacen("taxpayers cover the dam", "taxpayers finance the dam", 1);
    store
        .import(revised.as_bytes())
        .expect("import revised content");
    store
        .enqueue_research_job("job-2", "summarize", &entry_id, 1, 2)
        .expect_err("do not enqueue against a stale revision");
}

#[test]
fn revision_changes_during_a_running_job_reject_checkpoints_and_completion() {
    let db = TestDb::new();
    let (mut store, entry_id) = imported_store(&db);
    store
        .enqueue_research_job("job-1", "summarize", &entry_id, 1, 2)
        .unwrap();
    let attempt = store
        .dispatch_research_job("worker-a", 100, 60)
        .unwrap()
        .unwrap();
    let revised = EDITION.replacen("taxpayers cover the dam", "taxpayers finance the dam", 1);
    store.import(revised.as_bytes()).expect("revise edition");

    assert!(matches!(
        store.checkpoint_research_job("job-1", "worker-a", 1, "section:4", 101),
        Err(StoreError::RevisedResearchContent(_))
    ));
    assert!(matches!(
        store.complete_research_job("job-1", "worker-a", attempt.attempt, b"stale", 101),
        Err(StoreError::RevisedResearchContent(_))
    ));
    assert!(store
        .dispatch_research_job("worker-b", 102, 60)
        .unwrap()
        .is_none());
    assert_eq!(
        store.research_job("job-1").unwrap().status,
        ResearchJobStatus::Stale
    );
}

#[test]
fn cancellation_is_durable_and_prevents_late_completion() {
    let db = TestDb::new();
    let (mut store, entry_id) = imported_store(&db);
    store
        .enqueue_research_job("job-1", "summarize", &entry_id, 1, 2)
        .unwrap();
    let attempt = store
        .dispatch_research_job("worker-a", 100, 60)
        .unwrap()
        .unwrap();
    store.cancel_research_job("job-1").expect("cancel job");
    store
        .cancel_research_job("job-1")
        .expect("repeat cancellation");
    drop(store);

    let mut reopened = Store::open(db.path()).expect("reopen store");
    assert_eq!(
        reopened.research_job("job-1").unwrap().status,
        ResearchJobStatus::Cancelled
    );
    assert!(matches!(
        reopened.complete_research_job("job-1", "worker-a", attempt.attempt, b"late", 101),
        Err(StoreError::StaleResearchAttempt(_))
    ));
}

#[test]
fn concurrent_dispatchers_cannot_claim_the_same_attempt() {
    let db = TestDb::new();
    let (mut store, entry_id) = imported_store(&db);
    store
        .enqueue_research_job("job-1", "summarize", &entry_id, 1, 2)
        .unwrap();
    drop(store);

    let barrier = Arc::new(Barrier::new(2));
    let workers = ["worker-a", "worker-b"].map(|owner| {
        let path = db.path().to_owned();
        let barrier = Arc::clone(&barrier);
        std::thread::spawn(move || {
            let mut store = Store::open(&path).expect("open concurrent store");
            barrier.wait();
            store
                .dispatch_research_job(owner, 100, 60)
                .expect("dispatch job")
        })
    });
    let claims = workers
        .into_iter()
        .filter_map(|worker| worker.join().expect("dispatcher thread"))
        .count();
    assert_eq!(claims, 1);
}

#[test]
fn scoped_dispatch_claims_only_the_named_job() {
    let db = TestDb::new();
    let (mut store, entry_id) = imported_store(&db);
    assert_eq!(store.entry_revision(&entry_id).unwrap(), 1);
    store
        .enqueue_research_job("unrelated", "summarize", &entry_id, 1, 2)
        .unwrap();
    store
        .enqueue_research_job("requested", "summarize", &entry_id, 1, 2)
        .unwrap();

    let claimed = store
        .dispatch_research_job_by_id("requested", "worker", 100, 60)
        .unwrap()
        .expect("requested job is eligible");
    assert_eq!(claimed.id, "requested");
    assert_eq!(claimed.status, ResearchJobStatus::Running);
    assert_eq!(
        store.research_job("unrelated").unwrap().status,
        ResearchJobStatus::Queued
    );
    assert!(store
        .dispatch_research_job_by_id("missing", "worker", 100, 60)
        .unwrap()
        .is_none());
}
