// SPDX-License-Identifier: MIT OR Apache-2.0

//! Remembering which of a session's threads are done, while others have to be tried again.

use crate::slack::ThreadRef;
use parking_lot::Mutex;
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};
use tokio::time::Instant;

/// A notice that is being answered.
pub struct Notice<'a> {
    pub session: &'a str,
    /// Its place in the stream.
    pub sequence: u64,
}

/// The threads that need nothing more for a notice that has to be answered again because of
/// others.
pub struct Finished {
    notices: Mutex<HashMap<String, FinishedThreads>>,
    /// How long to remember a notice. Another replica may have answered it.
    memory: Duration,
}

struct FinishedThreads {
    sequence: u64,
    threads: HashSet<Option<ThreadRef>>,
    added: Instant,
}

impl Finished {
    pub fn new(memory: Duration) -> Self {
        Self {
            notices: Mutex::default(),
            memory,
        }
    }

    pub fn threads(&self, notice: &Notice<'_>) -> HashSet<Option<ThreadRef>> {
        let notices = self.notices.lock();
        let known = notices.get(notice.session);
        let known = known.filter(|known| known.sequence == notice.sequence);
        known.map(|known| known.threads.clone()).unwrap_or_default()
    }

    pub fn add(&self, notice: &Notice<'_>, thread: Option<ThreadRef>) {
        let mut notices = self.notices.lock();
        notices.retain(|_, known| known.added.elapsed() < self.memory);
        let known = notices.entry(notice.session.to_owned());
        let known = known.or_insert_with(|| FinishedThreads::of(notice));
        if known.sequence != notice.sequence {
            *known = FinishedThreads::of(notice);
        }
        known.threads.insert(thread);
        known.added = Instant::now();
    }

    pub fn forget(&self, notice: &Notice<'_>) {
        let mut notices = self.notices.lock();
        notices.retain(|session, known| {
            session != notice.session || known.sequence != notice.sequence
        });
    }
}

impl FinishedThreads {
    fn of(notice: &Notice<'_>) -> Self {
        Self {
            sequence: notice.sequence,
            threads: HashSet::new(),
            added: Instant::now(),
        }
    }
}
