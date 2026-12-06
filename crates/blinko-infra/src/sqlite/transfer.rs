//! Portable note import and export on the embedded engine.
//!
//! The wire format is not redefined here. [`crate::operations::transfer::normalized`]
//! computes the source digest, [`blinko_core::domain::operations::source_disposition`]
//! decides new/duplicate/conflict, and
//! [`crate::operations::transfer::bounded_export_json`] writes the document. Sharing
//! those means an export from here is importable by PostgreSQL and vice versa, which
//! is the only property that makes a "portable" format worth having. What is
//! engine-specific is the storage: `TEXT` columns for JSON and UUIDs, epoch
//! milliseconds for time, and SQLite's single write lock in place of PostgreSQL's
//! advisory locks.
//!
//! ## Timestamps lose their microseconds, and that is recorded rather than hidden
//!
//! PostgreSQL stores microseconds and exports `...T12:34:56.123456Z`. This engine
//! stores epoch milliseconds, so it exports `...T12:34:56.123000Z` and an import of a
//! PostgreSQL export truncates the last three digits. That is a real loss, so it is
//! not silent: a truncated import adds a warning to the preview, and every imported
//! note records both the digest of what arrived (`source_digest`) and the digest of
//! what was actually stored (`export_digest`).
//!
//! The second digest is what keeps re-import working. A client that exports from here
//! and imports the file back presents a digest computed over the truncated timestamp;
//! comparing only against `source_digest` would report a conflict with itself. This
//! matches PostgreSQL's `export_digest` column, which exists for the same reason.
//!
//! ## Archive imports are refused, not approximated
//!
//! ZIP imports and exports carry attachment bytes and depend on the storage profile
//! abstraction, which this engine does not have. [`Repository::create_export`]
//! rejects `zip` and the transfer routes answer 503 with that reason. Accepting the
//! request and dropping the attachments would produce an export that looks complete
//! and is not.

use blinko_contract::operations::{
    ImportPreviewResponse, NotesTransfer, TransferExportRequest, TransferNote as Dto,
};
use blinko_core::{
    AppError, AppResult,
    domain::{
        note::{NewNote, NoteRelations},
        operations::{
            Operation, PortableBatch, PortableNote, TransferNote, source_disposition,
            validate_portable_batch,
        },
    },
    ports::operations::OperationsRepository,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Row as _, Sqlite, SqlitePool, Transaction};
use std::collections::BTreeSet;
use uuid::Uuid;

use super::notes::{NoteFlags, create_imported_in_transaction};
use super::operations::{Repository, assert_live_lease, db, invalid, lease_is_live, now_millis};
use crate::{
    jobs::ClaimedJob,
    operations::transfer::{JsonExport, bounded_export_json, measure_json, normalized},
};

/// The same public limit PostgreSQL enforces. A larger import is not refused because
/// the engine cannot store it; it is refused because two engines with different limits
/// would let a file work on one and fail on the other.
pub const MAX_JSON_BYTES: usize = 8 * 1024 * 1024;

/// Bound from the domain validator, repeated here so a rejection can name the limit.
const MAX_NOTES: usize = 1000;

/// How long a preflight stays submittable. Matches PostgreSQL's `expires_in_seconds`.
const PREVIEW_TTL_MILLIS: i64 = 30 * 60 * 1000;

// ---------------------------------------------------------------------------
// Time
// ---------------------------------------------------------------------------

/// Formats epoch milliseconds the way PostgreSQL's exporter does: six fractional
/// digits and a `Z`.
///
/// The last three digits are always `000` because this engine cannot store more. The
/// six-digit shape is kept anyway - a consumer parsing the interchange format should
/// not have to handle two precisions depending on which engine produced the file.
pub(super) fn format_timestamp(timestamp_ms: i64) -> AppResult<String> {
    DateTime::<Utc>::from_timestamp_millis(timestamp_ms)
        .map(|instant| instant.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string())
        .ok_or_else(|| invalid("note date outside the representable range"))
}

/// Parses an RFC3339 timestamp with an offset and returns it as UTC milliseconds.
///
/// Returns `Ok((millis, truncated))` where `truncated` says whether the input carried
/// sub-millisecond precision that this engine cannot keep. The caller turns that into a
/// warning instead of letting the export look lossless.
pub(super) fn parse_timestamp(text: &str) -> AppResult<(i64, bool)> {
    let instant = DateTime::parse_from_rfc3339(text)
        .map_err(|_| invalid("timestamp must be RFC3339 with an offset"))?;
    let truncated = instant.timestamp_subsec_nanos() % 1_000_000 != 0;
    Ok((instant.timestamp_millis(), truncated))
}

/// Renders a stored note as the flat object the portable format expects.
///
/// Built through the contract DTO rather than a hand-written `json!` so the field
/// names come from the same `serde` attributes an importer deserializes with. A
/// hand-written object is how `sortOrder` and `sort_order` end up disagreeing.
fn note_json(note: &TransferNote) -> Value {
    let dto = Dto {
        content: note.content.clone(),
        note_type: note.note_type,
        is_archived: note.is_archived,
        is_recycle: note.is_recycle,
        is_top: note.is_top,
        is_reviewed: note.is_reviewed,
        metadata: note.metadata.clone(),
        sort_order: note.sort_order,
    };
    serde_json::to_value(dto).expect("a DTO of plain fields always serializes")
}

