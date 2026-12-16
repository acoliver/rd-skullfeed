use crate::{
    Action, EventKind, PendingSyncEvent, StoreError, SyncBatch, SyncEvent, SyncEventKind,
    SyncReadSource, SyncState,
};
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

pub(crate) fn migrate_outbox(transaction: &Transaction<'_>) -> Result<(), StoreError> {
    transaction.execute_batch(
        "ALTER TABLE sync_metadata ADD COLUMN device_id TEXT;
         UPDATE sync_metadata
         SET device_id = (
             SELECT lower(substr(value, 1, 8) || '-' || substr(value, 9, 4) || '-4' ||
                          substr(value, 14, 3) || '-' ||
                          substr('89AB', (instr('0123456789ABCDEF', substr(value, 17, 1)) - 1) % 4 + 1, 1) ||
                          substr(value, 18, 3) || '-' || substr(value, 21, 12))
             FROM (SELECT hex(randomblob(16)) AS value)
         )
         WHERE singleton = 1;
         CREATE TABLE local_sync_outbox (
             local_event_id TEXT PRIMARY KEY REFERENCES events(event_id),
             wire_event_id TEXT NOT NULL UNIQUE REFERENCES sync_events(event_id),
             sequence INTEGER NOT NULL UNIQUE CHECK(sequence > 0),
             base_cursor INTEGER NOT NULL CHECK(base_cursor >= 0),
             acknowledged INTEGER NOT NULL DEFAULT 0 CHECK(acknowledged IN (0, 1))
         );
         CREATE INDEX local_sync_outbox_pending
             ON local_sync_outbox(acknowledged, sequence);
         PRAGMA user_version = 4;",
    )?;

    load_state(transaction)?;
    let local_events = {
        let mut statement = transaction.prepare(
            "SELECT event_id, sequence, entry_id, revision, kind, action, target_event_id
             FROM events ORDER BY sequence",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };

    let mut wire_ids = HashMap::<String, String>::new();
    let mut previous_local_wire_id = None;
    for (local_id, sequence, entry_id, revision, kind, action, target_event_id) in local_events {
        let wire_id = unique_wire_id(transaction)?;
        let event_kind = match kind.as_str() {
            "action" => {
                SyncEventKind::Action(Action::from_str(action.as_deref().ok_or_else(|| {
                    StoreError::CorruptDatabase(format!("event {local_id} has no action"))
                })?)?)
            }
            "undo" => {
                let target = target_event_id.ok_or_else(|| {
                    StoreError::CorruptDatabase(format!("undo event {local_id} has no target"))
                })?;
                let target_wire_id = wire_ids.get(&target).ok_or_else(|| {
                    StoreError::CorruptDatabase(format!(
                        "undo event {local_id} targets an unavailable local event"
                    ))
                })?;
                SyncEventKind::Undo {
                    target_event_id: target_wire_id.clone(),
                }
            }
            other => {
                return Err(StoreError::CorruptDatabase(format!(
                    "event {local_id} has unknown kind {other}"
                )))
            }
        };
        // Legacy records have no observation timestamps, so only infer their local order.
        let event = SyncEvent {
            id: wire_id.clone(),
            entry_id,
            revision,
            causal_parents: previous_local_wire_id.iter().cloned().collect(),
            kind: event_kind,
        };
        persist_event(transaction, &event)?;
        persist_event_parents(transaction, &event)?;
        transaction.execute(
            "INSERT INTO local_sync_outbox
                (local_event_id, wire_event_id, sequence, base_cursor, acknowledged)
             VALUES (?1, ?2, ?3, 0, 0)",
            params![local_id, wire_id, sequence],
        )?;
        wire_ids.insert(local_id, wire_id.clone());
        previous_local_wire_id = Some(wire_id);
    }
    Ok(())
}

pub(crate) fn record_local_event(
    transaction: &Transaction<'_>,
    local_event_id: &str,
    sequence: i64,
    entry_id: &str,
    revision: i64,
    local_kind: &EventKind,
) -> Result<(), StoreError> {
    let state = load_state(transaction)?;
    let causal_parents = observed_heads(&state);
    let kind = match local_kind {
        EventKind::Action(action) => SyncEventKind::Action(*action),
        EventKind::Undo { target_event_id } => {
            let target_wire_id = transaction
                .query_row(
                    "SELECT wire_event_id FROM local_sync_outbox WHERE local_event_id = ?1",
                    [target_event_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .ok_or_else(|| {
                    StoreError::CorruptDatabase(format!(
                        "local undo target {target_event_id} has no sync event mapping"
                    ))
                })?;
            SyncEventKind::Undo {
                target_event_id: target_wire_id,
            }
        }
    };
    let event = SyncEvent {
        id: unique_wire_id(transaction)?,
        entry_id: entry_id.to_owned(),
        revision,
        causal_parents,
        kind,
    };
    state
        .reconcile_batch(&SyncBatch {
            from_cursor: state.cursor(),
            next_cursor: state.cursor(),
            events: vec![event.clone()],
        })
        .map_err(StoreError::Sync)?;

    let base_cursor = i64::try_from(state.cursor())
        .map_err(|_| StoreError::SyncCursorOutOfRange(state.cursor()))?;
    persist_event(transaction, &event)?;
    persist_event_parents(transaction, &event)?;
    transaction.execute(
        "INSERT INTO local_sync_outbox
            (local_event_id, wire_event_id, sequence, base_cursor, acknowledged)
         VALUES (?1, ?2, ?3, ?4, 0)",
        params![local_event_id, event.id, sequence, base_cursor],
    )?;
    Ok(())
}

pub(crate) fn pending_events(connection: &Connection) -> Result<Vec<PendingSyncEvent>, StoreError> {
    let device_id = device_id(connection)?;
    let state = load_state(connection)?;
    pending_events_for(connection, &device_id, &state)
}

pub(crate) fn device_id(connection: &Connection) -> Result<String, StoreError> {
    let device_id: String = connection
        .query_row(
            "SELECT device_id FROM sync_metadata WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| StoreError::CorruptDatabase("sync device ID is missing".to_owned()))?;
    if device_id.is_empty() {
        return Err(StoreError::CorruptDatabase(
            "sync device ID is empty".to_owned(),
        ));
    }
    Ok(device_id)
}

pub(crate) fn snapshot(
    connection: &Connection,
) -> Result<(String, SyncState, Vec<PendingSyncEvent>), StoreError> {
    let device_id = device_id(connection)?;
    let state = load_state(connection)?;
    let pending = pending_events_for(connection, &device_id, &state)?;
    Ok((device_id, state, pending))
}

fn pending_events_for(
    connection: &Connection,
    device_id: &str,
    state: &SyncState,
) -> Result<Vec<PendingSyncEvent>, StoreError> {
    let events_by_id = state
        .events()
        .map(|event| (event.id.as_str(), event))
        .collect::<HashMap<_, _>>();
    let pending_rows = {
        let mut statement = connection.prepare(
            "SELECT wire_event_id, sequence, base_cursor
             FROM local_sync_outbox
             WHERE acknowledged = 0
             ORDER BY sequence",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };

    pending_rows
        .into_iter()
        .map(|(wire_id, sequence, stored_base_cursor)| {
            let base_cursor = u64::try_from(stored_base_cursor).map_err(|_| {
                StoreError::CorruptDatabase(format!(
                    "outbox base cursor {stored_base_cursor} is negative"
                ))
            })?;
            let event = events_by_id.get(wire_id.as_str()).ok_or_else(|| {
                StoreError::CorruptDatabase(format!(
                    "outbox event {wire_id} is missing from sync history"
                ))
            })?;
            Ok(PendingSyncEvent {
                device_id: device_id.to_owned(),
                sequence,
                base_cursor,
                event: (*event).clone(),
            })
        })
        .collect()
}

pub(crate) fn acknowledge(
    connection: &mut Connection,
    wire_event_id: &str,
) -> Result<(), StoreError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute(
        "UPDATE local_sync_outbox SET acknowledged = 1 WHERE wire_event_id = ?1",
        [wire_event_id],
    )?;
    transaction.commit()?;
    Ok(())
}

fn observed_heads(state: &SyncState) -> Vec<String> {
    let events = state.events().collect::<Vec<_>>();
    let parents = events
        .iter()
        .flat_map(|event| event.causal_parents.iter().map(String::as_str))
        .collect::<HashSet<_>>();
    events
        .into_iter()
        .filter(|event| !parents.contains(event.id.as_str()))
        .map(|event| event.id.clone())
        .collect()
}

fn unique_wire_id(connection: &Connection) -> Result<String, StoreError> {
    for _ in 0..8 {
        let candidate: String = connection.query_row(
            "SELECT lower(substr(value, 1, 8) || '-' || substr(value, 9, 4) || '-4' ||
                           substr(value, 14, 3) || '-' ||
                           substr('89AB', (instr('0123456789ABCDEF', substr(value, 17, 1)) - 1) % 4 + 1, 1) ||
                           substr(value, 18, 3) || '-' || substr(value, 21, 12))
             FROM (SELECT hex(randomblob(16)) AS value)",
            [],
            |row| row.get(0),
        )?;
        let exists: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_events WHERE event_id = ?1)",
            [&candidate],
            |row| row.get(0),
        )?;
        if !exists {
            return Ok(candidate);
        }
    }
    Err(StoreError::CorruptDatabase(
        "could not allocate a unique sync event ID".to_owned(),
    ))
}

pub(crate) fn reconcile(
    connection: &mut Connection,
    batch: &SyncBatch,
) -> Result<SyncState, StoreError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let reconciled = reconcile_in_transaction(&transaction, batch)?;
    transaction.commit()?;
    Ok(reconciled)
}

pub(crate) fn commit_sync_response(
    connection: &mut Connection,
    acknowledged_ids: &[String],
    batch: &SyncBatch,
) -> Result<SyncState, StoreError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for event_id in acknowledged_ids {
        let updated = transaction.execute(
            "UPDATE local_sync_outbox SET acknowledged = 1 WHERE wire_event_id = ?1",
            [event_id],
        )?;
        if updated != 1 {
            return Err(StoreError::CorruptDatabase(format!(
                "acknowledged event {event_id} is missing from the local outbox"
            )));
        }
    }
    let reconciled = reconcile_in_transaction(&transaction, batch)?;
    transaction.commit()?;
    Ok(reconciled)
}

fn reconcile_in_transaction(
    transaction: &Transaction<'_>,
    batch: &SyncBatch,
) -> Result<SyncState, StoreError> {
    let current = load_state(transaction)?;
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
        persist_event(transaction, event)?;
    }
    for event in new_events {
        persist_event_parents(transaction, event)?;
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
