//! SQLite DDL for the slices implemented so far.
//!
//! Table and column names deliberately mirror the PostgreSQL schema so the
//! queries stay recognisable side by side. Types do not mirror it: PostgreSQL has
//! `vector`, SQLite has `BLOB`, and pretending otherwise produces the silent
//! divergence described in `docs/architecture/SQLITE_DIALECT.md`.
//!
//! `ALL` remains the frozen prototype schema; `MIGRATIONS` composes append-only
//! managed migrations for the portable database bootstrap.
//!
//! ## One owner per table
//!
//! Every table is declared exactly once, as its own constant, and the slice
//! constants below only *compose* those constants. This is not tidiness: a second
//! `CREATE TABLE IF NOT EXISTS "notes"` is a silent no-op, so two slices declaring
//! the same table with different columns would hand whichever column set happened
//! to run first to both of them - a difference no test can see and no compiler can
//! catch. `RAG_SLICE` used to carry a five-column `notes` of its own while
//! `NOTES_SLICE` carried an eighteen-column one; whichever was applied first won.
//!
//! ## Time
//!
//! Every timestamp column is INTEGER epoch milliseconds, computed by the caller.
//! The note slice already speaks milliseconds (`created_at_millis`), the job queue
//! compares leases against a millisecond deadline, and SQLite's own
//! `CURRENT_TIMESTAMP` is a *text* format with one-second resolution - mixing the
//! two produces comparisons that are correct only while the strings happen to sort
//! the way the numbers would. `jobs` inserts that do not name a time still get a
//! second-resolution default so the enqueue path stays a single statement.

/// Canonical `notes` table. Timestamps are epoch milliseconds; `metadata` is TEXT
/// holding JSON because SQLite accepts `CAST(x AS jsonb)` without doing anything.
///
/// `createdAt`/`updatedAt` carry `DEFAULT 0` so a test that only cares about the
/// columns it names does not have to invent a clock. The repository always binds
/// them explicitly, so the default never reaches production data.
const NOTES_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "notes"(
         "id" INTEGER PRIMARY KEY AUTOINCREMENT,
         "type" INTEGER NOT NULL DEFAULT 0,
         "content" TEXT NOT NULL DEFAULT '',
         "isArchived" BOOLEAN NOT NULL DEFAULT 0,
         "isRecycle" BOOLEAN NOT NULL DEFAULT 0,
         "isShare" BOOLEAN NOT NULL DEFAULT 0,
         "isTop" BOOLEAN NOT NULL DEFAULT 0,
         "isReviewed" BOOLEAN NOT NULL DEFAULT 0,
         "sharePassword" TEXT NOT NULL DEFAULT '',
         "shareEncryptedUrl" TEXT,
         "shareExpiryDate" INTEGER,
         "shareMaxView" INTEGER,
         "shareViewCount" INTEGER,
         "metadata" TEXT,
         "accountId" INTEGER,
         "sortOrder" INTEGER NOT NULL DEFAULT 0,
         "createdAt" INTEGER NOT NULL DEFAULT 0,
         "updatedAt" INTEGER NOT NULL DEFAULT 0,
         "revision" INTEGER NOT NULL DEFAULT 0
       )"#;

const NOTE_HISTORY_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "noteHistory"(
         "id" INTEGER PRIMARY KEY AUTOINCREMENT,
         "noteId" INTEGER NOT NULL,
         "content" TEXT NOT NULL,
         "metadata" TEXT,
         "version" INTEGER NOT NULL,
         "accountId" INTEGER,
         "createdAt" INTEGER NOT NULL
       )"#;

const NOTE_INTERNAL_SHARE_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "noteInternalShare"(
         "noteId" INTEGER NOT NULL,
         "accountId" INTEGER NOT NULL,
         "canEdit" BOOLEAN NOT NULL DEFAULT 0,
         PRIMARY KEY("noteId","accountId")
       )"#;

const TAGS_TO_NOTE_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "tagsToNote"(
         "noteId" INTEGER NOT NULL,
         "tagId" INTEGER NOT NULL,
         PRIMARY KEY("noteId","tagId")
       )"#;

/// Tag vocabulary. The unique index is on the *expression*
/// `COALESCE("accountId",0)`, matching PostgreSQL: a plain unique index over
/// `("accountId","parent","name")` would not deduplicate because SQLite treats
/// every NULL as distinct, so system tags (no owner) would be inserted again on
/// every save.
const TAG_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "tag"(
         "id" INTEGER PRIMARY KEY AUTOINCREMENT,
         "name" TEXT NOT NULL,
         "icon" TEXT NOT NULL DEFAULT '',
         "parent" INTEGER NOT NULL DEFAULT 0,
         "sortOrder" INTEGER NOT NULL DEFAULT 0,
         "accountId" INTEGER,
         "createdAt" INTEGER NOT NULL DEFAULT 0,
         "updatedAt" INTEGER NOT NULL DEFAULT 0
       )"#;

const TAG_PATH_INDEX: &str = r#"CREATE UNIQUE INDEX IF NOT EXISTS "tag_path_idx"
       ON "tag"(COALESCE("accountId",0),"parent","name")"#;

