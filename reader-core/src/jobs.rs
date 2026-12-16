use crate::StoreError;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResearchJobStatus {
    Queued,
    Running,
    Completed,
    Cancelled,
    Exhausted,
    Stale,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResearchJob {
    pub id: String,
    pub task: String,
    pub content_id: String,
    pub owner: Option<String>,
    pub revision: i64,
    pub attempt: u32,
    pub max_attempts: u32,
    pub deadline: Option<i64>,
    pub cursor: Option<String>,
    pub output_hash: Option<String>,
    pub status: ResearchJobStatus,
}

const JOB_COLUMNS: &str = "job_id, task, content_id, owner, revision, attempt,
                           max_attempts, deadline, cursor, output_hash, status";

pub(crate) fn migrate(transaction: &Transaction<'_>) -> Result<(), StoreError> {
    transaction.execute_batch(
        "CREATE TABLE research_jobs (
            job_id TEXT PRIMARY KEY CHECK(length(job_id) > 0),
            task TEXT NOT NULL CHECK(length(task) > 0),
            content_id TEXT NOT NULL CHECK(length(content_id) > 0),
            owner TEXT,
            revision INTEGER NOT NULL CHECK(revision > 0),
            attempt INTEGER NOT NULL DEFAULT 0 CHECK(attempt >= 0),
            max_attempts INTEGER NOT NULL CHECK(max_attempts > 0),
            deadline INTEGER,
            cursor TEXT,
            output_hash TEXT CHECK(output_hash IS NULL OR length(output_hash) = 64),
            status TEXT NOT NULL CHECK(status IN
                ('queued', 'running', 'completed', 'cancelled', 'exhausted', 'stale')),
            CHECK(attempt <= max_attempts),
            CHECK(status <> 'running' OR (owner IS NOT NULL AND deadline IS NOT NULL AND attempt > 0))
        );
        CREATE INDEX research_jobs_dispatch
            ON research_jobs(status, deadline, attempt, max_attempts);
        PRAGMA user_version = 5;",
    )?;
    Ok(())
}

pub(crate) fn enqueue(
    connection: &mut Connection,
    job_id: &str,
    task: &str,
    content_id: &str,
    revision: i64,
    max_attempts: u32,
) -> Result<(), StoreError> {
    if job_id.is_empty() || task.is_empty() || content_id.is_empty() || revision <= 0 {
        return Err(StoreError::InvalidResearchJob(
            "job ID, task and content ID must be nonempty and revision must be positive".to_owned(),
        ));
    }
    let max_attempts = i64::from(max_attempts);
    if max_attempts == 0 {
        return Err(StoreError::InvalidResearchJob(
            "maximum attempts must be positive".to_owned(),
        ));
    }

    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure_current_revision(&transaction, job_id, content_id, revision)?;
    let exists: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM research_jobs WHERE job_id = ?1)",
        [job_id],
        |row| row.get(0),
    )?;
    if exists {
        return Err(StoreError::ResearchJobAlreadyExists(job_id.to_owned()));
    }
    transaction.execute(
        "INSERT INTO research_jobs
            (job_id, task, content_id, revision, max_attempts, status)
         VALUES (?1, ?2, ?3, ?4, ?5, 'queued')",
        params![job_id, task, content_id, revision, max_attempts],
    )?;
    transaction.commit()?;
    Ok(())
}

pub(crate) fn dispatch(
    connection: &mut Connection,
    owner: &str,
    now: i64,
    lease_millis: i64,
) -> Result<Option<ResearchJob>, StoreError> {
    dispatch_matching(connection, owner, now, lease_millis, None)
}

pub(crate) fn dispatch_by_id(
    connection: &mut Connection,
    job_id: &str,
    owner: &str,
    now: i64,
    lease_millis: i64,
) -> Result<Option<ResearchJob>, StoreError> {
    if job_id.is_empty() {
        return Err(StoreError::InvalidResearchJob(
            "job ID must be nonempty".to_owned(),
        ));
    }
    dispatch_matching(connection, owner, now, lease_millis, Some(job_id))
}

