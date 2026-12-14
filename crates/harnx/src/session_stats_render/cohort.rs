//! The cohort stream lines of `harnx info sessions`. Each prints only when
//! the report has cohort streams or a record naming one, so the text for a
//! cluster without them is what it was before cohort streams existed.

use super::{counted, format_bytes, optional_rfc3339, sessions};
use harnx_runtime::session_stats::{
    AgentStatsReport, AgentTotals, CohortLogSummary, CohortStreamTotals,
};

/// The cluster view's cohort stream totals, after the `SESSION_` lines.
pub(super) fn cohort_totals_lines(cohort: &CohortStreamTotals) -> String {
    if cohort.streams.count + cohort.unmapped.count + cohort.sessions == 0 {
        return String::new();
    }
    let mut out = format!(
        "cohort streams: {}, {}, {} msgs, named by {}\n",
        cohort.streams.count,
        format_bytes(cohort.streams.bytes),
        cohort.streams.messages,
        sessions(cohort.sessions)
    );
    if cohort.unmapped.count > 0 {
        out.push_str(&format!(
            "  not readable as cohort streams: {} streams, {}, {} msgs\n",
            cohort.unmapped.count,
            format_bytes(cohort.unmapped.bytes),
            cohort.unmapped.messages
        ));
    }
    out
}

/// The heading of the cluster view's agent lines, which are sorted by
/// session-stream and cohort-stream bytes together. It names cohort streams
/// only when an agent has some.
pub(super) fn agents_heading(agents: &[AgentTotals]) -> &'static str {
    if agents.iter().any(|agent| agent.cohort.count > 0) {
        "agents by session and cohort stream bytes:\n"
    } else {
        "agents by session-stream bytes:\n"
    }
}

/// The end of an agent's line in the cluster view.
pub(super) fn agent_cohort_suffix(agent: &AgentTotals) -> String {
    if agent.cohort.count + agent.cohort_sessions == 0 {
        return String::new();
    }
    format!(
        "; {}, {}, {} msgs, {}",
        counted(agent.cohort.count, "cohort stream"),
        format_bytes(agent.cohort.bytes),
        agent.cohort.messages,
        sessions(agent.cohort_sessions)
    )
}

/// The agent view's cohort stream totals and one line per stream.
pub(super) fn agent_cohort_lines(report: &AgentStatsReport) -> String {
    if report.cohort.count + report.cohort_sessions == 0 {
        return String::new();
    }
    let mut out = format!(
        "cohort streams: {}, {}, {} msgs, named by {}\n",
        report.cohort.count,
        format_bytes(report.cohort.bytes),
        report.cohort.messages,
        sessions(report.cohort_sessions)
    );
    for entry in &report.cohort_streams {
        out.push_str(&format!(
            "  {}: {}, {} msgs, {}\n",
            entry.name,
            format_bytes(entry.bytes),
            entry.messages,
            sessions(entry.sessions)
        ));
    }
    out
}

/// The session view's cohort log: its entries and last write, its prefix,
/// and the shared stream's size, which covers every session in it.
pub(super) fn cohort_log_lines(log: &CohortLogSummary) -> String {
    let mut out = format!(
        "log: {} entries in cohort stream {}, last write {}\n",
        log.entries,
        log.stream,
        optional_rfc3339(log.last_write)
    );
    out.push_str(&format!(
        "  prefix {}{}\n",
        log.prefix,
        if log.closed { ", closed" } else { "" }
    ));
    match log.stream_bytes.zip(log.stream_messages) {
        Some((bytes, messages)) => out.push_str(&format!(
            "  shared stream: {}, {messages} msgs\n",
            format_bytes(bytes)
        )),
        None => out.push_str("  shared stream: (not created)\n"),
    }
    out
}
