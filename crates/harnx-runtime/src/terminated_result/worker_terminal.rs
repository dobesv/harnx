//! Classification of a failed turn's error text as a worker-side stop.

use super::{
    parse_budget_terminal, parse_compaction_limit_terminal, parse_timeout_terminal, BudgetTerminal,
    CompactionLimitTerminal, TerminationKind, TimeoutTerminal,
};

/// A worker-side stop recorded in a failed turn's error text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkerTerminal {
    Timeout(TimeoutTerminal),
    BudgetExceeded(BudgetTerminal),
    Repetition(harnx_core::loop_guard::RepetitionTerminal),
    CompactionLimit(CompactionLimitTerminal),
}

impl WorkerTerminal {
    // qual:allow(dry, boilerplate) reason: "each payload variant names its serialized kind; a derive would need a new dependency for one four-arm match"
    pub fn kind(&self) -> TerminationKind {
        match self {
            Self::Timeout(_) => TerminationKind::Timeout,
            Self::BudgetExceeded(_) => TerminationKind::BudgetExceeded,
            Self::Repetition(_) => TerminationKind::Repetition,
            Self::CompactionLimit(_) => TerminationKind::CompactionLimit,
        }
    }

    pub fn timeout(&self) -> Option<TimeoutTerminal> {
        match self {
            Self::Timeout(t) => Some(t.clone()),
            _ => None,
        }
    }

    pub fn budget(&self) -> Option<u64> {
        match self {
            Self::BudgetExceeded(terminal) => Some(terminal.budget),
            Self::Timeout(_) | Self::Repetition(_) | Self::CompactionLimit(_) => None,
        }
    }

    pub fn repetition(&self) -> Option<harnx_core::loop_guard::RepetitionTerminal> {
        match self {
            Self::Timeout(_) | Self::BudgetExceeded(_) | Self::CompactionLimit(_) => None,
            Self::Repetition(terminal) => Some(terminal.clone()),
        }
    }

    pub fn compaction_limit(&self) -> Option<CompactionLimitTerminal> {
        match self {
            Self::CompactionLimit(terminal) => Some(*terminal),
            _ => None,
        }
    }
}

/// Classify a failed turn's error text as a worker-side stop, if it is one.
pub fn parse_worker_terminal(message: &str) -> Option<WorkerTerminal> {
    if let Some(timeout) = parse_timeout_terminal(message) {
        return Some(WorkerTerminal::Timeout(timeout));
    }
    if let Some(budget) = parse_budget_terminal(message) {
        return Some(WorkerTerminal::BudgetExceeded(budget));
    }
    if let Some(terminal) = parse_compaction_limit_terminal(message) {
        return Some(WorkerTerminal::CompactionLimit(terminal));
    }
    harnx_core::loop_guard::parse_repetition_terminal(message).map(WorkerTerminal::Repetition)
}