/// Directed note-to-note links. Unlike `tagsToNote` this table is *rewritten* on
/// save, so it carries no extra columns.
const NOTE_REFERENCE_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "noteReference"(
         "fromNoteId" INTEGER NOT NULL,
         "toNoteId" INTEGER NOT NULL,
         PRIMARY KEY("fromNoteId","toNoteId")
       )"#;

/// Attachment rows need `accountId`, `type` and `updatedAt` because linking is
/// ownership-checked: a shared editor may keep links that already exist but must
/// not be able to pull another account's private file onto this note.
const ATTACHMENTS_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "attachments"(
         "id" INTEGER PRIMARY KEY AUTOINCREMENT,
         "noteId" INTEGER,
         "path" TEXT NOT NULL,
         "storageState" TEXT NOT NULL DEFAULT 'ready',
         "type" TEXT NOT NULL DEFAULT 'file',
         "accountId" INTEGER,
         "updatedAt" INTEGER NOT NULL DEFAULT 0
       )"#;

/// The PostgreSQL trigger `rag_note_revision` bumps `revision` when content,
/// `isRecycle` or `accountId` change, and the embedding coverage check depends on
/// that: "work row is done at the note's current revision" only means "the stored
/// vector matches the current content" if every such change moves the counter.
///
/// PostgreSQL can afford to recompute `md5(content)` inside the coverage query;
/// SQLite cannot without hashing every note in Rust on every job, which turns a
/// linear job into a quadratic pass over the library. Enforcing the invariant in
/// the database instead keeps coverage a single indexed comparison and makes the
/// rule impossible to forget in a future write path.
///
/// `IS NOT` rather than `<>` for `accountId`: it can be NULL, and `<>` against
/// NULL evaluates to NULL, which would let the assertion pass silently.
const NOTES_REVISION_TRIGGER: &str = r#"CREATE TRIGGER IF NOT EXISTS "notes_revision_monotonic"
       BEFORE UPDATE OF "content","isRecycle","accountId" ON "notes"
       FOR EACH ROW
       WHEN (NEW."content" <> OLD."content"
             OR NEW."isRecycle" <> OLD."isRecycle"
             OR NEW."accountId" IS NOT OLD."accountId")
            AND NEW."revision" <= OLD."revision"
       BEGIN
         SELECT RAISE(ABORT, 'note content changed without a revision bump');
       END"#;

const RAG_SETTINGS_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "rag_settings"(
         "id" INTEGER PRIMARY KEY,
         "enabled" BOOLEAN NOT NULL DEFAULT 0,
         "active_generation" INTEGER,
         "desired_generation" INTEGER
       )"#;

/// Generation configuration, mirroring the PostgreSQL columns the embedding
/// handler actually reads. The scan columns exist because publication is decided
/// by them: a generation is only allowed to become active once its scan finished
/// and every note has a vector.
const RAG_GENERATIONS_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "rag_generations"(
         "id" INTEGER PRIMARY KEY AUTOINCREMENT,
         "state" TEXT NOT NULL,
         "protocol" TEXT NOT NULL DEFAULT 'openai-compatible',
         "base_url" TEXT NOT NULL,
         "model" TEXT NOT NULL,
         "api_key" TEXT NOT NULL DEFAULT '',
         "dimensions" INTEGER NOT NULL,
         "timeout_ms" INTEGER NOT NULL DEFAULT 60000,
         "chunk_version" INTEGER NOT NULL DEFAULT 1,
         "scan_cursor" INTEGER NOT NULL DEFAULT 0,
         "scan_max_id" INTEGER NOT NULL DEFAULT 0,
         "scan_complete" BOOLEAN NOT NULL DEFAULT 0,
         "created_at" INTEGER NOT NULL DEFAULT 0
       )"#;

const NOTE_EMBEDDINGS_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "note_embeddings"(
         "generation_id" INTEGER NOT NULL,
         "note_id" INTEGER NOT NULL,
         "chunk_index" INTEGER NOT NULL,
         "revision" INTEGER NOT NULL,
         "content_hash" TEXT NOT NULL,
         "content" TEXT NOT NULL,
         "dimensions" INTEGER NOT NULL,
         "embedding" BLOB NOT NULL,
         PRIMARY KEY("generation_id","note_id","chunk_index")
       )"#;

const RAG_WORK_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "rag_work"(
         "generation_id" INTEGER NOT NULL,
         "note_id" INTEGER NOT NULL,
         "revision" INTEGER NOT NULL,
         "content_hash" TEXT NOT NULL,
         "state" TEXT NOT NULL DEFAULT 'pending'
             CHECK ("state" IN ('pending','done','failed')),
         "last_error" TEXT,
         PRIMARY KEY("generation_id","note_id")
       )"#;

