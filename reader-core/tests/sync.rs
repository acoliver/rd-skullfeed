use reader_core::{
    Action, PendingSyncEvent, ReadingPosition, ReadingPositionLookup, Store, StoreError, SyncBatch,
    SyncError, SyncEvent, SyncEventKind, SyncLimits, SyncReadSource, SyncRequest, SyncResponse,
    SyncRunError, SyncState, SyncTransport,
};
use rusqlite::Connection;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};

static NEXT_DB: AtomicUsize = AtomicUsize::new(0);
const EDITION: &str = include_str!("../../dev-docs/sample-edition.md");

struct TestDb(PathBuf);

impl TestDb {
    fn new() -> Self {
        let id = NEXT_DB.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "reader-core-sync-{}-{id}.sqlite",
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

fn event(id: &str, entry_id: &str, parents: &[&str], action: Action) -> SyncEvent {
    SyncEvent {
        id: id.to_owned(),
        entry_id: entry_id.to_owned(),
        revision: 1,
        causal_parents: parents.iter().map(|parent| (*parent).to_owned()).collect(),
        kind: SyncEventKind::Action(action),
    }
}

fn read_event(
    id: &str,
    entry_id: &str,
    parents: &[&str],
    read: bool,
    source: SyncReadSource,
) -> SyncEvent {
    SyncEvent {
        id: id.to_owned(),
        entry_id: entry_id.to_owned(),
        revision: 1,
        causal_parents: parents.iter().map(|parent| (*parent).to_owned()).collect(),
        kind: SyncEventKind::ReadState { read, source },
    }
}

fn undo_event(id: &str, entry_id: &str, parents: &[&str], target: &str) -> SyncEvent {
    SyncEvent {
        id: id.to_owned(),
        entry_id: entry_id.to_owned(),
        revision: 1,
        causal_parents: parents.iter().map(|parent| (*parent).to_owned()).collect(),
        kind: SyncEventKind::Undo {
            target_event_id: target.to_owned(),
        },
    }
}

fn batch(from_cursor: u64, next_cursor: u64, events: Vec<SyncEvent>) -> SyncBatch {
    SyncBatch {
        from_cursor,
        next_cursor,
        events,
    }
}

#[test]
fn reordered_and_duplicate_events_produce_the_same_projection() {
    let save = event("phone-save", "entry-1", &[], Action::Save);
    let unsave = event("desktop-unsave", "entry-1", &[], Action::Unsave);
    let skip = event("tablet-skip", "entry-1", &[], Action::Skip);
    let auto_read = read_event("auto-read", "entry-1", &[], true, SyncReadSource::Automatic);
    let manual_unread = read_event(
        "manual-unread",
        "entry-1",
        &[],
        false,
        SyncReadSource::Manual,
    );
    let events = vec![
        save.clone(),
        unsave.clone(),
        skip.clone(),
        auto_read.clone(),
        manual_unread.clone(),
    ];
    let reversed_with_duplicates = vec![
        manual_unread,
        skip.clone(),
        auto_read,
        unsave.clone(),
        save.clone(),
        skip,
        save,
        unsave,
    ];

    let forward = SyncState::default()
        .reconcile_batch(&batch(0, 7, events))
        .expect("merge forward batch");
    let reversed = SyncState::default()
        .reconcile_batch(&batch(0, 7, reversed_with_duplicates))
        .expect("merge reordered duplicate batch");

    assert_eq!(forward, reversed);
    assert!(forward.projection("entry-1").saved);
    assert!(!forward.projection("entry-1").read);
    assert!(!forward.projection("entry-1").queued);
    assert_eq!(forward.events().count(), 5);
}

#[test]
fn causally_later_unsave_wins_over_an_earlier_save() {
    let state = SyncState::default()
        .reconcile_batch(&batch(
            0,
            2,
            vec![
                event("unsave", "entry-1", &["save"], Action::Unsave),
                event("save", "entry-1", &[], Action::Save),
            ],
        ))
        .expect("merge causally ordered actions");

    assert!(!state.projection("entry-1").saved);
}

#[test]
fn skip_never_unsaves_and_targeted_undo_preserves_other_actions() {
    let state = SyncState::default()
        .reconcile_batch(&batch(
            0,
            4,
            vec![
                event("save", "entry-1", &[], Action::Save),
                event("skip", "entry-1", &[], Action::Skip),
                event("read", "entry-1", &[], Action::Read),
                undo_event("undo-save", "entry-1", &["save"], "save"),
            ],
        ))
        .expect("merge actions and targeted undo");

    let projection = state.projection("entry-1");
    assert!(!projection.saved);
    assert!(projection.read);
    assert!(!projection.queued);
    assert_eq!(state.events().count(), 4);
}

#[test]
fn manual_read_override_wins_over_later_automatic_inference() {
    let state = SyncState::default()
        .reconcile_batch(&batch(
            0,
            2,
            vec![
                read_event(
                    "manual-unread",
                    "entry-1",
                    &[],
                    false,
                    SyncReadSource::Manual,
                ),
                read_event(
                    "auto-read",
                    "entry-1",
                    &["manual-unread"],
                    true,
                    SyncReadSource::Automatic,
                ),
            ],
        ))
        .expect("merge read state events");

    assert!(!state.projection("entry-1").read);
}

#[test]
fn invalid_batch_does_not_advance_cursor_or_partially_apply_events() {
    let initial = SyncState::default()
        .reconcile_batch(&batch(
            0,
            4,
            vec![event("existing", "entry-1", &[], Action::Save)],
        ))
        .expect("apply initial batch");
    let invalid = batch(
        4,
        5,
        vec![event(
            "missing-cause",
            "entry-1",
            &["not-present"],
            Action::Unsave,
        )],
    );

    assert!(initial.reconcile_batch(&invalid).is_err());
    assert_eq!(initial.cursor(), 4);
    assert!(initial.projection("entry-1").saved);
    assert_eq!(initial.events().count(), 1);
}

#[test]
fn replay_after_a_lost_acknowledgment_is_idempotent() {
    let lost_ack_batch = batch(
        0,
        3,
        vec![
            event("phone-save", "entry-1", &[], Action::Save),
            event("desktop-skip", "entry-2", &[], Action::Skip),
        ],
    );
    let first = SyncState::default()
        .reconcile_batch(&lost_ack_batch)
        .expect("first delivery");
    let replayed = first
        .reconcile_batch(&lost_ack_batch)
        .expect("replay after lost acknowledgment");

    assert_eq!(first, replayed);
    assert_eq!(replayed.cursor(), 3);
    assert_eq!(replayed.events().count(), 2);
    assert!(replayed.projection("entry-1").saved);
    assert!(!replayed.projection("entry-2").queued);
}

#[test]
fn reusing_an_event_id_with_different_content_is_a_conflict() {
    let initial = SyncState::default()
        .reconcile_batch(&batch(
            0,
            1,
            vec![event("same-id", "entry-1", &[], Action::Save)],
        ))
        .expect("apply original event");

    assert!(initial
        .reconcile_batch(&batch(
            1,
            2,
            vec![event("same-id", "entry-1", &[], Action::Unsave)],
        ))
        .is_err());
    assert_eq!(initial.cursor(), 1);
    assert!(initial.projection("entry-1").saved);
}

#[test]
fn long_reversed_history_resolves_transitive_writes_without_recursion() {
    let mut changes = vec![event("0", "one", &[], Action::Save)];
    for n in 1..=5000 {
        let action = if n == 5000 {
            Action::Unsave
        } else {
            Action::Open
        };
        changes.push(event(
            &n.to_string(),
            "one",
            &[&(n - 1).to_string()],
            action,
        ));
    }
    changes.reverse();
    let state = SyncState::default()
        .reconcile_batch(&batch(0, 5001, changes))
        .unwrap();
    assert!(!state.projection("one").saved);
}

#[test]
fn store_persists_normalized_sync_history_and_replays_after_reopening() {
    let db = TestDb::new();
    let batch = batch(
        0,
        12,
        vec![
            event("child", "entry-1", &["root-z", "root-a"], Action::Read),
            undo_event("undo-root", "entry-1", &["root-z"], "root-z"),
            read_event(
                "manual-read-state",
                "entry-1",
                &["root-a"],
                false,
                SyncReadSource::Manual,
            ),
            event("root-z", "entry-1", &[], Action::Save),
            event("root-a", "entry-1", &[], Action::Open),
        ],
    );

    let expected = {
        let mut store = Store::open(db.path()).expect("open store");
        store
            .reconcile_sync_batch(&batch)
            .expect("persist sync batch")
    };

    let mut reopened = Store::open(db.path()).expect("reopen store");
    let restored = reopened.sync_state().expect("load sync state");
    assert_eq!(restored, expected);
    assert_eq!(restored.cursor(), 12);
    assert_eq!(
        restored
            .events()
            .find(|event| event.id == "child")
            .unwrap()
            .causal_parents,
        vec!["root-a", "root-z"]
    );

    assert_eq!(
        reopened
            .reconcile_sync_batch(&batch)
            .expect("replay acknowledged batch"),
        restored
    );
    drop(reopened);
    assert_eq!(
        Store::open(db.path())
            .unwrap()
            .sync_state()
            .expect("reload replayed state"),
        restored
    );
}

#[test]
fn store_rejects_conflicting_event_ids_without_advancing_the_cursor() {
    let db = TestDb::new();
    let mut store = Store::open(db.path()).expect("open store");
    store
        .reconcile_sync_batch(&batch(
            0,
            1,
            vec![event("same-id", "entry-1", &[], Action::Save)],
        ))
        .expect("persist original event");

    let conflict = store.reconcile_sync_batch(&batch(
        1,
        2,
        vec![event("same-id", "entry-1", &[], Action::Unsave)],
    ));

    assert!(matches!(
        conflict,
        Err(StoreError::Sync(SyncError::ConflictingEventId { event_id })) if event_id == "same-id"
    ));
    let state = store.sync_state().expect("read unchanged state");
    assert_eq!(state.cursor(), 1);
    assert_eq!(state.events().count(), 1);
    assert!(state.projection("entry-1").saved);
}

#[test]
fn store_rolls_back_new_events_when_cursor_update_fails() {
    let db = TestDb::new();
    let mut store = Store::open(db.path()).expect("open store");
    let connection = Connection::open(db.path()).expect("open trigger connection");
    connection
        .execute_batch(
            "CREATE TRIGGER fail_sync_cursor_update
             BEFORE UPDATE OF cursor ON sync_metadata
             BEGIN
                SELECT RAISE(ABORT, 'injected cursor failure');
             END;",
        )
        .expect("install failure trigger");

    assert!(store
        .reconcile_sync_batch(&batch(
            0,
            2,
            vec![event("not-committed", "entry-1", &[], Action::Save)],
        ))
        .is_err());
    let unchanged = store.sync_state().expect("load rolled-back state");
    assert_eq!(unchanged.cursor(), 0);
    assert_eq!(unchanged.events().count(), 0);

    connection
        .execute_batch("DROP TRIGGER fail_sync_cursor_update;")
        .expect("remove failure trigger");
    store
        .reconcile_sync_batch(&batch(
            0,
            2,
            vec![event("not-committed", "entry-1", &[], Action::Save)],
        ))
        .expect("persist batch after rollback");
    assert_eq!(store.sync_state().unwrap().cursor(), 2);
}

#[test]
fn schema_v1_and_v2_migrations_preserve_existing_store_data() {
    for version in [1, 2] {
        let db = TestDb::new();
        let (entry_id, events, position) = {
            let mut store = Store::open(db.path()).expect("create current store");
            store.import(EDITION.as_bytes()).expect("import edition");
            let entry_id = store.entries().unwrap()[0].id.clone();
            store.apply(&entry_id, Action::Save).unwrap();
            let events = store.events().unwrap();
            let position = ReadingPosition {
                occurrence_id: entry_id.clone(),
                revision: 1,
                section_id: "section-1".to_owned(),
                block_id: "block-1".to_owned(),
                utf8_offset: 7,
            };
            store.save_reading_position(&position).unwrap();
            (entry_id, events, position)
        };

        let legacy = Connection::open(db.path()).expect("open legacy database");
        legacy
            .execute_batch(
                "DROP TABLE research_jobs;
                 DROP TABLE local_sync_outbox;
                 ALTER TABLE sync_metadata DROP COLUMN device_id;
                 DROP TABLE sync_event_parents;
                 DROP TABLE sync_events;
                 DROP TABLE sync_metadata;",
            )
            .expect("remove sync schema before migration");
        if version == 1 {
            legacy
                .execute_batch("DROP TABLE reading_positions;")
                .expect("remove v2 table for v1 fixture");
        }
        legacy
            .pragma_update(None, "user_version", version)
            .expect("set legacy schema version");
        drop(legacy);

        let migrated = Store::open(db.path()).expect("migrate legacy store");
        assert_eq!(migrated.events().unwrap(), events);
        let entry = migrated
            .entries()
            .unwrap()
            .into_iter()
            .find(|entry| entry.id == entry_id)
            .unwrap();
        assert!(entry.saved);
        let sync_state = migrated.sync_state().unwrap();
        assert_eq!(sync_state.cursor(), 0);
        assert_eq!(sync_state.events().count(), events.len());
        let pending = migrated.pending_sync_events().unwrap();
        assert_eq!(pending.len(), events.len());
        assert_eq!(pending[0].event.kind, SyncEventKind::Action(Action::Save));
        if version == 2 {
            assert_eq!(
                migrated.reading_position(&entry_id, 1).unwrap(),
                Some(ReadingPositionLookup::Current(position))
            );
        } else {
            assert_eq!(migrated.reading_position(&entry_id, 1).unwrap(), None);
        }
    }
}

#[test]
fn local_actions_are_durable_ordered_and_acknowledged_by_wire_id() {
    let db = TestDb::new();
    let (local_event_id, first_pending) = {
        let mut store = Store::open(db.path()).expect("open store");
        store.import(EDITION.as_bytes()).expect("import edition");
        let entry_id = store.entries().unwrap()[0].id.clone();
        store.apply(&entry_id, Action::Save).expect("save entry");
        let local_event_id = store.events().unwrap()[0].id.clone();
        let first_pending = store.pending_sync_events().expect("read outbox");
        (local_event_id, first_pending)
    };

    assert_eq!(first_pending.len(), 1);
    let first = &first_pending[0];
    assert_ne!(first.event.id, local_event_id);
    assert_eq!(first.sequence, 1);
    assert_eq!(first.base_cursor, 0);
    assert_eq!(first.event.kind, SyncEventKind::Action(Action::Save));
    assert_eq!(first.device_id.len(), 36);

    let mut reopened = Store::open(db.path()).expect("reopen store");
    assert_eq!(reopened.pending_sync_events().unwrap(), first_pending);
    let inbound = event("remote-event", "remote-entry", &[], Action::Skip);
    reopened
        .reconcile_sync_batch(&batch(0, 8, vec![inbound]))
        .expect("apply inbound event");
    assert_eq!(reopened.pending_sync_events().unwrap(), first_pending);

    let entry_id = reopened.entries().unwrap()[0].id.clone();
    reopened.apply(&entry_id, Action::Read).expect("read entry");
    let pending = reopened.pending_sync_events().unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[1].sequence, 2);
    assert_eq!(pending[1].base_cursor, 8);
    assert!(pending[1].event.causal_parents.contains(&first.event.id));
    assert!(pending[1]
        .event
        .causal_parents
        .contains(&"remote-event".to_owned()));

    reopened
        .acknowledge_sync_event(&first.event.id)
        .expect("ack first event");
    reopened
        .acknowledge_sync_event(&first.event.id)
        .expect("repeat acknowledgment");
    assert_eq!(
        reopened
            .pending_sync_events()
            .unwrap()
            .iter()
            .map(|pending| pending.event.id.as_str())
            .collect::<Vec<_>>(),
        vec![pending[1].event.id.as_str()]
    );
    assert_eq!(reopened.events().unwrap()[0].id, local_event_id);
    assert!(reopened.entries().unwrap()[0].saved);
    drop(reopened);

    let mut reopened = Store::open(db.path()).expect("reopen after acknowledgment");
    assert_eq!(reopened.pending_sync_events().unwrap().len(), 1);
    reopened
        .acknowledge_sync_event(&first.event.id)
        .expect("repeat persisted acknowledgment");
    assert_eq!(reopened.pending_sync_events().unwrap().len(), 1);
}

#[test]
fn local_undo_is_mapped_to_wire_ids_and_is_atomic_with_sync_history() {
    let db = TestDb::new();
    let mut store = Store::open(db.path()).expect("open store");
    store.import(EDITION.as_bytes()).expect("import edition");
    let entry_id = store.entries().unwrap()[0].id.clone();
    store.apply(&entry_id, Action::Save).expect("save entry");
    let save = store.pending_sync_events().unwrap()[0].clone();
    store.undo().expect("undo save");

    let pending = store.pending_sync_events().unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(
        pending[1].event.kind,
        SyncEventKind::Undo {
            target_event_id: save.event.id.clone()
        }
    );
    assert!(pending[1].event.causal_parents.contains(&save.event.id));
    assert!(!store.entries().unwrap()[0].saved);
}

#[test]
fn local_event_and_outbox_roll_back_together_and_survive_restart() {
    let db = TestDb::new();
    let mut store = Store::open(db.path()).expect("open store");
    store.import(EDITION.as_bytes()).expect("import edition");
    let entry_id = store.entries().unwrap()[0].id.clone();
    let connection = Connection::open(db.path()).expect("open trigger connection");
    connection
        .execute_batch(
            "CREATE TRIGGER fail_outbox_insert
             BEFORE INSERT ON local_sync_outbox
             BEGIN
                SELECT RAISE(ABORT, 'injected outbox failure');
             END;",
        )
        .expect("install outbox failure trigger");

    assert!(store.apply(&entry_id, Action::Save).is_err());
    assert_eq!(store.events().unwrap().len(), 0);
    assert_eq!(store.pending_sync_events().unwrap().len(), 0);
    assert_eq!(store.sync_state().unwrap().events().count(), 0);

    connection
        .execute_batch("DROP TRIGGER fail_outbox_insert;")
        .expect("remove failure trigger");
    store
        .apply(&entry_id, Action::Save)
        .expect("save after rollback");
    let pending = store.pending_sync_events().unwrap();
    drop(store);

    let reopened = Store::open(db.path()).expect("reopen store");
    assert_eq!(reopened.pending_sync_events().unwrap(), pending);
    assert_eq!(reopened.events().unwrap().len(), 1);
    assert!(reopened.entries().unwrap()[0].saved);
}

#[test]
fn concurrent_store_actions_receive_unique_sequences_and_causal_order() {
    let db = TestDb::new();
    let mut store = Store::open(db.path()).expect("open store");
    store.import(EDITION.as_bytes()).expect("import edition");
    let entry_id = store.entries().unwrap()[0].id.clone();
    drop(store);

    let barrier = Arc::new(Barrier::new(2));
    let workers = (0..2)
        .map(|_| {
            let barrier = Arc::clone(&barrier);
            let path = db.path().to_owned();
            let entry_id = entry_id.clone();
            std::thread::spawn(move || {
                let mut store = Store::open(&path).expect("open concurrent store");
                barrier.wait();
                store.apply(&entry_id, Action::Open).expect("record action");
            })
        })
        .collect::<Vec<_>>();
    for worker in workers {
        worker.join().expect("concurrent action thread");
    }

    let store = Store::open(db.path()).expect("reopen concurrent store");
    let pending = store.pending_sync_events().unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].sequence, 1);
    assert_eq!(pending[1].sequence, 2);
    assert_ne!(pending[0].event.id, pending[1].event.id);
    assert!(pending[1]
        .event
        .causal_parents
        .contains(&pending[0].event.id));
}

