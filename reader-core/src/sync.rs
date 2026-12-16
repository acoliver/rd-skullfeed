use crate::Action;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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

/// A local sync event awaiting acknowledgment from its remote sync service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSyncEvent {
    pub device_id: String,
    pub sequence: i64,
    pub base_cursor: u64,
    pub event: SyncEvent,
}

/// The bounded local state sent to a sync service in one round trip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncRequest {
    pub device_id: String,
    pub cursor: u64,
    pub pending: Vec<PendingSyncEvent>,
}

/// A service reply, including the inbound cursor range and acknowledged wire IDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncResponse {
    pub ack_ids: Vec<String>,
    pub changes: SyncBatch,
    pub has_more: bool,
}

/// The maximum event count per request/reply and maximum round trips per run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncLimits {
    pub max_events_per_batch: usize,
    pub max_round_trips: usize,
}

impl Default for SyncLimits {
    fn default() -> Self {
        Self {
            max_events_per_batch: 100,
            max_round_trips: 10,
        }
    }
}

/// Summary of one bounded synchronization run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncReport {
    pub round_trips: usize,
    pub acknowledged_events: usize,
    pub cursor: u64,
    /// True when the service indicated more pages after the round-trip limit.
    pub has_more: bool,
}

/// Injectable boundary for exchanging sync requests and responses.
pub trait SyncTransport {
    type Error;

    fn exchange(&mut self, request: &SyncRequest) -> Result<SyncResponse, Self::Error>;
}

/// A sync run could not safely apply a transport response.
#[derive(Debug)]
pub enum SyncRunError<E> {
    Store(crate::StoreError),
    Transport(E),
    InvalidLimits,
    ResponseTooLarge { limit: usize, found: usize },
    UnexpectedAcknowledgment(String),
    DuplicateAcknowledgment(String),
    NoProgress { cursor: u64 },
}

impl<E: fmt::Display> fmt::Display for SyncRunError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => write!(f, "sync store error: {error}"),
            Self::Transport(error) => write!(f, "sync transport error: {error}"),
            Self::InvalidLimits => write!(f, "sync limits must be nonzero"),
            Self::ResponseTooLarge { limit, found } => write!(
                f,
                "sync response contains {found} events, exceeding limit {limit}"
            ),
            Self::UnexpectedAcknowledgment(event_id) => {
                write!(f, "sync service acknowledged unrequested event {event_id}")
            }
            Self::DuplicateAcknowledgment(event_id) => {
                write!(
                    f,
                    "sync service repeated acknowledgment for event {event_id}"
                )
            }
            Self::NoProgress { cursor } => {
                write!(
                    f,
                    "sync service reported more pages without progress at cursor {cursor}"
                )
            }
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for SyncRunError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(error) => Some(error),
            Self::Transport(error) => Some(error),
            Self::InvalidLimits
            | Self::ResponseTooLarge { .. }
            | Self::UnexpectedAcknowledgment(_)
            | Self::DuplicateAcknowledgment(_)
            | Self::NoProgress { .. } => None,
        }
    }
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

    /// Recomputes current independent fields for all occurrences from validated history.
    pub(crate) fn projections(&self) -> HashMap<String, SyncProjection> {
        let undone = self
            .events
            .values()
            .filter_map(|event| match &event.kind {
                SyncEventKind::Undo { target_event_id } => Some(target_event_id.as_str()),
                SyncEventKind::Action(_) | SyncEventKind::ReadState { .. } => None,
            })
            .collect::<HashSet<_>>();
        let mut builder = ProjectionBuilder::default();
        for event in self.events.values() {
            if !undone.contains(event.id.as_str()) {
                builder.include(event);
            }
        }
        builder.finish(&self.events)
    }

    /// Recomputes the current independent fields for one occurrence from history.
    pub fn projection(&self, entry_id: &str) -> SyncProjection {
        let mut projections = self.projections();
        projections.remove(entry_id).unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum ProjectionField {
    Saved,
    ManualRead,
    AutomaticRead,
}

#[derive(Default)]
struct ProjectionBuilder<'a> {
    projections: HashMap<String, SyncProjection>,
    candidates: HashMap<(&'a str, ProjectionField), Vec<(&'a SyncEvent, bool)>>,
    writer_fields: HashMap<&'a str, (&'a str, ProjectionField)>,
}

