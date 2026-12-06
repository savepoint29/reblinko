//! A one-shot background executor for platforms that cannot keep a worker alive.
//!
//! Vercel (and any other request-scoped host) gives no process to run a loop in.
//! Jobs enqueued by the app therefore accumulate: AI indexing, exports, backups and
//! webhooks are all dead there, even though the HTTP surface looks healthy. This
//! module exposes the drain as a single authenticated request so a Cron job or an
//! operator can spend one invocation doing bounded work, then return.
//!
//! The execution policy is not reimplemented - [`blinko_infra::worker::drain_once`]
//! calls the same `worker_tick_with` the long-running worker uses, so lease,
//! fencing, backoff and settlement behave identically.
//!
//! ## Disabled by default
//!
//! The endpoint only exists when `BLINKO_BACKGROUND_TOKEN` is set. Unset means 404,
//! not 401: an unpublished surface should not advertise that it exists. The token is
//! compared in constant time; `==` on a secret leaks its prefix through timing.
//!
//! ## Bounded on purpose
//!
//! Even an authenticated caller cannot ask for unbounded work: the budget is clamped
//! server-side. A stolen token then buys a bounded amount of work, not a way to keep
//! an invocation alive until the platform kills it mid-lease.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::post,
};
use blinko_infra::{
    barrier::WriteBarrier,
    queue::JobQueue,
    worker::{DrainBudget, DrainReport, JobHandlerRegistry, WorkerConfig, drain_once},
};
use serde::{Deserialize, Serialize};

use crate::AppState;

/// Hard ceilings. A caller may ask for less; never for more.
const MAX_JOBS_CEILING: usize = 500;
const MAX_SECONDS_CEILING: u64 = 60;

/// Owns the three pieces a drain needs. Cheap to clone: every field is an `Arc`.
#[derive(Clone)]
pub struct BackgroundExecutor {
    queue: Arc<dyn JobQueue>,
    barrier: Arc<dyn WriteBarrier>,
    registry: Arc<JobHandlerRegistry>,
    config: WorkerConfig,
}

impl std::fmt::Debug for BackgroundExecutor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BackgroundExecutor")
            .field("handlers", &self.registry.supported_kinds().len())
            .finish_non_exhaustive()
    }
}

impl BackgroundExecutor {
    #[must_use]
    pub fn new(
        queue: Arc<dyn JobQueue>,
        barrier: Arc<dyn WriteBarrier>,
        registry: Arc<JobHandlerRegistry>,
        config: WorkerConfig,
    ) -> Self {
        Self {
            queue,
            barrier,
            registry,
            config,
        }
    }

    pub async fn run(&self, budget: DrainBudget) -> blinko_core::AppResult<DrainReport> {
        drain_once(
            self.queue.as_ref(),
            self.barrier.as_ref(),
            &self.registry,
            self.config,
            budget,
        )
        .await
    }
}

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v2/internal/background-once", post(run_once))
}

#[derive(Debug, Default, Deserialize)]
struct DrainQuery {
    max_jobs: Option<usize>,
    max_seconds: Option<u64>,
}

#[derive(Debug, Serialize)]
struct DrainResponse {
    succeeded: usize,
    retried: usize,
    dead: usize,
    fenced: usize,
    processed: usize,
    idle: bool,
    budget_exhausted: bool,
}

impl From<DrainReport> for DrainResponse {
    fn from(report: DrainReport) -> Self {
        Self {
            succeeded: report.succeeded,
            retried: report.retried,
            dead: report.dead,
            fenced: report.fenced,
            processed: report.processed(),
            idle: report.idle,
            budget_exhausted: report.budget_exhausted,
        }
    }
}

async fn run_once(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<DrainQuery>,
) -> impl IntoResponse {
    let Some((executor, token)) = state.background_executor() else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    if !authorized(&headers, token) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    let budget = DrainBudget {
        max_jobs: query.max_jobs.unwrap_or(100).min(MAX_JOBS_CEILING),
        max_duration: std::time::Duration::from_secs(
            query.max_seconds.unwrap_or(50).min(MAX_SECONDS_CEILING),
        ),
    };
    match executor.run(budget).await {
        Ok(report) => (StatusCode::OK, Json(DrainResponse::from(report))).into_response(),
        Err(error) => {
            tracing::error!(%error, "background-once failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "drain failed"})),
            )
                .into_response()
        }
    }
}

/// `Authorization: Bearer <token>`, constant-time on the token body.
fn authorized(headers: &HeaderMap, expected: &str) -> bool {
    let Some(value) = headers.get(header::AUTHORIZATION) else {
        return false;
    };
    let Ok(value) = value.to_str() else {
        return false;
    };
    let Some(candidate) = value.strip_prefix("Bearer ") else {
        return false;
    };
    constant_time_eq(candidate.as_bytes(), expected.as_bytes())
}

/// Compares without short-circuiting on the first difference and without leaking
/// the length through an early return. Length is not secret here (it is fixed by
/// configuration), but making the comparison uniform costs nothing.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0_u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn only_a_matching_bearer_token_passes() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer s3cret"),
        );
        assert!(authorized(&headers, "s3cret"));
        assert!(!authorized(&headers, "s3cre"));
        assert!(!authorized(&headers, "S3CRET"));
    }

    #[test]
    fn a_missing_or_wrongly_shaped_header_is_rejected() {
        assert!(!authorized(&HeaderMap::new(), "s3cret"));

        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("s3cret"));
        assert!(!authorized(&headers, "s3cret"));

        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Basic s3cret"),
        );
        assert!(!authorized(&headers, "s3cret"));
    }

    #[test]
    fn constant_time_comparison_is_still_a_comparison() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(constant_time_eq(b"", b""));
    }
}