#[test]
fn schema_v3_migration_backfills_local_actions_without_uploading_inbound_events() {
    let db = TestDb::new();
    let mut store = Store::open(db.path()).expect("open store");
    store.import(EDITION.as_bytes()).expect("import edition");
    let entry_id = store.entries().unwrap()[0].id.clone();
    store.apply(&entry_id, Action::Save).expect("save entry");
    store.undo().expect("undo local action");
    let local_event_ids = store
        .events()
        .unwrap()
        .into_iter()
        .map(|event| event.id)
        .collect::<Vec<_>>();
    store
        .reconcile_sync_batch(&batch(
            0,
            4,
            vec![event("inbound-v3", "remote-entry", &[], Action::Skip)],
        ))
        .expect("store inbound event");
    drop(store);

    let legacy = Connection::open(db.path()).expect("open v3 database");
    legacy
        .execute_batch(
            "DROP TABLE research_jobs;
             DROP TABLE local_sync_outbox;
             DELETE FROM sync_event_parents;
             DELETE FROM sync_events WHERE event_id <> 'inbound-v3';
             ALTER TABLE sync_metadata DROP COLUMN device_id;
             PRAGMA user_version = 3;",
        )
        .expect("restore v3 schema");
    drop(legacy);

    let migrated = Store::open(db.path()).expect("migrate v3 store");
    let pending = migrated.pending_sync_events().expect("backfilled outbox");
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].event.kind, SyncEventKind::Action(Action::Save));
    assert_ne!(pending[0].event.id, local_event_ids[0]);
    assert_eq!(
        pending[1].event.kind,
        SyncEventKind::Undo {
            target_event_id: pending[0].event.id.clone()
        }
    );
    assert_eq!(
        migrated
            .events()
            .unwrap()
            .into_iter()
            .map(|event| event.id)
            .collect::<Vec<_>>(),
        local_event_ids
    );
    assert!(migrated
        .sync_state()
        .unwrap()
        .events()
        .any(|event| event.id == "inbound-v3"));
    assert!(!migrated.entries().unwrap()[0].saved);
}

