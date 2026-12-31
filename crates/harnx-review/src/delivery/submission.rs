// SPDX-License-Identifier: MIT OR Apache-2.0

//! The text about submissions to a review with a ledger, the same for pushed heads and plans: who
//! submitted what with which verdict, what now stands, and the threads that were sent.
//!
//! It lists only what the submissions sent. Counts, verdicts and the text of a thread are those of
//! the review at the time of writing, so a text about an older submission shows later wording.

mod fit;
mod threads;

use super::{
    author,
    frame::Frame,
    plan::{current_revisions, Current},
    plan_quote::{has_quote, QUOTE_NOTICE},
};
use crate::{
    model::ReviewTarget,
    plan_source::PlanSource,
    reviews::{
        agent_view::{agent_view, history::AgentVerdict, AgentThread},
        feedback::feedback_revision,
        ledger::{
            range::{sent_in_range, SentOriginal, SubmissionRange},
            ReviewSubmission, ReviewVerdict,
        },
        model::{ReviewDoc, ReviewVersion},
    },
};
use std::{cmp::Ordering, collections::BTreeMap, fmt::Write as _};

/// What agents are told about the submissions in `range`, with URLs on `url_base`. `None` if there
/// are none, or for a review that has no ledger or isn't of a pushed head or a plan.
pub(crate) async fn submissions_text(
    stored: &ReviewVersion,
    url_base: &url::Url,
    plans: Option<&dyn PlanSource>,
    range: SubmissionRange,
) -> Option<String> {
    // Before the URLs change: the reader that checks this number has them as stored.
    let revision = feedback_revision(stored).ok()?;
    let review = stored.clone().rebased(url_base).review;
    let mut report = Report::read(&review, revision, range)?;
    let listed: Vec<_> = report.sent.iter().map(|sent| sent.thread.clone()).collect();
    report.current = current_revisions(plans, &listed).await;
    Some(report.fitted())
}

/// A thread that was sent, and what that did to its original comment.
struct Listed {
    thread: AgentThread,
    original: Option<SentOriginal>,
}

/// Everything the text is made from.
struct Report<'a> {
    frame: Frame,
    /// Used instead of `frame` if everything fits with it and not with `frame`. Always smaller.
    brief: Option<Frame>,
    range: SubmissionRange,
    is_plan: bool,
    /// Oldest first.
    submissions: Vec<&'a ReviewSubmission>,
    standing: Vec<AgentVerdict>,
    sent: Vec<Listed>,
    deleted: usize,
    /// Open threads that agents can see and that aren't in `sent`.
    other_open: usize,
    current: BTreeMap<String, Current>,
}

impl<'a> Report<'a> {
    fn read(review: &'a ReviewDoc, revision: u64, range: SubmissionRange) -> Option<Self> {
        let frame = match &review.target {
            ReviewTarget::Commit { repo_id, .. } => Frame::commit(review, revision, *repo_id)?,
            ReviewTarget::Plan { plan_url } => Frame::roomy_plan(review, revision, plan_url),
            _ => return None,
        };
        let brief = Frame::brief_plan(review, revision);
        let brief = brief.filter(|brief| brief.bytes() < frame.bytes());
        let found = sent_in_range(review, range)?;
        if found.submissions.is_empty() {
            return None;
        }
        let originals: BTreeMap<_, _> = found.threads.iter().map(|t| (t.id, t.original)).collect();
        let view = agent_view(review);
        let (sent, others): (Vec<_>, Vec<_>) = view
            .threads
            .into_iter()
            .partition(|thread| originals.contains_key(thread.id.as_str()));
        let sent = sent.into_iter().map(|thread| Listed {
            original: originals[thread.id.as_str()],
            thread,
        });
        Some(Self {
            frame,
            brief,
            range,
            is_plan: matches!(review.target, ReviewTarget::Plan { .. }),
            submissions: found.submissions,
            standing: view.history?.standing,
            sent: sent.collect(),
            deleted: found.deleted,
            other_open: others.iter().filter(|thread| !thread.completed).count(),
            current: BTreeMap::new(),
        })
    }

