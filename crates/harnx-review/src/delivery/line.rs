// SPDX-License-Identifier: MIT OR Apache-2.0

//! Keeps deliveries that must stay in order waiting for each other, without holding up others.
//!
//! A delivery joins the line for its key at once, and gets its turn when the one before it is done.
//! The lines live in this process: instances running side by side each order only their own
//! deliveries.

use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
};
use tokio::sync::oneshot::{self, error::TryRecvError};

/// Lines remembered before those that nobody is in are forgotten.
const PRUNE_AT: usize = 1024;

/// The last place in each line. Its receiver resolves once that place is given up.
#[derive(Default)]
pub(super) struct Lines {
    last: Mutex<HashMap<String, oneshot::Receiver<()>>>,
}

/// A place in a line, kept until it's dropped.
pub(super) struct Place {
    before: Option<oneshot::Receiver<()>>,
    _done: oneshot::Sender<()>,
}

impl Lines {
    /// Takes the next place in the line for `key` without waiting.
    pub(super) fn take_place(&self, key: &str) -> Place {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if last.len() >= PRUNE_AT {
            last.retain(|_, done| matches!(done.try_recv(), Err(TryRecvError::Empty)));
        }
        let (done, finished) = oneshot::channel();
        Place {
            before: last.insert(key.to_owned(), finished),
            _done: done,
        }
    }
}

impl Place {
    /// Waits until the place before this one is given up. A wait that is cut off can't be taken up
    /// again; drop the place then.
    pub(super) async fn turn(&mut self) {
        if let Some(before) = self.before.take() {
            // The sender is only ever dropped, so this resolves to an error.
            let _ = before.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt as _;

    #[tokio::test]
    async fn turns_come_in_the_order_the_line_was_joined() {
        let lines = Lines::default();
        let mut first = lines.take_place("a");
        let mut second = lines.take_place("a");
        let mut third = lines.take_place("a");
        lines.take_place("b").turn().await;
        first.turn().await;
        assert!(third.turn().now_or_never().is_none());
        assert!(second.turn().now_or_never().is_none());
    }

    #[tokio::test]
    async fn a_place_given_up_lets_only_the_next_one_in() {
        let lines = Lines::default();
        let first = lines.take_place("a");
        let mut second = lines.take_place("a");
        let mut third = lines.take_place("a");
        let mut seconds_turn = Box::pin(second.turn());
        let mut thirds_turn = Box::pin(third.turn());
        assert!(seconds_turn.as_mut().now_or_never().is_none());
        assert!(thirds_turn.as_mut().now_or_never().is_none());
        drop(first);
        assert!(seconds_turn.as_mut().now_or_never().is_some());
        assert!(thirds_turn.as_mut().now_or_never().is_none());
        drop(seconds_turn);
        drop(second);
        assert!(thirds_turn.as_mut().now_or_never().is_some());
    }

    #[tokio::test]
    async fn only_empty_lines_are_forgotten() {
        let lines = Lines::default();
        let held = lines.take_place("held");
        for n in 0..PRUNE_AT {
            lines.take_place(&n.to_string());
        }
        assert_eq!(lines.last.lock().unwrap().len(), 2);
        let mut next = lines.take_place("held");
        assert!(next.turn().now_or_never().is_none());
        drop(held);
    }
}
