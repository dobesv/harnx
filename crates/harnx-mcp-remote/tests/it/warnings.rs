//! Captures this process's `warn!` records so a test can check what the
//! adapter logged. nextest runs each test in its own process, so the
//! process-wide logger only ever sees one test.

use std::sync::{Mutex, Once};

static WARNINGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
    }
    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let message = record.args().to_string();
            WARNINGS.lock().expect("warnings lock").push(message);
        }
    }
    fn flush(&self) {}
}

/// Install the capturing logger. Panics if another logger got there first,
/// since then nothing would be captured.
pub fn capture() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        log::set_logger(&Capture).expect("no other logger in this test process");
        log::set_max_level(log::LevelFilter::Warn);
    });
}

/// Warnings captured so far that mention `needle`.
pub fn matching(needle: &str) -> Vec<String> {
    WARNINGS
        .lock()
        .expect("warnings lock")
        .iter()
        .filter(|message| message.contains(needle))
        .cloned()
        .collect()
}