/// The durable queue. Columns match the PostgreSQL table after
/// `0010_p5_job_queue.sql`, with two deliberate differences: `payload` is TEXT
/// (SQLite has no `jsonb`, and `CAST(... AS jsonb)` is silently a no-op) and the
/// time columns are INTEGER epoch milliseconds (see the module docs).
///
/// `available_at` and the audit columns have second-resolution defaults so that
/// the enqueue statement in `rag_enqueue` stays a single `INSERT`; every other
/// writer binds them explicitly.
const JOBS_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "jobs"(
         "id" INTEGER PRIMARY KEY AUTOINCREMENT,
         "kind" TEXT NOT NULL,
         "payload" TEXT NOT NULL,
         "payload_version" INTEGER NOT NULL DEFAULT 1
             CHECK ("payload_version" > 0),
         "max_attempts" INTEGER NOT NULL DEFAULT 5
             CHECK ("max_attempts" > 0),
         "idempotency_key" TEXT UNIQUE,
         "state" TEXT NOT NULL DEFAULT 'pending'
             CHECK ("state" IN ('pending','running','succeeded','failed','dead')),
         "attempts" INTEGER NOT NULL DEFAULT 0
             CHECK ("attempts" >= 0),
         "available_at" INTEGER NOT NULL
             DEFAULT (CAST(strftime('%s','now') AS INTEGER) * 1000),
         "locked_at" INTEGER,
         "lock_token" TEXT,
         "lease_expires_at" INTEGER,
         "lease_generation" INTEGER NOT NULL DEFAULT 0
             CHECK ("lease_generation" >= 0),
         "last_error" TEXT,
         "created_at" INTEGER NOT NULL
             DEFAULT (CAST(strftime('%s','now') AS INTEGER) * 1000),
         "updated_at" INTEGER NOT NULL
             DEFAULT (CAST(strftime('%s','now') AS INTEGER) * 1000)
       )"#;

/// Durable interval schedules, mirroring PostgreSQL's `job_schedules`.
///
/// Timestamps are epoch milliseconds rather than timestamps: every other SQLite table
/// stores time that way, and mixing the two would make `next_run_at <= now` comparisons
/// depend on which side converted.
const JOB_SCHEDULES_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "job_schedules"(
         "id" INTEGER PRIMARY KEY AUTOINCREMENT,
         "name" TEXT NOT NULL UNIQUE,
         "job_kind" TEXT NOT NULL,
         "payload" TEXT NOT NULL DEFAULT '{}',
         "payload_version" INTEGER NOT NULL DEFAULT 1
             CHECK ("payload_version" > 0),
         "max_attempts" INTEGER NOT NULL DEFAULT 5
             CHECK ("max_attempts" > 0),
         "interval_seconds" INTEGER NOT NULL
             CHECK ("interval_seconds" > 0),
         "enabled" INTEGER NOT NULL DEFAULT 1,
         "next_run_at" INTEGER NOT NULL,
         "last_enqueued_at" INTEGER,
         "created_at" INTEGER NOT NULL
             DEFAULT (CAST(strftime('%s','now') AS INTEGER) * 1000),
         "updated_at" INTEGER NOT NULL
             DEFAULT (CAST(strftime('%s','now') AS INTEGER) * 1000)
       )"#;

const JOB_SCHEDULES_DUE_INDEX: &str = r#"CREATE INDEX IF NOT EXISTS "job_schedules_due_idx"
    ON "job_schedules"("enabled","next_run_at","id")"#;

const JOBS_CLAIM_INDEX: &str =
    r#"CREATE INDEX IF NOT EXISTS "jobs_claim_idx" ON "jobs"("state","available_at","id")"#;

/// Webhook configuration: exactly one row, as in PostgreSQL (`CHECK (id = 1)`).
///
/// The migration inserts the row instead of making `load` tolerate a missing one:
/// "no row" and "disabled" would otherwise be the same answer, and only the second
/// is a valid empty configuration.
const WEBHOOK_CONFIG_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "webhook_config"(
         "id" INTEGER PRIMARY KEY CHECK ("id" = 1),
         "endpoint" TEXT,
         "secret" TEXT,
         "enabled" BOOLEAN NOT NULL DEFAULT 0,
         "created_at" INTEGER NOT NULL DEFAULT 0,
         "updated_at" INTEGER NOT NULL DEFAULT 0
       )"#;

const WEBHOOK_CONFIG_ROW: &str =
    r#"INSERT INTO "webhook_config"("id") VALUES(1) ON CONFLICT("id") DO NOTHING"#;

/// The webhook outbox. `event_id` is TEXT because SQLite has no UUID type, and
/// `signing_secret` is frozen per row: rotating the configuration must not re-sign
/// an event queued under the previous key.
const WEBHOOK_DELIVERIES_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "webhook_deliveries"(
         "event_id" TEXT PRIMARY KEY,
         "job_id" INTEGER,
         "webhook_type" TEXT NOT NULL,
         "activity_type" TEXT NOT NULL,
         "endpoint" TEXT NOT NULL,
         "signing_secret" TEXT,
         "status" TEXT NOT NULL DEFAULT 'pending'
             CHECK ("status" IN ('pending','retrying','succeeded','permanent_failed','dead')),
         "attempts" INTEGER NOT NULL DEFAULT 0 CHECK ("attempts" >= 0),
         "status_code" INTEGER,
         "latency_ms" INTEGER,
         "response_body" TEXT,
         "last_error" TEXT,
         "created_at" INTEGER NOT NULL DEFAULT 0,
         "updated_at" INTEGER NOT NULL DEFAULT 0,
         "delivered_at" INTEGER
       )"#;

