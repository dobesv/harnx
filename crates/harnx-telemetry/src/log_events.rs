//! Keeps span bookkeeping out of an INFO log when traces are not exported.

use std::fmt::{self, Write as _};

use log::LevelFilter;
use tracing::field::{Field, Visit};
use tracing::span;

/// Stop `tracing` from writing a log line for every span and every field
/// recorded on one, while its events keep reaching the log.
///
/// With no subscriber installed, `tracing` mirrors spans and events alike to
/// the `log` facade, and a logger can't tell the two apart. Installing any
/// subscriber turns the mirroring off, so this one forwards the events and
/// declines the spans, which leaves them disabled just as before.
///
/// Every span is INFO, so only an INFO log needs this: a quieter log drops the
/// span lines by level, and a DEBUG or TRACE log keeps them as detail.
pub(crate) fn hide_spans_from_info_log() {
    if log::max_level() == LevelFilter::Info {
        // Err means the process already has a subscriber, which has turned the
        // mirroring off by itself.
        let _ = tracing::subscriber::set_global_default(LogEvents);
    }
}

struct LogEvents;

impl tracing::Subscriber for LogEvents {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        let level = log_level(metadata.level());
        metadata.is_event()
            && level <= log::max_level()
            && log::logger().enabled(&log_metadata(metadata))
    }

    fn event(&self, event: &tracing::Event<'_>) {
        let metadata = event.metadata();
        let mut line = EventLine::default();
        event.record(&mut line);
        log::logger().log(
            &log::Record::builder()
                .metadata(log_metadata(metadata))
                .module_path(metadata.module_path())
                .file(metadata.file())
                .line(metadata.line())
                .args(format_args!("{}", line.0))
                .build(),
        );
    }

    // `enabled` declines every span, so none of these is ever reached.
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

fn log_metadata<'a>(metadata: &tracing::Metadata<'a>) -> log::Metadata<'a> {
    log::Metadata::builder()
        .level(log_level(metadata.level()))
        .target(metadata.target())
        .build()
}

// qual:allow(dry, boilerplate) reason: "Both enums belong to other crates, so no derive can map them."
fn log_level(level: &tracing::Level) -> log::Level {
    match *level {
        tracing::Level::ERROR => log::Level::Error,
        tracing::Level::WARN => log::Level::Warn,
        tracing::Level::INFO => log::Level::Info,
        tracing::Level::DEBUG => log::Level::Debug,
        tracing::Level::TRACE => log::Level::Trace,
    }
}

/// An event's text in the layout `tracing` itself uses for the log: the
/// message, then ` name=value` for each field.
#[derive(Default)]
struct EventLine(String);

impl Visit for EventLine {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if !self.0.is_empty() {
            self.0.push(' ');
        }
        // Writing to a String can't fail.
        let _ = match field.name() {
            "message" => write!(self.0, "{value:?}"),
            name => write!(self.0, "{name}={value:?}"),
        };
    }
}

#[cfg(test)]
mod tests {
    use harnx_core::logging::{init_with, LogDest, LogFormat, LogSettings};

    use super::*;

    /// The log written at `level` by one span with a late field and one event.
    fn logged_at(level: LevelFilter) -> String {
        harnx_core::require_nextest();
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("harnx.log");
        init_with(LogSettings {
            level,
            format: LogFormat::Text,
            filter: "harnx".to_string(),
            exclude_targets: Vec::new(),
            dest: LogDest::File(path.clone()),
            max_bytes: None,
        })
        .expect("logger");
        hide_spans_from_info_log();

        let span = tracing::info_span!("probe_span", early = 1, late = tracing::field::Empty);
        span.record("late", 2);
        span.in_scope(|| tracing::info!(reason = "claimed", attempt = 3, "probe event"));
        tracing::info!(target: "dependency", "foreign event");

        std::fs::read_to_string(path).expect("log file")
    }

    #[test]
    fn info_log_keeps_events_and_drops_spans() {
        let log = logged_at(LevelFilter::Info);
        assert!(
            log.contains(
                "harnx_telemetry::log_events::tests: probe event reason=\"claimed\" attempt=3"
            ),
            "{log}"
        );
        assert_eq!(log.lines().count(), 1, "{log}");
    }

    #[test]
    fn debug_log_still_shows_spans() {
        let log = logged_at(LevelFilter::Debug);
        assert!(log.contains("probe event"), "{log}");
        assert!(log.contains("probe_span; early=1"), "{log}");
        assert!(log.contains("probe_span; late=2"), "{log}");
    }
}
