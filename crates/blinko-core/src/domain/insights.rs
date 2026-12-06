//! Bounded owner-scoped calendar filters and interactive question validation.
use crate::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;
pub const SUMMARY_MAX_NOTES: usize = 1000;
pub const SUMMARY_MAX_BODY_BYTES: usize = 48 * 1024;
pub const TOOL_MAX_BYTES: usize = 64 * 1024;
pub const STATS_MAX_MONTHS: u32 = 120;
fn invalid() -> AppError {
    AppError::InvalidInput("Invalid Agent range or question".into())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NoteRangeFilter {
    pub date_from: String,
    pub date_to: String,
    pub timezone: String,
    #[serde(default)]
    pub include_archived: bool,
    #[serde(default)]
    pub types: Vec<i32>,
    #[serde(default)]
    pub tag_ids: Vec<i64>,
}
/// Calendar validation is pure; the database adapter resolves real IANA zones/DST.
pub fn calendar_date(value: &str) -> AppResult<(u32, u32, u32)> {
    let b = value.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || b.iter()
            .enumerate()
            .any(|(i, c)| i != 4 && i != 7 && !c.is_ascii_digit())
    {
        return Err(invalid());
    }
    let year = value[..4].parse::<u32>().map_err(|_| invalid())?;
    let month = value[5..7].parse::<u32>().map_err(|_| invalid())?;
    let day = value[8..].parse::<u32>().map_err(|_| invalid())?;
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    };
    if year == 0 || day == 0 || day > days {
        return Err(invalid());
    }
    Ok((year, month, day))
}
impl NoteRangeFilter {
    pub fn validate(&self) -> AppResult<()> {
        calendar_date(&self.date_from)?;
        calendar_date(&self.date_to)?;
        if self.date_from > self.date_to
            || self.timezone.is_empty()
            || self.timezone.len() > 100
            || !self
                .timezone
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/_+-".contains(&c))
            || self.types.len() > 3
            || self.types.iter().any(|t| ![0, 1, 2].contains(t))
            || self.types.iter().collect::<BTreeSet<_>>().len() != self.types.len()
            || self.tag_ids.len() > 10
            || self.tag_ids.iter().any(|id| *id <= 0)
            || self.tag_ids.iter().collect::<BTreeSet<_>>().len() != self.tag_ids.len()
        {
            return Err(invalid());
        }
        Ok(())
    }
    pub fn month_count(&self) -> AppResult<u32> {
        self.validate()?;
        let (y, m, _) = calendar_date(&self.date_from)?;
        let (end_y, end_m, _) = calendar_date(&self.date_to)?;
        Ok((end_y - y) * 12 + end_m + 1 - m)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentQuestion {
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
}
impl AgentQuestion {
    pub fn validate(&self) -> AppResult<()> {
        if self.question.trim().is_empty()
            || self.question.chars().count() > 500
            || (!self.options.is_empty() && !(2..=5).contains(&self.options.len()))
            || self
                .options
                .iter()
                .any(|s| s.trim().is_empty() || s.chars().count() > 100)
            || self
                .options
                .iter()
                .map(|s| s.trim())
                .collect::<BTreeSet<_>>()
                .len()
                != self.options.len()
        {
            return Err(invalid());
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentAnswerInput {
    pub request_id: Uuid,
    pub expected_version: i64,
    pub answer: String,
}
impl AgentAnswerInput {
    pub fn validate(&self) -> AppResult<()> {
        if self.request_id.is_nil()
            || self.expected_version < 0
            || self.answer.trim().is_empty()
            || self.answer.chars().count() > 2000
        {
            return Err(invalid());
        }
        Ok(())
    }
}
