#![forbid(unsafe_code)]

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;
use std::path::Path;

mod anchors;
mod document;
mod jobs;
pub use jobs::research_output_digest;
mod markdown;
mod sync;
mod sync_store;
pub use anchors::{ReadingPosition, ReadingPositionLookup};
pub use document::{
    Document, DocumentBlock, DocumentBlockKind, DocumentLink, DocumentPart, DocumentPositionError,
    DocumentPositionMapping, DocumentPositionNotice,
};
pub use jobs::{ResearchJob, ResearchJobStatus};
use markdown::parse_edition;
pub use sync::{
    PendingSyncEvent, SyncBatch, SyncError, SyncEvent, SyncEventKind, SyncLimits, SyncProjection,
    SyncReadSource, SyncReport, SyncRequest, SyncResponse, SyncRunError, SyncState, SyncTransport,
};

const SCHEMA_VERSION: i64 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub more: String,
    pub saved: bool,
    pub read: bool,
    pub queued: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Open,
    Save,
    Skip,
    More,
    Read,
    Unread,
    Unsave,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventKind {
    Action(Action),
    Undo { target_event_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub id: String,
    pub sequence: i64,
    pub entry_id: String,
    pub revision: i64,
    pub kind: EventKind,
}

#[derive(Debug)]
pub enum StoreError {
    Sql(rusqlite::Error),
    InvalidEdition(String),
    InvalidReadingPosition(String),
    NotFound(String),
    NothingToUndo,
    EventAlreadyUndone(String),
    Sync(SyncError),
    SyncCursorOutOfRange(u64),
    InvalidResearchJob(String),
    ResearchJobAlreadyExists(String),
    StaleResearchAttempt(String),
    RevisedResearchContent(String),
    ResearchJobCompletionConflict(String),
    UnsupportedSchema(i64),
    CorruptDatabase(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sql(error) => write!(f, "SQLite error: {error}"),
            Self::InvalidEdition(message) => write!(f, "invalid edition: {message}"),
            Self::InvalidReadingPosition(message) => {
                write!(f, "invalid reading position: {message}")
            }
            Self::NotFound(message) => write!(f, "not found: {message}"),
            Self::NothingToUndo => write!(f, "there is no action to undo"),
            Self::EventAlreadyUndone(id) => write!(f, "event {id} has already been undone"),
            Self::Sync(error) => write!(f, "sync batch rejected: {error}"),
            Self::SyncCursorOutOfRange(cursor) => {
                write!(f, "sync cursor {cursor} exceeds SQLite's integer range")
            }
            Self::InvalidResearchJob(message) => write!(f, "invalid research job: {message}"),
            Self::ResearchJobAlreadyExists(id) => write!(f, "research job {id} already exists"),
            Self::StaleResearchAttempt(id) => write!(f, "research job {id} attempt is stale"),
            Self::RevisedResearchContent(id) => {
                write!(f, "research job {id} targets a revised content version")
            }
            Self::ResearchJobCompletionConflict(id) => {
                write!(f, "research job {id} was completed with different output")
            }
            Self::UnsupportedSchema(version) => {
                write!(f, "database schema version {version} is not supported")
            }
            Self::CorruptDatabase(message) => write!(f, "invalid store data: {message}"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sql(error) => Some(error),
            Self::Sync(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sql(value)
    }
}

pub struct Store {
    connection: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let mut connection = Connection::open(path)?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        match version {
            0 => {
                let transaction =
                    connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                transaction.execute_batch(
                    "CREATE TABLE editions (
                        edition_id TEXT PRIMARY KEY,
                        series TEXT NOT NULL,
                        edition_number INTEGER NOT NULL,
                        current_revision INTEGER NOT NULL DEFAULT 0,
                        UNIQUE(series, edition_number)
                    );
                    CREATE TABLE edition_revisions (
                        import_order INTEGER PRIMARY KEY AUTOINCREMENT,
                        edition_id TEXT NOT NULL REFERENCES editions(edition_id),
                        revision INTEGER NOT NULL,
                        digest BLOB NOT NULL,
                        raw BLOB NOT NULL,
                        UNIQUE(edition_id, revision),
                        UNIQUE(edition_id, digest)
                    );
                    CREATE TABLE entries (
                        entry_id TEXT PRIMARY KEY,
                        edition_id TEXT NOT NULL REFERENCES editions(edition_id),
                        work_id TEXT NOT NULL,
                        ordinal INTEGER NOT NULL,
                        title TEXT NOT NULL,
                        summary TEXT NOT NULL,
                        more TEXT NOT NULL,
                        revision INTEGER NOT NULL,
                        UNIQUE(edition_id, ordinal)
                    );
                    CREATE INDEX entries_edition_order ON entries(edition_id, ordinal);
                    CREATE TABLE events (
                        sequence INTEGER PRIMARY KEY,
                        event_id TEXT NOT NULL UNIQUE,
                        entry_id TEXT NOT NULL,
                        revision INTEGER NOT NULL,
                        kind TEXT NOT NULL,
                        target_event_id TEXT,
                        action TEXT,
                        UNIQUE(target_event_id)
                    );
                    PRAGMA user_version = 1;",
                )?;
                transaction.commit()?;
            }
            1 | 2 | 3 | 4 | SCHEMA_VERSION => {}
            other => return Err(StoreError::UnsupportedSchema(other)),
        }
        if version < 2 {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            anchors::migrate(&transaction)?;
            transaction.commit()?;
        }
        if version < 3 {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            sync_store::migrate(&transaction)?;
            transaction.commit()?;
        }
        if version < 4 {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            sync_store::migrate_outbox(&transaction)?;
            transaction.commit()?;
        }
        if version < SCHEMA_VERSION {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            jobs::migrate(&transaction)?;
            transaction.commit()?;
        }

        Ok(Self { connection })
    }

    /// Saves or replaces the resume location for an occurrence and revision.
    pub fn save_reading_position(&mut self, position: &ReadingPosition) -> Result<(), StoreError> {
        anchors::save(&self.connection, position)
    }

    /// Returns the exact-revision location or explicitly reports a changed revision.
    pub fn reading_position(
        &self,
        occurrence_id: &str,
        revision: i64,
    ) -> Result<Option<ReadingPositionLookup>, StoreError> {
        anchors::lookup(&self.connection, occurrence_id, revision)
    }

    /// Atomically reconciles sync history and advances its server cursor.
    pub fn reconcile_sync_batch(&mut self, batch: &SyncBatch) -> Result<SyncState, StoreError> {
        sync_store::reconcile(&mut self.connection, batch)
    }

    /// Reconstructs and validates durable sync history from SQLite.
    pub fn sync_state(&self) -> Result<SyncState, StoreError> {
        let snapshot = self.connection.unchecked_transaction()?;
        let state = sync_store::load_state(&snapshot)?;
        snapshot.commit()?;
        Ok(state)
    }

    /// Returns unacknowledged local events in their durable sequence order.
    pub fn pending_sync_events(&self) -> Result<Vec<PendingSyncEvent>, StoreError> {
        let snapshot = self.connection.unchecked_transaction()?;
        let events = sync_store::pending_events(&snapshot)?;
        snapshot.commit()?;
        Ok(events)
    }

    /// Marks a local wire event as acknowledged; repeating an acknowledgment is safe.
    pub fn acknowledge_sync_event(&mut self, wire_event_id: &str) -> Result<(), StoreError> {
        sync_store::acknowledge(&mut self.connection, wire_event_id)
    }

    /// Exchanges bounded outbox pages and atomically commits each valid response.
    pub fn sync<T: SyncTransport>(
        &mut self,
        transport: &mut T,
        limits: SyncLimits,
    ) -> Result<SyncReport, SyncRunError<T::Error>> {
        if limits.max_events_per_batch == 0 || limits.max_round_trips == 0 {
            return Err(SyncRunError::InvalidLimits);
        }

        let mut round_trips = 0;
        let mut acknowledged_events: usize = 0;
        let mut cursor = 0;
        let mut has_more = false;

        while round_trips < limits.max_round_trips {
            let (device_id, state, pending) = self.sync_snapshot().map_err(SyncRunError::Store)?;
            let pending_count = pending.len();
            let request = SyncRequest {
                device_id,
                cursor: state.cursor(),
                pending: pending
                    .into_iter()
                    .take(limits.max_events_per_batch)
                    .collect(),
            };
            let response = transport
                .exchange(&request)
                .map_err(SyncRunError::Transport)?;
            if response.changes.events.len() > limits.max_events_per_batch {
                return Err(SyncRunError::ResponseTooLarge {
                    limit: limits.max_events_per_batch,
                    found: response.changes.events.len(),
                });
            }

            let requested_ids = request
                .pending
                .iter()
                .map(|pending| pending.event.id.as_str())
                .collect::<HashSet<_>>();
            let mut acknowledged_ids = HashSet::new();
            for event_id in &response.ack_ids {
                if !acknowledged_ids.insert(event_id.as_str()) {
                    return Err(SyncRunError::DuplicateAcknowledgment(event_id.clone()));
                }
                if !requested_ids.contains(event_id.as_str()) {
                    return Err(SyncRunError::UnexpectedAcknowledgment(event_id.clone()));
                }
            }

            let proposed_state = state
                .reconcile_batch(&response.changes)
                .map_err(|error| SyncRunError::Store(StoreError::Sync(error)))?;
            if response.has_more && proposed_state == state {
                return Err(SyncRunError::NoProgress {
                    cursor: state.cursor(),
                });
            }

            let committed = sync_store::commit_sync_response(
                &mut self.connection,
                &response.ack_ids,
                &response.changes,
            )
            .map_err(SyncRunError::Store)?;
            round_trips += 1;
            acknowledged_events = acknowledged_events.saturating_add(response.ack_ids.len());
            cursor = committed.cursor();
            has_more = response.has_more || pending_count > response.ack_ids.len();
            if !has_more || (!response.has_more && response.ack_ids.is_empty()) {
                break;
            }
        }

        Ok(SyncReport {
            round_trips,
            acknowledged_events,
            cursor,
            has_more,
        })
    }

    fn sync_snapshot(&self) -> Result<(String, SyncState, Vec<PendingSyncEvent>), StoreError> {
        let snapshot = self.connection.unchecked_transaction()?;
        let state = sync_store::snapshot(&snapshot)?;
        snapshot.commit()?;
        Ok(state)
    }

    /// Enqueues a task tied to the current revision of a content entry.
    pub fn enqueue_research_job(
        &mut self,
        job_id: &str,
        task: &str,
        content_id: &str,
        revision: i64,
        max_attempts: u32,
    ) -> Result<(), StoreError> {
        jobs::enqueue(
            &mut self.connection,
            job_id,
            task,
            content_id,
            revision,
            max_attempts,
        )
    }

    /// Atomically claims one eligible job and advances its fenced attempt number.
    pub fn dispatch_research_job(
        &mut self,
        owner: &str,
        now: i64,
        lease_millis: i64,
    ) -> Result<Option<ResearchJob>, StoreError> {
        jobs::dispatch(&mut self.connection, owner, now, lease_millis)
    }

    /// Claims only the named eligible job, leaving every other queue entry untouched.
    pub fn dispatch_research_job_by_id(
        &mut self,
        job_id: &str,
        owner: &str,
        now: i64,
        lease_millis: i64,
    ) -> Result<Option<ResearchJob>, StoreError> {
        jobs::dispatch_by_id(&mut self.connection, job_id, owner, now, lease_millis)
    }

    /// Persists a checkpoint only while the caller owns the current live attempt.
    pub fn checkpoint_research_job(
        &mut self,
        job_id: &str,
        owner: &str,
        attempt: u32,
        cursor: &str,
        now: i64,
    ) -> Result<(), StoreError> {
        jobs::checkpoint(&mut self.connection, job_id, owner, attempt, cursor, now)
    }

    /// Returns a failed attempt to the queue, or exhausts its retry budget.
    pub fn retry_research_job(
        &mut self,
        job_id: &str,
        owner: &str,
        attempt: u32,
        now: i64,
    ) -> Result<(), StoreError> {
        jobs::retry(&mut self.connection, job_id, owner, attempt, now)
    }

    /// Completes the current attempt with a SHA-256 output digest; exact replay is safe.
    pub fn complete_research_job(
        &mut self,
        job_id: &str,
        owner: &str,
        attempt: u32,
        output: &[u8],
        now: i64,
    ) -> Result<String, StoreError> {
        jobs::complete(&mut self.connection, job_id, owner, attempt, output, now)
    }

    /// Cancels queued or running work; repeating cancellation is safe.
    pub fn cancel_research_job(&mut self, job_id: &str) -> Result<(), StoreError> {
        jobs::cancel(&mut self.connection, job_id)
    }

    /// Checks a dispatched lease and its content revision without changing the checkpoint.
    pub fn validate_research_lease(
        &self,
        dispatched: &ResearchJob,
        now: i64,
    ) -> Result<(), StoreError> {
        let snapshot = self.connection.unchecked_transaction()?;
        let current = jobs::get(&snapshot, &dispatched.id)?;
        let mut expected = dispatched.clone();
        expected.cursor.clone_from(&current.cursor);
        if current != expected || dispatched.owner.is_none() {
            return Err(StoreError::StaleResearchAttempt(dispatched.id.clone()));
        }
        jobs::validate_lease(
            &snapshot,
            &current,
            dispatched.owner.as_deref().unwrap_or_default(),
            dispatched.attempt,
            now,
        )?;
        snapshot.commit()?;
        Ok(())
    }

    /// A worker may cancel its own live attempt, never its replacement.
    pub fn cancel_research_attempt(
        &mut self,
        job: &ResearchJob,
        now: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = jobs::get(&tx, &job.id)?;
        let owner = job
            .owner
            .as_deref()
            .ok_or_else(|| StoreError::StaleResearchAttempt(job.id.clone()))?;
        jobs::validate_lease(&tx, &current, owner, job.attempt, now)?;
        tx.execute(
            "UPDATE research_jobs SET status = 'cancelled' WHERE job_id = ?1",
            [&job.id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Reads the durable job state, including its last checkpoint and output digest.
    pub fn research_job(&self, job_id: &str) -> Result<ResearchJob, StoreError> {
        jobs::get(&self.connection, job_id)
    }

    pub fn import(&mut self, bytes: &[u8]) -> Result<(), StoreError> {
        let edition = parse_edition(bytes)?;
        let digest = Sha256::digest(bytes).to_vec();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existing_revision = transaction
            .query_row(
                "SELECT raw FROM edition_revisions
                 WHERE edition_id = ?1 AND digest = ?2",
                params![edition.id, digest],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?;
        if let Some(existing) = existing_revision {
            if existing == bytes {
                transaction.commit()?;
                return Ok(());
            }
            return Err(StoreError::CorruptDatabase(
                "SHA-256 collision for edition content".to_owned(),
            ));
        }

        let edition_exists = transaction
            .query_row(
                "SELECT 1 FROM editions WHERE edition_id = ?1",
                [&edition.id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !edition_exists {
            transaction.execute(
                "INSERT INTO editions (edition_id, series, edition_number)
                 VALUES (?1, ?2, ?3)",
                params![edition.id, edition.series, edition.number],
            )?;
        }

        let current_revision: i64 = transaction.query_row(
            "SELECT current_revision FROM editions WHERE edition_id = ?1",
            [&edition.id],
            |row| row.get(0),
        )?;
        let revision = current_revision + 1;
        transaction.execute(
            "INSERT INTO edition_revisions (edition_id, revision, digest, raw)
             VALUES (?1, ?2, ?3, ?4)",
            params![edition.id, revision, digest, bytes],
        )?;

        transaction.execute("DELETE FROM entries WHERE edition_id = ?1", [&edition.id])?;
        for parsed in edition.entries {
            transaction.execute(
                "INSERT INTO entries
                    (entry_id, edition_id, work_id, ordinal, title, summary, more, revision)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    parsed.id,
                    edition.id,
                    parsed.work_id,
                    parsed.ordinal,
                    parsed.title,
                    parsed.summary,
                    parsed.more,
                    revision,
                ],
            )?;
        }
        transaction.execute(
            "UPDATE editions SET current_revision = ?1 WHERE edition_id = ?2",
            params![revision, edition.id],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn entries(&self) -> Result<Vec<Entry>, StoreError> {
        let snapshot = self.connection.unchecked_transaction()?;
        let stored_entries = {
            let mut statement = snapshot.prepare(
                "SELECT entry_id, title, summary, more
                 FROM entries e JOIN editions d USING (edition_id)
                 ORDER BY d.series COLLATE NOCASE, d.edition_number, e.ordinal, e.entry_id",
            )?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };

        let projections = sync_store::load_state(&snapshot)?.projections();
        snapshot.commit()?;

        Ok(stored_entries
            .into_iter()
            .map(|(id, title, summary, more)| {
                let projection = projections.get(&id).copied().unwrap_or_default();
                Entry {
                    id,
                    title,
                    summary,
                    more,
                    saved: projection.saved,
                    read: projection.read,
                    queued: projection.queued,
                }
            })
            .collect())
    }

    /// Returns the current content revision for one occurrence.
    pub fn entry_revision(&self, id: &str) -> Result<i64, StoreError> {
        self.connection
            .query_row(
                "SELECT revision FROM entries WHERE entry_id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("entry {id}")))
    }

    pub fn apply(&mut self, id: &str, action: Action) -> Result<(), StoreError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let revision: i64 = transaction
            .query_row(
                "SELECT revision FROM entries WHERE entry_id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("entry {id}")))?;
        let sequence = next_sequence(&transaction)?;
        let event_id = event_id(sequence);
        transaction.execute(
            "INSERT INTO events (sequence, event_id, entry_id, revision, kind, action)
             VALUES (?1, ?2, ?3, ?4, 'action', ?5)",
            params![sequence, event_id, id, revision, action.as_str()],
        )?;
        sync_store::record_local_event(
            &transaction,
            &event_id,
            sequence,
            id,
            revision,
            &EventKind::Action(action),
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn undo(&mut self) -> Result<(), StoreError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let target: Option<String> = transaction
            .query_row(
                "SELECT e.event_id
                 FROM events e
                 WHERE e.kind = 'action'
                   AND NOT EXISTS (
                       SELECT 1 FROM events u
                       WHERE u.kind = 'undo' AND u.target_event_id = e.event_id
                   )
                 ORDER BY e.sequence DESC
                 LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let target = target.ok_or(StoreError::NothingToUndo)?;
        insert_undo_event(&transaction, &target)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn undo_event(&mut self, target_event_id: &str) -> Result<(), StoreError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        insert_undo_event(&transaction, target_event_id)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn events(&self) -> Result<Vec<Event>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT event_id, sequence, entry_id, revision, kind, action, target_event_id
             FROM events ORDER BY sequence",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
            ))
        })?;
        rows.map(|row| {
            let (id, sequence, entry_id, revision, kind, action, target_event_id) = row?;
            let kind = match kind.as_str() {
                "action" => {
                    EventKind::Action(Action::from_str(action.as_deref().ok_or_else(|| {
                        StoreError::CorruptDatabase(format!("event {id} has no action"))
                    })?)?)
                }
                "undo" => EventKind::Undo {
                    target_event_id: target_event_id.ok_or_else(|| {
                        StoreError::CorruptDatabase(format!("undo event {id} has no target"))
                    })?,
                },
                other => {
                    return Err(StoreError::CorruptDatabase(format!(
                        "event {id} has unknown kind {other}"
                    )))
                }
            };
            Ok(Event {
                id,
                sequence,
                entry_id,
                revision,
                kind,
            })
        })
        .collect()
    }

    pub fn export(&self) -> Result<Vec<u8>, StoreError> {
        self.connection
            .query_row(
                "SELECT raw FROM edition_revisions ORDER BY import_order DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound("no imported edition".to_owned()))
    }

    pub fn export_edition(&self, edition_id: &str) -> Result<Vec<u8>, StoreError> {
        self.connection
            .query_row(
                "SELECT r.raw FROM edition_revisions r
                 JOIN editions d USING (edition_id)
                 WHERE d.edition_id = ?1 AND r.revision = d.current_revision",
                [edition_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("edition {edition_id}")))
    }

    pub fn export_revision(&self, edition_id: &str, revision: i64) -> Result<Vec<u8>, StoreError> {
        self.connection
            .query_row(
                "SELECT raw FROM edition_revisions WHERE edition_id = ?1 AND revision = ?2",
                params![edition_id, revision],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| {
                StoreError::NotFound(format!("edition {edition_id} revision {revision}"))
            })
    }

    pub fn revision_count(&self, edition_id: &str) -> Result<i64, StoreError> {
        self.connection
            .query_row(
                "SELECT COUNT(*) FROM edition_revisions WHERE edition_id = ?1",
                [edition_id],
                |row| row.get(0),
            )
            .map_err(StoreError::from)
    }

    pub fn latest_edition_id(&self) -> Result<String, StoreError> {
        self.connection
            .query_row(
                "SELECT edition_id FROM edition_revisions
                 ORDER BY import_order DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound("no imported edition".to_owned()))
    }
}

impl Action {
    fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Save => "save",
            Self::Skip => "skip",
            Self::More => "more",
            Self::Read => "read",
            Self::Unread => "unread",
            Self::Unsave => "unsave",
        }
    }

    fn from_str(value: &str) -> Result<Self, StoreError> {
        match value {
            "open" => Ok(Self::Open),
            "save" => Ok(Self::Save),
            "skip" => Ok(Self::Skip),
            "more" => Ok(Self::More),
            "read" => Ok(Self::Read),
            "unread" => Ok(Self::Unread),
            "unsave" => Ok(Self::Unsave),
            other => Err(StoreError::CorruptDatabase(format!(
                "unknown action {other}"
            ))),
        }
    }
}

fn next_sequence(transaction: &Transaction<'_>) -> Result<i64, StoreError> {
    let sequence: i64 = transaction.query_row(
        "SELECT COALESCE(MAX(sequence), 0) + 1 FROM events",
        [],
        |row| row.get(0),
    )?;
    Ok(sequence)
}

fn event_id(sequence: i64) -> String {
    format!("event-{sequence:020}")
}

fn insert_undo_event(
    transaction: &Transaction<'_>,
    target_event_id: &str,
) -> Result<(), StoreError> {
    let target: Option<(String, i64)> = transaction
        .query_row(
            "SELECT entry_id, revision FROM events
             WHERE event_id = ?1 AND kind = 'action'",
            [target_event_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (entry_id, revision) =
        target.ok_or_else(|| StoreError::NotFound(format!("action event {target_event_id}")))?;
    let already_undone: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM events WHERE kind = 'undo' AND target_event_id = ?1)",
        [target_event_id],
        |row| row.get(0),
    )?;
    if already_undone {
        return Err(StoreError::EventAlreadyUndone(target_event_id.to_owned()));
    }

    let sequence = next_sequence(transaction)?;
    let local_event_id = event_id(sequence);
    transaction.execute(
        "INSERT INTO events
            (sequence, event_id, entry_id, revision, kind, target_event_id)
         VALUES (?1, ?2, ?3, ?4, 'undo', ?5)",
        params![
            sequence,
            local_event_id,
            entry_id,
            revision,
            target_event_id,
        ],
    )?;
    sync_store::record_local_event(
        transaction,
        &local_event_id,
        sequence,
        &entry_id,
        revision,
        &EventKind::Undo {
            target_event_id: target_event_id.to_owned(),
        },
    )?;
    Ok(())
}
