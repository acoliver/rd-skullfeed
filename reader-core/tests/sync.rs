use reader_core::{Action, SyncBatch, SyncEvent, SyncEventKind, SyncReadSource, SyncState};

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
