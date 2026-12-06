//! Provider usage events replace a per-request snapshot, never increment it.
use crate::domain::ai::AiUsage;
use std::collections::BTreeMap;
#[derive(Default)]
pub struct AgentUsageAccumulator {
    rounds: BTreeMap<u8, AiUsage>,
}
impl AgentUsageAccumulator {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    pub fn observe(&mut self, round: u8, snapshot: AiUsage) {
        self.rounds.insert(round, snapshot);
    }
    #[must_use]
    pub fn total(&self) -> AiUsage {
        fn sum(values: impl Iterator<Item = Option<u64>>) -> Option<u64> {
            values.fold(None, |total, value| match (total, value) {
                (Some(a), Some(b)) => Some(a.saturating_add(b)),
                (None, Some(b)) => Some(b),
                (a, None) => a,
            })
        }
        AiUsage {
            input_tokens: sum(self.rounds.values().map(|x| x.input_tokens)),
            output_tokens: sum(self.rounds.values().map(|x| x.output_tokens)),
            total_tokens: sum(self.rounds.values().map(|x| x.total_tokens)),
        }
    }
}