struct StoreExchange {
    first_entry_id: String,
    second_entry_id: String,
    save_local_id: String,
    first_pending: Vec<PendingSyncEvent>,
    second_pending: Vec<PendingSyncEvent>,
}

fn prepare_store_exchange(first_db: &TestDb, second_db: &TestDb) -> StoreExchange {
    let mut first = Store::open(first_db.path()).expect("open first store");
    let mut second = Store::open(second_db.path()).expect("open second store");
    first
        .import(EDITION.as_bytes())
        .expect("import into first store");
    second
        .import(EDITION.as_bytes())
        .expect("import into second store");
    let entries = first.entries().expect("first entries");
    let first_entry_id = entries[0].id.clone();
    let second_entry_id = entries[1].id.clone();
    first
        .apply(&first_entry_id, Action::Save)
        .expect("save on first store");
    let save_local_id = first.events().unwrap()[0].id.clone();
    first
        .apply(&first_entry_id, Action::Skip)
        .expect("skip on first store");
    second
        .apply(&first_entry_id, Action::Unsave)
        .expect("unsave on second store");
    second
        .apply(&first_entry_id, Action::Read)
        .expect("read on second store");
    StoreExchange {
        first_entry_id,
        second_entry_id,
        save_local_id,
        first_pending: first.pending_sync_events().expect("first outbox"),
        second_pending: second.pending_sync_events().expect("second outbox"),
    }
}