impl<'a> ProjectionBuilder<'a> {
    fn include(&mut self, event: &'a SyncEvent) {
        match &event.kind {
            SyncEventKind::Action(Action::Save) => {
                self.projections
                    .entry(event.entry_id.clone())
                    .or_default()
                    .queued = false;
                self.add_candidate(event, ProjectionField::Saved, true);
            }
            SyncEventKind::Action(Action::Unsave) => {
                self.add_candidate(event, ProjectionField::Saved, false);
            }
            SyncEventKind::Action(Action::Skip | Action::More) => {
                self.projections
                    .entry(event.entry_id.clone())
                    .or_default()
                    .queued = false;
            }
            SyncEventKind::Action(Action::Read) => {
                self.add_candidate(event, ProjectionField::ManualRead, true);
            }
            SyncEventKind::Action(Action::Unread) => {
                self.add_candidate(event, ProjectionField::ManualRead, false);
            }
            SyncEventKind::ReadState { read, source } => {
                let field = match source {
                    SyncReadSource::Manual => ProjectionField::ManualRead,
                    SyncReadSource::Automatic => ProjectionField::AutomaticRead,
                };
                self.add_candidate(event, field, *read);
            }
            SyncEventKind::Action(Action::Open) | SyncEventKind::Undo { .. } => {}
        }
    }

    fn add_candidate(&mut self, event: &'a SyncEvent, field: ProjectionField, value: bool) {
        let entry_id = event.entry_id.as_str();
        self.candidates
            .entry((entry_id, field))
            .or_default()
            .push((event, value));
        self.writer_fields
            .insert(event.id.as_str(), (entry_id, field));
    }

    fn finish(
        mut self,
        events: &'a BTreeMap<String, SyncEvent>,
    ) -> HashMap<String, SyncProjection> {
        let repeated_fields = self
            .candidates
            .iter()
            .filter_map(|(field, writes)| (writes.len() > 1).then_some(*field))
            .collect::<HashSet<_>>();
        let superseded = superseded_field_writers(events, &self.writer_fields, &repeated_fields);
        let manual_read_entries = self
            .candidates
            .keys()
            .filter_map(|(entry_id, field)| {
                (*field == ProjectionField::ManualRead).then_some(*entry_id)
            })
            .collect::<HashSet<_>>();
        for ((entry_id, field), writes) in self.candidates {
            if field == ProjectionField::AutomaticRead && manual_read_entries.contains(entry_id) {
                continue;
            }
            if let Some(value) = resolve_candidate_group(field, &writes, &superseded) {
                let projection = self.projections.entry(entry_id.to_owned()).or_default();
                match field {
                    ProjectionField::Saved => projection.saved = value,
                    ProjectionField::ManualRead | ProjectionField::AutomaticRead => {
                        projection.read = value;
                    }
                }
            }
        }
        self.projections
    }
}

fn resolve_candidate_group(
    field: ProjectionField,
    candidates: &[(&SyncEvent, bool)],
    superseded: &HashSet<&str>,
) -> Option<bool> {
    candidates
        .iter()
        .filter(|(event, _)| !superseded.contains(event.id.as_str()))
        .max_by(|(left_event, left_value), (right_event, right_value)| {
            if field == ProjectionField::Saved {
                left_value
                    .cmp(right_value)
                    .then_with(|| left_event.id.cmp(&right_event.id))
            } else {
                left_event.id.cmp(&right_event.id)
            }
        })
        .map(|(_, value)| *value)
}

fn superseded_field_writers<'a>(
    events: &'a BTreeMap<String, SyncEvent>,
    writer_fields: &HashMap<&'a str, (&'a str, ProjectionField)>,
    repeated_fields: &HashSet<(&'a str, ProjectionField)>,
) -> HashSet<&'a str> {
    let mut superseded = HashSet::new();
    for (&writer_id, &field_key) in writer_fields {
        if !repeated_fields.contains(&field_key) {
            continue;
        }
        let mut pending = events[writer_id]
            .causal_parents
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let mut visited = HashSet::new();
        while let Some(ancestor_id) = pending.pop() {
            if !visited.insert(ancestor_id) {
                continue;
            }
            // This writer's own scan accounts for any earlier same-field candidates.
            if writer_fields
                .get(ancestor_id)
                .is_some_and(|ancestor_field| *ancestor_field == field_key)
            {
                superseded.insert(ancestor_id);
            } else {
                pending.extend(
                    events[ancestor_id]
                        .causal_parents
                        .iter()
                        .map(String::as_str),
                );
            }
        }
    }
    superseded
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
