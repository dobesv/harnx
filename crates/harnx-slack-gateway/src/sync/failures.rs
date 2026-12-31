// SPDX-License-Identifier: MIT OR Apache-2.0

//! Remembering how often following a thread has failed.
//!
//! Only this replica knows. NATS counts how often it brought up a notice, but it also does that
//! while a thread is merely busy.

use crate::slack::ThreadRef;
use parking_lot::Mutex;
use std::{collections::HashMap, time::Duration};
use tokio::time::Instant;

/// The storage key of a session and one of its threads, or `None` for what goes wrong before any
/// thread is followed.
type Place = (String, Option<ThreadRef>);

pub struct Failures {
    counts: Mutex<HashMap<Place, Count>>,
    /// How long to remember the last failure. Another replica may have followed the thread since.
    memory: Duration,
}

struct Count {
    failures: u32,
    last: Instant,
}

impl Failures {
    pub fn new(memory: Duration) -> Self {
        Self {
            counts: Mutex::default(),
            memory,
        }
    }

    /// Returns how many failures there were in a row, with this one.
    pub fn add(&self, session: &str, thread: Option<ThreadRef>) -> u32 {
        let mut counts = self.counts.lock();
        counts.retain(|_, count| count.last.elapsed() < self.memory);
        let place = (session.to_owned(), thread);
        let failures = counts.get(&place).map_or(1, |count| count.failures + 1);
        let last = Instant::now();
        counts.insert(place, Count { failures, last });
        failures
    }

    /// Start again after a success.
    pub fn forget(&self, session: &str, thread: Option<ThreadRef>) {
        self.counts.lock().remove(&(session.to_owned(), thread));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_thread_has_its_own_count() {
        let failures = Failures::new(Duration::from_secs(60));
        let thread = |ts: &str| {
            Some(ThreadRef {
                channel: "D1".into(),
                ts: ts.into(),
            })
        };
        assert_eq!(failures.add("one", thread("1.1")), 1);
        assert_eq!(failures.add("one", thread("1.1")), 2);
        assert_eq!(failures.add("one", thread("1.2")), 1);
        assert_eq!(failures.add("two", thread("1.1")), 1);
        assert_eq!(failures.add("one", None), 1);
        failures.forget("one", thread("1.1"));
        assert_eq!(failures.add("one", thread("1.1")), 1);
        assert_eq!(failures.add("one", thread("1.2")), 2);
    }

    #[test]
    fn old_failures_are_forgotten() {
        let failures = Failures::new(Duration::ZERO);
        assert_eq!(failures.add("one", None), 1);
        assert_eq!(failures.add("one", None), 1);
    }
}
