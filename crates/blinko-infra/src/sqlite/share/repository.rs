use super::super::notes::{COLUMNS, note_from_row};
use async_trait::async_trait;
use blinko_core::{
    AppError, AppResult,
    domain::{
        note::Note,
        reference::{NoteReferenceRelations, NoteReferenceSummary},
        share::*,
        tag::Tag,
    },
    ports::share::ShareRepository,
};
use rand::Rng;
use sqlx::{Row, SqlitePool};
#[derive(Clone, Debug)]
pub struct SqliteShareRepository {
    pool: SqlitePool,
}
fn db(e: sqlx::Error) -> AppError {
    AppError::unavailable("sqlite share", e.to_string())
}
fn missing() -> AppError {
    AppError::NotFound("Share unavailable".into())
}
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
const LIVE: &str =
    "n.isShare AND NOT n.isRecycle AND (n.shareExpiryDate IS NULL OR n.shareExpiryDate>?)";
const CAP: &str =
    "(n.shareMaxView IS NULL OR n.shareMaxView<=0 OR COALESCE(n.shareViewCount,0)<n.shareMaxView)";
const RESOURCE: &str = "(? IS NULL OR EXISTS(SELECT 1 FROM attachments a WHERE a.id=? AND (a.noteId=n.id OR EXISTS(SELECT 1 FROM note_attachments na WHERE na.note_id=n.id AND na.attachment_id=a.id)) AND a.accountId=n.accountId AND a.storageState='ready'))";
impl SqliteShareRepository {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
    async fn comment(
        &self,
        key: &str,
        credential: &str,
        session: bool,
        content: &str,
        name: &str,
        parent: Option<i64>,
    ) -> AppResult<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let sql = if session {
            format!(
                "SELECT n.id FROM notes n JOIN publicShareSession s ON s.noteId=n.id AND s.generation=n.shareGeneration WHERE n.shareEncryptedUrl=? AND s.ticket=? AND s.expiresAt>? AND {LIVE}"
            )
        } else {
            format!(
                "SELECT n.id FROM notes n WHERE n.shareEncryptedUrl=? AND n.sharePassword=? AND {LIVE} AND {CAP}"
            )
        };
        let mut q = sqlx::query_scalar::<_, i64>(&sql)
            .bind(key)
            .bind(credential)
            .bind(now());
        if session {
            q = q.bind(now());
        }
        let id = q
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?
            .ok_or_else(missing)?;
        if let Some(parent) = parent {
            let ok: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM comments WHERE id=? AND noteId=?)")
                    .bind(parent)
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(db)?;
            if !ok {
                return Err(AppError::NotFound("Parent comment not found".into()));
            }
        }
        sqlx::query("INSERT INTO comments(content,noteId,parentId,guestName,accountId,createdAt,updatedAt) VALUES(?,?,?,?,NULL,?,?)").bind(content).bind(id).bind(parent).bind(name).bind(now()).bind(now()).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)
    }
    async fn hydrate(
        &self,
        note: Note,
        tags: bool,
        references: bool,
    ) -> AppResult<PublicSharedNote> {
        let owner = if let Some(id) = note.account_id {
            sqlx::query("SELECT id,name,nickname,image FROM accounts WHERE id=?")
                .bind(id)
                .fetch_optional(&self.pool)
                .await
                .map_err(db)?
                .map(|r| ShareOwner {
                    id: r.get("id"),
                    name: r.get("name"),
                    nickname: r.get("nickname"),
                    image: r.get("image"),
                })
        } else {
            None
        };
        let rows=sqlx::query("SELECT a.*,COALESCE(na.sort_order,a.sortOrder) AS link_sort FROM attachments a LEFT JOIN note_attachments na ON na.attachment_id=a.id AND na.note_id=? WHERE (a.noteId=? OR na.note_id IS NOT NULL) AND a.accountId=? AND a.storageState='ready' ORDER BY link_sort,a.id").bind(note.id).bind(note.id).bind(note.account_id).fetch_all(&self.pool).await.map_err(db)?;
        let mut attachments = Vec::new();
        for r in rows {
            let id: i64 = r.get("id");
            let aliases=sqlx::query_scalar("SELECT DISTINCT f.source_path FROM file_operations f WHERE f.attachment_id=? AND f.state='completed' AND NOT EXISTS(SELECT 1 FROM attachments a WHERE a.path=f.source_path) AND NOT EXISTS(SELECT 1 FROM file_operations c WHERE c.source_path=f.source_path AND c.state='completed' AND c.attachment_id<>f.attachment_id) ORDER BY f.source_path").bind(id).fetch_all(&self.pool).await.map_err(db)?;
            let metadata: Option<String> = r.try_get("metadata").map_err(db)?;
            attachments.push(ShareAttachment {
                id,
                is_share: r.get("isShare"),
                share_password: r.get("sharePassword"),
                name: r.get("name"),
                path: r.get("path"),
                size: r.get("size"),
                attachment_type: r.get("type"),
                note_id: Some(note.id),
                account_id: r.get("accountId"),
                sort_order: r.get("link_sort"),
                created_at_millis: r.get("createdAt"),
                updated_at_millis: r.get("updatedAt"),
                prefix_path: r.get("perfixPath"),
                depth: r.get("depth"),
                metadata: metadata
                    .map(|s| serde_json::from_str(&s))
                    .transpose()
                    .map_err(|e| AppError::Internal(e.to_string()))?,
                alias_paths: aliases,
            });
        }
        let mut tag_rows = Vec::new();
        if tags {
            for r in sqlx::query("SELECT rel.rowid AS relid,t.* FROM tagsToNote rel JOIN tag t ON t.id=rel.tagId WHERE rel.noteId=? ORDER BY rel.rowid").bind(note.id).fetch_all(&self.pool).await.map_err(db)?{let id=r.get("id");tag_rows.push(ShareTagRelation{id:r.get("relid"),note_id:note.id,tag_id:id,tag:Tag{id,name:r.get("name"),icon:r.get("icon"),parent:r.get("parent"),sort_order:r.get("sortOrder"),account_id:r.get("accountId"),created_at_millis:r.get("createdAt"),updated_at_millis:r.get("updatedAt")}});}
        }
        let mut refs = NoteReferenceRelations::default();
        if references {
            for (from, to, out) in [
                ("fromNoteId", "toNoteId", &mut refs.references),
                ("toNoteId", "fromNoteId", &mut refs.referenced_by),
            ] {
                let sql = format!(
                    "SELECT n.id,n.content,n.createdAt,n.updatedAt FROM noteReference r JOIN notes n ON n.id=r.{to} WHERE r.{from}=? AND {LIVE} AND n.sharePassword='' AND {CAP} ORDER BY r.rowid"
                );
                for r in sqlx::query(&sql)
                    .bind(note.id)
                    .bind(now())
                    .fetch_all(&self.pool)
                    .await
                    .map_err(db)?
                {
                    out.push(NoteReferenceSummary {
                        note_id: r.get("id"),
                        content: r.get("content"),
                        created_at_millis: r.get("createdAt"),
                        updated_at_millis: r.get("updatedAt"),
                    });
                }
            }
        }
        let comment_count = sqlx::query_scalar("SELECT COUNT(*) FROM comments WHERE noteId=?")
            .bind(note.id)
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        let history_count = sqlx::query_scalar("SELECT COUNT(*) FROM noteHistory WHERE noteId=?")
            .bind(note.id)
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        Ok(PublicSharedNote {
            note,
            owner,
            attachments,
            tags: tag_rows,
            references: refs,
            comment_count,
            history_count,
        })
    }
}
#[async_trait]
impl ShareRepository for SqliteShareRepository {
    async fn public_access(
        &self,
        key: &str,
        password: Option<&str>,
        resource: Option<i64>,
    ) -> AppResult<(i64, i64)> {
        let sql = format!(
            "SELECT n.accountId,n.id FROM notes n WHERE n.shareEncryptedUrl=? AND n.sharePassword=? AND {LIVE} AND {CAP} AND {RESOURCE}"
        );
        sqlx::query_as(&sql)
            .bind(key)
            .bind(password.unwrap_or(""))
            .bind(now())
            .bind(resource)
            .bind(resource)
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?
            .ok_or_else(missing)
    }
    async fn public_session_access(
        &self,
        key: &str,
        ticket: &str,
        resource: Option<i64>,
    ) -> AppResult<(i64, i64)> {
        let ticket = uuid::Uuid::parse_str(ticket)
            .map_err(|_| missing())?
            .to_string();
        let sql = format!(
            "SELECT n.accountId,n.id FROM notes n JOIN publicShareSession s ON s.noteId=n.id AND s.generation=n.shareGeneration WHERE n.shareEncryptedUrl=? AND s.ticket=? AND s.expiresAt>? AND {LIVE} AND {RESOURCE}"
        );
        sqlx::query_as(&sql)
            .bind(key)
            .bind(ticket)
            .bind(now())
            .bind(now())
            .bind(resource)
            .bind(resource)
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?
            .ok_or_else(missing)
    }
    async fn public_admit(
        &self,
        key: &str,
        password: Option<&str>,
        ticket: Option<&str>,
    ) -> AppResult<String> {
        if let Some(ticket) = ticket {
            self.public_session_access(key, ticket, None).await?;
            return Ok(ticket.into());
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let sql = format!(
            "SELECT n.id,n.shareGeneration FROM notes n WHERE n.shareEncryptedUrl=? AND n.sharePassword=? AND {LIVE} AND {CAP}"
        );
        let (id, generation): (i64, i64) = sqlx::query_as(&sql)
            .bind(key)
            .bind(password.unwrap_or(""))
            .bind(now())
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?
            .ok_or_else(missing)?;
        sqlx::query("UPDATE notes SET shareViewCount=COALESCE(shareViewCount,0)+1 WHERE id=?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query("DELETE FROM publicShareSession WHERE expiresAt<=?")
            .bind(now())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let ticket = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO publicShareSession(ticket,noteId,generation,expiresAt) VALUES(?,?,?,?)",
        )
        .bind(&ticket)
        .bind(id)
        .bind(generation)
        .bind(now() + 1_800_000)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(ticket)
    }
    async fn public_session_comment(
        &self,
        key: &str,
        ticket: &str,
        content: &str,
        name: &str,
        parent: Option<i64>,
    ) -> AppResult<()> {
        let ticket = uuid::Uuid::parse_str(ticket)
            .map_err(|_| missing())?
            .to_string();
        self.comment(key, &ticket, true, content, name, parent)
            .await
    }
    async fn public_guest_comment(
        &self,
        key: &str,
        password: Option<&str>,
        content: &str,
        name: &str,
        parent: Option<i64>,
    ) -> AppResult<()> {
        self.comment(key, password.unwrap_or(""), false, content, name, parent)
            .await
    }
    async fn public_session_detail(&self, key: &str, ticket: &str) -> AppResult<PublicShareDetail> {
        let (_, id) = self.public_session_access(key, ticket, None).await?;
        let sql = format!("SELECT {COLUMNS} FROM notes WHERE id=?");
        let note = note_from_row(
            &sqlx::query(&sql)
                .bind(id)
                .fetch_one(&self.pool)
                .await
                .map_err(db)?,
        )?;
        Ok(PublicShareDetail {
            has_password: !note.share_password.is_empty(),
            data: Some(self.hydrate(note, true, true).await?),
            error: None,
        })
    }
    async fn share_owned(
        &self,
        account: i64,
        id: i64,
        request: &ShareNoteRequest,
    ) -> AppResult<Option<Note>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let existing: Option<Option<String>> =
            sqlx::query_scalar("SELECT shareEncryptedUrl FROM notes WHERE id=? AND accountId=?")
                .bind(id)
                .bind(account)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        let Some(existing) = existing else {
            return Ok(None);
        };
        if request.is_cancel {
            sqlx::query("UPDATE notes SET isShare=0,sharePassword='',shareExpiryDate=NULL,shareEncryptedUrl=NULL,updatedAt=? WHERE id=? AND accountId=?").bind(now()).bind(id).bind(account).execute(&mut *tx).await.map_err(db)?;
        } else {
            let expiry = request
                .expire_at
                .as_ref()
                .map(|v| chrono::DateTime::parse_from_rfc3339(v).map(|v| v.timestamp_millis()))
                .transpose()
                .map_err(|e| AppError::InvalidInput(e.to_string()))?;
            let key = existing.unwrap_or_else(generate_share_id);
            sqlx::query("UPDATE notes SET isShare=1,shareEncryptedUrl=?,sharePassword=COALESCE(?,sharePassword),shareExpiryDate=COALESCE(?,shareExpiryDate),updatedAt=? WHERE id=? AND accountId=?").bind(key).bind(&request.password).bind(expiry).bind(now()).bind(id).bind(account).execute(&mut *tx).await.map_err(db)?;
        }
        let sql = format!("SELECT {COLUMNS} FROM notes WHERE id=?");
        let note = note_from_row(
            &sqlx::query(&sql)
                .bind(id)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?,
        )?;
        tx.commit().await.map_err(db)?;
        Ok(Some(note))
    }
    async fn public_list(&self, q: &PublicShareListQuery) -> AppResult<Vec<PublicSharedNote>> {
        let sql = format!(
            "SELECT {COLUMNS} FROM notes n WHERE {LIVE} AND {CAP} AND n.sharePassword='' AND instr(lower(n.content),lower(?))>0 ORDER BY isTop DESC,updatedAt DESC LIMIT ? OFFSET ?"
        );
        let rows = sqlx::query(&sql)
            .bind(now())
            .bind(&q.search_text)
            .bind(i64::from(q.normalized_size()))
            .bind(q.offset())
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(self.hydrate(note_from_row(&row)?, true, false).await?);
        }
        Ok(out)
    }
    async fn public_detail(
        &self,
        key: &str,
        password: Option<&str>,
    ) -> AppResult<PublicShareDetail> {
        let sql = format!(
            "SELECT {COLUMNS} FROM notes WHERE shareEncryptedUrl=? AND isShare AND NOT isRecycle LIMIT 1"
        );
        let note = sqlx::query(&sql)
            .bind(key)
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?
            .as_ref()
            .map(note_from_row)
            .transpose()?;
        let Some(note) = note else {
            return Ok(PublicShareDetail {
                has_password: false,
                data: None,
                error: None,
            });
        };
        if note.share_expiry_millis.is_some_and(|t| t <= now()) {
            return Ok(PublicShareDetail {
                has_password: false,
                data: None,
                error: Some(PublicShareDetailError::Expired),
            });
        }
        let has_password = !note.share_password.is_empty();
        if has_password && password.is_none() {
            return Ok(PublicShareDetail {
                has_password: true,
                data: None,
                error: None,
            });
        }
        self.public_access(key, password, None).await?;
        Ok(PublicShareDetail {
            has_password,
            data: Some(self.hydrate(note, false, true).await?),
            error: None,
        })
    }
}

fn generate_share_id() -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::thread_rng();
    (0..8)
        .map(|_| char::from(ALPHABET[rng.gen_range(0..ALPHABET.len())]))
        .collect()
}
