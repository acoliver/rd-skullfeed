use crate::StoreError;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::convert::TryFrom;

/// A resume location within one occurrence and one immutable content revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadingPosition {
    /// Stable occurrence ID (the imported entry ID).
    pub occurrence_id: String,
    pub revision: i64,
    /// Stable section anchor supplied by the document parser.
    pub section_id: String,
    /// Stable block anchor within that section.
    pub block_id: String,
    /// UTF-8 byte offset within the block, at a character boundary.
    pub utf8_offset: u64,
}

/// A stored position classified against the revision requested by the reader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadingPositionLookup {
    /// The anchor belongs to the requested revision.
    Current(ReadingPosition),
    /// Only an anchor for different content exists; the caller must re-anchor it.
    RevisionChanged {
        stored: ReadingPosition,
        requested_revision: i64,
    },
}

pub(crate) fn migrate(transaction: &Transaction<'_>) -> Result<(), StoreError> {
    transaction.execute_batch(
        "CREATE TABLE reading_positions (
            occurrence_id TEXT NOT NULL CHECK(length(occurrence_id) > 0),
            revision INTEGER NOT NULL CHECK(revision > 0),
            section_id TEXT NOT NULL CHECK(length(section_id) > 0),
            block_id TEXT NOT NULL CHECK(length(block_id) > 0),
            utf8_offset INTEGER NOT NULL CHECK(utf8_offset >= 0),
            PRIMARY KEY(occurrence_id, revision)
        );
        PRAGMA user_version = 2;",
    )?;
    Ok(())
}

pub(crate) fn save(connection: &Connection, position: &ReadingPosition) -> Result<(), StoreError> {
    validate_identity(&position.occurrence_id, position.revision)?;
    validate_anchor_id(&position.section_id, "section")?;
    validate_anchor_id(&position.block_id, "block")?;
    let utf8_offset = i64::try_from(position.utf8_offset).map_err(|_| {
        StoreError::InvalidReadingPosition(
            "UTF-8 byte offset exceeds SQLite's integer range".to_owned(),
        )
    })?;

    connection.execute(
        "INSERT INTO reading_positions
            (occurrence_id, revision, section_id, block_id, utf8_offset)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(occurrence_id, revision) DO UPDATE SET
            section_id = excluded.section_id,
            block_id = excluded.block_id,
            utf8_offset = excluded.utf8_offset",
        params![
            position.occurrence_id,
            position.revision,
            position.section_id,
            position.block_id,
            utf8_offset,
        ],
    )?;
    Ok(())
}

pub(crate) fn lookup(
    connection: &Connection,
    occurrence_id: &str,
    requested_revision: i64,
) -> Result<Option<ReadingPositionLookup>, StoreError> {
    validate_identity(occurrence_id, requested_revision)?;
    let row = connection
        .query_row(
            "SELECT occurrence_id, revision, section_id, block_id, utf8_offset
             FROM reading_positions
             WHERE occurrence_id = ?1
             ORDER BY (revision = ?2) DESC, revision DESC
             LIMIT 1",
            params![occurrence_id, requested_revision],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            },
        )
        .optional()?;

    row.map(
        |(occurrence_id, revision, section_id, block_id, utf8_offset)| {
            let utf8_offset = u64::try_from(utf8_offset).map_err(|_| {
                StoreError::CorruptDatabase(format!(
                    "reading position for occurrence {occurrence_id} has a negative UTF-8 offset"
                ))
            })?;
            let position = ReadingPosition {
                occurrence_id,
                revision,
                section_id,
                block_id,
                utf8_offset,
            };
            if revision == requested_revision {
                Ok(ReadingPositionLookup::Current(position))
            } else {
                Ok(ReadingPositionLookup::RevisionChanged {
                    stored: position,
                    requested_revision,
                })
            }
        },
    )
    .transpose()
}

fn validate_identity(occurrence_id: &str, revision: i64) -> Result<(), StoreError> {
    if occurrence_id.is_empty() {
        return Err(StoreError::InvalidReadingPosition(
            "occurrence ID must not be empty".to_owned(),
        ));
    }
    if revision <= 0 {
        return Err(StoreError::InvalidReadingPosition(
            "revision must be positive".to_owned(),
        ));
    }
    Ok(())
}

fn validate_anchor_id(anchor_id: &str, kind: &str) -> Result<(), StoreError> {
    if anchor_id.is_empty() {
        return Err(StoreError::InvalidReadingPosition(format!(
            "{kind} ID must not be empty"
        )));
    }
    Ok(())
}
