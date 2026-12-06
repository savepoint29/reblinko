use super::store::{McpServerStore, validate};
use async_trait::async_trait;
use blinko_core::{AppError, AppResult};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;
#[derive(Clone, FromRow)]
pub struct Server {
    pub id: i64,
    pub owner_id: i32,
    pub name: String,
    pub url: String,
    pub token: String,
    pub enabled: bool,
    pub revision: i64,
}
#[derive(Clone)]
pub struct Repository {
    pub pool: PgPool,
}
fn db(_: impl std::fmt::Display) -> AppError {
    AppError::unavailable("MCP configuration", "storage operation failed")
}
impl Repository {
    pub async fn list(&self, owner: i64) -> AppResult<Vec<Server>> {
        sqlx::query_as("SELECT id,owner_id,name,url,token,enabled,revision FROM remote_mcp_servers WHERE owner_id=$1 ORDER BY id DESC").bind(owner as i32).fetch_all(&self.pool).await.map_err(db)
    }
    pub async fn find(&self, owner: i64, id: i64) -> AppResult<Server> {
        sqlx::query_as("SELECT id,owner_id,name,url,token,enabled,revision FROM remote_mcp_servers WHERE owner_id=$1 AND id=$2").bind(owner as i32).bind(id).fetch_optional(&self.pool).await.map_err(db)?.ok_or_else(||AppError::NotFound("MCP server not found".into()))
    }
    pub async fn save(
        &self,
        owner: i64,
        id: Option<i64>,
        name: String,
        url: String,
        token: Option<String>,
        enabled: bool,
    ) -> AppResult<Server> {
        if name.trim().is_empty()
            || name.chars().count() > 100
            || name.chars().any(char::is_control)
            || token
                .as_ref()
                .is_some_and(|s| s.len() > 8192 || s.chars().any(char::is_control))
        {
            return Err(AppError::InvalidInput("invalid MCP configuration".into()));
        }
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query("SELECT id FROM accounts WHERE id=$1 FOR UPDATE")
            .bind(owner as i32)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let result = if let Some(id) = id {
            sqlx::query_as("UPDATE remote_mcp_servers SET name=$3,url=$4,token=COALESCE($5,token),enabled=$6,revision=revision+1,updated_at=now() WHERE owner_id=$1 AND id=$2 RETURNING id,owner_id,name,url,token,enabled,revision").bind(owner as i32).bind(id).bind(name).bind(url).bind(token).bind(enabled).fetch_optional(&mut *tx).await.map_err(db)?.ok_or_else(||AppError::NotFound("MCP server not found".into()))?
        } else {
            let count: i64 =
                sqlx::query_scalar("SELECT count(*) FROM remote_mcp_servers WHERE owner_id=$1")
                    .bind(owner as i32)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(db)?;
            if count >= 16 {
                return Err(AppError::InvalidInput("server limit reached".into()));
            }
            sqlx::query_as("INSERT INTO remote_mcp_servers(owner_id,name,url,token,enabled) VALUES($1,$2,$3,$4,$5) RETURNING id,owner_id,name,url,token,enabled,revision").bind(owner as i32).bind(name).bind(url).bind(token.unwrap_or_default()).bind(enabled).fetch_one(&mut *tx).await.map_err(db)?
        };
        tx.commit().await.map_err(db)?;
        Ok(result)
    }
    pub async fn delete(&self, owner: i64, id: i64) -> AppResult<()> {
        let r = sqlx::query("DELETE FROM remote_mcp_servers WHERE owner_id=$1 AND id=$2")
            .bind(owner as i32)
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        if r.rows_affected() == 0 {
            return Err(AppError::NotFound("MCP server not found".into()));
        }
        Ok(())
    }
    pub async fn audit_start(
        &self,
        id: Uuid,
        owner: i64,
        server: i64,
        tool: Option<&str>,
        kind: &str,
    ) -> AppResult<()> {
        sqlx::query("INSERT INTO mcp_call_audit(id,owner_id,server_id,tool_name,kind,status) VALUES($1,$2,$3,$4,$5,'running')").bind(id).bind(owner as i32).bind(server).bind(tool).bind(kind).execute(&self.pool).await.map_err(db)?;
        Ok(())
    }
    pub async fn audit_finish(
        &self,
        id: Uuid,
        owner: i64,
        status: &str,
        error: Option<&str>,
    ) -> AppResult<()> {
        sqlx::query("UPDATE mcp_call_audit SET status=$3,error_code=$4,updated_at=now() WHERE id=$1 AND owner_id=$2").bind(id).bind(owner as i32).bind(status).bind(error).execute(&self.pool).await.map_err(db)?;
        Ok(())
    }
    pub async fn audit(&self, owner: i64) -> AppResult<Vec<serde_json::Value>> {
        sqlx::query_scalar("SELECT jsonb_build_object('id',id,'server_id',server_id,'tool_name',tool_name,'kind',kind,'status',CASE WHEN status='running' AND created_at<now()-interval '3 minutes' THEN 'failed' ELSE status END,'error_code',CASE WHEN status='running' AND created_at<now()-interval '3 minutes' THEN 'remote_outcome_unknown_after_disconnect' ELSE error_code END,'created_at',created_at) FROM mcp_call_audit WHERE owner_id=$1 ORDER BY created_at DESC LIMIT 50").bind(owner as i32).fetch_all(&self.pool).await.map_err(db)
    }
}

#[async_trait]
impl McpServerStore for Repository {
    async fn list(&self, owner: i64) -> AppResult<Vec<Server>> {
        Repository::list(self, owner).await
    }

    async fn find(&self, owner: i64, id: i64) -> AppResult<Server> {
        Repository::find(self, owner, id).await
    }

    async fn save(
        &self,
        owner: i64,
        id: Option<i64>,
        name: String,
        url: String,
        token: Option<String>,
        enabled: bool,
    ) -> AppResult<Server> {
        validate(&name, token.as_ref())?;
        Repository::save(self, owner, id, name, url, token, enabled).await
    }

    async fn delete(&self, owner: i64, id: i64) -> AppResult<()> {
        Repository::delete(self, owner, id).await
    }

    async fn audit_start(
        &self,
        id: Uuid,
        owner: i64,
        server: i64,
        tool: Option<&str>,
        kind: &str,
    ) -> AppResult<()> {
        Repository::audit_start(self, id, owner, server, tool, kind).await
    }

    async fn audit_finish(
        &self,
        id: Uuid,
        owner: i64,
        status: &str,
        error: Option<&str>,
    ) -> AppResult<()> {
        Repository::audit_finish(self, id, owner, status, error).await
    }

    async fn audit(&self, owner: i64) -> AppResult<Vec<serde_json::Value>> {
        Repository::audit(self, owner).await
    }

    fn legacy_pool(&self) -> Option<&sqlx::PgPool> {
        Some(&self.pool)
    }

    async fn legacy_importable(&self) -> AppResult<bool> {
        sqlx::query_scalar("SELECT to_regclass('public.\"mcpServers\"') IS NOT NULL")
            .fetch_one(&self.pool)
            .await
            .map_err(db)
    }
}
