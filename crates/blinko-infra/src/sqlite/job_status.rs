//! Job status for the embedded engine.
//!
//! PostgreSQL answers with one statement that aggregates counts and recent rows into a
//! single JSON document, so both halves come from the same MVCC snapshot. SQLite has no
//! equivalent single-statement form without `json_group_object` gymnastics, so this
//! uses two queries: states first, then the recent rows.
//!
//! The difference is only observable while a job is being settled - the counts may
//! describe a moment one statement older than the list. For a status surface that is
//! acceptable, and it is recorded here rather than left for someone to discover by
//! comparing two responses.
use std::collections::BTreeMap;

use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    application::job_status::{JobStatus, JobSummary},
    ports::job_status::JobStatusRepository,
};
use sqlx::SqlitePool;

pub struct SqliteStatusRepository(pub SqlitePool);

#[async_trait]
impl JobStatusRepository for SqliteStatusRepository {
    async fn status(&self) -> AppResult<JobStatus> {
        let rows: Vec<(String, i64)> =
            sqlx::query_as(r#"SELECT state, count(*) FROM "jobs" GROUP BY state"#)
                .fetch_all(&self.0)
                .await
                .map_err(|_| AppError::Internal("could not load job status".into()))?;
        let counts: BTreeMap<String, i64> = rows.into_iter().collect();

        let recent: Vec<(i64, String, String, i64)> = sqlx::query_as(
            r#"SELECT id, kind, state, attempts FROM "jobs" ORDER BY id DESC LIMIT 100"#,
        )
        .fetch_all(&self.0)
        .await
        .map_err(|_| AppError::Internal("could not load job status".into()))?;

        Ok(JobStatus {
            counts,
            recent: recent
                .into_iter()
                .map(|(id, kind, state, attempts)| JobSummary {
                    id,
                    kind,
                    state,
                    attempts: i32::try_from(attempts).unwrap_or(i32::MAX),
                })
                .collect(),
        })
    }
}
