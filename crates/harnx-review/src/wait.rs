// SPDX-License-Identifier: MIT OR Apache-2.0

//! `harnx-review wait`: returns the feedback submitted on a review, for an agent that no server
//! can prompt. It polls the file store's directory and changes nothing there, so it runs beside
//! any number of servers and in a sandbox that can only read the directory.

mod command;

pub(crate) use command::checked_paths;
pub use command::try_command_line;

use crate::{
    config::public_base,
    delivery::feedback_text,
    error::Error,
    model::ReviewTarget,
    plan_source::{FilePlanSource, FilePlans, PlanSource},
    policy::RENDER_FILE_BYTES,
    reviews::{
        agent_view::agent_view, bucket::files::FileStore, cursor::cursor, ReviewPolicy,
        ReviewStore, RETENTION_SECONDS,
    },
};
use anyhow::{anyhow, Context};
use axum::http::StatusCode;
use std::{
    fmt::Display,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use url::Url;

pub(crate) const DEFAULT_TIMEOUT_SECONDS: u64 = 21_600;

/// Waits for submitted review feedback in a file store and prints it.
///
/// Exits with 0 when there is feedback, 1 on an error, 2 on wrong usage and 3 on a timeout.
#[derive(clap::Parser, Clone, Debug)]
#[command(name = "harnx-review wait", bin_name = "harnx-review wait")]
#[command(group(clap::ArgGroup::new("review").required(true).args(["repo_id", "plan_url"])))]
pub struct WaitArgs {
    /// The server's store directory. It is only read.
    #[arg(long)]
    pub store_dir: PathBuf,
    /// Base of the review URLs in the printed feedback.
    #[arg(long, value_parser = |value: &str| -> anyhow::Result<Url> { public_base(value.parse()?) })]
    pub url_base: Url,
    /// The GitHub repository of a pushed commit's review.
    #[arg(long, requires = "head_sha", conflicts_with = "plan_url")]
    pub repo_id: Option<u64>,
    /// The commit of a pushed commit's review.
    #[arg(long, requires = "repo_id", conflicts_with = "plan_url")]
    pub head_sha: Option<String>,
    /// The plan of a plan review.
    #[arg(long)]
    pub plan_url: Option<String>,
    /// The cursor from `reviews_link` or the last `wait`. Without it, existing submitted feedback
    /// is returned at once.
    #[arg(long)]
    pub since: Option<String>,
    /// How long to wait before giving up.
    #[arg(long, default_value_t = DEFAULT_TIMEOUT_SECONDS)]
    pub timeout_seconds: u64,
    /// The server's --review-retention-seconds.
    #[arg(long, default_value_t = RETENTION_SECONDS)]
    pub retention_seconds: u64,
    /// The server's --max-file-bytes.
    #[arg(long, default_value_t = RENDER_FILE_BYTES)]
    pub max_file_bytes: usize,
}

impl WaitArgs {
    fn target(&self) -> anyhow::Result<ReviewTarget> {
        match (self.repo_id, &self.head_sha, &self.plan_url) {
            (Some(repo_id), Some(head_sha), None) => Ok(ReviewTarget::Commit {
                repo_id,
                head_sha: head_sha.clone(),
            }),
            (None, None, Some(plan_url)) => Ok(ReviewTarget::Plan {
                plan_url: plan_url.clone(),
            }),
            _ => Err(anyhow!(
                "name one review: --repo-id with --head-sha, or --plan-url"
            )),
        }
    }
}

/// How many polls in a row may fail to read the review before the wait fails. On Windows a read
/// can fail while a server replaces the record.
const TOLERATED_FAILURES: u32 = 5;

pub enum Outcome {
    Feedback { text: String, cursor: String },
    TimedOut,
}

pub const TIMED_OUT_EXIT: u8 = 3;

/// Polls the review every `poll` until it has submitted feedback and its cursor differs from
/// `args.since`, or the timeout passes. A review that is missing or expired has no feedback yet.
/// One that can't be read is an error only after several polls, or when time runs out.
pub async fn wait(args: &WaitArgs, poll: Duration) -> anyhow::Result<Outcome> {
    let started = Instant::now();
    let timeout = Duration::from_secs(args.timeout_seconds);
    let review = Review::open(args)?;
    let mut failures = 0;
    loop {
        let failed = match review.feedback(args).await? {
            Polled::Feedback(feedback) => return Ok(feedback),
            Polled::Nothing => None,
            Polled::Unreadable(error) => Some(error),
        };
        let left = timeout.saturating_sub(started.elapsed());
        failures = tolerated(failures, failed, left.is_zero())?;
        if left.is_zero() {
            return Ok(Outcome::TimedOut);
        }
        tokio::time::sleep(poll.min(left)).await;
    }
}

/// What one poll found.
enum Polled {
    Feedback(Outcome),
    Nothing,
    /// The review's record could not be read, which may pass.
    Unreadable(anyhow::Error),
}

/// How many polls in a row have failed, after `failures` before this one. Returns the error once
/// there are too many. The `last` poll's error is returned at once, since a timeout would claim
/// that there was no feedback.
fn tolerated(failures: u32, failed: Option<anyhow::Error>, last: bool) -> anyhow::Result<u32> {
    match failed {
        None => Ok(0),
        Some(error) if last || failures >= TOLERATED_FAILURES => Err(error),
        Some(_) => Ok(failures + 1),
    }
}

/// What `main` prints for an outcome, and the process exit code.
pub fn report(args: &WaitArgs, exe: &Path, outcome: &Outcome) -> (String, u8) {
    match outcome {
        Outcome::Feedback { text, cursor } => {
            let next = WaitArgs {
                since: Some(cursor.clone()),
                ..args.clone()
            };
            // The feedback is printed even when the command can't be.
            let rerun = match try_command_line(exe, &next) {
                Ok((_, command)) => format!("To wait for the next submit, run:\n{command}"),
                Err(error) => format!(
                    "To wait for the next submit, run `wait` again with this cursor as --since. \
                     The command can't be printed: {error:#}"
                ),
            };
            let text = text.trim_end();
            let printed = format!("{text}\n\ncursor: {cursor}\n{rerun}\n");
            (printed, 0)
        }
        Outcome::TimedOut => {
            let printed = format!(
                "No new feedback after {} seconds. Run the same command again to keep waiting.\n",
                args.timeout_seconds
            );
            (printed, TIMED_OUT_EXIT)
        }
    }
}

/// The review `wait` was asked about, in a store that is only read.
struct Review {
    target: ReviewTarget,
    store: Arc<ReviewStore>,
    /// Tells whether a commented plan file has changed. Plan reviews only.
    plans: Option<FilePlanSource>,
}

impl Review {
    fn open(args: &WaitArgs) -> anyhow::Result<Self> {
        let target = args.target()?;
        let policy = ReviewPolicy {
            retention: Duration::from_secs(args.retention_seconds),
            ..Default::default()
        };
        // First, so that a bad retention isn't reported as a problem with the directory.
        policy.validate()?;
        Self::open_store(args, target, policy)
            .map_err(|error| unreadable(&args.store_dir, format!("{error:#}")))
    }

    fn open_store(
        args: &WaitArgs,
        target: ReviewTarget,
        policy: ReviewPolicy,
    ) -> anyhow::Result<Self> {
        let files = FileStore::open_read_only(&args.store_dir, policy.retention)?;
        let plans = match target {
            ReviewTarget::Plan { .. } => {
                let plans = FilePlans::open(&files, args.max_file_bytes)?;
                // This process can read only what the agent that runs it can.
                Some(FilePlanSource::unrestricted(Arc::new(plans)))
            }
            _ => None,
        };
        Ok(Self {
            target,
            store: ReviewStore::open_files(&files, policy)?,
            plans,
        })
    }

    /// Reads the submitted feedback, if there is any that `args.since` doesn't cover.
    ///
    /// A changed cursor alone isn't enough. A review that was reopened, or whose reviewer submitted
    /// and then edited a submitted comment, has a new cursor but no feedback, and its text would
    /// read as an approval.
    async fn feedback(&self, args: &WaitArgs) -> anyhow::Result<Polled> {
        let version = match self.store.read(&self.target).await {
            Ok(Some(version)) => version,
            Ok(None) => return Ok(Polled::Nothing),
            Err(error) => return unread(args, &error),
        };
        let cursor = cursor(&version.review);
        let seen = args.since.as_ref() == Some(&cursor);
        if seen || !agent_view(&version.review).has_prompt_feedback() {
            return Ok(Polled::Nothing);
        }
        let plans = self.plans.as_ref().map(|plans| plans as &dyn PlanSource);
        let text = feedback_text(&version, &args.url_base, plans)
            .await
            .context("the review has no repository")?;
        Ok(Polled::Feedback(Outcome::Feedback { text, cursor }))
    }
}

/// A poll that failed with `error`. Fails if polling again can't help.
fn unread(args: &WaitArgs, error: &Error) -> anyhow::Result<Polled> {
    if error.status == StatusCode::SERVICE_UNAVAILABLE {
        let error = unreadable(&args.store_dir, "a review record can't be read");
        Ok(Polled::Unreadable(error))
    } else {
        // The arguments don't name a valid review.
        Err(anyhow!(error.message))
    }
}

fn unreadable(dir: &Path, cause: impl Display) -> anyhow::Error {
    anyhow!(
        "can't read the review store {} (--store-dir): {cause}. If this command runs in a \
         sandbox, allow it to read that directory.",
        dir.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// Whether a poll that failed after `failures` others in a row ends the wait.
    fn fails(failures: u32, last: bool) -> bool {
        tolerated(failures, Some(anyhow!("unreadable")), last).is_err()
    }

    #[test]
    fn only_too_many_failed_polls_in_a_row_end_the_wait() {
        let mut failures = 0;
        for _ in 0..2 {
            for _ in 0..5 {
                failures = tolerated(failures, Some(anyhow!("unreadable")), false).unwrap();
            }
            assert!(fails(failures, false));
            // A poll that works starts the count again.
            failures = tolerated(failures, None, false).unwrap();
            assert!(!fails(failures, false));
        }
    }

    #[test]
    fn a_failed_last_poll_is_not_a_timeout() {
        assert!(fails(0, true));
        assert_eq!(tolerated(3, None, true).unwrap(), 0);
    }

    /// Review URLs are made by appending to the base.
    #[test]
    fn the_url_base_is_checked_and_ends_in_a_slash() {
        let parse = |base: &str| {
            let args = ["wait", "--store-dir=/s", "--plan-url=p", "--url-base", base];
            WaitArgs::try_parse_from(args)
        };
        for base in ["https://host/team", "https://host/team/"] {
            assert_eq!(parse(base).unwrap().url_base.as_str(), "https://host/team/");
        }
        for refused in ["http://host/", "https://host/?q", "https://u@host/", "host"] {
            let error = parse(refused).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{refused}");
            assert!(error.to_string().contains("--url-base"), "{error}");
        }
    }

    #[test]
    fn one_review_must_be_named() {
        let head = "a".repeat(40);
        let commit = ["--repo-id", "42", "--head-sha", &head];
        let plan = ["--plan-url", "cid:plan:files/0123/plan"];
        let parse = |review: &[&str]| {
            let base = ["wait", "--store-dir", "/s", "--url-base", "https://h/"];
            WaitArgs::try_parse_from(base.iter().chain(review))
        };
        parse(&commit).unwrap();
        parse(&plan).unwrap();
        for refused in [
            &[][..],
            &commit[..2],
            &commit[2..],
            &[&commit[..], &plan[..]].concat(),
            &[&commit[..2], &plan[..]].concat(),
            &[&commit[2..], &plan[..]].concat(),
        ] {
            assert!(parse(refused).is_err(), "{refused:?}");
        }
    }
}