const WEBHOOK_DELIVERIES_INDEX: &str = r#"CREATE INDEX IF NOT EXISTS "webhook_deliveries_status_created_idx"
       ON "webhook_deliveries"("status","created_at")"#;

/// Data operations: one row per requested import, export or backup.
///
/// `id` is TEXT holding a UUID string. SQLite has no UUID type, and a BLOB would
/// make the value unreadable from `sqlite3`, which is the tool an operator reaches
/// for when a backup job is stuck.
///
/// `input` and `artifact` are TEXT JSON, matching the rest of the embedded schema:
/// `CAST(x AS jsonb)` is accepted by SQLite and does nothing, so a column that
/// *looks* typed JSON would silently store text anyway.
const DATA_OPERATIONS_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "data_operations"(
         "id" TEXT PRIMARY KEY,
         "owner_id" INTEGER NOT NULL REFERENCES "accounts"("id") ON DELETE CASCADE,
         "kind" TEXT NOT NULL
             CHECK ("kind" IN ('import.notes','export.notes','backup.create')),
         "state" TEXT NOT NULL DEFAULT 'pending'
             CHECK ("state" IN ('pending','running','succeeded','failed','cancelled')),
         "input" TEXT,
         "processed" INTEGER NOT NULL DEFAULT 0 CHECK ("processed" >= 0),
         "total" INTEGER NOT NULL DEFAULT 0 CHECK ("total" >= 0),
         "job_id" INTEGER,
         "artifact" TEXT,
         "error_code" TEXT,
         "created_at" INTEGER NOT NULL DEFAULT 0,
         "updated_at" INTEGER NOT NULL DEFAULT 0
       )"#;

const DATA_OPERATIONS_OWNER_INDEX: &str = r#"CREATE INDEX IF NOT EXISTS "data_operations_owner_idx"
       ON "data_operations"("owner_id","created_at" DESC)"#;

/// The single-row maintenance window, mirroring PostgreSQL's `maintenance_state`.
///
/// PostgreSQL uses it to refuse writes during `pg_dump`. Nothing in the embedded
/// runtime gates note writes on it yet: SQLite's `VACUUM INTO` reads a consistent
/// snapshot without stopping writers, so the window only serialises two concurrent
/// backups and answers `GET /api/v2/maintenance`. Saying so here keeps the next
/// reader from assuming a guarantee that is not implemented.
const MAINTENANCE_STATE_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "maintenance_state"(
         "id" INTEGER PRIMARY KEY CHECK ("id" = 1),
         "owner_token" TEXT,
         "expires_at" INTEGER,
         "started_at" INTEGER,
         "reason" TEXT
       )"#;

const MAINTENANCE_STATE_ROW: &str = r#"INSERT INTO "maintenance_state"("id") VALUES(1)
       ON CONFLICT("id") DO NOTHING"#;

/// Schema for the operations slice, for fixtures that only exercise operations.
pub const OPERATIONS_SLICE: &[&str] = &[
    DATA_OPERATIONS_TABLE,
    DATA_OPERATIONS_OWNER_INDEX,
    MAINTENANCE_STATE_TABLE,
    MAINTENANCE_STATE_ROW,
];

/// The portable-transfer catalog: where an exported note came from, and which
/// incoming notes have already been applied.
///
/// `portable_transfer_namespace` is the identity of *this* instance. A note exported
/// from here carries `source_namespace = blinko:<namespace>:<owner>`, so importing it
/// back recognises its own provenance instead of creating a duplicate. It is a
/// single row for the same reason PostgreSQL makes it one: two namespaces in one
/// database would make that identity ambiguous.
///
/// The value is generated in SQL because migrations are a static statement list.
/// The expression is the standard SQLite UUID v4 construction - `randomblob(4)` is
/// eight hex characters, and the version/variant nibbles are overwritten rather than
/// derived, so the result is a well-formed UUID and not just 36 random characters.
const PORTABLE_NAMESPACE_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "portable_transfer_namespace"(
         "id" INTEGER PRIMARY KEY CHECK ("id" = 1),
         "namespace" TEXT NOT NULL
       )"#;

const PORTABLE_NAMESPACE_ROW: &str = r#"INSERT INTO "portable_transfer_namespace"("id","namespace")
       VALUES(1, lower(
         hex(randomblob(4)) || '-' ||
         hex(randomblob(2)) || '-4' || substr(hex(randomblob(2)),2) || '-' ||
         substr('89ab', abs(random()) % 4 + 1, 1) || substr(hex(randomblob(2)),2) || '-' ||
         hex(randomblob(6))
       ))
       ON CONFLICT("id") DO NOTHING"#;