#[test]
fn independent_stores_converge_after_reversed_delivery_lost_ack_and_targeted_undo() {
    let first_db = TestDb::new();
    let second_db = TestDb::new();
    let StoreExchange {
        first_entry_id,
        second_entry_id,
        save_local_id,
        first_pending,
        second_pending,
    } = prepare_store_exchange(&first_db, &second_db);

    let mut exchanged = first_pending
        .iter()
        .chain(&second_pending)
        .map(|pending| pending.event.clone())
        .collect::<Vec<_>>();
    exchanged.reverse();
    let exchange = batch(0, exchanged.len() as u64, exchanged);
    {
        let mut first = Store::open(first_db.path()).expect("reopen first store");
        let mut second = Store::open(second_db.path()).expect("reopen second store");
        first
            .reconcile_sync_batch(&exchange)
            .expect("deliver reversed envelopes to first store");
        second
            .reconcile_sync_batch(&exchange)
            .expect("deliver reversed envelopes to second store");
    }

    let mut first = Store::open(first_db.path()).expect("reopen after lost acknowledgment");
    assert_eq!(
        first.pending_sync_events().expect("unacknowledged outbox"),
        first_pending
    );
    first
        .reconcile_sync_batch(&exchange)
        .expect("replay after lost acknowledgment");
    let before_undo = first.entries().expect("entries before undo");
    let first_entry = before_undo
        .iter()
        .find(|entry| entry.id == first_entry_id)
        .expect("first occurrence before undo");
    assert!(first_entry.saved);
    assert!(first_entry.read);
    assert!(!first_entry.queued);
    first
        .undo_event(&save_local_id)
        .expect("undo only the original save");
    let undo = first
        .pending_sync_events()
        .expect("outbox after undo")
        .into_iter()
        .find(|pending| matches!(pending.event.kind, SyncEventKind::Undo { .. }))
        .expect("undo envelope");
    let undo_batch = batch(
        exchange.next_cursor,
        exchange.next_cursor + 1,
        vec![undo.event],
    );

    let mut second = Store::open(second_db.path()).expect("reopen second store");
    second
        .reconcile_sync_batch(&undo_batch)
        .expect("deliver targeted undo");
    first
        .reconcile_sync_batch(&undo_batch)
        .expect("confirm targeted undo");

    let first_entries = first.entries().expect("first projected entries");
    let second_entries = second.entries().expect("second projected entries");
    assert_eq!(first_entries, second_entries);
    let first_entry = first_entries
        .iter()
        .find(|entry| entry.id == first_entry_id)
        .expect("first occurrence");
    assert!(!first_entry.saved);
    assert!(first_entry.read);
    assert!(!first_entry.queued);
    let untouched_entry = first_entries
        .iter()
        .find(|entry| entry.id == second_entry_id)
        .expect("second occurrence");
    assert!(!untouched_entry.saved && !untouched_entry.read && untouched_entry.queued);
}

