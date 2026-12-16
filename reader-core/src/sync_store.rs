use crate::{Action, StoreError, SyncBatch, SyncEvent, SyncEventKind, SyncReadSource, SyncState};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::collections::{HashMap, HashSet};

pub(crate) fn migrate(transaction: &Transaction<'_>) -> Result<(), StoreError> {
    transaction.execute_batch(
        "CREATE TABLE sync_metadata (
            singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
            cursor INTEGER NOT NULL CHECK(cursor >= 0)
        );
        INSERT INTO sync_metadata (singleton, cursor) VALUES (1, 0);
        CREATE TABLE sync_events (
            event_id TEXT PRIMARY KEY CHECK(length(event_id) > 0),
            entry_id TEXT NOT NULL CHECK(length(entry_id) > 0),
            revision INTEGER NOT NULL CHECK(revision > 0),
            kind TEXT NOT NULL,
            action TEXT,
            read_state INTEGER,
            read_source TEXT,
            target_event_id TEXT,
            CHECK(
                (kind = 'action'
                    AND action IS NOT NULL
                    AND action IN ('open', 'save', 'skip', 'more', 'read', 'unread', 'unsave')
                    AND read_state IS NULL AND read_source IS NULL AND target_event_id IS NULL)
                OR (kind = 'read_state'
                    AND action IS NULL AND read_state IS NOT NULL AND read_state IN (0, 1)
                    AND read_source IS NOT NULL AND read_source IN ('automatic', 'manual')
                    AND target_event_id IS NULL)
                OR (kind = 'undo'
                    AND action IS NULL AND read_state IS NULL AND read_source IS NULL
                    AND target_event_id IS NOT NULL AND length(target_event_id) > 0)
            )
        );
        CREATE TABLE sync_event_parents (
            event_id TEXT NOT NULL REFERENCES sync_events(event_id) ON DELETE CASCADE,
            parent_event_id TEXT NOT NULL REFERENCES sync_events(event_id),
            CHECK(length(parent_event_id) > 0),
            CHECK(event_id <> parent_event_id),
            PRIMARY KEY(event_id, parent_event_id)
        );
        PRAGMA user_version = 3;",
    )?;
    Ok(())
}

pub(crate) fn reconcile(
    connection: &mut Connection,
    batch: &SyncBatch,
) -> Result<SyncState, StoreError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = load_state(&transaction)?;
    let reconciled = current.reconcile_batch(batch).map_err(StoreError::Sync)?;
    let cursor = i64::try_from(reconciled.cursor())
        .map_err(|_| StoreError::SyncCursorOutOfRange(reconciled.cursor()))?;
    let existing_ids = current
        .events()
        .map(|event| event.id.as_str())
        .collect::<HashSet<_>>();

    let new_events = reconciled
        .events()
        .filter(|event| !existing_ids.contains(event.id.as_str()))
        .collect::<Vec<_>>();
    for event in &new_events {
        persist_event(&transaction, event)?;
    }
    for event in new_events {
        persist_event_parents(&transaction, event)?;
    }

    let updated = transaction.execute(
        "UPDATE sync_metadata SET cursor = ?1 WHERE singleton = 1",
        [cursor],
    )?;
    if updated != 1 {
        return Err(StoreError::CorruptDatabase(
            "sync metadata row is missing".to_owned(),
        ));
    }
    transaction.commit()?;
    Ok(reconciled)
}