/// One row per (account, source) pair: the digest of what was imported, the note it
/// became, and the digest that note had when it was exported back out.
///
/// `target_note_id` is nullable on purpose. Deleting an imported note leaves the
/// row behind as a tombstone: without it, re-importing the same file would resurrect
/// a note the user deliberately deleted, and a conflicting edit would be accepted
/// because "there is no such source". `source_disposition` in `blinko-core` reads
/// this table and is shared with PostgreSQL rather than reimplemented here.
///
/// `export_digest` is the digest of the *stored* note, which differs from
/// `source_digest` whenever the engine changed something on the way in - the
/// millisecond timestamp truncation this engine performs is exactly such a case. An
/// importing client must be able to re-import its own export without being told it
/// conflicts with itself.
const PORTABLE_NOTE_SOURCES_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "portable_note_sources"(
         "owner_id" INTEGER NOT NULL,
         "source_namespace" TEXT NOT NULL,
         "source_id" TEXT NOT NULL,
         "source_digest" TEXT NOT NULL,
         "target_note_id" INTEGER,
         "export_digest" TEXT,
         "archive_digest" TEXT,
         "created_at" INTEGER NOT NULL DEFAULT 0,
         PRIMARY KEY ("owner_id","source_namespace","source_id")
       )"#;

const PORTABLE_NOTE_SOURCES_TARGET_INDEX: &str = r#"CREATE INDEX IF NOT EXISTS "portable_note_sources_target_idx"
       ON "portable_note_sources"("owner_id","target_note_id")"#;

/// A parsed, normalized import held between `preflight` and `submit`.
///
/// The batch is stored normalized rather than as the uploaded bytes: `submit` must
/// enqueue exactly what the caller was shown a preview of, and re-parsing the
/// original upload at submit time would allow the two to disagree if the parser
/// changed between the two calls.
const PORTABLE_PREVIEWS_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "portable_transfer_previews"(
         "id" TEXT PRIMARY KEY,
         "owner_id" INTEGER NOT NULL,
         "input" TEXT NOT NULL,
         "created_at" INTEGER NOT NULL DEFAULT 0,
         "expires_at" INTEGER NOT NULL DEFAULT 0,
         "operation_id" TEXT
       )"#;

const PORTABLE_PREVIEWS_EXPIRY_INDEX: &str = r#"CREATE INDEX IF NOT EXISTS "portable_previews_expiry_idx"
       ON "portable_transfer_previews"("expires_at")"#;

/// One row per source index an import attempt has finished.
///
/// This is the import's checkpoint: a worker that loses its lease mid-batch resumes
/// by skipping the indexes already present here, which is what makes a retry
/// idempotent without re-reading the note to decide whether it was written.
const DATA_OPERATION_ITEMS_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "data_operation_items"(
         "operation_id" TEXT NOT NULL,
         "source_index" INTEGER NOT NULL,
         "target_note_id" INTEGER,
         "outcome" TEXT NOT NULL DEFAULT 'new'
             CHECK ("outcome" IN ('new','duplicate','conflict')),
         PRIMARY KEY ("operation_id","source_index")
       )"#;

/// Schema for the portable-transfer slice, for fixtures that exercise import/export.
pub const TRANSFER_SLICE: &[&str] = &[
    PORTABLE_NAMESPACE_TABLE,
    PORTABLE_NAMESPACE_ROW,
    PORTABLE_NOTE_SOURCES_TABLE,
    PORTABLE_NOTE_SOURCES_TARGET_INDEX,
    PORTABLE_PREVIEWS_TABLE,
    PORTABLE_PREVIEWS_EXPIRY_INDEX,
    DATA_OPERATION_ITEMS_TABLE,
];

/// Schema for fixtures that exercise note writes: every write may enqueue a
/// webhook, so a fixture without these tables fails on its first insert.
///
/// Kept out of `ALL` on purpose - `ALL` is migration 1's frozen statement list,
/// and extending it would change a checksum that every existing database records.
pub const WEBHOOK_SLICE: &[&str] = &[
    WEBHOOK_CONFIG_TABLE,
    WEBHOOK_CONFIG_ROW,
    WEBHOOK_DELIVERIES_TABLE,
    WEBHOOK_DELIVERIES_INDEX,
];

/// The identity stub migration 4 created for the agent tool catalog's foreign key.
///
/// It carries only the columns that catalog needed; the client surface arrived later
/// and extends it rather than recreating it, because every `ai_agent_tool_catalog` row
/// points at this table by id.
pub const MCP_IDENTITY_TABLE: &str = "CREATE TABLE remote_mcp_servers(id INTEGER PRIMARY KEY,owner_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,revision INTEGER NOT NULL DEFAULT 1,enabled INTEGER NOT NULL DEFAULT 0)";

/// The client surface: the columns PostgreSQL's `remote_mcp_servers` has, added to the
/// stub, plus the call audit.
///
/// `ALTER TABLE ... ADD COLUMN` rather than `CREATE TABLE IF NOT EXISTS`: the stub
/// already exists on every database that ran migration 4, so a `CREATE` would be a
/// silent no-op and every later query would fail on a missing column. Rebuilding the
/// table is not an option either - the agent catalog references it.
pub const MCP_SLICE: &[&str] = &[
    r#"ALTER TABLE "remote_mcp_servers" ADD COLUMN "name" TEXT NOT NULL DEFAULT ''"#,
    r#"ALTER TABLE "remote_mcp_servers" ADD COLUMN "url" TEXT NOT NULL DEFAULT ''"#,
    r#"ALTER TABLE "remote_mcp_servers" ADD COLUMN "token" TEXT NOT NULL DEFAULT ''"#,
    r#"ALTER TABLE "remote_mcp_servers" ADD COLUMN "created_at" INTEGER NOT NULL DEFAULT 0"#,
    r#"ALTER TABLE "remote_mcp_servers" ADD COLUMN "updated_at" INTEGER NOT NULL DEFAULT 0"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS "remote_mcp_servers_owner_name_idx"
       ON "remote_mcp_servers"("owner_id","name")"#,
    MCP_AUDIT_TABLE,
    MCP_AUDIT_OWNER_INDEX,
];