struct ScriptedTransport {
    requests: Vec<SyncRequest>,
    responses: VecDeque<Result<SyncResponse, &'static str>>,
}

impl SyncTransport for ScriptedTransport {
    type Error = &'static str;

    fn exchange(&mut self, request: &SyncRequest) -> Result<SyncResponse, Self::Error> {
        self.requests.push(request.clone());
        self.responses.pop_front().expect("scripted response")
    }
}

fn sync_response(
    ack_ids: Vec<String>,
    from_cursor: u64,
    next_cursor: u64,
    events: Vec<SyncEvent>,
    has_more: bool,
) -> SyncResponse {
    SyncResponse {
        ack_ids,
        changes: batch(from_cursor, next_cursor, events),
        has_more,
    }
}

fn store_with_pending(db: &TestDb, count: usize) -> Store {
    let mut store = Store::open(db.path()).expect("open store");
    store.import(EDITION.as_bytes()).expect("import edition");
    let entries = store.entries().expect("entries");
    for entry in entries.iter().take(count) {
        store
            .apply(&entry.id, Action::Save)
            .expect("record local event");
    }
    store
}

#[test]
fn orchestration_replays_after_a_lost_response_without_losing_pending_events() {
    let db = TestDb::new();
    let mut store = store_with_pending(&db, 1);
    let pending = store.pending_sync_events().unwrap();
    let remote = event("remote-after-loss", "remote-entry", &[], Action::Skip);
    let mut transport = ScriptedTransport {
        requests: Vec::new(),
        responses: VecDeque::from([
            Err("response lost after server commit"),
            Ok(sync_response(
                vec![pending[0].event.id.clone()],
                0,
                1,
                vec![remote.clone()],
                false,
            )),
        ]),
    };

    assert!(matches!(
        store.sync(&mut transport, SyncLimits::default()),
        Err(SyncRunError::Transport("response lost after server commit"))
    ));
    assert_eq!(store.pending_sync_events().unwrap(), pending);
    assert_eq!(store.sync_state().unwrap().cursor(), 0);

    let report = store
        .sync(&mut transport, SyncLimits::default())
        .expect("replay response");
    assert_eq!(report.cursor, 1);
    assert_eq!(report.acknowledged_events, 1);
    assert_eq!(store.pending_sync_events().unwrap().len(), 0);
    assert!(store
        .sync_state()
        .unwrap()
        .events()
        .any(|stored| stored == &remote));
    assert_eq!(transport.requests.len(), 2);
    assert_eq!(transport.requests[0], transport.requests[1]);
}

