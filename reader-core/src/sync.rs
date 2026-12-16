use crate::Action;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// An event exchanged between offline reader installations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncEvent {
    pub id: String,
    pub entry_id: String,
    pub revision: i64,
    /// Direct causal predecessors observed by the device creating this event.
    pub causal_parents: Vec<String>,
    pub kind: SyncEventKind,
}

/// The durable change represented by a synchronization event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncEventKind {
    Action(Action),
    ReadState { read: bool, source: SyncReadSource },
    Undo { target_event_id: String },
}

/// Whether a read state is an explicit user choice or automatic inference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncReadSource {
    Automatic,
    Manual,
}

/// One server response's changes and cursor range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncBatch {
    pub from_cursor: u64,
    pub next_cursor: u64,
    pub events: Vec<SyncEvent>,
}

/// Reconciled event history and the last fully applied server cursor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncState {
    cursor: u64,
    events: BTreeMap<String, SyncEvent>,
}

/// The independent fields derived for one occurrence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncProjection {
    pub saved: bool,
    pub read: bool,
    pub queued: bool,
}

impl Default for SyncProjection {
    fn default() -> Self {
        Self {
            saved: false,
            read: false,
            queued: true,
        }
    }
}

/// A batch could not be safely merged into the current event history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncError {
    EmptyEventId,
    EmptyEntryId {
        event_id: String,
    },
    InvalidRevision {
        event_id: String,
        revision: i64,
    },
    EmptyCausalParent {
        event_id: String,
    },
    DuplicateCausalParent {
        event_id: String,
        parent_id: String,
    },
    SelfDependency {
        event_id: String,
    },
    MissingCausalDependency {
        event_id: String,
        parent_id: String,
    },
    CausalityCycle,
    ConflictingEventId {
        event_id: String,
    },
    InvalidUndo {
        event_id: String,
        target_event_id: String,
    },
    CursorRegression {
        from_cursor: u64,
        next_cursor: u64,
    },
    CursorMismatch {
        expected: u64,
        found: u64,
    },
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyEventId => write!(f, "event ID must not be empty"),
            Self::EmptyEntryId { event_id } => {
                write!(f, "event {event_id} has an empty entry ID")
            }
            Self::InvalidRevision { event_id, revision } => {
                write!(f, "event {event_id} has invalid revision {revision}")
            }
            Self::EmptyCausalParent { event_id } => {
                write!(f, "event {event_id} has an empty causal parent ID")
            }
            Self::DuplicateCausalParent {
                event_id,
                parent_id,
            } => {
                write!(f, "event {event_id} repeats causal parent {parent_id}")
            }
            Self::SelfDependency { event_id } => {
                write!(f, "event {event_id} depends on itself")
            }
            Self::MissingCausalDependency {
                event_id,
                parent_id,
            } => {
                write!(f, "event {event_id} depends on missing event {parent_id}")
            }
            Self::CausalityCycle => write!(f, "event causality contains a cycle"),
            Self::ConflictingEventId { event_id } => {
                write!(f, "event ID {event_id} has conflicting contents")
            }
            Self::InvalidUndo {
                event_id,
                target_event_id,
            } => write!(f, "event {event_id} cannot undo event {target_event_id}"),
            Self::CursorRegression {
                from_cursor,
                next_cursor,
            } => write!(
                f,
                "sync cursor regressed from {from_cursor} to {next_cursor}"
            ),
            Self::CursorMismatch { expected, found } => write!(
                f,
                "sync batch starts at cursor {found}, expected {expected}"
            ),
        }
    }
}

impl std::error::Error for SyncError {}

impl SyncState {
    /// Returns the last cursor whose complete batch was applied.
    pub const fn cursor(&self) -> u64 {
        self.cursor
    }

    /// Returns the deduplicated event history in stable event-ID order.
    pub fn events(&self) -> impl Iterator<Item = &SyncEvent> {
        self.events.values()
    }

