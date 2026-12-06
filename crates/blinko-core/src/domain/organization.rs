//! Suggestion policy has no provider, persistence or side-effect authority.
use crate::{AppError, AppResult};
use serde::{Deserialize, Serialize};
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct OrganizationOptions {
    pub tags: bool,
    pub summary: bool,
}
impl Default for OrganizationOptions {
    fn default() -> Self {
        Self {
            tags: true,
            summary: true,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct OrganizationResult {
    pub tags: Vec<String>,
    pub summary: String,
}
fn invalid() -> AppError {
    AppError::InvalidInput("invalid organization suggestion".into())
}
pub fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.chars().count() <= 64
        && tag.split('/').all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
}
pub fn parse_result(text: &str, options: OrganizationOptions) -> AppResult<OrganizationResult> {
    if text.len() > 16384 {
        return Err(invalid());
    }
    let mut result: OrganizationResult = serde_json::from_str(text).map_err(|_| invalid())?;
    if result.tags.len() > 5
        || result.summary.chars().count() > 600
        || result
            .summary
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        || result.tags.iter().any(|t| !valid_tag(t))
        || (!options.tags && !result.tags.is_empty())
        || (!options.summary && !result.summary.is_empty())
    {
        return Err(invalid());
    }
    let mut seen = std::collections::HashSet::new();
    result.tags.retain(|t| seen.insert(t.clone()));
    result.summary = result.summary.trim().to_owned();
    Ok(result)
}
pub fn append_tags(content: &str, tags: &[String]) -> AppResult<String> {
    if tags.len() > 5 || tags.iter().any(|t| !valid_tag(t)) {
        return Err(invalid());
    }
    // Do not append anything into an unfinished fenced block.
    if !tags.is_empty()
        && (!content.matches("```").count().is_multiple_of(2)
            || !content.matches("~~~").count().is_multiple_of(2))
    {
        return Err(AppError::Conflict(
            "close the Markdown code fence before applying tags".into(),
        ));
    }
    let prose = content
        .split("```")
        .step_by(2)
        .collect::<Vec<_>>()
        .join(" ");
    let mut present = prose
        .split_whitespace()
        .filter_map(|p| p.strip_prefix('#'))
        .map(str::to_owned)
        .collect::<std::collections::HashSet<_>>();
    let added = tags
        .iter()
        .filter(|t| present.insert((*t).clone()))
        .map(|t| format!("#{t}"))
        .collect::<Vec<_>>();
    if added.is_empty() {
        Ok(content.to_owned())
    } else {
        Ok(format!("{content}\n\n{}", added.join(" ")))
    }
}
