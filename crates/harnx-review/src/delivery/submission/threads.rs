// SPDX-License-Identifier: MIT OR Apache-2.0

//! One submitted thread: where it is, its state, the comment and every submitted reply.

use super::{Listed, Report};
use crate::{
    delivery::{
        author,
        cut::{cut, fair_shares},
        plan::push_plan_place,
    },
    reviews::{
        agent_view::{AgentReply, AgentSendState, AgentThread},
        ledger::range::SentOriginal,
        model::AnchorLocation,
    },
};
use std::fmt::Write as _;

/// Part of a thread's share its quote may use; what people wrote gets the rest.
const QUOTE_SHARE_DIVISOR: usize = 4;
/// Room a message gets, with its label, before replies are left out instead.
const MIN_MESSAGE_BYTES: usize = 256;
/// Room for the line above a message that says whose it is.
const LABEL_BYTES: usize = 80;
/// `> ` before each line of a git quote.
const QUOTE_PREFIX_BYTES: usize = 2;
/// Unlike the prompts for ready selections, this text has the replies.
const DRAFT_ORIGINAL: &str = "(not submitted yet by its author)";

impl Report<'_> {
    pub(super) fn whole_thread(&self, listed: &Listed) -> String {
        let mut text = self.place(&listed.thread);
        let thread = &listed.thread;
        let body = thread.body.as_deref();
        push_original(&mut text, listed.original, body.unwrap_or(DRAFT_ORIGINAL));
        for reply in &thread.replies {
            self.push_reply(&mut text, reply, &reply.body);
        }
        text
    }

    /// [`Self::whole_thread`] cut to about `share` bytes. Every message is shortened first, then
    /// the oldest replies are left out, those from earlier submissions before new ones.
    pub(super) fn shortened_thread(&self, listed: &Listed, share: usize) -> String {
        let mut thread = listed.thread.clone();
        cut_quote(&mut thread, share / QUOTE_SHARE_DIVISOR);
        let mut text = self.place(&thread);
        let room = share.saturating_sub(text.len());
        let replies = self.replies_to_keep(&thread, (room / MIN_MESSAGE_BYTES).saturating_sub(1));
        let original = thread.body.as_deref().unwrap_or(DRAFT_ORIGINAL);
        let bodies = replies.iter().map(|reply| reply.body.as_str());
        let messages: Vec<_> = std::iter::once(original).chain(bodies).collect();
        let lengths: Vec<_> = messages.iter().map(|message| message.len()).collect();
        let room = room.saturating_sub(messages.len() * LABEL_BYTES);
        let mut cuts = messages.iter().zip(fair_shares(&lengths, room));
        let mut next = || {
            cuts.next()
                .map_or(String::new(), |(text, max)| cut(text, max))
        };
        push_original(&mut text, listed.original, &next());
        let left_out = thread.replies.len() - replies.len();
        if left_out > 0 {
            let _ = writeln!(text, "... {left_out} other replies aren't shown");
        }
        for reply in replies {
            self.push_reply(&mut text, reply, &next());
        }
        text
    }

    /// At least the newest reply this text is about, or the newest one.
    fn replies_to_keep<'t>(&self, thread: &'t AgentThread, room_for: usize) -> Vec<&'t AgentReply> {
        let mut kept: Vec<_> = thread.replies.iter().enumerate().collect();
        kept.sort_by_key(|(at, reply)| std::cmp::Reverse((self.is_new(reply), *at)));
        kept.truncate(room_for.max(1));
        kept.sort_by_key(|(at, _)| *at);
        kept.into_iter().map(|(_, reply)| reply).collect()
    }

    fn is_new(&self, reply: &AgentReply) -> bool {
        reply
            .submission
            .is_some_and(|number| self.range.contains(number))
    }

    fn push_reply(&self, text: &mut String, reply: &AgentReply, body: &str) {
        let new = if self.is_new(reply) { " (new)" } else { "" };
        let _ = writeln!(text, "reply by {}{new}:\n{body}", author(&reply.author));
    }

    /// Everything before the messages.
    fn place(&self, thread: &AgentThread) -> String {
        let mut text = String::new();
        push_plan_place(&mut text, thread, &self.current);
        let status = if thread.completed {
            "completed"
        } else {
            "open"
        };
        let _ = write!(text, "status: {status}");
        let Some(state) = &thread.send_state else {
            text.push('\n');
            return text;
        };
        if let Some(number) = self.reopened_in(thread, state) {
            let _ = write!(text, " (reopened in submission {number})");
        }
        text.push('\n');
        if !state.unsubmitted_by.is_empty() {
            let logins = state.unsubmitted_by.iter();
            let handles: Vec<_> = logins.map(|login| format!("@{login}")).collect();
            let _ = writeln!(
                text,
                "not submitted yet: part of this thread by {}",
                handles.join(", ")
            );
        }
        text
    }

    /// The submission that reopened the thread, if this text is about it and it's still open.
    fn reopened_in(&self, thread: &AgentThread, state: &AgentSendState) -> Option<u64> {
        let number = state.reopened_in?;
        (!thread.completed && self.range.contains(number)).then_some(number)
    }
}

fn push_original(text: &mut String, original: Option<SentOriginal>, body: &str) {
    let change = match original {
        Some(SentOriginal::New) => " (new)",
        Some(SentOriginal::Edited) => " (edited; this replaces the earlier text)",
        None => "",
    };
    let _ = writeln!(text, "comment{change}:\n{body}");
}

fn cut_quote(thread: &mut AgentThread, max: usize) {
    match &mut thread.anchor.location {
        AnchorLocation::Plan { plan } => {
            if let Some(quote) = &mut plan.quote {
                quote.text = cut(&quote.text, max);
            }
        }
        AnchorLocation::Git(git) => {
            if let Some(quote) = &mut git.quote {
                quote.text = cut(&quote.text, prefixed_room(&quote.text, max));
            }
        }
    }
}

/// How much of `text` fits in `max` bytes when each line gets a prefix, as in a git quote.
fn prefixed_room(text: &str, max: usize) -> usize {
    let (mut used, mut fits) = (0, 0);
    for line in text.split_inclusive('\n') {
        let left = max.saturating_sub(used + QUOTE_PREFIX_BYTES);
        fits += line.len().min(left);
        if line.len() > left {
            return fits;
        }
        used += QUOTE_PREFIX_BYTES + line.len();
    }
    fits
}