    /// Reconciles a batch atomically, leaving this state unchanged on failure.
    pub fn reconcile_batch(&self, batch: &SyncBatch) -> Result<Self, SyncError> {
        if batch.next_cursor < batch.from_cursor {
            return Err(SyncError::CursorRegression {
                from_cursor: batch.from_cursor,
                next_cursor: batch.next_cursor,
            });
        }

        let normalized_events = normalize_batch_events(batch)?;
        if batch.from_cursor < self.cursor {
            let is_replay = batch.next_cursor <= self.cursor
                && normalized_events.iter().all(|(id, event)| {
                    self.events
                        .get(id)
                        .is_some_and(|existing| existing == event)
                });
            return if is_replay {
                Ok(self.clone())
            } else {
                Err(SyncError::CursorMismatch {
                    expected: self.cursor,
                    found: batch.from_cursor,
                })
            };
        }
        if batch.from_cursor > self.cursor {
            return Err(SyncError::CursorMismatch {
                expected: self.cursor,
                found: batch.from_cursor,
            });
        }

        let mut events = self.events.clone();
        for (id, event) in normalized_events {
            if let Some(existing) = events.get(&id) {
                if existing != &event {
                    return Err(SyncError::ConflictingEventId { event_id: id });
                }
            } else {
                events.insert(id, event);
            }
        }

        validate_causality(&events)?;
        validate_undo_events(&events)?;

        Ok(Self {
            cursor: batch.next_cursor,
            events,
        })
    }

    /// Recomputes the current independent fields for one occurrence from history.
    pub fn projection(&self, entry_id: &str) -> SyncProjection {
        let undone = self
            .events
            .values()
            .filter_map(|event| match &event.kind {
                SyncEventKind::Undo { target_event_id } => Some(target_event_id.as_str()),
                SyncEventKind::Action(_) | SyncEventKind::ReadState { .. } => None,
            })
            .collect::<BTreeSet<_>>();

        let active = self
            .events
            .values()
            .filter(|event| event.entry_id == entry_id && !undone.contains(event.id.as_str()))
            .collect::<Vec<_>>();

        let mut projection = SyncProjection::default();
        let mut save_events = Vec::new();
        let mut manual_read_events = Vec::new();
        let mut automatic_read_events = Vec::new();

        for event in active {
            match &event.kind {
                SyncEventKind::Action(Action::Save) => {
                    projection.queued = false;
                    save_events.push((event, true));
                }
                SyncEventKind::Action(Action::Unsave) => save_events.push((event, false)),
                SyncEventKind::Action(Action::Skip | Action::More) => {
                    projection.queued = false;
                }
                SyncEventKind::Action(Action::Read) => manual_read_events.push((event, true)),
                SyncEventKind::Action(Action::Unread) => manual_read_events.push((event, false)),
                SyncEventKind::ReadState { read, source } => match source {
                    SyncReadSource::Manual => manual_read_events.push((event, *read)),
                    SyncReadSource::Automatic => automatic_read_events.push((event, *read)),
                },
                SyncEventKind::Action(Action::Open) | SyncEventKind::Undo { .. } => {}
            }
        }

        if let Some(saved) = resolve_field(&save_events, &self.events, true) {
            projection.saved = saved;
        }
        let read_events = if manual_read_events.is_empty() {
            &automatic_read_events
        } else {
            &manual_read_events
        };
        if let Some(read) = resolve_field(read_events, &self.events, false) {
            projection.read = read;
        }
        projection
    }
}

fn normalize_batch_events(batch: &SyncBatch) -> Result<BTreeMap<String, SyncEvent>, SyncError> {
    let mut normalized = BTreeMap::new();
    for event in &batch.events {
        let event = normalize_event(event)?;
        if let Some(existing) = normalized.get(&event.id) {
            if existing != &event {
                return Err(SyncError::ConflictingEventId { event_id: event.id });
            }
        } else {
            normalized.insert(event.id.clone(), event);
        }
    }
    Ok(normalized)
}