fn dispatch_matching(
    connection: &mut Connection,
    owner: &str,
    now: i64,
    lease_millis: i64,
    job_id: Option<&str>,
) -> Result<Option<ResearchJob>, StoreError> {
    if owner.is_empty() || lease_millis <= 0 {
        return Err(StoreError::InvalidResearchJob(
            "owner must be nonempty and lease duration must be positive".to_owned(),
        ));
    }
    let deadline = now.checked_add(lease_millis).ok_or_else(|| {
        StoreError::InvalidResearchJob("lease deadline exceeds the supported range".to_owned())
    })?;

    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute(
        "UPDATE research_jobs
         SET status = 'stale'
         WHERE status IN ('queued', 'running')
           AND NOT EXISTS (
               SELECT 1 FROM entries
               WHERE entries.entry_id = research_jobs.content_id
                 AND entries.revision = research_jobs.revision
           )
           AND (?1 IS NULL OR job_id = ?1)",
        [job_id],
    )?;
    transaction.execute(
        "UPDATE research_jobs SET status = 'exhausted'
         WHERE status IN ('queued', 'running') AND attempt >= max_attempts
           AND (status = 'queued' OR deadline <= ?1)
           AND (?2 IS NULL OR job_id = ?2)",
        params![now, job_id],
    )?;

    let job_id: Option<String> = transaction
        .query_row(
            "SELECT job_id FROM research_jobs
             WHERE attempt < max_attempts
               AND (status = 'queued' OR (status = 'running' AND deadline <= ?1))
               AND (?2 IS NULL OR job_id = ?2)
             ORDER BY rowid LIMIT 1",
            params![now, job_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(job_id) = job_id else {
        transaction.commit()?;
        return Ok(None);
    };

    let updated = transaction.execute(
        "UPDATE research_jobs
         SET status = 'running', owner = ?1, attempt = attempt + 1, deadline = ?2
         WHERE job_id = ?3 AND attempt < max_attempts
           AND (status = 'queued' OR (status = 'running' AND deadline <= ?4))",
        params![owner, deadline, job_id, now],
    )?;
    if updated != 1 {
        return Err(StoreError::CorruptDatabase(
            "selected research job could not be claimed".to_owned(),
        ));
    }
    let job = load_job(&transaction, &job_id)?;
    transaction.commit()?;
    Ok(Some(job))
}

pub(crate) fn checkpoint(
    connection: &mut Connection,
    job_id: &str,
    owner: &str,
    attempt: u32,
    cursor: &str,
    now: i64,
) -> Result<(), StoreError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let job = load_job(&transaction, job_id)?;
    validate_lease(&transaction, &job, owner, attempt, now)?;
    let updated = transaction.execute(
        "UPDATE research_jobs SET cursor = ?1
         WHERE job_id = ?2 AND status = 'running' AND owner = ?3 AND attempt = ?4
           AND deadline > ?5",
        params![cursor, job_id, owner, i64::from(attempt), now],
    )?;
    if updated != 1 {
        return Err(StoreError::StaleResearchAttempt(job_id.to_owned()));
    }
    transaction.commit()?;
    Ok(())
}

pub(crate) fn retry(
    connection: &mut Connection,
    job_id: &str,
    owner: &str,
    attempt: u32,
    now: i64,
) -> Result<(), StoreError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let job = load_job(&transaction, job_id)?;
    validate_lease(&transaction, &job, owner, attempt, now)?;
    let status = if attempt >= job.max_attempts {
        "exhausted"
    } else {
        "queued"
    };
    let (owner, deadline) = if status == "queued" {
        (None, None)
    } else {
        (job.owner.as_deref(), job.deadline)
    };
    let updated = transaction.execute(
        "UPDATE research_jobs SET status = ?1, owner = ?2, deadline = ?3
         WHERE job_id = ?4 AND status = 'running' AND owner = ?5 AND attempt = ?6",
        params![
            status,
            owner,
            deadline,
            job_id,
            job.owner,
            i64::from(attempt)
        ],
    )?;
    if updated != 1 {
        return Err(StoreError::StaleResearchAttempt(job_id.to_owned()));
    }
    transaction.commit()?;
    Ok(())
}

pub(crate) fn complete(
    connection: &mut Connection,
    job_id: &str,
    owner: &str,
    attempt: u32,
    output: &[u8],
    now: i64,
) -> Result<String, StoreError> {
    let output_hash = research_output_digest(output);
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let job = load_job(&transaction, job_id)?;
    if job.status == ResearchJobStatus::Completed {
        if job.owner.as_deref() == Some(owner)
            && job.attempt == attempt
            && job.output_hash.as_deref() == Some(output_hash.as_str())
        {
            transaction.commit()?;
            return Ok(output_hash);
        }
        return Err(StoreError::ResearchJobCompletionConflict(job_id.to_owned()));
    }
    validate_lease(&transaction, &job, owner, attempt, now)?;
    let updated = transaction.execute(
        "UPDATE research_jobs SET status = 'completed', output_hash = ?1
         WHERE job_id = ?2 AND status = 'running' AND owner = ?3 AND attempt = ?4
           AND deadline > ?5",
        params![output_hash, job_id, owner, i64::from(attempt), now],
    )?;
    if updated != 1 {
        return Err(StoreError::StaleResearchAttempt(job_id.to_owned()));
    }
    transaction.commit()?;
    Ok(output_hash)
}

