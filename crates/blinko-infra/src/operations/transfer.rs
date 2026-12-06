//! Portable normalization and owner-scoped preflight/submission. Archive formats
//! can submit the same PortableBatch without bypassing the fenced import worker.
use super::*;
use blinko_contract::operations::{ImportPreviewResponse, TransferExportRequest};
use blinko_core::domain::operations::{
    PortableBatch, PortableNote, SourceDisposition, source_disposition,
};
pub const MAX_JSON_BYTES: usize = 8 * 1024 * 1024;
pub async fn parse_json(pool: &PgPool, bytes: &[u8]) -> AppResult<PortableBatch> {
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
    let mut warnings=vec!["JSON does not contain attachment bytes; attachment links and external resources are dependencies. Use ZIP for attachments.".into()];
    let mut notes = Vec::new();
    if format == "blinko-notes-v1" {
        let input: NotesTransfer =
            serde_json::from_value(value).map_err(|_| invalid("invalid v1 note fields"))?;
        let digest = hex::encode(Sha256::digest(
            serde_json::to_vec(&input).map_err(|_| invalid("invalid v1 input"))?,
        ));
        warnings.push("JSON v1 has no original timestamps; import time is used.".into());
        for (index, n) in input.notes.into_iter().enumerate() {
            notes.push(normalized(
                format!("v1:{digest}"),
                index.to_string(),
                None,
                None,
                from_dto(n),
            )?);
        }
    } else if format == "blinko-notes-v2" {
        let object = value
            .as_object_mut()
            .ok_or_else(|| invalid("expected notes object"))?;
        if object.keys().any(|k| {
            ![
                "format",
                "version",
                "source_namespace",
                "attachment_namespace",
                "notes",
            ]
            .contains(&k.as_str())
        }) || object.get("version").and_then(Value::as_u64) != Some(2)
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
            .and_then(|v| v.as_array().cloned())
            .ok_or_else(|| invalid("missing notes"))?;
        if namespace.is_empty()
            || namespace.len() > 256
            || entries.is_empty()
            || entries.len() > 1000
        {
            return Err(invalid("invalid namespace or note count"));
        }
        for mut entry in entries {
            let object = entry
                .as_object_mut()
                .ok_or_else(|| invalid("invalid portable note"))?;
            let source = object
                .remove("source_id")
                .and_then(|v| v.as_str().map(str::to_owned))
                .ok_or_else(|| invalid("missing source id"))?;
            let ns = match object.remove("source_namespace") {
                None | Some(Value::Null) => namespace.clone(),
                Some(Value::String(v)) => v,
                _ => return Err(invalid("invalid source namespace")),
            };
            let created = normalize_timestamp(pool, object.remove("created_at")).await?;
            let updated = normalize_timestamp(pool, object.remove("updated_at")).await?;
            let n: Dto =
                serde_json::from_value(entry).map_err(|_| invalid("invalid v2 note fields"))?;
            notes.push(normalized(
                ns,
                source,
                Some(created),
                Some(updated),
                from_dto(n),
            )?);
        }
    } else {
        return Err(invalid("unsupported import format"));
    }
    validate_batch(&notes)?;
    let mut stable_dependencies = false;
    for note in &notes {
        if note.note.content.contains("/api/v2/resources/")
            && markdown::links(&note.note.content)?
                .iter()
                .any(|(_, dest)| {
                    dest.starts_with("/api/v2/resources/") && dest.ends_with("/content")
                })
        {
            stable_dependencies = true;
        }
    }
    if stable_dependencies {
        let local: Uuid =
            sqlx::query_scalar("SELECT namespace FROM portable_transfer_namespace WHERE id=1")
                .fetch_one(pool)
                .await
                .map_err(db)?;
        if attachment_namespace.as_deref() != Some(local.to_string().as_str()) {
            return Err(invalid(
                "JSON stable attachment references belong to another or unknown catalog; use ZIP to migrate attachment bytes safely",
            ));
        }
    }

    let dependency = regex::Regex::new(
        r#"(?:/api/(?:file|s3file|storage|v2/resources)/[^\s)<>"]+|https?://[^\s)<>"]+)"#,
    )
    .expect("constant dependency syntax");
    let references = notes
        .iter()
        .flat_map(|n| {
            dependency
                .find_iter(&n.note.content)
                .map(|m| m.as_str().to_owned())
        })
        .collect::<std::collections::BTreeSet<_>>();
    if !references.is_empty() {
        warnings.push(format!(
            "{} attachment or external resource dependencies are not carried in this JSON.",
            references.len()
        ));
        for reference in references.iter().take(20) {
            warnings.push(format!("Unbundled dependency: {reference}"));
        }
        if references.len() > 20 {
            warnings.push("Only the first 20 dependencies are listed.".into());
        }
    }
    Ok(PortableBatch { notes, warnings })
}
pub async fn normalize_timestamp(pool: &PgPool, value: Option<Value>) -> AppResult<String> {
    let text = value
        .and_then(|v| v.as_str().map(str::to_owned))
        .ok_or_else(|| invalid("missing original timestamp"))?;
    let syntax =
        regex::Regex::new(r"^\d{4}-\d{2}-\d{2}T(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(\.\d{1,6})?(Z|[+-](?:[01]\d|2[0-3]):[0-5]\d)$")
            .expect("constant timestamp syntax");
    if !syntax.is_match(&text) {
        return Err(invalid("timestamp must be RFC3339 with an offset"));
    }
    let normalized:Option<String>=sqlx::query_scalar("SELECT CASE WHEN utc >= TIMESTAMP '0001-01-01 00:00:00' AND utc < TIMESTAMP '10000-01-01 00:00:00' THEN to_char(utc,'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') END FROM (SELECT $1::text::timestamptz AT TIME ZONE 'UTC' AS utc) instant").bind(text).fetch_one(pool).await.map_err(|_|invalid("invalid original timestamp"))?;
    normalized.ok_or_else(|| invalid("note date outside UTC years 0001..9999"))
}
pub fn normalized(
    namespace: String,
    source_id: String,
    created_at: Option<String>,
    updated_at: Option<String>,
    note: TransferNote,
) -> AppResult<PortableNote> {
    let digest = hex::encode(Sha256::digest(
        serde_json::to_vec(&json!({"note":note,"created_at":created_at,"updated_at":updated_at}))
            .map_err(|_| invalid("invalid note"))?,
    ));
    Ok(PortableNote {
        source_namespace: namespace,
        source_id,
        source_digest: digest,
        created_at,
        updated_at,
        note,
    })
}
pub fn validate_batch(notes: &[PortableNote]) -> AppResult<()> {
    blinko_core::domain::operations::validate_portable_batch(&PortableBatch {
        notes: notes.to_vec(),
        warnings: vec![],
    })
}
impl Repository {
    pub async fn preflight_json(
        &self,
        owner: i64,
        bytes: &[u8],
    ) -> AppResult<ImportPreviewResponse> {
        let batch = parse_json(&self.pool, bytes).await?;
        self.preflight_batch(owner, &batch).await
    }
    pub async fn preflight_batch(
        &self,
        owner: i64,
        batch: &PortableBatch,
    ) -> AppResult<ImportPreviewResponse> {
        validate_batch(&batch.notes)?;
        let mut preview = ImportPreviewResponse {
            preview_id: Uuid::new_v4().to_string(),
            new_count: 0,
            duplicate_count: 0,
            conflict_count: 0,
            warnings: batch.warnings.clone(),
            expires_in_seconds: 1800,
        };
        for n in &batch.notes {
            let prior: Option<(String,Option<String>)> = sqlx::query_as("SELECT source_digest,COALESCE(CASE WHEN archive_digest=$4 THEN archive_digest END,export_digest) FROM portable_note_sources WHERE owner_id=$1 AND source_namespace=$2 AND source_id=$3").bind(owner as i32).bind(&n.source_namespace).bind(&n.source_id).bind(&n.source_digest).fetch_optional(&self.pool).await.map_err(db)?;
            let digest = prior.as_ref().map(|(source, export)| {
                if export.as_deref() == Some(&n.source_digest) {
                    n.source_digest.as_str()
                } else {
                    source.as_str()
                }
            });
            match source_disposition(digest, &n.source_digest) {
                SourceDisposition::New => preview.new_count += 1,
                SourceDisposition::Duplicate => preview.duplicate_count += 1,
                SourceDisposition::Conflict => preview.conflict_count += 1,
            }
        }
        let input = serde_json::to_value(batch).map_err(|_| invalid("invalid normalized batch"))?;
        measure_json(&input, 272 * 1024 * 1024)?;
        self.retire_transfer_sources().await?;
        sqlx::query("INSERT INTO portable_transfer_previews(id,owner_id,input) VALUES($1,$2,$3)")
            .bind(Uuid::parse_str(&preview.preview_id).expect("generated UUID"))
            .bind(owner as i32)
            .bind(input)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(preview)
    }
    /// Retire at most 100 locked records per preflight. File deletion precedes
    /// removal of its durable reference. Failed attempts rotate to the back of
    /// their queue, and previews reserve half the capacity for operations.
    async fn retire_transfer_sources(&self) -> AppResult<()> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        // Fetch only descriptors, never the potentially large normalized inputs.
        let previews:Vec<(Uuid,Option<Value>)>=sqlx::query_as("SELECT p.id,p.input->'archive' FROM portable_transfer_previews p WHERE p.expires_at<clock_timestamp() AND (p.operation_id IS NULL OR EXISTS(SELECT 1 FROM data_operations d WHERE d.id=p.operation_id AND d.state IN ('succeeded','cancelled','failed') AND NOT EXISTS(SELECT 1 FROM jobs j WHERE j.id=d.job_id AND j.state='running' AND j.lease_expires_at>clock_timestamp()))) ORDER BY COALESCE((p.input->>'archive_retirement_attempted_at')::timestamptz,p.expires_at),p.id LIMIT 50 FOR UPDATE OF p SKIP LOCKED").fetch_all(&mut *tx).await.map_err(db)?;
        let remaining = 100 - previews.len();
        for (id, source) in previews {
            if self.retire_source_file(source.as_ref()).await {
                sqlx::query("DELETE FROM portable_transfer_previews WHERE id=$1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await
                    .map_err(db)?;
            } else {
                // Persist queue rotation even when removal repeatedly fails;
                // later eligible sources must not be hidden by a failed prefix.
                sqlx::query("UPDATE portable_transfer_previews SET input=input||jsonb_build_object('archive_retirement_attempted_at',clock_timestamp()) WHERE id=$1")
                    .bind(id).execute(&mut *tx).await.map_err(db)?;
            }
        }
        if remaining > 0 {
            let operations:Vec<(Uuid,Option<Value>)>=sqlx::query_as("SELECT d.id,d.input->'archive' FROM data_operations d WHERE d.state IN ('succeeded','cancelled','failed') AND d.updated_at<clock_timestamp()-interval '30 minutes' AND d.input ? 'archive' AND NOT EXISTS(SELECT 1 FROM jobs j WHERE j.id=d.job_id AND j.state='running' AND j.lease_expires_at>clock_timestamp()) ORDER BY COALESCE((d.input->>'archive_retirement_attempted_at')::timestamptz,d.updated_at),d.id LIMIT $1 FOR UPDATE OF d SKIP LOCKED").bind(remaining as i64).fetch_all(&mut *tx).await.map_err(db)?;
            for (id, source) in operations {
                if self.retire_source_file(source.as_ref()).await {
                    // Clearing the descriptor is persistent retirement progress;
                    // future batches no longer repeatedly select this operation.
                    sqlx::query("UPDATE data_operations SET input=(input-'archive'-'archive_retirement_attempted_at')||'{\"archive_retired\":true}'::jsonb WHERE id=$1").bind(id).execute(&mut *tx).await.map_err(db)?;
                } else {
                    sqlx::query("UPDATE data_operations SET input=input||jsonb_build_object('archive_retirement_attempted_at',clock_timestamp()) WHERE id=$1")
                        .bind(id).execute(&mut *tx).await.map_err(db)?;
                }
            }
        }
        tx.commit().await.map_err(db)
    }
    async fn retire_source_file(&self, source: Option<&Value>) -> bool {
        let Some(source) = source else { return true };
        let Some(name) = source.get("name").and_then(Value::as_str) else {
            return false;
        };
        if !name
            .strip_prefix("source-")
            .and_then(|n| n.strip_suffix(".zip"))
            .is_some_and(|n| Uuid::parse_str(n).is_ok())
        {
            return false;
        }
        match tokio::fs::remove_file(self.root.join(name)).await {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(_) => false,
        }
    }
    pub async fn submit_preview(&self, owner: i64, id: Uuid) -> AppResult<Operation> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        // The account lock is also used by legacy operation creation.
        sqlx::query("SELECT id FROM accounts WHERE id=$1 FOR UPDATE")
            .bind(owner as i32)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let row:Option<(Value,Option<Uuid>)>=sqlx::query_as("SELECT input,operation_id FROM portable_transfer_previews WHERE id=$1 AND owner_id=$2 AND expires_at>now() FOR UPDATE").bind(id).bind(owner as i32).fetch_optional(&mut *tx).await.map_err(db)?;
        let (input, existing) =
            row.ok_or_else(|| AppError::NotFound("preview unavailable or expired".into()))?;
        if let Some(existing) = existing {
            tx.commit().await.map_err(db)?;
            return OperationsRepository::find(self, owner, existing)
                .await?
                .ok_or_else(|| invalid("preview operation unavailable"));
        }
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM data_operations WHERE owner_id=$1 AND state IN ('pending','running') AND NOT EXISTS(SELECT 1 FROM jobs WHERE jobs.id=data_operations.job_id AND jobs.state='dead')").bind(owner as i32).fetch_one(&mut *tx).await.map_err(db)?;
        if count >= 4 {
            return Err(invalid("at most four active data operations per account"));
        }
        let total = input["notes"]
            .as_array()
            .ok_or_else(|| invalid("invalid preview"))?
            .len() as i32;
        let op = Uuid::new_v4();
        let job = enqueue_job(
            &mut tx,
            &JobSpec::new("import.notes", json!({"operation_id":op})),
        )
        .await?;
        let sql = format!(
            "INSERT INTO data_operations(id,owner_id,kind,input,total,job_id) VALUES($1,$2,'import.notes',$3,$4,$5) RETURNING {COLS}"
        );
        let row: Row = sqlx::query_as(&sql)
            .bind(op)
            .bind(owner as i32)
            .bind(input)
            .bind(total)
            .bind(job)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query("UPDATE portable_transfer_previews SET operation_id=$2 WHERE id=$1")
            .bind(id)
            .bind(op)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(row.into())
    }
    pub async fn transfer_export(
        &self,
        owner: i64,
        input: &TransferExportRequest,
    ) -> AppResult<Operation> {
        if !["json", "markdown", "zip"].contains(&input.format.as_str())
            || (input.format == "markdown"
                && input.note_ids.as_ref().is_none_or(|ids| ids.len() != 1))
        {
            return Err(invalid("unsupported export format"));
        }
        if let Some(ids) = &input.note_ids {
            if ids.is_empty() || ids.len() > 1000 {
                return Err(invalid("select 1..1000 notes"));
            }
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM notes WHERE \"accountId\"=$1 AND id::bigint=ANY($2)",
            )
            .bind(owner as i32)
            .bind(ids)
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
            if count != ids.len() as i64 {
                return Err(AppError::NotFound("selected note unavailable".into()));
            }
        }
        // Persist the selection before publishing the job in the same transaction.
        self.create_export_selection(owner, input).await
    }
    async fn create_export_selection(
        &self,
        owner: i64,
        input: &TransferExportRequest,
    ) -> AppResult<Operation> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query("SELECT id FROM accounts WHERE id=$1 FOR UPDATE")
            .bind(owner as i32)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM data_operations WHERE owner_id=$1 AND state IN ('pending','running') AND NOT EXISTS(SELECT 1 FROM jobs WHERE jobs.id=data_operations.job_id AND jobs.state='dead')").bind(owner as i32).fetch_one(&mut *tx).await.map_err(db)?;
        if count >= 4 {
            return Err(invalid("at most four active data operations per account"));
        }
        let id = Uuid::new_v4();
        let job = enqueue_job(
            &mut tx,
            &JobSpec::new("export.notes", json!({"operation_id":id})),
        )
        .await?;
        let sql = format!(
            "INSERT INTO data_operations(id,owner_id,kind,input,job_id) VALUES($1,$2,'export.notes',$3,$4) RETURNING {COLS}"
        );
        let row: Row = sqlx::query_as(&sql)
            .bind(id)
            .bind(owner as i32)
            .bind(json!(input))
            .bind(job)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(row.into())
    }
}