fn normalize_event(event: &SyncEvent) -> Result<SyncEvent, SyncError> {
    if event.id.is_empty() {
        return Err(SyncError::EmptyEventId);
    }
    if event.entry_id.is_empty() {
        return Err(SyncError::EmptyEntryId {
            event_id: event.id.clone(),
        });
    }
    if event.revision <= 0 {
        return Err(SyncError::InvalidRevision {
            event_id: event.id.clone(),
            revision: event.revision,
        });
    }

    let mut normalized = event.clone();
    normalized.causal_parents.sort_unstable();
    for pair in normalized.causal_parents.windows(2) {
        if pair[0].is_empty() {
            return Err(SyncError::EmptyCausalParent {
                event_id: event.id.clone(),
            });
        }
        if pair[0] == pair[1] {
            return Err(SyncError::DuplicateCausalParent {
                event_id: event.id.clone(),
                parent_id: pair[0].clone(),
            });
        }
    }
    if normalized
        .causal_parents
        .last()
        .is_some_and(String::is_empty)
    {
        return Err(SyncError::EmptyCausalParent {
            event_id: event.id.clone(),
        });
    }
    if normalized
        .causal_parents
        .iter()
        .any(|parent| parent == &event.id)
    {
        return Err(SyncError::SelfDependency {
            event_id: event.id.clone(),
        });
    }
    if let SyncEventKind::Undo { target_event_id } = &normalized.kind {
        if target_event_id.is_empty() {
            return Err(SyncError::InvalidUndo {
                event_id: event.id.clone(),
                target_event_id: target_event_id.clone(),
            });
        }
    }
    Ok(normalized)
}

fn validate_causality(events: &BTreeMap<String, SyncEvent>) -> Result<(), SyncError> {
    let mut child_events = BTreeMap::<String, Vec<String>>::new();
    let mut remaining_parents = BTreeMap::<String, usize>::new();
    for event in events.values() {
        remaining_parents.insert(event.id.clone(), event.causal_parents.len());
        for parent_id in &event.causal_parents {
            if !events.contains_key(parent_id) {
                return Err(SyncError::MissingCausalDependency {
                    event_id: event.id.clone(),
                    parent_id: parent_id.clone(),
                });
            }
            child_events
                .entry(parent_id.clone())
                .or_default()
                .push(event.id.clone());
        }
    }

    let mut ready = remaining_parents
        .iter()
        .filter_map(|(event_id, count)| (*count == 0).then_some(event_id.clone()))
        .collect::<BTreeSet<_>>();

    let mut processed = 0;

    while let Some(event_id) = ready.pop_first() {
        processed += 1;
        if let Some(children) = child_events.get(&event_id) {
            for child_id in children {
                let remaining = remaining_parents
                    .get_mut(child_id)
                    .expect("every child was inserted into the dependency map");
                *remaining -= 1;
                if *remaining == 0 {
                    ready.insert(child_id.clone());
                }
            }
        }
    }

    if processed != events.len() {
        return Err(SyncError::CausalityCycle);
    }
    Ok(())
}

fn validate_undo_events(events: &BTreeMap<String, SyncEvent>) -> Result<(), SyncError> {
    for event in events.values() {
        let SyncEventKind::Undo { target_event_id } = &event.kind else {
            continue;
        };
        let target = events.get(target_event_id);
        let is_valid_target = target.is_some_and(|target| {
            target.entry_id == event.entry_id
                && !matches!(target.kind, SyncEventKind::Undo { .. })
                && predecessors(events, [event]).contains(target_event_id.as_str())
        });
        if !is_valid_target {
            return Err(SyncError::InvalidUndo {
                event_id: event.id.clone(),
                target_event_id: target_event_id.clone(),
            });
        }
    }
    Ok(())
}

// Walk the union of predecessor paths once, not a transitive closure per event.
fn predecessors<'a>(
    events: &'a BTreeMap<String, SyncEvent>,
    roots: impl IntoIterator<Item = &'a SyncEvent>,
) -> BTreeSet<&'a str> {
    let mut pending: Vec<_> = roots.into_iter().flat_map(|e| &e.causal_parents).collect();
    let mut seen = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if seen.insert(id.as_str()) {
            pending.extend(&events[id].causal_parents);
        }
    }
    seen
}

fn resolve_field(
    candidates: &[(&SyncEvent, bool)],
    events: &BTreeMap<String, SyncEvent>,
    prefer_true_for_concurrent_ties: bool,
) -> Option<bool> {
    let superseded = predecessors(events, candidates.iter().map(|(event, _)| *event));
    candidates
        .iter()
        .filter(|(event, _)| !superseded.contains(event.id.as_str()))
        .max_by(|(left_event, left_value), (right_event, right_value)| {
            if prefer_true_for_concurrent_ties {
                left_value
                    .cmp(right_value)
                    .then_with(|| left_event.id.cmp(&right_event.id))
            } else {
                left_event.id.cmp(&right_event.id)
            }
        })
        .map(|(_, value)| *value)
}