fn db_error(error: sqlx::Error) -> AppError {
    db(error)
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Parses an uploaded JSON document into a normalized batch.
///
/// Accepts the two formats the PostgreSQL importer accepts, and applies the same
/// version rules: v2 requires an explicit `version: 2`, a source namespace and no
/// unknown top-level fields. Being stricter than necessary here is deliberate - a v2
/// document with a misspelled field would otherwise import with that field dropped and
/// nobody the wiser.
pub async fn parse_json(pool: &SqlitePool, bytes: &[u8]) -> AppResult<PortableBatch> {
    if bytes.len() > MAX_JSON_BYTES {
        return Err(invalid("import exceeds 8 MiB"));
    }
    let mut value: Value =
        serde_json::from_slice(bytes).map_err(|_| invalid("invalid notes JSON"))?;
    let format = value["format"].as_str().unwrap_or("").to_owned();
    let attachment_namespace = value
        .get("attachment_namespace")
        .and_then(Value::as_str)
        .map(str::to_owned);

    let mut warnings = vec![
        "JSON does not contain attachment bytes; attachment links and external \
         resources are dependencies. Use ZIP for attachments."
            .to_owned(),
    ];
    let mut notes = Vec::new();
    let mut truncated = false;

    if format == "blinko-notes-v1" {
        let input: NotesTransfer =
            serde_json::from_value(value).map_err(|_| invalid("invalid v1 note fields"))?;
        // v1 carries no per-note identity, so the digest of the document is the
        // best available namespace and the index is the source id. Same as
        // PostgreSQL: re-importing the identical file is idempotent, re-importing an
        // edited one conflicts.
        let digest = hex::encode(Sha256::digest(
            serde_json::to_vec(&input).map_err(|_| invalid("invalid v1 input"))?,
        ));
        warnings.push("JSON v1 has no original timestamps; import time is used.".to_owned());
        for (index, entry) in input.notes.into_iter().enumerate() {
            notes.push(normalized(
                format!("v1:{digest}"),
                index.to_string(),
                None,
                None,
                from_dto(entry),
            )?);
        }
    } else if format == "blinko-notes-v2" {
        let object = value
            .as_object_mut()
            .ok_or_else(|| invalid("expected notes object"))?;
        let known = [
            "format",
            "version",
            "source_namespace",
            "attachment_namespace",
            "notes",
        ];
        if object.keys().any(|key| !known.contains(&key.as_str()))
            || object.get("version").and_then(Value::as_u64) != Some(2)
        {
            return Err(invalid("invalid v2 version or fields"));
        }
        let namespace = object
            .get("source_namespace")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("missing source namespace"))?
            .to_owned();
        let entries = object
            .remove("notes")
            .and_then(|value| value.as_array().cloned())
            .ok_or_else(|| invalid("missing notes"))?;
        if namespace.is_empty()
            || namespace.len() > 256
            || entries.is_empty()
            || entries.len() > MAX_NOTES
        {
            return Err(invalid("invalid namespace or note count"));
        }
        for mut entry in entries {
            let object = entry
                .as_object_mut()
                .ok_or_else(|| invalid("invalid portable note"))?;
            let source = object
                .remove("source_id")
                .and_then(|value| value.as_str().map(str::to_owned))
                .ok_or_else(|| invalid("missing source id"))?;
            let entry_namespace = match object.remove("source_namespace") {
                None | Some(Value::Null) => namespace.clone(),
                Some(Value::String(text)) => text,
                _ => return Err(invalid("invalid source namespace")),
            };
            let created = optional_timestamp(object.remove("created_at"), &mut truncated)?;
            let updated = optional_timestamp(object.remove("updated_at"), &mut truncated)?;
            let dto: Dto =
                serde_json::from_value(entry).map_err(|_| invalid("invalid v2 note fields"))?;
            notes.push(normalized(
                entry_namespace,
                source,
                created,
                updated,
                from_dto(dto),
            )?);
        }
    } else {
        return Err(invalid("unsupported import format"));
    }

    validate_portable_batch(&PortableBatch {
        notes: notes.clone(),
        warnings: vec![],
    })?;

    if truncated {
        // Naming the consequence, not just the mechanism: the user is about to lose
        // sub-millisecond precision and the export they take afterwards will not
        // reproduce the file they imported.
        warnings.push(
            "Timestamps were truncated to milliseconds: this engine stores epoch \
             milliseconds, so microseconds in the source file are dropped."
                .to_owned(),
        );
    }

    // Stable attachment references name a catalog, and importing them into a
    // different one would leave links pointing at attachments that are not here.
    // PostgreSQL checks the same way and for the same reason.
    let mut stable_dependencies = false;
    for note in &notes {
        if note.note.content.contains("/api/v2/resources/") {
            stable_dependencies = crate::operations::markdown::links(&note.note.content)?
                .iter()
                .any(|(_, dest)| {
                    dest.starts_with("/api/v2/resources/") && dest.ends_with("/content")
                });
        }
        if stable_dependencies {
            break;
        }
    }
    if stable_dependencies {
        let local: String = sqlx::query_scalar::<Sqlite, String>(
            r#"SELECT "namespace" FROM "portable_transfer_namespace" WHERE "id"=1"#,
        )
        .fetch_one(pool)
        .await
        .map_err(db_error)?;
        if attachment_namespace.as_deref() != Some(local.as_str()) {
            return Err(invalid(
                "JSON stable attachment references belong to another or unknown \
                 catalog; use ZIP to migrate attachment bytes safely",
            ));
        }
    }

    let dependency = regex::Regex::new(
        r#"(?:/api/(?:file|s3file|storage|v2/resources)/[^\s)<>"]+|https?://[^\s)<>"]+)"#,
    )
    .expect("constant dependency syntax");
    let references = notes
        .iter()
        .flat_map(|note| {
            dependency
                .find_iter(&note.note.content)
                .map(|found| found.as_str().to_owned())
        })
        .collect::<BTreeSet<_>>();
    if !references.is_empty() {
        warnings.push(format!(
            "{} attachment or external resource dependencies are not carried in this JSON.",
            references.len()
        ));
        for reference in references.iter().take(20) {
            warnings.push(format!("Unbundled dependency: {reference}"));
        }
        if references.len() > 20 {
            warnings.push("Only the first 20 dependencies are listed.".to_owned());
        }
    }

    Ok(PortableBatch { notes, warnings })
}

/// Validates one optional timestamp and reports whether milliseconds were lost.
fn optional_timestamp(value: Option<Value>, truncated: &mut bool) -> AppResult<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let text = value
        .as_str()
        .ok_or_else(|| invalid("missing original timestamp"))?;
    let (millis, lost) = parse_timestamp(text)?;
    *truncated |= lost;
    // Round-trip through the millisecond value so the digest covers what will
    // actually be stored, not what was written in the file.
    Ok(Some(format_timestamp(millis)?))
}

fn from_dto(note: Dto) -> TransferNote {
    crate::operations::from_dto(note)
}

// ---------------------------------------------------------------------------
// Preflight and submission
// ---------------------------------------------------------------------------

impl Repository {
    pub async fn preflight_json(
        &self,
        owner: i64,
        bytes: &[u8],
    ) -> AppResult<ImportPreviewResponse> {
        let batch = parse_json(&self.pool, bytes).await?;
        self.preflight_batch(owner, &batch).await
    }

    /// Counts what the batch would do without writing any notes.
    ///
    /// The counts come from `portable_note_sources`, so "duplicate" means "this exact
    /// source was already applied", not "the text looks similar". A conflict is a
    /// source that was applied before but now arrives with a different digest - which
    /// is a decision for the user, not something an importer should resolve by
    /// overwriting.
    pub async fn preflight_batch(
        &self,
        owner: i64,
        batch: &PortableBatch,
    ) -> AppResult<ImportPreviewResponse> {
        validate_portable_batch(batch)?;
        let mut preview = ImportPreviewResponse {
            preview_id: Uuid::new_v4().to_string(),
            new_count: 0,
            duplicate_count: 0,
            conflict_count: 0,
            warnings: batch.warnings.clone(),
            expires_in_seconds: (PREVIEW_TTL_MILLIS / 1000) as i32,
        };

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        for note in &batch.notes {
            let prior = prior_source(&mut tx, owner, note).await?;
            match source_disposition(
                prior.as_ref().map(|(digest, _)| digest.as_str()),
                &note.source_digest,
            ) {
                blinko_core::domain::operations::SourceDisposition::New => {
                    preview.new_count += 1;
                }
                blinko_core::domain::operations::SourceDisposition::Duplicate => {
                    preview.duplicate_count += 1;
                }
                blinko_core::domain::operations::SourceDisposition::Conflict => {
                    preview.conflict_count += 1;
                }
            }
        }

        let input =
            serde_json::to_string(batch).map_err(|_| invalid("invalid normalized batch"))?;
        measure_json(&input, 272 * 1024 * 1024)?;
        let now = now_millis();
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "portable_transfer_previews"("id","owner_id","input","created_at","expires_at")
               VALUES(?,?,?,?,?)"#,
        )
        .bind(&preview.preview_id)
        .bind(owner)
        .bind(&input)
        .bind(now)
        .bind(now.saturating_add(PREVIEW_TTL_MILLIS))
        .execute(&mut *tx)
        .await
        .map_err(db)?;

        // Expired previews hold up to 272 MiB of normalized input each. Removing them
        // here rather than on a timer means the cost is paid by the request that
        // creates the next one.
        sqlx::query::<Sqlite>(
            r#"DELETE FROM "portable_transfer_previews" WHERE "expires_at"<? AND "operation_id" IS NULL"#,
        )
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(db)?;

