use reader_core::{ReadingPosition, ReadingPositionLookup, Store};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_DB: AtomicUsize = AtomicUsize::new(0);
const SAMPLE_EDITION: &str = include_str!("../../dev-docs/sample-edition.md");

struct TestDb {
    path: PathBuf,
}

impl TestDb {
    fn new() -> Self {
        let id = NEXT_DB.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "reader-core-anchors-{}-{id}.sqlite",
            std::process::id()
        ));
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

fn position(occurrence_id: &str, revision: i64, utf8_offset: u64) -> ReadingPosition {
    ReadingPosition {
        occurrence_id: occurrence_id.to_owned(),
        revision,
        section_id: "section-introduction".to_owned(),
        block_id: "paragraph-2".to_owned(),
        utf8_offset,
    }
}

#[test]
fn positions_are_scoped_to_occurrence_and_revision_and_survive_reopen() {
    let db = TestDb::new();
    let (first_id, second_id) = {
        let mut store = Store::open(db.path()).expect("open store");
        store
            .import(SAMPLE_EDITION.as_bytes())
            .expect("import edition");
        let entries = store.entries().expect("entries");
        let first_id = entries[0].id.clone();
        let second_id = entries[1].id.clone();
        let first_position = position(&first_id, 1, 19);
        store
            .save_reading_position(&first_position)
            .expect("save first position");
        store
            .save_reading_position(&position(&first_id, 1, 37))
            .expect("update first position");
        store
            .save_reading_position(&position(&second_id, 1, 19))
            .expect("save second occurrence position");
        (first_id, second_id)
    };

    let reopened = Store::open(db.path()).expect("reopen store");
    assert_eq!(
        reopened
            .reading_position(&first_id, 1)
            .expect("read first position"),
        Some(ReadingPositionLookup::Current(position(&first_id, 1, 37)))
    );
    assert_eq!(
        reopened
            .reading_position(&second_id, 1)
            .expect("read second position"),
        Some(ReadingPositionLookup::Current(position(&second_id, 1, 19)))
    );
    assert_eq!(
        reopened
            .reading_position(&first_id, 2)
            .expect("missing position for revision 2"),
        Some(ReadingPositionLookup::RevisionChanged {
            stored: position(&first_id, 1, 37),
            requested_revision: 2,
        })
    );
    assert_eq!(
        reopened
            .reading_position("unknown-occurrence", 1)
            .expect("missing occurrence"),
        None
    );
}

#[test]
fn a_changed_revision_is_reported_until_a_position_is_saved_for_it() {
    let db = TestDb::new();
    let mut store = Store::open(db.path()).expect("open store");
    store
        .import(SAMPLE_EDITION.as_bytes())
        .expect("import first revision");
    let occurrence_id = store.entries().expect("entries")[0].id.clone();
    let saved = position(&occurrence_id, 1, 23);
    store
        .save_reading_position(&saved)
        .expect("save first revision position");

    let revised = SAMPLE_EDITION.replace("If taxpayers cover", "When taxpayers cover");
    store
        .import(revised.as_bytes())
        .expect("import changed revision");

    assert_eq!(
        store
            .reading_position(&occurrence_id, 2)
            .expect("read position for new revision"),
        Some(ReadingPositionLookup::RevisionChanged {
            stored: saved.clone(),
            requested_revision: 2,
        })
    );

    let updated = position(&occurrence_id, 2, 31);
    store
        .save_reading_position(&updated)
        .expect("save new revision position");
    assert_eq!(
        store
            .reading_position(&occurrence_id, 2)
            .expect("read updated position"),
        Some(ReadingPositionLookup::Current(updated))
    );
    assert_eq!(
        store
            .reading_position(&occurrence_id, 1)
            .expect("read prior revision position"),
        Some(ReadingPositionLookup::Current(saved))
    );
}

#[test]
fn version_one_database_is_migrated_to_reading_positions() {
    let db = TestDb::new();
    let occurrence_id = {
        let mut store = Store::open(db.path()).expect("open store");
        store
            .import(SAMPLE_EDITION.as_bytes())
            .expect("import edition");
        let occurrence_id = store.entries().expect("entries")[0].id.clone();
        store
            .save_reading_position(&position(&occurrence_id, 1, 29))
            .expect("save position before migration");
        occurrence_id
    };

    {
        let connection = Connection::open(db.path()).expect("open database directly");
        connection
            .execute_batch(
                "DROP TABLE research_jobs;
                 DROP TABLE reading_positions;
                 DROP TABLE local_sync_outbox;
                 ALTER TABLE sync_metadata DROP COLUMN device_id;
                 DROP TABLE sync_event_parents;
                 DROP TABLE sync_events;
                 DROP TABLE sync_metadata;
                 PRAGMA user_version = 1;",
            )
            .expect("restore version-one schema state");
    }

    let mut reopened = Store::open(db.path()).expect("migrate version-one database");
    let connection = Connection::open(db.path()).expect("inspect migrated database");
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("read schema version");
    assert_eq!(version, 5);
    drop(connection);
    assert_eq!(
        reopened
            .reading_position(&occurrence_id, 1)
            .expect("position after migration"),
        None
    );
    let migrated_position = position(&occurrence_id, 1, 29);
    reopened
        .save_reading_position(&migrated_position)
        .expect("save position after migration");
    assert_eq!(
        reopened
            .reading_position(&occurrence_id, 1)
            .expect("read position after migration"),
        Some(ReadingPositionLookup::Current(migrated_position))
    );
}
