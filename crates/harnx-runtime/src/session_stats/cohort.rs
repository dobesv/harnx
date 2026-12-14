//! Cohort stream numbers for the cluster and agent views, from the stream
//! listing and the record snapshot those views already read, so they cost
//! no request of their own. A cohort stream belongs to the agent whose label
//! its name carries; NATS reports bytes per stream, not per subject, so a
//! cohort session has no size of its own here.
use super::report::{
    AgentTotals, CohortStreamEntry, CohortStreamTotals, StatsAgentSource, StreamBreakdown,
};
use super::snapshot::{CohortStreamInput, SessionInput};
use crate::session_log_layout::{agent_label, INLINE_AGENT_LABEL};
use std::collections::HashMap;

/// The cluster's `SESSIONS_` streams, split into those that read as cohort
/// streams and those that don't, and how many records name a cohort
/// location.
pub(super) fn cluster_totals(
    sessions: &[SessionInput],
    streams: &[CohortStreamInput],
) -> CohortStreamTotals {
    let mut totals = CohortStreamTotals {
        sessions: sessions
            .iter()
            .filter(|session| session.cohort_stream.is_some())
            .count() as u64,
        ..CohortStreamTotals::default()
    };
    for stream in streams {
        let group = if stream.stream.is_some() {
            &mut totals.streams
        } else {
            &mut totals.unmapped
        };
        group.add_stream(stream.bytes, stream.messages);
    }
    totals
}

/// Give each agent the cohort streams its label names. Agents whose names
/// share a label each get the same streams.
pub(super) fn add_agent_streams<'a>(
    agents: impl Iterator<Item = &'a mut AgentTotals>,
    streams: &[CohortStreamInput],
) {
    let mut by_label: HashMap<&str, StreamBreakdown> = HashMap::new();
    for input in streams {
        if let Some(stream) = &input.stream {
            by_label
                .entry(stream.label.as_str())
                .or_default()
                .add_stream(input.bytes, input.messages);
        }
    }
    for agent in agents {
        if let Some(breakdown) = label_of(&agent.agent).and_then(|label| by_label.get(&*label)) {
            agent.cohort = *breakdown;
        }
    }
}

/// The label an agent's cohort streams carry. A name no label can be made
/// from owns no stream.
pub(super) fn label_of(agent: &StatsAgentSource) -> Option<String> {
    match agent {
        StatsAgentSource::Named { name } => agent_label(Some(name)).ok(),
        StatsAgentSource::Inline => Some(INLINE_AGENT_LABEL.to_string()),
    }
}

/// The cohort streams `label` names, newest date first and then by name,
/// each with how many of `sessions` name it.
pub(super) fn agent_streams<'a>(
    label: Option<&str>,
    streams: &[CohortStreamInput],
    sessions: impl Iterator<Item = &'a SessionInput>,
) -> Vec<CohortStreamEntry> {
    let Some(label) = label else {
        return Vec::new();
    };
    let mut named: HashMap<&str, u64> = HashMap::new();
    for stream in sessions.filter_map(|session| session.cohort_stream.as_deref()) {
        *named.entry(stream).or_default() += 1;
    }
    let mut entries: Vec<CohortStreamEntry> = streams
        .iter()
        .filter_map(|input| {
            let stream = input
                .stream
                .as_ref()
                .filter(|stream| stream.label == label)?;
            Some(CohortStreamEntry {
                name: stream.name.clone(),
                date: stream.date,
                bytes: input.bytes,
                messages: input.messages,
                sessions: named.get(stream.name.as_str()).copied().unwrap_or(0),
            })
        })
        .collect();
    entries.sort_by(|left, right| {
        right
            .date
            .cmp(&left.date)
            .then_with(|| left.name.cmp(&right.name))
    });
    entries
}

/// The streams of `entries`, summed.
pub(super) fn total(entries: &[CohortStreamEntry]) -> StreamBreakdown {
    let mut total = StreamBreakdown::default();
    for entry in entries {
        total.add_stream(entry.bytes, entry.messages);
    }
    total
}