#[test]
fn orchestration_rolls_back_acknowledgments_and_changes_together() {
    let db = TestDb::new();
    let mut store = store_with_pending(&db, 1);
    let pending = store.pending_sync_events().unwrap();
    let connection = Connection::open(db.path()).expect("open trigger connection");
    connection
        .execute_batch(
            "CREATE TRIGGER fail_sync_cursor_update
             BEFORE UPDATE OF cursor ON sync_metadata
             BEGIN
                SELECT RAISE(ABORT, 'injected cursor failure');
             END;",
        )
        .expect("install cursor failure trigger");
    let mut transport = ScriptedTransport {
        requests: Vec::new(),
        responses: VecDeque::from([Ok(sync_response(
            vec![pending[0].event.id.clone()],
            0,
            1,
            vec![event("must-roll-back", "remote-entry", &[], Action::Skip)],
            false,
        ))]),
    };

    assert!(matches!(
        store.sync(&mut transport, SyncLimits::default()),
        Err(SyncRunError::Store(_))
    ));
    assert_eq!(store.pending_sync_events().unwrap(), pending);
    let unchanged = store.sync_state().unwrap();
    assert_eq!(unchanged.cursor(), 0);
    assert_eq!(unchanged.events().count(), 1);

    connection
        .execute_batch("DROP TRIGGER fail_sync_cursor_update;")
        .expect("remove cursor failure trigger");
    let mut replay_transport = ScriptedTransport {
        requests: Vec::new(),
        responses: VecDeque::from([Ok(sync_response(
            vec![pending[0].event.id.clone()],
            0,
            1,
            vec![event("must-roll-back", "remote-entry", &[], Action::Skip)],
            false,
        ))]),
    };
    store
        .sync(&mut replay_transport, SyncLimits::default())
        .expect("commit response after rollback");
    assert_eq!(store.pending_sync_events().unwrap().len(), 0);
    assert_eq!(store.sync_state().unwrap().cursor(), 1);
}