    /// Everything before the threads, about the submissions `listed` with their `messages`.
    /// `notice` comes before those.
    fn overview(&self, notice: &str, listed: &[&ReviewSubmission], messages: &[String]) -> String {
        let mut text = self.frame.head.clone();
        let _ = writeln!(
            text,
            "What follows is only what {} submission(s) sent. Notifications can arrive out of \
             order; reviews_feedback is authoritative.",
            self.submissions.len()
        );
        text.push_str(notice);
        let left_out = self.submissions.len() - listed.len();
        if left_out > 0 {
            let _ = writeln!(text, "\nThe {left_out} earliest submission(s) aren't listed. Threads they sent are below if they fit.");
        }
        for (submission, message) in listed.iter().zip(messages) {
            push_submission(&mut text, submission, message);
        }
        text.push('\n');
        self.push_verdicts(&mut text, listed);
        self.push_counts(&mut text);
        if self.sent.iter().any(|sent| has_quote(&sent.thread)) {
            let _ = writeln!(text, "\n{QUOTE_NOTICE}");
        }
        if !self.sent.is_empty() {
            let _ = writeln!(text, "\n{} submitted thread(s):", self.sent.len());
        }
        text
    }

    /// What stands now for each reviewer who made one of the submissions `listed`.
    fn push_verdicts(&self, text: &mut String, listed: &[&ReviewSubmission]) {
        let mut others = 0;
        for standing in &self.standing {
            let reviewer = standing.author.reviewer_id();
            let mut own = listed.iter().rev();
            let latest = own.find(|made| made.author.reviewer_id() == reviewer);
            match latest {
                Some(latest) => {
                    let _ = writeln!(text, "{}", self.verdict_sentence(standing, latest.number));
                }
                None => others += usize::from(standing.verdict == ReviewVerdict::RequestChanges),
            }
        }
        if others > 0 {
            let _ = writeln!(
                text,
                "Request changes by {others} other reviewer(s) still stands."
            );
        }
    }

    /// `latest` is the reviewer's newest submission in this text.
    fn verdict_sentence(&self, standing: &AgentVerdict, latest: u64) -> String {
        let who = author(&standing.author);
        if standing.verdict == ReviewVerdict::Comment {
            return format!(
                "No verdict by {who} stands: a Comment neither approves nor requests changes."
            );
        }
        let (verdict, number) = (verdict_name(standing.verdict), standing.submission);
        let stands = match number.cmp(&latest) {
            Ordering::Equal => format!("The verdict of {who} is {verdict}."),
            Ordering::Less => {
                format!("The earlier {verdict} by {who}, submission {number}, still stands.")
            }
            Ordering::Greater => {
                format!("{who} submitted again since: {verdict}, submission {number}, stands now.")
            }
        };
        if standing.verdict == ReviewVerdict::RequestChanges {
            return format!("{stands} Their comments and messages need to be addressed.");
        }
        let open = match standing.open_threads {
            0 => "They have no open comments.".to_owned(),
            open => format!("Their open comments: {open}. Those are optional."),
        };
        let plan = if self.is_plan {
            " Approving a plan doesn't authorize carrying it out. reviews_feedback says whether \
             the plan changed since."
        } else {
            ""
        };
        format!("{stands} {open}{plan}")
    }

    fn push_counts(&self, text: &mut String) {
        if self.deleted > 0 {
            let _ = writeln!(
                text,
                "Sent, then deleted by the reviewer: {} thread(s).",
                self.deleted
            );
        }
        let elsewhere = self.told_elsewhere();
        if elsewhere > 0 {
            let _ = writeln!(
                text,
                "Sent again in a later submission or deleted since: {elsewhere} thread(s)."
            );
        }
        let _ = write!(
            text,
            "Still open from other submissions: {} thread(s)",
            self.other_open
        );
        text.push_str(match self.other_open {
            0 => ".\n",
            _ => "; read them with reviews_feedback as described above.\n",
        });
    }

    /// How many threads the submission sent that this text can't show any more, because a later
    /// one replaced what it sent. Only known for a single submission: in a longer range, the
    /// submissions' counts can include the same thread more than once.
    fn told_elsewhere(&self) -> usize {
        match self.submissions[..] {
            [only] => (only.threads as usize).saturating_sub(self.sent.len() + self.deleted),
            _ => 0,
        }
    }
}

// qual:allow(dry, repeated_matches) — the match has the shape of one over an unrelated enum in another crate.
fn verdict_name(verdict: ReviewVerdict) -> &'static str {
    match verdict {
        ReviewVerdict::Comment => "Comment",
        ReviewVerdict::Approve => "Approve",
        ReviewVerdict::RequestChanges => "Request changes",
    }
}

fn push_submission(text: &mut String, submission: &ReviewSubmission, message: &str) {
    let _ = writeln!(
        text,
        "\nSubmission {} by {}: {}, {} thread(s)",
        submission.number,
        author(&submission.author),
        verdict_name(submission.verdict),
        submission.threads
    );
    if !message.is_empty() {
        let _ = writeln!(text, "message:\n{message}");
    }
}
