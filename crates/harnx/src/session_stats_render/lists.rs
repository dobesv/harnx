//! The agent view's largest and oldest session lists of
//! `harnx info sessions`.

use super::{format_bytes, rfc3339};
use harnx_runtime::session_stats::AgentStatsReport;

/// The agent view's largest sessions. The list ranks only sessions with a
/// stream of their own, so its count leaves out the sessions in shared
/// streams, and one line says how many those are and why.
pub(super) fn largest_sessions_lines(report: &AgentStatsReport) -> String {
    let ranked = report.session_count.saturating_sub(report.cohort_sessions);
    let mut out = format!(
        "largest sessions (top {} of {ranked}):\n",
        report.largest_sessions.len()
    );
    for entry in &report.largest_sessions {
        out.push_str(&format!(
            "  {}: {}, {} msgs\n",
            entry.session_id,
            format_bytes(entry.bytes),
            entry.messages
        ));
    }
    match report.cohort_sessions {
        0 => {}
        1 => out.push_str(
            "  1 session in a shared stream is not ranked: its size can't be read \
             without scanning the stream\n",
        ),
        unranked => out.push_str(&format!(
            "  {unranked} sessions in shared streams are not ranked: their sizes can't be read \
             without scanning the streams\n"
        )),
    }
    out
}

/// The agent view's oldest sessions, by effective activity.
pub(super) fn oldest_sessions_lines(report: &AgentStatsReport) -> String {
    let mut out = format!(
        "oldest sessions (top {} of {}):\n",
        report.oldest_sessions.len(),
        report.session_count
    );
    for entry in &report.oldest_sessions {
        out.push_str(&format!(
            "  {}: effective activity {}\n",
            entry.session_id,
            rfc3339(entry.effective_activity)
        ));
    }
    out
}