impl Handler {
    pub(super) async fn import(&self, job: &ClaimedJob, id: Uuid) -> AppResult<()> {
        let (owner, input): (i32, Value) =
            sqlx::query_as("SELECT owner_id,input FROM data_operations WHERE id=$1")
                .bind(id)
                .fetch_one(&self.repository.pool)
                .await
                .map_err(db)?;
        let storage = if input.get("archive").is_some() {
            Some(self.transfer_storage().await?)
        } else {
            None
        };
        let archive = self
            .repository
            .staged_archive(
                &input,
                storage
                    .as_ref()
                    .and_then(|s| s.max_object_bytes())
                    .unwrap_or(100 * 1024 * 1024),
            )
            .await?;
        if let (Some(parsed), Some(storage)) = (&archive, &storage) {
            self.reserve_assets(job, id, owner, parsed, storage.as_ref())
                .await?;
        }
        let transfer: blinko_core::domain::operations::PortableBatch =
            if input.get("format").is_some() {
                transfer::parse_json(
                    &self.repository.pool,
                    &serde_json::to_vec(&input).map_err(|_| invalid("invalid persisted import"))?,
                )
                .await?
            } else {
                serde_json::from_value(input).map_err(|_| invalid("invalid persisted import"))?
            };
        for (index, portable) in transfer.notes.iter().enumerate() {
            let mut n = portable.note.clone();
            let mut attachment_ids = Vec::new();
            // RAG generation locks precede note writes, matching normal NoteRepository.
            let mut tx = self.repository.pool.begin().await.map_err(db)?;
            sqlx::query("SELECT set_config('blinko.organization_suppress','on',true)")
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            sqlx::query("SELECT id FROM rag_settings WHERE id=1 FOR SHARE")
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=$1 AND lock_token=$2 AND lease_generation=$3 AND state='running' AND lease_expires_at>clock_timestamp() FOR UPDATE)").bind(job.id).bind(job.lock_token).bind(job.lease_generation).fetch_one(&mut *tx).await.map_err(db)?;
            if !valid {
                return Err(invalid("import lease expired"));
            }
            let state: String =
                sqlx::query_scalar("SELECT state FROM data_operations WHERE id=$1 FOR UPDATE")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(db)?;
            if state == "cancelled" {
                return Ok(());
            }
            if state != "running" {
                return Err(invalid("import no longer running"));
            }
            let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM data_operation_items WHERE operation_id=$1 AND source_index=$2)").bind(id).bind(index as i32).fetch_one(&mut *tx).await.map_err(db)?;
            if exists {
                continue;
            }
            // Cross-operation serialization by source identity, not content. Acquire
            // only one source lock per item, after the normal RAG/lease locks.
            let key = format!(
                "{owner}:{}:{}",
                portable.source_namespace, portable.source_id
            );
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,2424))")
                .bind(key)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            // A lock wait may outlive the worker lease; revalidate using the wall
            // clock (now() is frozen at transaction start).
            let live: bool = sqlx::query_scalar(
                "SELECT lease_expires_at>clock_timestamp() FROM jobs WHERE id=$1",
            )
            .bind(job.id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
            if !live {
                return Err(invalid("import lease expired"));
            }
            let prior:Option<(String,Option<String>,Option<i32>)>=sqlx::query_as("SELECT source_digest,COALESCE(CASE WHEN archive_digest=$4 THEN archive_digest END,export_digest),target_note_id FROM portable_note_sources WHERE owner_id=$1 AND source_namespace=$2 AND source_id=$3").bind(owner).bind(&portable.source_namespace).bind(&portable.source_id).bind(&portable.source_digest).fetch_optional(&mut *tx).await.map_err(db)?;
            if let Some((digest, export_digest, target)) = prior {
                let outcome = if digest == portable.source_digest
                    || export_digest.as_deref() == Some(&portable.source_digest)
                {
                    "duplicate"
                } else {
                    "conflict"
                };
                sqlx::query("INSERT INTO data_operation_items(operation_id,source_index,target_note_id,outcome) VALUES($1,$2,$3,$4)").bind(id).bind(index as i32).bind(target).bind(outcome).execute(&mut *tx).await.map_err(db)?;
                checkpoint(&mut tx, id, index as i32 + 1).await?;
                tx.commit().await.map_err(db)?;
                continue;
            }
            if let (Some(parsed), Some(storage)) = (&archive, &storage) {
                let (content, ids) = self
                    .import_assets(&mut tx, id, index, owner, parsed, storage.as_ref())
                    .await?;
                n.content = content;
                attachment_ids = ids;
            }
            let (note_id,created_at,updated_at):(i32,String,String)=sqlx::query_as("INSERT INTO notes(content,type,\"accountId\",\"isArchived\",\"isRecycle\",\"isTop\",\"isReviewed\",metadata,\"sortOrder\",\"createdAt\",\"updatedAt\") VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,COALESCE($10::text::timestamptz,now()),COALESCE($11::text::timestamptz,now())) RETURNING id,to_char(\"createdAt\" AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),to_char(\"updatedAt\" AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')").bind(&n.content).bind(n.note_type).bind(owner).bind(n.is_archived).bind(n.is_recycle).bind(n.is_top).bind(n.is_reviewed).bind(&n.metadata).bind(n.sort_order).bind(&portable.created_at).bind(&portable.updated_at).fetch_one(&mut *tx).await.map_err(db)?;
            let export_digest = normalized(
                portable.source_namespace.clone(),
                portable.source_id.clone(),
                Some(created_at),
                Some(updated_at),
                n.clone(),
            )?
            .source_digest;
            sqlx::query("INSERT INTO portable_note_sources(owner_id,source_namespace,source_id,source_digest,target_note_id,export_digest) VALUES($1,$2,$3,$4,$5,$6)").bind(owner).bind(&portable.source_namespace).bind(&portable.source_id).bind(&portable.source_digest).bind(note_id).bind(export_digest).execute(&mut *tx).await.map_err(db)?;
            for attachment in attachment_ids {
                sqlx::query("UPDATE attachments SET \"noteId\"=$2,\"storageState\"='ready',\"updatedAt\"=now() WHERE id=$1 AND \"accountId\"=$3 AND \"storageState\"='pending'").bind(attachment).bind(note_id).bind(owner).execute(&mut *tx).await.map_err(db)?;
                sqlx::query("INSERT INTO note_attachments(note_id,attachment_id) VALUES($1,$2) ON CONFLICT DO NOTHING").bind(note_id).bind(attachment).execute(&mut *tx).await.map_err(db)?;
            }
            crate::tags::sync_note_tags_in_transaction(
                &mut tx,
                i64::from(owner),
                i64::from(note_id),
                &n.content,
            )
            .await?;
            crate::webhook::enqueue_note_webhook(
                &mut tx,
                "create",
                "blinko.note.create",
                json!({"id":note_id,"content":n.content,"type":n.note_type,"accountId":owner}),
            )
            .await?;
            sqlx::query("INSERT INTO data_operation_items(operation_id,source_index,target_note_id) VALUES($1,$2,$3)").bind(id).bind(index as i32).bind(note_id).execute(&mut *tx).await.map_err(db)?;
            checkpoint(&mut tx, id, index as i32 + 1).await?;
            tx.commit().await.map_err(db)?;
        }
        self.repository.prepare().await?;
        let outcomes:Vec<(i32,String)>=sqlx::query_as("SELECT source_index,outcome FROM data_operation_items WHERE operation_id=$1 ORDER BY source_index").bind(id).fetch_all(&self.repository.pool).await.map_err(db)?;
        let items=outcomes.into_iter().map(|(index,outcome)| {let note=&transfer.notes[index as usize];json!({"source_index":index,"source_namespace":note.source_namespace,"source_id":note.source_id,"outcome":outcome})}).collect::<Vec<_>>();
        let bytes = serde_json::to_vec(
            &json!({"operation_id":id,"warnings":transfer.warnings,"items":items}),
        )
        .map_err(|_| invalid("cannot serialize import report"))?;
        let temp = self
            .repository
            .root
            .join(format!(".{id}.{}.tmp", Uuid::new_v4()));
        write_private(&temp, &bytes).await?;
        let result = self
            .repository
            .publish(
                job,
                id,
                &temp,
                "json",
                "application/json",
                transfer.notes.len() as i32,
            )
            .await;
        let _ = tokio::fs::remove_file(&temp).await;
        result
    }
    pub(super) async fn export(&self, job: &ClaimedJob, id: Uuid) -> AppResult<()> {
        let (owner, selection): (i32, Option<Value>) =
            sqlx::query_as("SELECT owner_id,input FROM data_operations WHERE id=$1")
                .bind(id)
                .fetch_one(&self.repository.pool)
                .await
                .map_err(db)?;
        let format = selection
            .as_ref()
            .and_then(|v| v["format"].as_str())
            .unwrap_or("json");
        let storage = if format == "zip" {
            Some(self.transfer_storage().await?)
        } else {
            None
        };
        let max_bytes = if format == "zip" {
            archive::MAX_EXPANDED as usize
        } else {
            MAX_JSON_BYTES
        };
        let mut tx = self.repository.pool.begin().await.map_err(db)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let lease:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=$1 AND lock_token=$2 AND lease_generation=$3 AND state='running' AND lease_expires_at>clock_timestamp() FOR UPDATE)").bind(job.id).bind(job.lock_token).bind(job.lease_generation).fetch_one(&mut *tx).await.map_err(db)?;
        if !lease {
            return Err(invalid("export lease expired"));
        }
        let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM data_operations WHERE id=$1 AND job_id=$2 AND state='running' FOR UPDATE)").bind(id).bind(job.id).fetch_one(&mut *tx).await.map_err(db)?;
        if !active {
            return Err(invalid("export no longer running"));
        }
        let ids: Option<Vec<i64>> = selection
            .as_ref()
            .and_then(|v| v.get("note_ids"))
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|_| invalid("invalid export selection"))?;
        // Bound the selected owner snapshot before materializing any note JSON.
        let (count,raw_bytes):(i64,Option<i64>)=sqlx::query_as(r#"SELECT count(*),sum(octet_length(content)::bigint+COALESCE(octet_length(metadata::text),0)::bigint)::bigint FROM notes WHERE "accountId"=$1 AND ($2::bigint[] IS NULL OR id::bigint=ANY($2))"#).bind(owner).bind(&ids).fetch_one(&mut *tx).await.map_err(db)?;
        if count > 1000
            || raw_bytes.unwrap_or(0) > max_bytes as i64
            || ids.as_ref().is_some_and(|ids| ids.len() as i64 != count)
        {
            return Err(invalid(
                "export exceeds 1000 notes or 8 MiB, or selected notes changed",
            ));
        }
        let namespace: Uuid =
            sqlx::query_scalar("SELECT namespace FROM portable_transfer_namespace WHERE id=1")
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        let mut rows:Vec<(i32,Value)>=sqlx::query_as(r#"SELECT n.id,jsonb_build_object('content',n.content,'type',n.type,'is_archived',n."isArchived",'is_recycle',n."isRecycle",'is_top',n."isTop",'is_reviewed',n."isReviewed",'metadata',n.metadata,'sort_order',n."sortOrder",'source_id',COALESCE(p.source_id,n.id::text),'source_namespace',COALESCE(p.source_namespace,$2),'created_at',to_char(n."createdAt" AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),'updated_at',to_char(n."updatedAt" AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"')) FROM notes n LEFT JOIN LATERAL (SELECT source_namespace,source_id FROM portable_note_sources WHERE owner_id=$1 AND target_note_id=n.id ORDER BY created_at,source_namespace,source_id LIMIT 1) p ON true WHERE n."accountId"=$1 AND ($3::bigint[] IS NULL OR n.id::bigint=ANY($3)) ORDER BY n.id LIMIT 1001"#).bind(owner).bind(format!("blinko:{namespace}:{owner}")).bind(&ids).fetch_all(&mut *tx).await.map_err(db)?;
        let count = rows.len();
        if count > 1000 || ids.as_ref().is_some_and(|ids| ids.len() != count) {
            return Err(invalid(
                "export exceeds 1000 notes or selected notes changed",
            ));
        }
        if rows
            .iter()
            .any(|(_, n)| ![-1, 0, 1, 2].contains(&(n["type"].as_i64().unwrap_or(99) as i32)))
        {
            return Err(invalid("unsupported exported note type"));
        }
        let native_namespace = format!("blinko:{namespace}:{owner}");
        // Legacy v1 has no attachment-catalog namespace. Upgrade only when
        // stable references need that identity; old path-only full exports keep v1.
        let mut portable_v2 = selection.is_some();
        for (_, value) in &rows {
            let content = value["content"].as_str().unwrap_or("");
            if content.contains("/api/v2/resources/")
                && markdown::links(content)?.iter().any(|(_, dest)| {
                    dest.starts_with("/api/v2/resources/") && dest.ends_with("/content")
                })
            {
                portable_v2 = true;
            }
        }
        if !portable_v2 {
            for (_, value) in &mut rows {
                if let Some(object) = value.as_object_mut() {
                    for key in ["source_id", "source_namespace", "created_at", "updated_at"] {
                        object.remove(key);
                    }
                }
            }
        }
        let attachment_namespace = namespace.to_string();
        let output = JsonExport {
            format: if portable_v2 {
                "blinko-notes-v2"
            } else {
                "blinko-notes-v1"
            },
            version: portable_v2.then_some(2),
            source_namespace: portable_v2.then_some(native_namespace.as_str()),
            attachment_namespace: portable_v2.then_some(attachment_namespace.as_str()),
            notes: rows.iter().map(|(_, value)| value).collect(),
        };
        // Escapes and field overhead can exceed the raw estimate. Stop writing
        // at 8 MiB, and reject before committing any native source provenance.
        let (bytes, extension, mime, archive_digests) = match format {
            "json" => (
                bounded_export_json(&output)?,
                "json",
                "application/json",
                vec![],
            ),
            "markdown" => {
                if rows.len() != 1 {
                    return Err(invalid("standalone Markdown requires one selected note"));
                }
                let value = &rows[0].1;
                (
                    markdown::render(
                        value,
                        value["content"]
                            .as_str()
                            .ok_or_else(|| invalid("missing content"))?,
                    )?,
                    "md",
                    "text/markdown; charset=utf-8",
                    vec![],
                )
            }
            "zip" => {
                let (bytes, digests) = archive::export_bytes(
                    &mut tx,
                    owner,
                    &rows,
                    storage.as_ref().expect("ZIP storage").as_ref(),
                )
                .await?;
                (bytes, "zip", "application/zip", digests)
            }
            _ => return Err(invalid("unsupported export format")),
        };
        // Establish native-source provenance in the same export snapshot. Imported
        // sources retain their original identity and digest, including tombstones.
        for (target, value) in rows.iter().filter(|_| portable_v2) {
            if value["source_namespace"].as_str() == Some(&native_namespace) {
                let mut note_value = value.clone();
                let object = note_value
                    .as_object_mut()
                    .ok_or_else(|| invalid("invalid export note"))?;
                object.remove("source_id");
                object.remove("source_namespace");
                object.remove("created_at");
                object.remove("updated_at");
                let dto: Dto = serde_json::from_value(note_value)
                    .map_err(|_| invalid("invalid export note"))?;
                let source_id = value["source_id"]
                    .as_str()
                    .ok_or_else(|| invalid("invalid source id"))?;
                let portable = transfer::normalized(
                    native_namespace.clone(),
                    source_id.into(),
                    value["created_at"].as_str().map(str::to_owned),
                    value["updated_at"].as_str().map(str::to_owned),
                    from_dto(dto),
                )?;
                sqlx::query("INSERT INTO portable_note_sources(owner_id,source_namespace,source_id,source_digest,target_note_id) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING").bind(owner).bind(&native_namespace).bind(source_id).bind(portable.source_digest).bind(target).execute(&mut *tx).await.map_err(db)?;
            }
        }
        for (target, value) in &rows {
            if let Some((_, digest)) = archive_digests.iter().find(|((namespace, source), _)| {
                value["source_id"].as_str() == Some(source.as_str())
                    && value["source_namespace"].as_str() == Some(namespace.as_str())
            }) {
                let original = transfer::normalized(
                    value["source_namespace"]
                        .as_str()
                        .expect("namespace")
                        .into(),
                    value["source_id"].as_str().expect("source").into(),
                    value["created_at"].as_str().map(str::to_owned),
                    value["updated_at"].as_str().map(str::to_owned),
                    {
                        let mut dto = value.clone();
                        for key in ["source_id", "source_namespace", "created_at", "updated_at"] {
                            dto.as_object_mut().expect("object").remove(key);
                        }
                        from_dto(
                            serde_json::from_value(dto)
                                .map_err(|_| invalid("invalid export note"))?,
                        )
                    },
                )?;
                sqlx::query("UPDATE portable_note_sources SET archive_digest=$4 WHERE owner_id=$1 AND source_namespace=$2 AND source_id=$3 AND target_note_id=$5 AND archive_digest IS NULL AND (source_digest=$6 OR export_digest=$6)").bind(owner).bind(value["source_namespace"].as_str()).bind(value["source_id"].as_str()).bind(digest).bind(target).bind(original.source_digest).execute(&mut *tx).await.map_err(db)?;
            }
        }
        assert_live_lease(&mut tx, job).await?;
        if format != "zip" {
            tx.commit().await.map_err(db)?;
            self.repository.prepare().await?;
            let temp = self
                .repository
                .root
                .join(format!(".{id}.{}.tmp", Uuid::new_v4()));
            write_private(&temp, &bytes).await?;
            let result = self
                .repository
                .publish(job, id, &temp, extension, mime, count as i32)
                .await;
            let _ = tokio::fs::remove_file(&temp).await;
            result
        } else {
            self.repository.prepare().await?;
            let temp = self
                .repository
                .root
                .join(format!(".{id}.{}.tmp", Uuid::new_v4()));
            write_private(&temp, &bytes).await?;
            let name = format!("{id}.{}.zip", job.lease_generation);
            let sha = hex::encode(Sha256::digest(&bytes));
            tokio::fs::rename(&temp, self.repository.root.join(&name))
                .await
                .map_err(|_| invalid("cannot publish ZIP artifact"))?;
            let artifact = json!({"name":name,"size":bytes.len(),"sha256":sha,"content_type":mime,"warnings":rows.iter().flat_map(|(_,n)|markdown::links(n["content"].as_str().unwrap_or("")).unwrap_or_default().into_iter().filter(|(_,d)|d.starts_with("https://")||d.starts_with("http://")).map(|(_,d)|format!("External dependency (not fetched): {d}"))).take(24).collect::<Vec<_>>()});
            sqlx::query("UPDATE data_operations SET state='succeeded',processed=$2,total=$2,artifact=$3,updated_at=now() WHERE id=$1").bind(id).bind(count as i32).bind(artifact).execute(&mut *tx).await.map_err(db)?;
            assert_live_lease(&mut tx, job).await?;
            tx.commit().await.map_err(db)?;
            Ok(())
        }
    }
}