pub(crate) fn cancel(connection: &mut Connection, job_id: &str) -> Result<(), StoreError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let exists: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM research_jobs WHERE job_id = ?1)",
        [job_id],
        |row| row.get(0),
    )?;
    if !exists {
        return Err(StoreError::NotFound(format!("research job {job_id}")));
    }
    transaction.execute(
        "UPDATE research_jobs SET status = 'cancelled'
         WHERE job_id = ?1 AND status IN ('queued', 'running')",
        [job_id],
    )?;
    transaction.commit()?;
    Ok(())
}

pub(crate) fn get(connection: &Connection, job_id: &str) -> Result<ResearchJob, StoreError> {
    load_job(connection, job_id)
}

fn load_job(connection: &Connection, job_id: &str) -> Result<ResearchJob, StoreError> {
    connection
        .query_row(
            &format!("SELECT {JOB_COLUMNS} FROM research_jobs WHERE job_id = ?1"),
            [job_id],
            decode_job,
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(format!("research job {job_id}")))
}

fn decode_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<ResearchJob> {
    let status: String = row.get(10)?;
    let status = match status.as_str() {
        "queued" => ResearchJobStatus::Queued,
        "running" => ResearchJobStatus::Running,
        "completed" => ResearchJobStatus::Completed,
        "cancelled" => ResearchJobStatus::Cancelled,
        "exhausted" => ResearchJobStatus::Exhausted,
        "stale" => ResearchJobStatus::Stale,
        _ => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                10,
                rusqlite::types::Type::Text,
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("unknown research job status {status}"),
                )),
            ))
        }
    };
    let attempt: i64 = row.get(5)?;
    let max_attempts: i64 = row.get(6)?;
    Ok(ResearchJob {
        id: row.get(0)?,
        task: row.get(1)?,
        content_id: row.get(2)?,
        owner: row.get(3)?,
        revision: row.get(4)?,
        attempt: u32::try_from(attempt).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                5,
                rusqlite::types::Type::Integer,
                Box::new(error),
            )
        })?,
        max_attempts: u32::try_from(max_attempts).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                6,
                rusqlite::types::Type::Integer,
                Box::new(error),
            )
        })?,
        deadline: row.get(7)?,
        cursor: row.get(8)?,
        output_hash: row.get(9)?,
        status,
    })
}

pub(crate) fn validate_lease(
    connection: &Connection,
    job: &ResearchJob,
    owner: &str,
    attempt: u32,
    now: i64,
) -> Result<(), StoreError> {
    if job.status != ResearchJobStatus::Running
        || job.owner.as_deref() != Some(owner)
        || job.attempt != attempt
        || job.deadline.is_none_or(|deadline| deadline <= now)
    {
        return Err(StoreError::StaleResearchAttempt(job.id.clone()));
    }
    match ensure_current_revision(connection, &job.id, &job.content_id, job.revision) {
        Err(StoreError::NotFound(_)) => Err(StoreError::RevisedResearchContent(job.id.clone())),
        result => result,
    }
}

fn ensure_current_revision(
    connection: &Connection,
    job_id: &str,
    content_id: &str,
    revision: i64,
) -> Result<(), StoreError> {
    let current_revision: Option<i64> = connection
        .query_row(
            "SELECT revision FROM entries WHERE entry_id = ?1",
            [content_id],
            |row| row.get(0),
        )
        .optional()?;
    match current_revision {
        None => Err(StoreError::NotFound(format!("entry {content_id}"))),
        Some(current) if current != revision => {
            Err(StoreError::RevisedResearchContent(job_id.to_owned()))
        }
        Some(_) => Ok(()),
    }
}

/// SHA-256 identifier used for staging and completing a research result.
pub fn research_output_digest(output: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(64);
    for byte in Sha256::digest(output) {
        encoded.push(char::from(HEX[usize::from(byte >> 4)]));
        encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    encoded
}