#[test]
fn orchestration_paginates_with_ordered_bounded_pending_and_advancing_cursor() {
    let db = TestDb::new();
    let mut store = store_with_pending(&db, 2);
    let pending = store.pending_sync_events().unwrap();
    let first_remote = event("page-one", "remote-one", &[], Action::Skip);
    let second_remote = event("page-two", "remote-two", &["page-one"], Action::Skip);
    let mut transport = ScriptedTransport {
        requests: Vec::new(),
        responses: VecDeque::from([
            Ok(sync_response(
                vec![pending[0].event.id.clone()],
                0,
                2,
                vec![first_remote],
                true,
            )),
            Ok(sync_response(
                vec![pending[1].event.id.clone()],
                2,
                4,
                vec![second_remote],
                false,
            )),
        ]),
    };
    let report = store
        .sync(
            &mut transport,
            SyncLimits {
                max_events_per_batch: 1,
                max_round_trips: 3,
            },
        )
        .expect("complete paginated sync");

    assert_eq!(report.round_trips, 2);
    assert_eq!(report.acknowledged_events, 2);
    assert_eq!(report.cursor, 4);
    assert!(!report.has_more);
    assert_eq!(transport.requests[0].cursor, 0);
    assert_eq!(transport.requests[1].cursor, 2);
    assert_eq!(transport.requests[0].pending, vec![pending[0].clone()]);
    assert_eq!(transport.requests[1].pending, vec![pending[1].clone()]);
    assert_eq!(transport.requests[0].device_id, pending[0].device_id);
    assert_eq!(store.pending_sync_events().unwrap().len(), 0);
}

#[test]
fn orchestration_rejects_unrequested_acknowledgments_without_committing() {
    let db = TestDb::new();
    let mut store = store_with_pending(&db, 1);
    let pending = store.pending_sync_events().unwrap();
    let mut transport = ScriptedTransport {
        requests: Vec::new(),
        responses: VecDeque::from([Ok(sync_response(
            vec!["not-requested".to_owned()],
            0,
            1,
            vec![event("must-not-commit", "remote-entry", &[], Action::Skip)],
            false,
        ))]),
    };

    assert!(matches!(
        store.sync(&mut transport, SyncLimits::default()),
        Err(SyncRunError::UnexpectedAcknowledgment(id)) if id == "not-requested"
    ));
    assert_eq!(store.pending_sync_events().unwrap(), pending);
    assert_eq!(store.sync_state().unwrap().cursor(), 0);
    assert_eq!(store.sync_state().unwrap().events().count(), 1);
}

#[test]
fn orchestration_rejects_no_progress_pagination_without_acknowledging() {
    let db = TestDb::new();
    let mut store = store_with_pending(&db, 1);
    let pending = store.pending_sync_events().unwrap();
    let mut transport = ScriptedTransport {
        requests: Vec::new(),
        responses: VecDeque::from([Ok(sync_response(
            vec![pending[0].event.id.clone()],
            0,
            0,
            Vec::new(),
            true,
        ))]),
    };

    assert!(matches!(
        store.sync(&mut transport, SyncLimits::default()),
        Err(SyncRunError::NoProgress { cursor: 0 })
    ));
    assert_eq!(store.pending_sync_events().unwrap(), pending);
    assert_eq!(store.sync_state().unwrap().cursor(), 0);
}

#[derive(Default)]
struct FakeSyncService {
    events: Vec<SyncEvent>,
}

struct FakeServerTransport<'a>(&'a Mutex<FakeSyncService>);