/// One row per remote call or agent run. The status is written before the network
/// call and finished after it, so a crash leaves `running` - which the read path
/// reports as a failure with an unknown outcome rather than as success.
const MCP_AUDIT_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "mcp_call_audit"(
         "id" TEXT PRIMARY KEY,
         "owner_id" INTEGER NOT NULL,
         "server_id" INTEGER,
         "tool_name" TEXT,
         "kind" TEXT NOT NULL CHECK ("kind" IN ('call','run')),
         "status" TEXT NOT NULL
             CHECK ("status" IN ('running','succeeded','failed','cancelled')),
         "error_code" TEXT,
         "created_at" INTEGER NOT NULL DEFAULT (unixepoch()*1000),
         "updated_at" INTEGER NOT NULL DEFAULT (unixepoch()*1000)
       )"#;

const MCP_AUDIT_OWNER_INDEX: &str = r#"CREATE INDEX IF NOT EXISTS "mcp_audit_owner_idx"
       ON "mcp_call_audit"("owner_id","created_at" DESC)"#;

/// The columns the logical snapshot importer compares by name.
///
/// A snapshot is only portable if both engines describe a table with the same
/// columns. Five tables disagreed, and the mismatch was invisible until a real
/// cross-engine import ran:
///
/// - `accounts` lacked `description`, `note` and `linkAccountId`, so a PostgreSQL
///   profile would have been truncated on the way in.
/// - `attachments` called its public-delivery flag `public_enabled`, while PostgreSQL
///   calls it `publicDeliveryEnabled` - the same fact under two names.
/// - `tagsToNote`, `noteReference` and `noteInternalShare` had no surrogate `id`, and
///   the two latter no timestamps.
///
/// Added rather than rebuilt: every one of these tables is referenced by a foreign
/// key or by a row-level trigger, and SQLite cannot add a primary key in place. A
/// unique index on the backfilled `id` gives the importer what it needs - uniqueness -
/// without pretending the table was recreated.
const TRANSFER_PARITY_SLICE: &[&str] = &[
    r#"ALTER TABLE "accounts" ADD COLUMN "description" TEXT NOT NULL DEFAULT ''"#,
    r#"ALTER TABLE "accounts" ADD COLUMN "note" INTEGER NOT NULL DEFAULT 0"#,
    r#"ALTER TABLE "accounts" ADD COLUMN "linkAccountId" INTEGER"#,
    r#"ALTER TABLE "attachments" ADD COLUMN "publicDeliveryEnabled" INTEGER NOT NULL DEFAULT 0"#,
    r#"UPDATE "attachments" SET "publicDeliveryEnabled"="public_enabled""#,
    r#"ALTER TABLE "attachments" DROP COLUMN "public_enabled""#,
    r#"ALTER TABLE "tagsToNote" ADD COLUMN "id" INTEGER"#,
    r#"UPDATE "tagsToNote" SET "id"=rowid WHERE "id" IS NULL"#,
    // The three tables now carry a surrogate id, but SQLite only auto-fills one for
    // `INTEGER PRIMARY KEY`, which these tables cannot become in place. The trigger
    // supplies rowid, so every row written after the migration is importable - not
    // only the rows the backfill above happened to see.
    r#"CREATE TRIGGER IF NOT EXISTS "tagsToNote_id_assign"
       AFTER INSERT ON "tagsToNote" WHEN NEW."id" IS NULL
       BEGIN UPDATE "tagsToNote" SET "id"=NEW.rowid WHERE rowid=NEW.rowid; END"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS "tagsToNote_id_idx" ON "tagsToNote"("id")"#,
    r#"ALTER TABLE "noteReference" ADD COLUMN "id" INTEGER"#,
    r#"ALTER TABLE "noteReference" ADD COLUMN "createdAt" INTEGER NOT NULL DEFAULT 0"#,
    r#"UPDATE "noteReference" SET "id"=rowid,
                                     "createdAt"=CAST(strftime('%s','now') AS INTEGER)*1000
       WHERE "id" IS NULL"#,
    r#"CREATE TRIGGER IF NOT EXISTS "noteReference_id_assign"
       AFTER INSERT ON "noteReference" WHEN NEW."id" IS NULL
       BEGIN UPDATE "noteReference" SET "id"=NEW.rowid WHERE rowid=NEW.rowid; END"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS "noteReference_id_idx" ON "noteReference"("id")"#,
    r#"ALTER TABLE "noteInternalShare" ADD COLUMN "id" INTEGER"#,
    r#"ALTER TABLE "noteInternalShare" ADD COLUMN "createdAt" INTEGER NOT NULL DEFAULT 0"#,
    r#"ALTER TABLE "noteInternalShare" ADD COLUMN "updatedAt" INTEGER NOT NULL DEFAULT 0"#,
    r#"UPDATE "noteInternalShare" SET "id"=rowid,
                                        "createdAt"=CAST(strftime('%s','now') AS INTEGER)*1000,
                                        "updatedAt"=CAST(strftime('%s','now') AS INTEGER)*1000
       WHERE "id" IS NULL"#,
    r#"CREATE TRIGGER IF NOT EXISTS "noteInternalShare_id_assign"
       AFTER INSERT ON "noteInternalShare" WHEN NEW."id" IS NULL
       BEGIN UPDATE "noteInternalShare" SET "id"=NEW.rowid WHERE rowid=NEW.rowid; END"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS "noteInternalShare_id_idx" ON "noteInternalShare"("id")"#,
];

