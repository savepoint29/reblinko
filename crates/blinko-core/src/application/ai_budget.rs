//! Shared estimated context/output policy, independent of provider protocols.
use crate::{
    AppError, AppResult,
    domain::{
        ai::{AiContentPart, AiRequest},
        ai_catalog::ModelBudget,
    },
};
fn invalid() -> AppError {
    AppError::InvalidInput("AI input exceeds the selected model context or output budget".into())
}
pub(super) fn estimate(text: &str) -> u64 {
    text.len().div_ceil(3) as u64 + 8
}
pub(super) fn input_limit(budget: &ModelBudget, output: u64) -> u64 {
    (budget.context_window - output) * 9 / 10
}
pub fn effective_output(budget: &ModelBudget, requested: Option<u64>) -> AppResult<u64> {
    budget.validate()?;
    let output = requested.unwrap_or(budget.default_output_tokens);
    if output == 0 || output > budget.max_output_tokens {
        return Err(invalid());
    }
    Ok(output)
}
pub fn apply_request_budget(request: &mut AiRequest, budget: &ModelBudget) -> AppResult<()> {
    let output = effective_output(budget, request.max_output_tokens)?;
    request.validate().map_err(|_| invalid())?;
    let estimated = request
        .messages
        .iter()
        .flat_map(|m| &m.content)
        .map(|part| match part {
            AiContentPart::Text { text } => estimate(text),
        })
        .fold(0u64, u64::saturating_add);
    if estimated > input_limit(budget, output) {
        return Err(invalid());
    }
    request.max_output_tokens = Some(output);
    Ok(())
}