impl SyncTransport for FakeServerTransport<'_> {
    type Error = String;

    fn exchange(&mut self, request: &SyncRequest) -> Result<SyncResponse, Self::Error> {
        let mut service = self.0.lock().expect("lock fake service");
        let mut ack_ids = Vec::new();
        for pending in &request.pending {
            if let Some(existing) = service
                .events
                .iter()
                .find(|event| event.id == pending.event.id)
            {
                if existing != &pending.event {
                    return Err(format!("event {} conflicts", pending.event.id));
                }
            } else {
                service.events.push(pending.event.clone());
            }
            ack_ids.push(pending.event.id.clone());
        }

        let from = usize::try_from(request.cursor).map_err(|error| error.to_string())?;
        if from > service.events.len() {
            return Err("request cursor is beyond fake service history".to_owned());
        }
        let events = service.events[from..].to_vec();
        let next_cursor = u64::try_from(service.events.len()).map_err(|error| error.to_string())?;
        Ok(sync_response(
            ack_ids,
            request.cursor,
            next_cursor,
            events,
            false,
        ))
    }
}

#[test]
fn two_stores_converge_through_the_same_fake_sync_transport() {
    let first_db = TestDb::new();
    let second_db = TestDb::new();
    let mut first = Store::open(first_db.path()).expect("open first store");
    let mut second = Store::open(second_db.path()).expect("open second store");
    first
        .import(EDITION.as_bytes())
        .expect("import first edition");
    second
        .import(EDITION.as_bytes())
        .expect("import second edition");
    let entries = first.entries().expect("entries");
    first
        .apply(&entries[0].id, Action::Save)
        .expect("save on first store");
    second
        .apply(&entries[1].id, Action::Read)
        .expect("read on second store");
    let service = Mutex::new(FakeSyncService::default());

    first
        .sync(&mut FakeServerTransport(&service), SyncLimits::default())
        .expect("sync first store");
    second
        .sync(&mut FakeServerTransport(&service), SyncLimits::default())
        .expect("sync second store");
    first
        .sync(&mut FakeServerTransport(&service), SyncLimits::default())
        .expect("fetch second store event");

    assert_eq!(first.entries().unwrap(), second.entries().unwrap());
    assert_eq!(first.pending_sync_events().unwrap().len(), 0);
    assert_eq!(second.pending_sync_events().unwrap().len(), 0);
    assert_eq!(first.sync_state().unwrap(), second.sync_state().unwrap());
}

#[test]
fn orchestration_stops_after_the_configured_round_trip_limit() {
    let db = TestDb::new();
    let mut store = store_with_pending(&db, 0);
    let mut transport = ScriptedTransport {
        requests: Vec::new(),
        responses: VecDeque::from([
            Ok(sync_response(
                Vec::new(),
                0,
                1,
                vec![event("first-page", "remote-entry", &[], Action::Skip)],
                true,
            )),
            Ok(sync_response(Vec::new(), 1, 2, Vec::new(), false)),
        ]),
    };

    let report = store
        .sync(
            &mut transport,
            SyncLimits {
                max_events_per_batch: 1,
                max_round_trips: 1,
            },
        )
        .expect("stop at configured bound");
    assert_eq!(report.round_trips, 1);
    assert_eq!(report.cursor, 1);
    assert!(report.has_more);
    assert_eq!(transport.requests.len(), 1);
}

#[test]
fn orchestration_rejects_responses_over_the_event_bound_before_commit() {
    let db = TestDb::new();
    let mut store = store_with_pending(&db, 1);
    let pending = store.pending_sync_events().unwrap();
    let mut transport = ScriptedTransport {
        requests: Vec::new(),
        responses: VecDeque::from([Ok(sync_response(
            vec![pending[0].event.id.clone()],
            0,
            2,
            vec![
                event("too-large-one", "remote-one", &[], Action::Skip),
                event("too-large-two", "remote-two", &[], Action::Skip),
            ],
            false,
        ))]),
    };

    assert!(matches!(
        store.sync(
            &mut transport,
            SyncLimits {
                max_events_per_batch: 1,
                max_round_trips: 1,
            }
        ),
        Err(SyncRunError::ResponseTooLarge { limit: 1, found: 2 })
    ));
    assert_eq!(store.pending_sync_events().unwrap(), pending);
    assert_eq!(store.sync_state().unwrap().cursor(), 0);
    assert_eq!(store.sync_state().unwrap().events().count(), 1);
}

#[test]
fn empty_download_does_not_strand_second_upload_page() {
    let db = TestDb::new();
    let mut store = store_with_pending(&db, 2);
    let pending = store.pending_sync_events().unwrap();
    let mut transport = ScriptedTransport {
        requests: Vec::new(),
        responses: pending
            .iter()
            .map(|item| {
                Ok(sync_response(
                    vec![item.event.id.clone()],
                    0,
                    0,
                    vec![],
                    false,
                ))
            })
            .collect(),
    };
    let report = store
        .sync(
            &mut transport,
            SyncLimits {
                max_events_per_batch: 1,
                max_round_trips: 2,
            },
        )
        .unwrap();
    assert_eq!(report.acknowledged_events, 2);
    assert!(!report.has_more);
    assert_eq!(store.pending_sync_events().unwrap().len(), 0);
}
