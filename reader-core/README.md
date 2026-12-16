# reader_core

Offline core and SQLite store for Skullfeed. This crate is a member of the app Cargo workspace.

## API

- `Store::open(&Path)` opens or creates a versioned SQLite database.
- `Store::import(&[u8])` imports a UTF-8 Markdown edition transactionally. Re-importing identical bytes is a no-op; changed bytes for the same series and edition number create a retained revision.
- `Store::entries()` returns current entries ordered by series, edition number, and numbered heading. Their IDs are derived from edition identity and work title; saved/read/queued state is replayed from the event log.
- `Store::apply(id, Action)` appends a deterministic sequential event. `Open` records a visit; `Save`, `Skip`, and `More` leave the deck; `Read`/`Unread` and `Save`/`Unsave` update independent fields.
- `Store::undo()` compensates the newest undoable action. `Store::undo_event(event_id)` compensates a specific action without dropping later events.
- `Store::export()` returns the exact bytes of the most recently imported revision. `export_edition` and `export_revision` select stored raw bytes explicitly.

The importer recognizes numbered level-two work headings (`## 1. Title`, etc.), ignores headings inside fenced code and the unnumbered concluding section, rejects malformed numbering, active HTML, and unsupported link schemes, and retains the original Markdown bytes for exact export. Content parsing populates a card summary from the first paragraph and stores the remaining section as `more`.

Run tests from the app workspace root with:

```sh
cargo test --offline -p reader_core
```
