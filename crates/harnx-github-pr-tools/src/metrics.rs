// SPDX-License-Identifier: MIT OR Apache-2.0

//! Prometheus metrics for PR watching, exported through the server's `--metrics-addr`.

/// GitHub responses to watch requests, by `class`: `200` (any 2xx), `304`,
/// `rate_limited` or `error`.
pub const REQUESTS_TOTAL: &str = "harnx_github_pr_requests_total";
/// Credential buckets the poller is holding back right now.
pub const PAUSED_BUCKETS: &str = "harnx_github_pr_paused_buckets";
/// Stored watches at the last wake, by `state`: `active` or `idle`.
pub const WATCHES: &str = "harnx_github_pr_watches";
/// Watch polls, by `outcome` (see `poller::PollOutcome::label`).
pub const POLLS_TOTAL: &str = "harnx_github_pr_polls_total";

const SUCCESS: std::ops::RangeInclusive<u16> = 200..=299;

/// The class a response is counted under.
pub fn response_class(status: u16, rate_limited: bool) -> &'static str {
    match status {
        _ if rate_limited => "rate_limited",
        304 => "304",
        status if SUCCESS.contains(&status) => "200",
        _ => "error",
    }
}

pub(crate) fn record_response(status: u16, rate_limited: bool) {
    metrics::counter!(REQUESTS_TOTAL, "class" => response_class(status, rate_limited)).increment(1);
}

pub(crate) fn record_wake(active: usize, idle: usize, paused_buckets: usize) {
    metrics::gauge!(WATCHES, "state" => "active").set(active as f64);
    metrics::gauge!(WATCHES, "state" => "idle").set(idle as f64);
    metrics::gauge!(PAUSED_BUCKETS).set(paused_buckets as f64);
}

pub(crate) fn record_poll(outcome: &'static str) {
    metrics::counter!(POLLS_TOTAL, "outcome" => outcome).increment(1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    #[test]
    fn classes_cover_the_documented_set() {
        assert_eq!(response_class(200, false), "200");
        assert_eq!(response_class(201, false), "200");
        assert_eq!(response_class(304, false), "304");
        assert_eq!(response_class(403, true), "rate_limited");
        assert_eq!(response_class(429, true), "rate_limited");
        assert_eq!(response_class(404, false), "error");
        assert_eq!(response_class(502, false), "error");
    }

    #[test]
    fn wake_and_request_metrics_are_recorded() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        metrics::with_local_recorder(&recorder, || {
            record_response(304, false);
            record_response(403, true);
            record_wake(2, 5, 1);
            record_poll("unchanged");
        });
        let values: Vec<(String, String)> = snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .map(|(key, _, _, value)| {
                let labels: Vec<String> = key
                    .key()
                    .labels()
                    .map(|l| format!("{}={}", l.key(), l.value()))
                    .collect();
                let value = match value {
                    DebugValue::Counter(n) => n as f64,
                    DebugValue::Gauge(g) => g.into_inner(),
                    DebugValue::Histogram(_) => f64::NAN,
                };
                (
                    format!("{}{{{}}}", key.key().name(), labels.join(",")),
                    value.to_string(),
                )
            })
            .collect();
        for expected in [
            (format!("{REQUESTS_TOTAL}{{class=304}}"), "1"),
            (format!("{REQUESTS_TOTAL}{{class=rate_limited}}"), "1"),
            (format!("{WATCHES}{{state=active}}"), "2"),
            (format!("{WATCHES}{{state=idle}}"), "5"),
            (format!("{PAUSED_BUCKETS}{{}}"), "1"),
            (format!("{POLLS_TOTAL}{{outcome=unchanged}}"), "1"),
        ] {
            assert!(
                values.contains(&(expected.0.clone(), expected.1.to_owned())),
                "{expected:?} not in {values:?}"
            );
        }
    }
}