async fn checkpoint(tx: &mut Transaction<'_, Postgres>, id: Uuid, processed: i32) -> AppResult<()> {
    sqlx::query("UPDATE data_operations SET processed=$2,artifact=(SELECT jsonb_build_object('new_count',count(*) FILTER(WHERE outcome='new'),'duplicate_count',count(*) FILTER(WHERE outcome='duplicate'),'conflict_count',count(*) FILTER(WHERE outcome='conflict')) FROM data_operation_items WHERE operation_id=$1),updated_at=now() WHERE id=$1").bind(id).bind(processed).execute(&mut **tx).await.map_err(db)?;
    let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM jobs j JOIN data_operations d ON d.job_id=j.id WHERE d.id=$1 AND j.state='running' AND j.lease_expires_at>clock_timestamp())").bind(id).fetch_one(&mut **tx).await.map_err(db)?;
    if !live {
        return Err(invalid("import lease expired before checkpoint commit"));
    }
    Ok(())
}

/// The exported document, shared by both engines.
///
/// Deliberately one definition: the field names and the order the optional fields
/// appear in *are* the interchange format. A second copy on the embedded side would
/// drift the first time either engine gained a field, and the drift would only show
/// up as an import that silently ignored a flag.
#[derive(serde::Serialize)]
pub(crate) struct JsonExport<'a> {
    pub(crate) format: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source_namespace: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) attachment_namespace: Option<&'a str>,
    pub(crate) notes: Vec<&'a Value>,
}
/// The exact output buffer never grows beyond the public JSON byte limit.
pub(crate) fn bounded_export_json(output: &JsonExport<'_>) -> AppResult<Vec<u8>> {
    struct BoundedWriter {
        bytes: Vec<u8>,
    }
    impl std::io::Write for BoundedWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > MAX_JSON_BYTES - self.bytes.len() {
                return Err(std::io::Error::other("export JSON exceeds 8 MiB"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = BoundedWriter {
        bytes: Vec::with_capacity(MAX_JSON_BYTES),
    };
    serde_json::to_writer(&mut writer, output)
        .map_err(|_| invalid("export JSON exceeds 8 MiB or cannot be serialized"))?;
    Ok(writer.bytes)
}

pub(crate) fn measure_json<T: serde::Serialize>(value: &T, limit: usize) -> AppResult<()> {
    struct Counter {
        count: usize,
        limit: usize,
    }
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit - self.count {
                return Err(std::io::Error::other("normalized preview exceeds limit"));
            }
            self.count += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(&mut Counter { count: 0, limit }, value)
        .map_err(|_| invalid("normalized preview exceeds limit"))
}