pub(crate) fn load_state(connection: &Connection) -> Result<SyncState, StoreError> {
    let stored_cursor: i64 = connection
        .query_row(
            "SELECT cursor FROM sync_metadata WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| StoreError::CorruptDatabase("sync metadata row is missing".to_owned()))?;
    let cursor = u64::try_from(stored_cursor).map_err(|_| {
        StoreError::CorruptDatabase(format!("sync cursor {stored_cursor} is negative"))
    })?;

    let mut parents_by_event = HashMap::<String, Vec<String>>::new();
    {
        let mut statement = connection.prepare(
            "SELECT event_id, parent_event_id
             FROM sync_event_parents ORDER BY event_id, parent_event_id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (event_id, parent_id) = row?;
            parents_by_event
                .entry(event_id)
                .or_default()
                .push(parent_id);
        }
    }

    let stored_events = {
        let mut statement = connection.prepare(
            "SELECT event_id, entry_id, revision, kind, action, read_state, read_source,
                    target_event_id
             FROM sync_events ORDER BY event_id",
        )?;
        let events = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        events
    };

    let mut events = Vec::with_capacity(stored_events.len());
    for (id, entry_id, revision, kind, action, read_state, read_source, target_event_id) in
        stored_events
    {
        events.push(SyncEvent {
            causal_parents: parents_by_event.remove(&id).unwrap_or_default(),
            kind: decode_event_kind(
                &id,
                &kind,
                action.as_deref(),
                read_state,
                read_source.as_deref(),
                target_event_id,
            )?,
            id,
            entry_id,
            revision,
        });
    }
    if !parents_by_event.is_empty() {
        return Err(StoreError::CorruptDatabase(
            "sync parent row refers to a missing event".to_owned(),
        ));
    }

    SyncState::default()
        .reconcile_batch(&SyncBatch {
            from_cursor: 0,
            next_cursor: cursor,
            events,
        })
        .map_err(StoreError::Sync)
}

fn decode_event_kind(
    event_id: &str,
    kind: &str,
    action: Option<&str>,
    read_state: Option<i64>,
    read_source: Option<&str>,
    target_event_id: Option<String>,
) -> Result<SyncEventKind, StoreError> {
    match kind {
        "action" if read_state.is_none() && read_source.is_none() && target_event_id.is_none() => {
            Ok(SyncEventKind::Action(Action::from_str(
                action.ok_or_else(|| {
                    StoreError::CorruptDatabase(format!("sync event {event_id} has no action"))
                })?,
            )?))
        }
        "read_state" if action.is_none() && target_event_id.is_none() => {
            let read = match read_state {
                Some(0) => false,
                Some(1) => true,
                _ => {
                    return Err(StoreError::CorruptDatabase(format!(
                        "sync event {event_id} has invalid read state"
                    )))
                }
            };
            let source = match read_source {
                Some("automatic") => SyncReadSource::Automatic,
                Some("manual") => SyncReadSource::Manual,
                _ => {
                    return Err(StoreError::CorruptDatabase(format!(
                        "sync event {event_id} has invalid read source"
                    )))
                }
            };
            Ok(SyncEventKind::ReadState { read, source })
        }
        "undo" if action.is_none() && read_state.is_none() && read_source.is_none() => {
            let target_event_id = target_event_id.ok_or_else(|| {
                StoreError::CorruptDatabase(format!("sync undo event {event_id} has no target"))
            })?;
            Ok(SyncEventKind::Undo { target_event_id })
        }
        other => Err(StoreError::CorruptDatabase(format!(
            "sync event {event_id} has invalid kind or payload {other}"
        ))),
    }
}

fn persist_event(transaction: &Transaction<'_>, event: &SyncEvent) -> Result<(), StoreError> {
    let (kind, action, read_state, read_source, target_event_id) = match &event.kind {
        SyncEventKind::Action(action) => ("action", Some(action.as_str()), None, None, None),
        SyncEventKind::ReadState { read, source } => (
            "read_state",
            None,
            Some(i64::from(*read)),
            Some(match source {
                SyncReadSource::Automatic => "automatic",
                SyncReadSource::Manual => "manual",
            }),
            None,
        ),
        SyncEventKind::Undo { target_event_id } => {
            ("undo", None, None, None, Some(target_event_id.as_str()))
        }
    };
    transaction.execute(
        "INSERT INTO sync_events
            (event_id, entry_id, revision, kind, action, read_state, read_source, target_event_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            event.id,
            event.entry_id,
            event.revision,
            kind,
            action,
            read_state,
            read_source,
            target_event_id,
        ],
    )?;
    Ok(())
}

fn persist_event_parents(
    transaction: &Transaction<'_>,
    event: &SyncEvent,
) -> Result<(), StoreError> {
    for parent_id in &event.causal_parents {
        transaction.execute(
            "INSERT INTO sync_event_parents (event_id, parent_event_id) VALUES (?1, ?2)",
            params![event.id, parent_id],
        )?;
    }
    Ok(())
}
