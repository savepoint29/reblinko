use crate::{AppError, AppResult};
use async_trait::async_trait;
use std::sync::Arc;
#[derive(Clone, Debug, PartialEq)]
pub struct DailyCount {
    pub date: String,
    pub count: i64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct TagCount {
    pub tag_name: String,
    pub count: i64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct MonthlyStats {
    pub note_count: i64,
    pub total_words: i64,
    pub max_daily_words: i64,
    pub active_days: i64,
    pub tag_stats: Vec<TagCount>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct FontMetadata {
    pub id: i64,
    pub name: String,
    pub display_name: String,
    pub url: Option<String>,
    pub is_local: bool,
    pub is_system: bool,
    pub weights: Vec<i32>,
    pub category: String,
    pub sort_order: i32,
    pub created_at_millis: i64,
    pub updated_at_millis: i64,
}
pub const MAX_FONT_BYTES: usize = 10 * 1024 * 1024;
pub fn validate_month(month: &str) -> AppResult<()> {
    let bytes = month.as_bytes();
    if bytes.len() != 7
        || bytes[4] != b'-'
        || !bytes[..4]
            .iter()
            .chain(bytes[5..].iter())
            .all(u8::is_ascii_digit)
    {
        return Err(AppError::InvalidInput("month must be YYYY-MM".into()));
    }
    let year = month[..4].parse::<u16>().unwrap_or(0);
    let number = month[5..].parse::<u8>().unwrap_or(0);
    if year == 0 || !(1..=12).contains(&number) {
        return Err(AppError::InvalidInput("invalid calendar month".into()));
    }
    Ok(())
}
pub fn validate_font_name(name: &str) -> AppResult<()> {
    if name.is_empty()
        || name.len() > 255
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '\'' | '"' | '\\' | '<' | '>' | '{' | '}' | ';'))
    {
        return Err(AppError::InvalidInput("invalid font name".into()));
    }
    Ok(())
}
#[async_trait]
pub trait ProductReportsRepository: Send + Sync {
    async fn daily(&self, owner: i64) -> AppResult<Vec<DailyCount>>;
    async fn monthly(&self, owner: i64, month: &str) -> AppResult<MonthlyStats>;
    async fn fonts(&self, category: Option<&str>) -> AppResult<Vec<FontMetadata>>;
    async fn font_data(&self, name: &str) -> AppResult<Option<Vec<u8>>>;
}
#[derive(Clone)]
pub struct ProductReportsService {
    repo: Arc<dyn ProductReportsRepository>,
}
impl ProductReportsService {
    pub fn new(repo: Arc<dyn ProductReportsRepository>) -> Self {
        Self { repo }
    }
    pub async fn daily(&self, owner: i64) -> AppResult<Vec<DailyCount>> {
        if owner <= 0 {
            return Err(AppError::Unauthorized("login required".into()));
        }
        self.repo.daily(owner).await
    }
    pub async fn monthly(&self, owner: i64, month: &str) -> AppResult<MonthlyStats> {
        if owner <= 0 {
            return Err(AppError::Unauthorized("login required".into()));
        }
        validate_month(month)?;
        self.repo.monthly(owner, month).await
    }
    pub async fn fonts(&self, category: Option<&str>) -> AppResult<Vec<FontMetadata>> {
        self.repo.fonts(category).await
    }
    pub async fn font_data(&self, name: &str) -> AppResult<Option<Vec<u8>>> {
        validate_font_name(name)?;
        let data = self.repo.font_data(name).await?;
        if data.as_ref().is_some_and(|d| d.len() > MAX_FONT_BYTES) {
            return Err(AppError::InvalidInput("font exceeds 10 MiB".into()));
        }
        Ok(data)
    }
}