        tx.commit().await.map_err(db)?;
        Ok(preview)
    }

    /// Turns a preview into an `import.notes` operation and its job.
    ///
    /// Submitting twice returns the operation the first submit created. A client that
    /// retries after a timeout must not queue the same thousand notes twice, and the
    /// `operation_id` column is what makes that possible without a second idempotency
    /// key.
    pub async fn submit_import_preview(&self, owner: i64, id: Uuid) -> AppResult<Operation> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let row = sqlx::query(
            r#"SELECT "input","operation_id" FROM "portable_transfer_previews"
                WHERE "id"=? AND "owner_id"=? AND "expires_at">?"#,
        )
        .bind(id.to_string())
        .bind(owner)
        .bind(now_millis())
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        let row = row.ok_or_else(|| AppError::NotFound("preview unavailable or expired".into()))?;
        let input: String = row.try_get("input").map_err(db)?;
        let existing: Option<String> = row.try_get("operation_id").map_err(db)?;
        if let Some(existing) = existing {
            let existing = Uuid::parse_str(&existing)
                .map_err(|_| invalid("preview operation is not a UUID"))?;
            tx.commit().await.map_err(db)?;
            return <Self as OperationsRepository>::find(self, owner, existing)
                .await?
                .ok_or_else(|| invalid("preview operation unavailable"));
        }

        let active = self.active_operation_count(&mut tx, owner).await?;
        if active >= 4 {
            return Err(invalid("at most four active data operations per account"));
        }
        let total = serde_json::from_str::<PortableBatch>(&input)
            .map_err(|_| invalid("invalid preview"))?
            .notes
            .len();
        let total = i32::try_from(total).map_err(|_| invalid("invalid preview"))?;

        let op = Uuid::new_v4();
        let job = self
            .enqueue_operation_job(&mut tx, "import.notes", op)
            .await?;
        let row: super::operations::Row = sqlx::query_as::<Sqlite, super::operations::Row>(
            &format!(
                r#"INSERT INTO "data_operations"("id","owner_id","kind","input","total","job_id","created_at","updated_at")
                   VALUES(?,?,'import.notes',?,?,?,?,?) RETURNING {}"#,
                super::operations::COLUMNS
            ),
        )
        .bind(op.to_string())
        .bind(owner)
        .bind(&input)
        .bind(total)
        .bind(job)
        .bind(now_millis())
        .bind(now_millis())
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query::<Sqlite>(
            r#"UPDATE "portable_transfer_previews" SET "operation_id"=? WHERE "id"=?"#,
        )
        .bind(op.to_string())
        .bind(id.to_string())
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        row.into_operation()
    }

    /// Creates an `export.notes` operation and its job.
    pub async fn create_export(
        &self,
        owner: i64,
        request: &TransferExportRequest,
    ) -> AppResult<Operation> {
        let format = request.format.as_str();
        if !["json", "markdown", "zip"].contains(&format) {
            return Err(invalid("unsupported export format"));
        }
        if format == "zip" {
            return Err(AppError::unavailable(
                "operations",
                "ZIP export needs the attachment storage profile, which is not \
                 implemented for the embedded engine; use json",
            ));
        }
        if format == "markdown" && request.note_ids.as_ref().is_none_or(|ids| ids.len() != 1) {
            return Err(invalid("standalone Markdown requires one selected note"));
        }
        if let Some(ids) = &request.note_ids {
            if ids.is_empty() || ids.len() > MAX_NOTES {
                return Err(invalid("select 1..1000 notes"));
            }
            let count = count_owned_notes(&self.pool, owner, Some(ids)).await?;
            if count != ids.len() as i64 {
                return Err(AppError::NotFound("selected note unavailable".into()));
            }
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let active = self.active_operation_count(&mut tx, owner).await?;
        if active >= 4 {
            return Err(invalid("at most four active data operations per account"));
        }
        let op = Uuid::new_v4();
        let job = self
            .enqueue_operation_job(&mut tx, "export.notes", op)
            .await?;
        let input =
            serde_json::to_string(request).map_err(|_| invalid("invalid export request"))?;
        let row: super::operations::Row = sqlx::query_as::<Sqlite, super::operations::Row>(
            &format!(
                r#"INSERT INTO "data_operations"("id","owner_id","kind","input","job_id","created_at","updated_at")
                   VALUES(?,?,'export.notes',?,?,?,?) RETURNING {}"#,
                super::operations::COLUMNS
            ),
        )
        .bind(op.to_string())
        .bind(owner)
        .bind(&input)
        .bind(job)
        .bind(now_millis())
        .bind(now_millis())
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        row.into_operation()
    }

    /// Counts operations that can still move, ignoring ones whose job is already dead.
    ///
    /// A dead job can never advance its operation, so counting it would lock an
    /// account out of every future import until someone edited the database.
    async fn active_operation_count(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        owner: i64,
    ) -> AppResult<i64> {
        sqlx::query_scalar::<Sqlite, i64>(
            r#"SELECT count(*) FROM "data_operations"
                WHERE "owner_id"=? AND "state" IN ('pending','running')
                  AND NOT EXISTS(SELECT 1 FROM "jobs"
                                  WHERE "jobs"."id"="data_operations"."job_id"
                                    AND "jobs"."state"='dead')"#,
        )
        .bind(owner)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)
    }

    async fn enqueue_operation_job(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        kind: &str,
        operation: Uuid,
    ) -> AppResult<i64> {
        sqlx::query_scalar::<Sqlite, i64>(
            r#"INSERT INTO "jobs"("kind","payload","payload_version") VALUES(?,?,1) RETURNING "id""#,
        )
        .bind(kind)
        .bind(json!({"operation_id": operation.to_string()}).to_string())
        .fetch_one(&mut **tx)
        .await
        .map_err(db)
    }
}