/// Schema for the interval-scheduler slice: the schedule table and its due index.
pub const SCHEDULES_SLICE: &[&str] = &[JOB_SCHEDULES_TABLE, JOB_SCHEDULES_DUE_INDEX];

/// Schema for the RAG search slice: the canonical note table plus the vector
/// tables the search reads. `rag_work` is included because the status route counts
/// it - a slice that could search but not report progress would pass a search test
/// and fail the first `GET /api/v2/rag/status`.
pub const RAG_SLICE: &[&str] = &[
    NOTES_TABLE,
    RAG_SETTINGS_TABLE,
    RAG_GENERATIONS_TABLE,
    NOTE_EMBEDDINGS_TABLE,
    RAG_WORK_TABLE,
];

/// Schema for the note slice, including the relation tables an update writes.
pub const NOTES_SLICE: &[&str] = &[
    NOTES_TABLE,
    NOTE_HISTORY_TABLE,
    NOTE_INTERNAL_SHARE_TABLE,
    TAGS_TO_NOTE_TABLE,
    TAG_TABLE,
    TAG_PATH_INDEX,
    NOTE_REFERENCE_TABLE,
    ATTACHMENTS_TABLE,
    NOTES_REVISION_TRIGGER,
];

/// Schema for the embedding enqueue slice: the work table and the queue it writes.
pub const RAG_ENQUEUE: &[&str] = &[RAG_WORK_TABLE, JOBS_TABLE, JOBS_CLAIM_INDEX];

/// Schema for the queue alone, for tests that exercise the worker.
pub const QUEUE: &[&str] = &[JOBS_TABLE, JOBS_CLAIM_INDEX];

/// Everything, for tests that need the whole local database. Order matters only
/// in that the trigger follows its table.
pub const ALL: &[&str] = &[
    NOTES_TABLE,
    NOTE_HISTORY_TABLE,
    NOTE_INTERNAL_SHARE_TABLE,
    TAGS_TO_NOTE_TABLE,
    TAG_TABLE,
    TAG_PATH_INDEX,
    NOTE_REFERENCE_TABLE,
    ATTACHMENTS_TABLE,
    NOTES_REVISION_TRIGGER,
    RAG_SETTINGS_TABLE,
    RAG_GENERATIONS_TABLE,
    NOTE_EMBEDDINGS_TABLE,
    RAG_WORK_TABLE,
    JOBS_TABLE,
    JOBS_CLAIM_INDEX,
];

/// Append-only managed schema registry. The prototype schema is frozen as v1.
pub const MIGRATIONS: &[super::database::Migration] = &[
    super::database::Migration {
        version: 1,
        name: "prototype",
        statements: ALL,
    },
    super::database::Migration {
        version: 2,
        name: "accounts",
        statements: super::auth::SCHEMA,
    },
    super::database::Migration {
        version: 3,
        name: "conversations",
        statements: super::conversations::SCHEMA,
    },
    super::database::Migration {
        version: 4,
        name: "mcp_identity",
        statements: &[MCP_IDENTITY_TABLE],
    },
    super::database::Migration {
        version: 5,
        name: "agent",
        statements: super::agent::SCHEMA,
    },
    super::database::Migration {
        version: 6,
        name: "organization",
        statements: super::organization::SCHEMA,
    },
    super::database::Migration {
        version: 7,
        name: "comments",
        statements: super::comments::SCHEMA,
    },
    super::database::Migration {
        version: 8,
        name: "attachment_identity",
        statements: super::attachments::SCHEMA,
    },
    super::database::Migration {
        version: 9,
        name: "share_sessions",
        statements: super::share::SCHEMA,
    },
    super::database::Migration {
        version: 10,
        name: "notes_trigram_search",
        statements: &[
            "CREATE VIRTUAL TABLE notes_search USING fts5(content,content='notes',content_rowid='id',tokenize='trigram')",
            "INSERT INTO notes_search(notes_search) VALUES('rebuild')",
            "CREATE TRIGGER notes_search_insert AFTER INSERT ON notes BEGIN INSERT INTO notes_search(rowid,content) VALUES(NEW.id,NEW.content); END",
            "CREATE TRIGGER notes_search_delete AFTER DELETE ON notes BEGIN INSERT INTO notes_search(notes_search,rowid,content) VALUES('delete',OLD.id,OLD.content); END",
            "CREATE TRIGGER notes_search_update AFTER UPDATE OF content ON notes BEGIN INSERT INTO notes_search(notes_search,rowid,content) VALUES('delete',OLD.id,OLD.content); INSERT INTO notes_search(rowid,content) VALUES(NEW.id,NEW.content); END",
        ],
    },
    super::database::Migration {
        version: 11,
        name: "job_schedules",
        statements: SCHEDULES_SLICE,
    },
    super::database::Migration {
        version: 12,
        name: "webhook",
        statements: WEBHOOK_SLICE,
    },
    super::database::Migration {
        version: 13,
        name: "operations",
        statements: OPERATIONS_SLICE,
    },
    super::database::Migration {
        version: 14,
        name: "portable_transfer",
        statements: TRANSFER_SLICE,
    },
    super::database::Migration {
        version: 15,
        name: "mcp",
        statements: MCP_SLICE,
    },
    super::database::Migration {
        version: 16,
        name: "transfer_parity",
        statements: TRANSFER_PARITY_SLICE,
    },
    super::database::Migration {
        version: 17,
        name: "two_factor_challenges",
        statements: TWO_FACTOR_CHALLENGES_SLICE,
    },
    super::database::Migration {
        version: 18,
        name: "plugin_documents",
        statements: PLUGIN_DOCUMENTS_SLICE,
    },
];

const AUTH_TWO_FACTOR_CHALLENGES_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "auth_two_factor_challenges"(
         "challenge_hash" TEXT PRIMARY KEY,
         "account_id" INTEGER NOT NULL REFERENCES "accounts"("id") ON DELETE CASCADE,
         "auth_version" INTEGER NOT NULL,
         "attempts" INTEGER NOT NULL DEFAULT 0 CHECK ("attempts" >= 0),
         "max_attempts" INTEGER NOT NULL DEFAULT 5 CHECK ("max_attempts" > 0),
         "consumed" INTEGER NOT NULL DEFAULT 0 CHECK ("consumed" IN (0, 1)),
         "expires_at" INTEGER NOT NULL,
         "created_at" INTEGER NOT NULL
       )"#;

const AUTH_TWO_FACTOR_CHALLENGES_EXPIRES_INDEX: &str = r#"CREATE INDEX IF NOT EXISTS "auth_two_factor_challenges_expires_idx"
       ON "auth_two_factor_challenges"("expires_at")"#;

const AUTH_TWO_FACTOR_CHALLENGES_ACCOUNT_INDEX: &str = r#"CREATE INDEX IF NOT EXISTS "auth_two_factor_challenges_account_idx"
       ON "auth_two_factor_challenges"("account_id")"#;

pub const TWO_FACTOR_CHALLENGES_SLICE: &[&str] = &[
    AUTH_TWO_FACTOR_CHALLENGES_TABLE,
    AUTH_TWO_FACTOR_CHALLENGES_EXPIRES_INDEX,
    AUTH_TWO_FACTOR_CHALLENGES_ACCOUNT_INDEX,
];

const PLUGIN_DOCUMENTS_TABLE: &str = r#"CREATE TABLE IF NOT EXISTS "plugin_documents"(
         "account_id" INTEGER NOT NULL REFERENCES "accounts"("id") ON DELETE CASCADE,
         "plugin_id" TEXT NOT NULL,
         "doc_key" TEXT NOT NULL,
         "content" TEXT NOT NULL,
         "updated_at" INTEGER NOT NULL,
         PRIMARY KEY ("account_id", "plugin_id", "doc_key")
       )"#;

const PLUGIN_DOCUMENTS_ACCOUNT_PLUGIN_INDEX: &str = r#"CREATE INDEX IF NOT EXISTS "plugin_documents_account_plugin_idx"
       ON "plugin_documents"("account_id", "plugin_id")"#;

pub const PLUGIN_DOCUMENTS_SLICE: &[&str] = &[
    PLUGIN_DOCUMENTS_TABLE,
    PLUGIN_DOCUMENTS_ACCOUNT_PLUGIN_INDEX,
];

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use super::*;

    #[test]
    fn migrations_are_strictly_monotonic_and_each_table_has_one_ddl() {
        let mut seen_names = HashSet::new();
        let mut table_ddls: HashMap<String, &str> = HashMap::new();

        for (idx, m) in MIGRATIONS.iter().enumerate() {
            assert_eq!(
                m.version,
                (idx + 1) as i64,
                "SQLite migration version must be contiguous 1..=N"
            );
            assert!(!m.name.is_empty(), "migration name must not be empty");
            assert!(
                seen_names.insert(m.name),
                "duplicate SQLite migration name: {}",
                m.name
            );
            assert!(
                !m.statements.is_empty(),
                "migration {} has no statements",
                m.name
            );

            for stmt in m.statements {
                let trimmed = stmt.trim();
                if let Some(rest) = trimmed.strip_prefix("CREATE TABLE IF NOT EXISTS \"")
                    && let Some(end_quote) = rest.find('"')
                {
                    let table = rest[..end_quote].to_owned();
                    if let Some(prev) = table_ddls.insert(table.clone(), trimmed) {
                        assert_eq!(
                            prev, trimmed,
                            "SQLite table \"{table}\" declared with conflicting DDL across migrations"
                        );
                    }
                }
            }
        }
    }
}