/// The digest an incoming source is compared against, or `None` if it never arrived.
///
/// Mirrors PostgreSQL's `COALESCE(CASE WHEN archive_digest=$4 THEN archive_digest END,
/// export_digest)` selection: when the previously recorded export digest *is* the
/// incoming digest, this file is the one we exported, so it compares equal instead of
/// conflicting with the row that produced it.
async fn prior_source(
    tx: &mut Transaction<'_, Sqlite>,
    owner: i64,
    note: &PortableNote,
) -> AppResult<Option<(String, Option<i64>)>> {
    let row = sqlx::query(
        r#"SELECT "source_digest","export_digest","target_note_id"
             FROM "portable_note_sources"
            WHERE "owner_id"=? AND "source_namespace"=? AND "source_id"=?"#,
    )
    .bind(owner)
    .bind(&note.source_namespace)
    .bind(&note.source_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    let Some(row) = row else { return Ok(None) };
    let source: String = row.try_get("source_digest").map_err(db)?;
    let export: Option<String> = row.try_get("export_digest").map_err(db)?;
    let target: Option<i64> = row.try_get("target_note_id").map_err(db)?;
    let digest = if export.as_deref() == Some(note.source_digest.as_str()) {
        note.source_digest.clone()
    } else {
        source
    };
    Ok(Some((digest, target)))
}

async fn count_owned_notes(
    pool: &SqlitePool,
    owner: i64,
    ids: Option<&Vec<i64>>,
) -> AppResult<i64> {
    let sql = match ids {
        Some(ids) if !ids.is_empty() => format!(
            r#"SELECT count(*) FROM "notes" WHERE "accountId"=? AND "id" IN ({})"#,
            placeholders(ids.len())
        ),
        _ => r#"SELECT count(*) FROM "notes" WHERE "accountId"=?"#.to_owned(),
    };
    let mut query = sqlx::query_scalar::<Sqlite, i64>(&sql).bind(owner);
    if let Some(ids) = ids {
        for id in ids {
            query = query.bind(*id);
        }
    }
    query.fetch_one(pool).await.map_err(db)
}

fn placeholders(count: usize) -> String {
    std::iter::repeat_n("?", count)
        .collect::<Vec<_>>()
        .join(",")
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

impl super::operations::Handler {
    /// Applies a normalized batch, one source per transaction.
    ///
    /// Per-source transactions rather than one big one: a thousand-note import that
    /// fails on note 900 must keep the 899 already applied, because the operation's
    /// contract is "resumable under the next lease", not "all or nothing". The
    /// `data_operation_items` row written in the same transaction is the checkpoint,
    /// so a retry skips what is already done instead of re-deciding from the note
    /// table.
    ///
    /// PostgreSQL additionally takes `pg_advisory_xact_lock` on the source identity
    /// to serialise two concurrent imports of the same file. SQLite needs no
    /// equivalent: `BEGIN IMMEDIATE` takes the database write lock for the whole
    /// transaction, so no second writer can be inside one at the same time.
    pub(super) async fn import(&self, job: &ClaimedJob, id: Uuid) -> AppResult<()> {
        let row = sqlx::query(r#"SELECT "owner_id","input" FROM "data_operations" WHERE "id"=?"#)
            .bind(id.to_string())
            .fetch_one(&self.repository.pool)
            .await
            .map_err(db)?;
        let owner: i64 = row.try_get("owner_id").map_err(db)?;
        let input: String = row.try_get("input").map_err(db)?;
        let batch: PortableBatch = serde_json::from_str(&input)
            .map_err(|_| invalid("invalid persisted import payload"))?;

        for (position, portable) in batch.notes.iter().enumerate() {
            let index = i32::try_from(position).map_err(|_| invalid("invalid import index"))?;
            let mut tx = self
                .repository
                .pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(db)?;

            if !lease_is_live(&mut tx, job).await? {
                return Err(invalid("import lease expired"));
            }
            let state: String = sqlx::query_scalar::<Sqlite, String>(
                r#"SELECT "state" FROM "data_operations" WHERE "id"=?"#,
            )
            .bind(id.to_string())
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
            if state == "cancelled" {
                // Cancellation is a decision, not a failure: the notes already applied
                // stay applied and the operation ends without an error code.
                return Ok(());
            }
            if state != "running" {
                return Err(invalid("import no longer running"));
            }

            let done = sqlx::query_scalar::<Sqlite, bool>(
                r#"SELECT EXISTS(SELECT 1 FROM "data_operation_items"
                                  WHERE "operation_id"=? AND "source_index"=?)"#,
            )
            .bind(id.to_string())
            .bind(index)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
            if done {
                continue;
            }

            let prior = prior_source(&mut tx, owner, portable).await?;
            if let Some((digest, target)) = prior {
                let outcome = if digest == portable.source_digest {
                    "duplicate"
                } else {
                    "conflict"
                };
                sqlx::query::<Sqlite>(
                    r#"INSERT INTO "data_operation_items"("operation_id","source_index","target_note_id","outcome")
                       VALUES(?,?,?,?)"#,
                )
                .bind(id.to_string())
                .bind(index)
                .bind(target)
                .bind(outcome)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
                checkpoint(&mut tx, id, job, index + 1).await?;
                tx.commit().await.map_err(db)?;
                continue;
            }

            let created_at = portable
                .created_at
                .as_deref()
                .map(parse_timestamp)
                .transpose()?
                .map(|(millis, _)| millis);
            let updated_at = portable
                .updated_at
                .as_deref()
                .map(parse_timestamp)
                .transpose()?
                .map(|(millis, _)| millis);
            let note = NewNote {
                created_at_millis: created_at,
                updated_at_millis: updated_at,
                content: portable.note.content.clone(),
                note_type: portable.note.note_type,
                is_share: false,
                is_top: portable.note.is_top,
                metadata: portable.note.metadata.clone(),
                sort_order: portable.note.sort_order,
            };
            let flags = NoteFlags {
                is_archived: portable.note.is_archived,
                is_recycle: portable.note.is_recycle,
                is_reviewed: portable.note.is_reviewed,
            };
            let relations = NoteRelations {
                references: None,
                attachment_paths: Vec::new(),
            };
            let created =
                create_imported_in_transaction(&mut tx, owner, &note, flags, &relations).await?;

            // The digest of what was actually stored, which differs from the incoming
            // digest whenever this engine changed something - in practice, whenever the
            // source timestamp had microseconds. Recording it is what lets the client
            // re-import its own export without being told it conflicts with itself.
            let export_digest = normalized(
                portable.source_namespace.clone(),
                portable.source_id.clone(),
                Some(format_timestamp(created.created_at_millis)?),
                Some(format_timestamp(created.updated_at_millis)?),
                TransferNote {
                    content: created.content.clone(),
                    note_type: created.note_type,
                    is_archived: created.is_archived,
                    is_recycle: created.is_recycle,
                    is_top: created.is_top,
                    is_reviewed: created.is_reviewed,
                    metadata: created.metadata.clone(),
                    sort_order: created.sort_order,
                },
            )?
            .source_digest;

            sqlx::query::<Sqlite>(
                r#"INSERT INTO "portable_note_sources"(
                     "owner_id","source_namespace","source_id","source_digest",
                     "target_note_id","export_digest","created_at")
                   VALUES(?,?,?,?,?,?,?)"#,
            )
            .bind(owner)
            .bind(&portable.source_namespace)
            .bind(&portable.source_id)
            .bind(&portable.source_digest)
            .bind(created.id)
            .bind(&export_digest)
            .bind(now_millis())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            sqlx::query::<Sqlite>(
                r#"INSERT INTO "data_operation_items"("operation_id","source_index","target_note_id","outcome")
                   VALUES(?,?,?,'new')"#,
            )
            .bind(id.to_string())
            .bind(index)
            .bind(created.id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
            checkpoint(&mut tx, id, job, index + 1).await?;
            tx.commit().await.map_err(db)?;
        }

        self.repository.prepare().await?;
        let items = sqlx::query(
            r#"SELECT "source_index","outcome" FROM "data_operation_items"
                WHERE "operation_id"=? ORDER BY "source_index""#,
        )
        .bind(id.to_string())
        .fetch_all(&self.repository.pool)
        .await
        .map_err(db)?;
        let mut outcomes = Vec::with_capacity(items.len());
        for item in items {
            let index: i64 = item.try_get("source_index").map_err(db)?;
            let outcome: String = item.try_get("outcome").map_err(db)?;
            let source = batch
                .notes
                .get(usize::try_from(index).unwrap_or(usize::MAX))
                .ok_or_else(|| invalid("import checkpoint refers to a missing source"))?;
            outcomes.push(json!({
                "source_index": index,
                "source_namespace": source.source_namespace,
                "source_id": source.source_id,
                "outcome": outcome,
            }));
        }
        let bytes = serde_json::to_vec(&json!({
            "operation_id": id,
            "warnings": batch.warnings,
            "items": outcomes,
        }))
        .map_err(|_| invalid("cannot serialize import report"))?;
        let staged = self.repository.staging_path(id, job.lease_generation);
        write_private(&staged, &bytes).await?;
        let total = i32::try_from(batch.notes.len()).unwrap_or(i32::MAX);
        let result = self
            .repository
            .publish(job, id, &staged, "json", "application/json", total)
            .await;
        let _ = tokio::fs::remove_file(&staged).await;
        result
    }
}

/// Records progress so a resumed attempt knows how far it got.
///
/// The counts live in `artifact` - the same place PostgreSQL puts them - so the
/// progress a client polls is available before the operation finishes, not only in the
/// final report. `SUM(CASE ...)` rather than `count(*) FILTER`: the aggregate filter
/// needs SQLite 3.30, and this schema has to work on whatever the bundled engine is.
async fn checkpoint(
    tx: &mut Transaction<'_, Sqlite>,
    id: Uuid,
    job: &ClaimedJob,
    processed: i32,
) -> AppResult<()> {
    let counts = sqlx::query(
        r#"SELECT COALESCE(SUM(CASE WHEN "outcome"='new' THEN 1 ELSE 0 END),0) AS "new_count",
                  COALESCE(SUM(CASE WHEN "outcome"='duplicate' THEN 1 ELSE 0 END),0) AS "duplicate_count",
                  COALESCE(SUM(CASE WHEN "outcome"='conflict' THEN 1 ELSE 0 END),0) AS "conflict_count"
             FROM "data_operation_items" WHERE "operation_id"=?"#,
    )
    .bind(id.to_string())
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    let artifact = json!({
        "new_count": counts.try_get::<i64, _>("new_count").map_err(db)?,
        "duplicate_count": counts.try_get::<i64, _>("duplicate_count").map_err(db)?,
        "conflict_count": counts.try_get::<i64, _>("conflict_count").map_err(db)?,
    });
    sqlx::query::<Sqlite>(
        r#"UPDATE "data_operations"
              SET "processed"=?,"artifact"=?,"updated_at"=? WHERE "id"=?"#,
    )
    .bind(processed)
    .bind(artifact.to_string())
    .bind(now_millis())
    .bind(id.to_string())
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    // A checkpoint that commits after the lease expired would tell the next worker
    // that work was done under a lease that no longer existed, so it rolls back too.
    assert_live_lease(tx, job).await
}

async fn write_private(path: &std::path::Path, bytes: &[u8]) -> AppResult<()> {
    crate::operations::write_private(path, bytes).await
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

/// One stored note joined with the source it originally came from.
#[derive(sqlx::FromRow)]
struct ExportRow {
    id: i64,
    content: String,
    note_type: i64,
    is_archived: i64,
    is_recycle: i64,
    is_top: i64,
    is_reviewed: i64,
    metadata: Option<String>,
    sort_order: i64,
    created_at: i64,
    updated_at: i64,
    /// `source_namespace` and `source_id` from `portable_note_sources`, joined with
    /// U+001F because a correlated subquery cannot return two columns at once without
    /// a lateral join, which SQLite does not have. The separator is a control
    /// character precisely so it cannot occur in a namespace a client chose.
    origin: Option<String>,
}

impl ExportRow {
    fn note(&self) -> AppResult<TransferNote> {
        Ok(TransferNote {
            content: self.content.clone(),
            note_type: i32::try_from(self.note_type).map_err(|_| invalid("invalid note type"))?,
            is_archived: self.is_archived != 0,
            is_recycle: self.is_recycle != 0,
            is_top: self.is_top != 0,
            is_reviewed: self.is_reviewed != 0,
            metadata: match &self.metadata {
                Some(text) => Some(
                    serde_json::from_str(text)
                        .map_err(|_| invalid("stored note metadata is not JSON"))?,
                ),
                None => None,
            },
            sort_order: i32::try_from(self.sort_order)
                .map_err(|_| invalid("invalid sort order"))?,
        })
    }

    fn source(&self) -> AppResult<(String, Option<String>)> {
        match &self.origin {
            Some(origin) => {
                let (namespace, id) = origin
                    .split_once('\u{1f}')
                    .ok_or_else(|| invalid("corrupt source origin"))?;
                Ok((namespace.to_owned(), Some(id.to_owned())))
            }
            None => Ok((String::new(), None)),
        }
    }

    /// The flat portable object: note fields, then the identity fields a v2 export
    /// adds. `native` fills in the identity of a note this instance owns.
    fn portable(&self, native: &str, version_two: bool) -> AppResult<Value> {
        let mut value = note_json(&self.note()?);
        if !version_two {
            return Ok(value);
        }
        let object = value.as_object_mut().expect("note_json returns an object");
        let (namespace, source) = self.source()?;
        object.insert(
            "source_id".into(),
            json!(source.unwrap_or_else(|| self.id.to_string())),
        );
        object.insert(
            "source_namespace".into(),
            json!(if namespace.is_empty() {
                native.to_owned()
            } else {
                namespace
            }),
        );
        object.insert(
            "created_at".into(),
            json!(format_timestamp(self.created_at)?),
        );
        object.insert(
            "updated_at".into(),
            json!(format_timestamp(self.updated_at)?),
        );
        Ok(value)
    }
}

impl super::operations::Handler {
    /// Writes the selected notes as JSON or Markdown.
    ///
    /// The whole read runs in one transaction so the row set cannot change between
    /// counting it and writing it out. SQLite's `BEGIN IMMEDIATE` gives that without
    /// the explicit `REPEATABLE READ` PostgreSQL asks for, because a deferred read
    /// transaction can still see a commit that lands mid-scan.
    pub(super) async fn export(&self, job: &ClaimedJob, id: Uuid) -> AppResult<()> {
        let row = sqlx::query(r#"SELECT "owner_id","input" FROM "data_operations" WHERE "id"=?"#)
            .bind(id.to_string())
            .fetch_one(&self.repository.pool)
            .await
            .map_err(db)?;
        let owner: i64 = row.try_get("owner_id").map_err(db)?;
        let input: Option<String> = row.try_get("input").map_err(db)?;
        let request: TransferExportRequest = match input {
            Some(text) => {
                serde_json::from_str(&text).map_err(|_| invalid("invalid export selection"))?
            }
            None => return Err(invalid("missing export selection")),
        };
        let format = request.format.as_str();
        if format == "zip" {
            // `export_selection` already refuses this; refusing again here keeps the
            // invariant true for a job row written by an older build or by hand.
            return Err(AppError::unavailable(
                "operations",
                "ZIP export needs the attachment storage profile, which is not \
                 implemented for the embedded engine; use json",
            ));
        }
        let max_bytes = MAX_JSON_BYTES;

        let mut tx = self
            .repository
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db)?;
        if !lease_is_live(&mut tx, job).await? {
            return Err(invalid("export lease expired"));
        }
        let active: bool = sqlx::query_scalar::<Sqlite, bool>(
            r#"SELECT EXISTS(SELECT 1 FROM "data_operations"
                              WHERE "id"=? AND "job_id"=? AND "state"='running')"#,
        )
        .bind(id.to_string())
        .bind(job.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if !active {
            return Err(invalid("export no longer running"));
        }

        let ids = request.note_ids.clone();
        let (count, raw_bytes) = owned_notes_size(&mut tx, owner, ids.as_ref()).await?;
        if count > MAX_NOTES as i64 || raw_bytes > max_bytes as i64 {
            return Err(invalid(
                "export exceeds 1000 notes or 8 MiB, or selected notes changed",
            ));
        }
        if ids.as_ref().is_some_and(|ids| ids.len() as i64 != count) {
            return Err(invalid(
                "export exceeds 1000 notes or 8 MiB, or selected notes changed",
            ));
        }

        let namespace: String = sqlx::query_scalar::<Sqlite, String>(
            r#"SELECT "namespace" FROM "portable_transfer_namespace" WHERE "id"=1"#,
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        let native = format!("blinko:{namespace}:{owner}");

        let rows = read_notes(&mut tx, owner, ids.as_ref()).await?;
        if rows.len() as i64 != count {
            return Err(invalid(
                "export exceeds 1000 notes or 8 MiB, or selected notes changed",
            ));
        }
        for row in &rows {
            let note_type = i32::try_from(row.note_type).unwrap_or(i32::MAX);
            if ![-1, 0, 1, 2].contains(&note_type) {
                return Err(invalid("unsupported exported note type"));
            }
        }

        // A selection is always v2: the caller picked specific notes and will expect
        // their identities to survive the round trip. A full export stays v1 unless a
        // stable attachment reference forces the upgrade, which is exactly what
        // PostgreSQL decides.
        let mut version_two = ids.is_some();
        if !version_two {
            for row in &rows {
                if row.content.contains("/api/v2/resources/")
                    && crate::operations::markdown::links(&row.content)?
                        .iter()
                        .any(|(_, dest)| {
                            dest.starts_with("/api/v2/resources/") && dest.ends_with("/content")
                        })
                {
                    version_two = true;
                    break;
                }
            }
        }

        let notes = rows
            .iter()
            .map(|row| row.portable(&native, version_two))
            .collect::<AppResult<Vec<_>>>()?;
        let document = JsonExport {
            format: if version_two {
                "blinko-notes-v2"
            } else {
                "blinko-notes-v1"
            },
            version: version_two.then_some(2),
            source_namespace: version_two.then_some(native.as_str()),
            attachment_namespace: version_two.then_some(namespace.as_str()),
            notes: notes.iter().collect(),
        };

        let (bytes, extension, mime) = match format {
            "json" => (bounded_export_json(&document)?, "json", "application/json"),
            "markdown" => {
                if rows.len() != 1 {
                    return Err(invalid("standalone Markdown requires one selected note"));
                }
                let value = &notes[0];
                (
                    crate::operations::markdown::render(
                        value,
                        value["content"]
                            .as_str()
                            .ok_or_else(|| invalid("missing content"))?,
                    )?,
                    "md",
                    "text/markdown; charset=utf-8",
                )
            }
            _ => return Err(invalid("unsupported export format")),
        };

        // An export is also the moment this instance learns where its own notes came
        // from. Recording it here means a later import of this very file is recognised
        // as a duplicate instead of creating a second copy of everything.
        if version_two {
            for (row, value) in rows.iter().zip(&notes) {
                if value["source_namespace"].as_str() != Some(native.as_str()) {
                    continue;
                }
                let source_id = value["source_id"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid source id"))?;
                let portable = normalized(
                    native.clone(),
                    source_id.to_owned(),
                    Some(format_timestamp(row.created_at)?),
                    Some(format_timestamp(row.updated_at)?),
                    row.note()?,
                )?;
                sqlx::query::<Sqlite>(
                    r#"INSERT INTO "portable_note_sources"(
                         "owner_id","source_namespace","source_id","source_digest",
                         "target_note_id","export_digest","created_at")
                       VALUES(?,?,?,?,?,?,?)
                       ON CONFLICT("owner_id","source_namespace","source_id") DO NOTHING"#,
                )
                .bind(owner)
                .bind(&native)
                .bind(source_id)
                .bind(&portable.source_digest)
                .bind(row.id)
                .bind(&portable.source_digest)
                .bind(now_millis())
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            }
        }

        assert_live_lease(&mut tx, job).await?;
        tx.commit().await.map_err(db)?;

        self.repository.prepare().await?;
        let staged = self.repository.staging_path(id, job.lease_generation);
        crate::operations::write_private(&staged, &bytes).await?;
        let total = i32::try_from(rows.len()).unwrap_or(i32::MAX);
        let result = self
            .repository
            .publish(job, id, &staged, extension, mime, total)
            .await;
        let _ = tokio::fs::remove_file(&staged).await;
        result
    }
}

/// Byte size of the owned note set, measured the way the limit is stated.
///
/// `length()` on TEXT counts characters, not bytes - it returns 1 for a three-byte
/// CJK character. Casting to BLOB first is what makes this an `octet_length`
/// equivalent; without it an 8 MiB limit would admit roughly 24 MiB of Chinese text.
async fn owned_notes_size(
    tx: &mut Transaction<'_, Sqlite>,
    owner: i64,
    ids: Option<&Vec<i64>>,
) -> AppResult<(i64, i64)> {
    let sql = match ids {
        Some(ids) if !ids.is_empty() => format!(
            r#"SELECT count(*) AS "count",
                      COALESCE(SUM(length(CAST("content" AS BLOB))
                                   + COALESCE(length(CAST("metadata" AS BLOB)),0)),0) AS "bytes"
                 FROM "notes" WHERE "accountId"=? AND "id" IN ({})"#,
            placeholders(ids.len())
        ),
        _ => r#"SELECT count(*) AS "count",
                       COALESCE(SUM(length(CAST("content" AS BLOB))
                                    + COALESCE(length(CAST("metadata" AS BLOB)),0)),0) AS "bytes"
                  FROM "notes" WHERE "accountId"=?"#
            .to_owned(),
    };
    let mut query = sqlx::query(&sql).bind(owner);
    if let Some(ids) = ids {
        for id in ids {
            query = query.bind(*id);
        }
    }
    let row = query.fetch_one(&mut **tx).await.map_err(db)?;
    Ok((
        row.try_get("count").map_err(db)?,
        row.try_get("bytes").map_err(db)?,
    ))
}

async fn read_notes(
    tx: &mut Transaction<'_, Sqlite>,
    owner: i64,
    ids: Option<&Vec<i64>>,
) -> AppResult<Vec<ExportRow>> {
    let sql = match ids {
        Some(ids) if !ids.is_empty() => format!(
            r#"SELECT n."id" AS "id", n."content" AS "content", n."type" AS "note_type",
                      n."isArchived" AS "is_archived", n."isRecycle" AS "is_recycle",
                      n."isTop" AS "is_top", n."isReviewed" AS "is_reviewed",
                      n."metadata" AS "metadata", n."sortOrder" AS "sort_order",
                      n."createdAt" AS "created_at", n."updatedAt" AS "updated_at",
                      (SELECT p."source_namespace" || char(31) || p."source_id"
                         FROM "portable_note_sources" p
                        WHERE p."owner_id"=? AND p."target_note_id"=n."id"
                        ORDER BY p."created_at", p."source_namespace", p."source_id"
                        LIMIT 1) AS "origin"
                 FROM "notes" n
                WHERE n."accountId"=? AND n."id" IN ({})
                ORDER BY n."id" LIMIT 1001"#,
            placeholders(ids.len())
        ),
        _ => r#"SELECT n."id" AS "id", n."content" AS "content", n."type" AS "note_type",
                      n."isArchived" AS "is_archived", n."isRecycle" AS "is_recycle",
                      n."isTop" AS "is_top", n."isReviewed" AS "is_reviewed",
                      n."metadata" AS "metadata", n."sortOrder" AS "sort_order",
                      n."createdAt" AS "created_at", n."updatedAt" AS "updated_at",
                      (SELECT p."source_namespace" || char(31) || p."source_id"
                         FROM "portable_note_sources" p
                        WHERE p."owner_id"=? AND p."target_note_id"=n."id"
                        ORDER BY p."created_at", p."source_namespace", p."source_id"
                        LIMIT 1) AS "origin"
                 FROM "notes" n
                WHERE n."accountId"=?
                ORDER BY n."id" LIMIT 1001"#
            .to_owned(),
    };
    let mut query = sqlx::query_as::<Sqlite, ExportRow>(&sql)
        .bind(owner)
        .bind(owner);
    if let Some(ids) = ids {
        for id in ids {
            query = query.bind(*id);
        }
    }
    query.fetch_all(&mut **tx).await.map_err(db)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::{auth, queue::SqliteJobQueue, queue::SqliteWriteBarrier, schema};
    use crate::worker::{DrainBudget, WorkerConfig};
    use sqlx::sqlite::SqlitePoolOptions;

    const OWNER: i64 = 11;

    fn unique(name: &str) -> String {
        format!("blinko-sqlite-transfer-{}-{name}", std::process::id())
    }

    /// Clears a previous run's leftovers, best effort while no pool exists yet.
    fn remove_leftovers(path: &std::path::Path) {
        for suffix in ["", "-wal", "-shm"] {
            let candidate = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
            let _ = std::fs::remove_file(&candidate);
        }
    }

    /// Closes the pool before unlinking: Windows refuses to remove an open file, so
    /// leaving the pool alive turns teardown into a failure that Linux never reports.
    async fn close_and_remove(pool: &SqlitePool, path: &std::path::Path) {
        pool.close().await;
        for suffix in ["", "-wal", "-shm"] {
            let candidate = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
            if candidate.exists() {
                std::fs::remove_file(&candidate).expect("cleanup");
            }
        }
    }

    #[derive(sqlx::FromRow)]
    struct StoredNote {
        content: String,
        note_type: i64,
        is_archived: i64,
        is_recycle: i64,
        is_top: i64,
        is_reviewed: i64,
        metadata: Option<String>,
        sort_order: i64,
        created_at_millis: i64,
    }

    impl StoredNote {
        fn metadata(&self) -> Value {
            serde_json::from_str(self.metadata.as_deref().expect("metadata")).expect("json")
        }
    }

    struct Fixture {
        repository: Repository,
        database: std::path::PathBuf,
    }

    impl Fixture {
        async fn new(name: &str) -> Self {
            let database = std::env::temp_dir().join(format!("{}.db", unique(name)));
            remove_leftovers(&database);
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect(&format!("sqlite:{}?mode=rwc", database.display()))
                .await
                .expect("sqlite connects");
            let _: String = sqlx::query_scalar::<Sqlite, String>("PRAGMA journal_mode=WAL")
                .fetch_one(&pool)
                .await
                .expect("wal mode");
            // Every table a note write touches: the note, its history, the tag and
            // reference tables, the webhook outbox and the transfer catalog. A fixture
            // missing one fails on the first import with a missing-table error that
            // says nothing about the code under test.
            for statement in auth::SCHEMA
                .iter()
                .chain(schema::ALL)
                .chain(schema::OPERATIONS_SLICE)
                .chain(schema::WEBHOOK_SLICE)
                .chain(schema::TRANSFER_SLICE)
            {
                sqlx::query::<Sqlite>(statement)
                    .execute(&pool)
                    .await
                    .expect("schema applies");
            }
            sqlx::query::<Sqlite>(
                r#"INSERT INTO "accounts"("id","name","password") VALUES(?,'owner','x')"#,
            )
            .bind(OWNER)
            .execute(&pool)
            .await
            .expect("account");
            let root = std::env::temp_dir().join(format!("{}-artifacts", unique(name)));
            let repository = Repository::new(pool, root);
            repository.prepare().await.expect("artifact root");
            Self {
                repository,
                database,
            }
        }

        /// Requests an export and runs the worker until it settles.
        async fn export(&self, request: TransferExportRequest) -> Vec<u8> {
            let operation = self
                .repository
                .create_export(OWNER, &request)
                .await
                .expect("create export");
            self.drain().await;
            let operation = self
                .repository
                .find_operation(OWNER, operation.id)
                .await
                .expect("find");
            assert_eq!(operation.state, "succeeded", "{operation:?}");
            let (path, _) = self
                .repository
                .download(&operation)
                .await
                .expect("download");
            tokio::fs::read(path).await.expect("read artifact")
        }

        /// Submits a document the way the HTTP route does and runs the worker.
        async fn import(&self, document: &Value) -> Operation {
            let bytes = serde_json::to_vec(document).expect("serialize");
            let preview = self
                .repository
                .preflight_json(OWNER, &bytes)
                .await
                .expect("preflight");
            let preview_id = Uuid::parse_str(&preview.preview_id).expect("uuid");
            let operation = self
                .repository
                .submit_import_preview(OWNER, preview_id)
                .await
                .expect("submit");
            self.drain().await;
            self.repository
                .find_operation(OWNER, operation.id)
                .await
                .expect("find")
        }

        async fn drain(&self) {
            let mut registry = crate::worker::JobHandlerRegistry::new();
            super::super::operations::register(
                &mut registry,
                self.repository.pool.clone(),
                &self.repository.root,
            )
            .await
            .expect("register");
            crate::worker::drain_once(
                &SqliteJobQueue::new(self.repository.pool.clone()),
                &SqliteWriteBarrier::new(),
                &registry,
                WorkerConfig::default(),
                DrainBudget::default(),
            )
            .await
            .expect("drain");
        }

        async fn note_count(&self) -> i64 {
            sqlx::query_scalar::<Sqlite, i64>(r#"SELECT count(*) FROM "notes""#)
                .fetch_one(&self.repository.pool)
                .await
                .expect("count")
        }

        async fn note(&self) -> StoredNote {
            sqlx::query_as::<Sqlite, StoredNote>(
                r#"SELECT "content" AS "content", "type" AS "note_type",
                          "isArchived" AS "is_archived", "isRecycle" AS "is_recycle",
                          "isTop" AS "is_top", "isReviewed" AS "is_reviewed",
                          "metadata" AS "metadata", "sortOrder" AS "sort_order",
                          "createdAt" AS "created_at_millis"
                     FROM "notes" LIMIT 1"#,
            )
            .fetch_one(&self.repository.pool)
            .await
            .expect("note")
        }

        async fn cleanup(&self) {
            close_and_remove(&self.repository.pool, &self.database).await;
            let _ = std::fs::remove_dir_all(&self.repository.root);
        }
    }

    impl Repository {
        /// The trait's `find` is the public surface; this keeps the tests readable.
        async fn find_operation(&self, owner: i64, id: Uuid) -> AppResult<Operation> {
            <Self as OperationsRepository>::find(self, owner, id)
                .await?
                .ok_or_else(|| invalid("operation missing"))
        }
    }

    fn document_v2(notes: Vec<Value>) -> Value {
        json!({
            "format": "blinko-notes-v2",
            "version": 2,
            "source_namespace": "source-instance",
            "notes": notes,
        })
    }

    fn portable_note(id: &str, content: &str, created: &str) -> Value {
        json!({
            "source_id": id,
            "content": content,
            "type": 0,
            "created_at": created,
            "updated_at": created,
        })
    }

    #[tokio::test]
    async fn a_selected_export_is_v2_and_carries_millisecond_timestamps() {
        let fixture = Fixture::new("export-v2").await;
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "notes"("content","type","accountId","createdAt","updatedAt")
               VALUES('hello',0,?,1700000000123,1700000000456)"#,
        )
        .bind(OWNER)
        .execute(&fixture.repository.pool)
        .await
        .expect("note");
        let id: i64 = sqlx::query_scalar::<Sqlite, i64>(r#"SELECT "id" FROM "notes""#)
            .fetch_one(&fixture.repository.pool)
            .await
            .expect("id");

        let bytes = fixture
            .export(TransferExportRequest {
                format: "json".into(),
                note_ids: Some(vec![id]),
            })
            .await;
        let document: Value = serde_json::from_slice(&bytes).expect("json");

        assert_eq!(document["format"], "blinko-notes-v2");
        assert_eq!(document["version"], 2);
        let note = &document["notes"][0];
        assert_eq!(note["content"], "hello");
        assert_eq!(note["source_id"], id.to_string());
        // Six fractional digits, and the last three are zero because this engine
        // cannot store what PostgreSQL would have kept.
        assert_eq!(note["created_at"], "2023-11-14T22:13:20.123000Z");
        assert_eq!(note["updated_at"], "2023-11-14T22:13:20.456000Z");
        // The namespace names this instance, so an import here recognises its own.
        let namespace = document["source_namespace"].as_str().expect("namespace");
        assert!(namespace.starts_with("blinko:"), "{namespace}");
        assert!(namespace.ends_with(":11"), "{namespace}");

        fixture.cleanup().await;
    }

    #[tokio::test]
    async fn a_full_export_stays_v1_unless_a_stable_reference_forces_v2() {
        let fixture = Fixture::new("export-v1").await;
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "notes"("content","type","accountId") VALUES('plain',0,?)"#,
        )
        .bind(OWNER)
        .execute(&fixture.repository.pool)
        .await
        .expect("note");

        let bytes = fixture
            .export(TransferExportRequest {
                format: "json".into(),
                note_ids: None,
            })
            .await;
        let document: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(document["format"], "blinko-notes-v1");
        assert!(document.get("version").is_none(), "v1 has no version field");
        assert!(
            document["notes"][0].get("source_id").is_none(),
            "v1 carries no identities"
        );

        fixture.cleanup().await;
    }

    #[tokio::test]
    async fn importing_an_export_of_this_instance_is_a_duplicate_not_a_copy() {
        let fixture = Fixture::new("roundtrip").await;
        sqlx::query::<Sqlite>(
            r#"INSERT INTO "notes"("content","type","accountId","isArchived","isTop","sortOrder")
               VALUES('round trip',0,?,1,1,7)"#,
        )
        .bind(OWNER)
        .execute(&fixture.repository.pool)
        .await
        .expect("note");
        let id: i64 = sqlx::query_scalar::<Sqlite, i64>(r#"SELECT "id" FROM "notes""#)
            .fetch_one(&fixture.repository.pool)
            .await
            .expect("id");

        let bytes = fixture
            .export(TransferExportRequest {
                format: "json".into(),
                note_ids: Some(vec![id]),
            })
            .await;
        let document: Value = serde_json::from_slice(&bytes).expect("json");

        let operation = fixture.import(&document).await;
        assert_eq!(operation.state, "succeeded");
        assert_eq!(
            fixture.note_count().await,
            1,
            "importing our own export must not create a second note"
        );
        let artifact = operation.artifact.expect("artifact");
        assert_eq!(artifact["duplicate_count"], 1);
        assert_eq!(artifact["new_count"], 0);

        fixture.cleanup().await;
    }

    #[tokio::test]
    async fn an_import_preserves_the_flags_it_arrived_with() {
        let fixture = Fixture::new("flags").await;
        let document = document_v2(vec![json!({
            "source_id": "one",
            "content": "archived and recycled",
            "type": 1,
            "is_archived": true,
            "is_recycle": true,
            "is_top": true,
            "is_reviewed": true,
            "sort_order": 42,
            "metadata": {"source": "elsewhere"},
            "created_at": "2020-02-02T02:02:02.000000Z",
            "updated_at": "2020-03-03T03:03:03.000000Z",
        })]);

        let operation = fixture.import(&document).await;
        assert_eq!(operation.state, "succeeded");

        let note = fixture.note().await;
        assert_ne!(note.is_archived, 0, "archived must survive the import");
        assert_ne!(note.is_recycle, 0, "recycle must survive the import");
        assert_ne!(note.is_top, 0);
        assert_ne!(note.is_reviewed, 0);
        assert_eq!(note.sort_order, 42);
        assert_eq!(note.metadata()["source"], "elsewhere");
        assert_eq!(note.note_type, 1);
        assert_eq!(
            note.created_at_millis,
            DateTime::parse_from_rfc3339("2020-02-02T02:02:02Z")
                .expect("instant")
                .timestamp_millis()
        );

        fixture.cleanup().await;
    }

    #[tokio::test]
    async fn microseconds_are_reported_as_lost_and_do_not_become_a_conflict() {
        let fixture = Fixture::new("precision").await;
        let document = document_v2(vec![portable_note(
            "precise",
            "sub-millisecond source",
            "2021-05-05T05:05:05.123456Z",
        )]);

        let bytes = serde_json::to_vec(&document).expect("serialize");
        let preview = fixture
            .repository
            .preflight_json(OWNER, &bytes)
            .await
            .expect("preflight");
        assert!(
            preview
                .warnings
                .iter()
                .any(|warning| warning.contains("truncated to milliseconds")),
            "the precision loss must be stated: {:?}",
            preview.warnings
        );

        let preview_id = Uuid::parse_str(&preview.preview_id).expect("uuid");
        let operation = fixture
            .repository
            .submit_import_preview(OWNER, preview_id)
            .await
            .expect("submit");
        fixture.drain().await;
        let operation = fixture
            .repository
            .find_operation(OWNER, operation.id)
            .await
            .expect("find");
        assert_eq!(operation.state, "succeeded");

        // Stored with milliseconds, so the digest recorded as `export_digest` differs
        // from the incoming one. Re-importing the same file must still be a duplicate:
        // that is precisely what `export_digest` exists for.
        let note = fixture.note().await;
        assert_eq!(note.created_at_millis % 1000, 123);
        let again = fixture.import(&document).await;
        assert_eq!(again.state, "succeeded");
        assert_eq!(fixture.note_count().await, 1, "no second copy");
        assert_eq!(again.artifact.expect("artifact")["duplicate_count"], 1);

        fixture.cleanup().await;
    }

    #[tokio::test]
    async fn an_edited_source_conflicts_and_does_not_overwrite() {
        let fixture = Fixture::new("conflict").await;
        let original = document_v2(vec![portable_note(
            "same-id",
            "first version",
            "2022-01-01T00:00:00.000000Z",
        )]);
        assert_eq!(fixture.import(&original).await.state, "succeeded");
        assert_eq!(fixture.note_count().await, 1);

        let edited = document_v2(vec![portable_note(
            "same-id",
            "second version",
            "2022-01-01T00:00:00.000000Z",
        )]);
        let operation = fixture.import(&edited).await;
        assert_eq!(operation.state, "succeeded");
        assert_eq!(
            fixture.note_count().await,
            1,
            "a conflict must not create a second note"
        );
        assert_eq!(operation.artifact.expect("artifact")["conflict_count"], 1);
        assert_eq!(
            fixture.note().await.content,
            "first version",
            "an import must never overwrite an existing note"
        );

        fixture.cleanup().await;
    }

    #[tokio::test]
    async fn a_v1_document_imports_without_identities() {
        let fixture = Fixture::new("v1-import").await;
        let document = json!({
            "format": "blinko-notes-v1",
            "notes": [
                {"content": "first", "type": 0},
                {"content": "second", "type": 0, "is_top": true}
            ]
        });
        let operation = fixture.import(&document).await;
        assert_eq!(operation.state, "succeeded");
        assert_eq!(fixture.note_count().await, 2);

        // v1 identifies a source by its position in the document, so the same bytes
        // twice is a duplicate and an edited document is a conflict - the behaviour
        // PostgreSQL implements with the document digest.
        let again = fixture.import(&document).await;
        assert_eq!(again.artifact.expect("artifact")["duplicate_count"], 2);
        assert_eq!(fixture.note_count().await, 2);

        fixture.cleanup().await;
    }

    #[tokio::test]
    async fn a_v2_document_with_an_unknown_field_is_refused() {
        let fixture = Fixture::new("unknown-field").await;
        let mut document = document_v2(vec![portable_note(
            "one",
            "content",
            "2020-01-01T00:00:00.000000Z",
        )]);
        document["unexpected"] = json!(true);

        let bytes = serde_json::to_vec(&document).expect("serialize");
        let error = fixture
            .repository
            .preflight_json(OWNER, &bytes)
            .await
            .expect_err("an unknown top-level field must be refused");
        assert!(error.to_string().contains("invalid v2"), "{error}");
        assert_eq!(fixture.note_count().await, 0);

        fixture.cleanup().await;
    }

    #[tokio::test]
    async fn an_import_does_not_enqueue_organization_work() {
        let fixture = Fixture::new("no-organization").await;
        let document = document_v2(vec![portable_note(
            "one",
            "content",
            "2020-01-01T00:00:00.000000Z",
        )]);
        assert_eq!(fixture.import(&document).await.state, "succeeded");

        let kinds: Vec<String> =
            sqlx::query_scalar::<Sqlite, String>(r#"SELECT "kind" FROM "jobs""#)
                .fetch_all(&fixture.repository.pool)
                .await
                .expect("jobs");
        assert!(
            !kinds.iter().any(|kind| kind == "organization.generate"),
            "importing must not queue per-note LLM work: {kinds:?}"
        );

        fixture.cleanup().await;
    }

    #[tokio::test]
    async fn markdown_export_requires_exactly_one_note() {
        let fixture = Fixture::new("markdown").await;
        for content in ["one", "two"] {
            sqlx::query::<Sqlite>(
                r#"INSERT INTO "notes"("content","type","accountId") VALUES(?,0,?)"#,
            )
            .bind(content)
            .bind(OWNER)
            .execute(&fixture.repository.pool)
            .await
            .expect("note");
        }
        let ids: Vec<i64> = sqlx::query_scalar::<Sqlite, i64>(r#"SELECT "id" FROM "notes""#)
            .fetch_all(&fixture.repository.pool)
            .await
            .expect("ids");

        let error = fixture
            .repository
            .create_export(
                OWNER,
                &TransferExportRequest {
                    format: "markdown".into(),
                    note_ids: Some(ids.clone()),
                },
            )
            .await
            .expect_err("two notes cannot become one Markdown file");
        assert!(error.to_string().contains("one selected note"), "{error}");

        let bytes = fixture
            .export(TransferExportRequest {
                format: "markdown".into(),
                note_ids: Some(vec![ids[0]]),
            })
            .await;
        let text = String::from_utf8(bytes).expect("utf-8");
        assert!(text.contains("one"), "{text}");

        fixture.cleanup().await;
    }

    #[tokio::test]
    async fn zip_export_is_refused_with_a_reason() {
        let fixture = Fixture::new("zip").await;
        let error = fixture
            .repository
            .create_export(
                OWNER,
                &TransferExportRequest {
                    format: "zip".into(),
                    note_ids: None,
                },
            )
            .await
            .expect_err("zip needs the storage profile");
        assert!(
            error.to_string().contains("attachment storage profile"),
            "{error}"
        );
        let jobs: i64 = sqlx::query_scalar::<Sqlite, i64>(r#"SELECT count(*) FROM "jobs""#)
            .fetch_one(&fixture.repository.pool)
            .await
            .expect("count");
        assert_eq!(jobs, 0, "a refused request must not leave a job behind");

        fixture.cleanup().await;
    }

    #[tokio::test]
    async fn an_expired_preview_cannot_be_submitted() {
        let fixture = Fixture::new("expired").await;
        let document = document_v2(vec![portable_note(
            "one",
            "content",
            "2020-01-01T00:00:00.000000Z",
        )]);
        let bytes = serde_json::to_vec(&document).expect("serialize");
        let preview = fixture
            .repository
            .preflight_json(OWNER, &bytes)
            .await
            .expect("preflight");
        sqlx::query::<Sqlite>(r#"UPDATE "portable_transfer_previews" SET "expires_at"=1"#)
            .execute(&fixture.repository.pool)
            .await
            .expect("expire");

        let error = fixture
            .repository
            .submit_import_preview(OWNER, Uuid::parse_str(&preview.preview_id).expect("uuid"))
            .await
            .expect_err("an expired preview must not import");
        assert!(matches!(error, AppError::NotFound(_)), "{error}");
        assert_eq!(fixture.note_count().await, 0);

        fixture.cleanup().await;
    }

    #[tokio::test]
    async fn submitting_the_same_preview_twice_returns_one_operation() {
        let fixture = Fixture::new("idempotent-submit").await;
        let document = document_v2(vec![portable_note(
            "one",
            "content",
            "2020-01-01T00:00:00.000000Z",
        )]);
        let bytes = serde_json::to_vec(&document).expect("serialize");
        let preview = fixture
            .repository
            .preflight_json(OWNER, &bytes)
            .await
            .expect("preflight");
        let id = Uuid::parse_str(&preview.preview_id).expect("uuid");

        let first = fixture
            .repository
            .submit_import_preview(OWNER, id)
            .await
            .expect("first submit");
        let second = fixture
            .repository
            .submit_import_preview(OWNER, id)
            .await
            .expect("second submit");
        assert_eq!(
            first.id, second.id,
            "a retry must not queue a second import"
        );

        let jobs: i64 = sqlx::query_scalar::<Sqlite, i64>(r#"SELECT count(*) FROM "jobs""#)
            .fetch_one(&fixture.repository.pool)
            .await
            .expect("count");
        assert_eq!(jobs, 1);

        fixture.cleanup().await;
    }

    #[tokio::test]
    async fn an_oversized_document_is_refused_before_it_is_parsed() {
        let fixture = Fixture::new("oversized").await;
        let padding = "x".repeat(MAX_JSON_BYTES + 1);
        let bytes = padding.into_bytes();
        let error = fixture
            .repository
            .preflight_json(OWNER, &bytes)
            .await
            .expect_err("8 MiB is the limit");
        assert!(error.to_string().contains("8 MiB"), "{error}");
        fixture.cleanup().await;
    }

    #[tokio::test]
    async fn imported_notes_are_searchable_by_tag_like_any_other() {
        let fixture = Fixture::new("tags").await;
        let document = document_v2(vec![portable_note(
            "one",
            "#work/rust an imported note",
            "2020-01-01T00:00:00.000000Z",
        )]);
        assert_eq!(fixture.import(&document).await.state, "succeeded");

        // Tags are parsed out of the content during the insert, not replayed from the
        // file: an import that skipped them would leave notes the tag filter cannot
        // find, which looks like data loss to the user.
        let tags: Vec<String> =
            sqlx::query_scalar::<Sqlite, String>(r#"SELECT "name" FROM "tag" ORDER BY "name""#)
                .fetch_all(&fixture.repository.pool)
                .await
                .expect("tags");
        assert!(
            tags.iter().any(|tag| tag == "work" || tag == "work/rust"),
            "imported content must produce tags: {tags:?}"
        );

        fixture.cleanup().await;
    }
}
