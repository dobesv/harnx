// SPDX-License-Identifier: MIT OR Apache-2.0

//! What linked sessions are told about submissions to a review with a ledger. The tests check
//! facts in the text, not its wording.

use super::{
    admission::{submission_admission_id, target_fields},
    feedback_text,
    ordering_tests::{commit, delivery, Fake, KEY, PLAN},
    plan_quote::QUOTE_NOTICE,
    submissions_text, News,
};
use crate::{
    model::ReviewTarget,
    reviews::{
        feedback::feedback_revision,
        ledger::{
            range::SubmissionRange,
            tests::{ledger, reply, review, reviewer, submission, thread},
        },
        model::ReviewVersion,
        projection::MACHINE_BYTES,
    },
};
use serde_json::{json, Value};
use std::{
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

fn plan_target() -> ReviewTarget {
    ReviewTarget::Plan {
        plan_url: PLAN.into(),
    }
}

fn on(target: ReviewTarget, threads: Vec<Value>, submissions: Value) -> ReviewVersion {
    let mut review = review(threads, ledger(submissions, json!([])));
    review.target = target;
    ReviewVersion {
        revision: 909_090_909,
        review,
    }
}

fn on_commit(threads: Vec<Value>, submissions: Value) -> ReviewVersion {
    on(commit(1).review.target, threads, submissions)
}

fn with(mut submission: Value, field: &str, value: Value) -> Value {
    submission[field] = value;
    submission
}

fn sent(id: &str, user: u64, first: u64, last: u64) -> Value {
    let sent = json!({"content_version": 2, "first": first, "last": last});
    thread(id, json!({"author": reviewer(user), "sent": sent}))
}

fn long_plan_url(names: usize) -> String {
    format!("cid:plan:{}/abcDEF/the-plan", "n".repeat(names))
}

fn numbered(n: u64, user: u64, first: u64, last: u64) -> Value {
    sent(&format!("t{n}"), user, first, last)
}

async fn told(version: &ReviewVersion, range: SubmissionRange) -> String {
    let base = "http://localhost/".parse().unwrap();
    submissions_text(version, &base, None, range).await.unwrap()
}

async fn about(version: &ReviewVersion, number: u64) -> String {
    told(version, SubmissionRange::only(number)).await
}

#[track_caller]
fn has(text: &str, facts: &[&str]) {
    for fact in facts {
        assert!(text.contains(fact), "missing {fact:?} in {text}");
    }
}

#[track_caller]
fn lacks(text: &str, others: &[&str]) {
    for other in others {
        assert!(!text.contains(other), "{other:?} in {text}");
    }
}

fn admitted(version: &ReviewVersion, number: u64) -> String {
    let target = target_fields(&version.review.target).unwrap();
    submission_admission_id(&target, "g", number, KEY)
}

#[tokio::test]
async fn submissions_that_arrive_in_reverse_all_go_out() {
    let submissions = json!([
        submission(1, 5, "request_changes"),
        submission(2, 6, "comment")
    ]);
    let threads = vec![sent("first", 5, 1, 1), sent("second", 6, 2, 2)];
    for target in [commit(1).review.target, plan_target()] {
        let fake = Fake::new();
        let delivery = delivery(&fake);
        let newer = on(target, threads.clone(), submissions.clone());
        let mut older = newer.clone();
        older.revision -= 1;
        older.review.comments.pop();
        older.review.ledger.as_mut().unwrap().submissions.pop();
        delivery.deliver(newer.clone(), News::Submission(2)).await;
        delivery.deliver(older, News::Submission(1)).await;
        assert_eq!(fake.sent(), [admitted(&newer, 2), admitted(&newer, 1)]);
        let texts = fake.texts.lock().unwrap();
        has(&texts[0], &["Submission 2 by @user6", "comment_id: second"]);
        lacks(&texts[0], &["comment_id: first"]);
        has(&texts[1], &["Submission 1 by @user5", "comment_id: first"]);
        for text in texts.iter() {
            has(text, &["out of order", "reviews_feedback is authoritative"]);
        }
    }
}

#[tokio::test]
async fn submissions_to_one_review_go_out_one_at_a_time() {
    let (fake, mut entered) = Fake::gated();
    let delivery = delivery(&fake);
    let submissions = json!([submission(1, 5, "comment"), submission(2, 6, "comment")]);
    let version = on_commit(vec![], submissions);
    let send = |number| {
        let (delivery, version) = (Arc::clone(&delivery), version.clone());
        tokio::spawn(async move { delivery.deliver(version, News::Submission(number)).await })
    };
    let first = send(2);
    assert_eq!(entered.recv().await, Some(admitted(&version, 2)));
    let second = send(1);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(entered.try_recv().is_err(), "both are sending");
    fake.let_one_through();
    first.await.unwrap();
    assert_eq!(entered.recv().await, Some(admitted(&version, 1)));
    fake.let_one_through();
    second.await.unwrap();
}

/// The id is all that keeps a session from getting a prompt twice. The record's revision can have
/// changed by the time a submit is repeated.
#[tokio::test(start_paused = true)]
async fn a_repeated_announcement_keeps_its_admission_id() {
    let fake = Fake::new();
    let delivery = delivery(&fake);
    let mut version = on_commit(vec![], json!([submission(1, 5, "approve")]));
    fake.fail.store(true, Ordering::SeqCst);
    delivery.deliver(version.clone(), News::Submission(1)).await;
    fake.fail.store(false, Ordering::SeqCst);
    delivery.deliver(version.clone(), News::Submission(1)).await;
    version.revision += 1;
    delivery.deliver(version.clone(), News::Submission(1)).await;
    let id = admitted(&version, 1);
    assert_eq!(fake.sent(), [id.clone(), id.clone()]);

    let plan = on(plan_target(), vec![], json!([submission(1, 5, "approve")]));
    let target = target_fields(&version.review.target).unwrap();
    for other in [
        admitted(&version, 2),
        admitted(&plan, 1),
        submission_admission_id(&target, "h", 1, KEY),
        submission_admission_id(&target, "g", 1, "another session"),
    ] {
        assert_ne!(id, other);
    }

    let in_case = |head_sha: String| {
        let target = ReviewTarget::Commit {
            repo_id: 42,
            head_sha,
        };
        admitted(&on(target, vec![], json!([])), 1)
    };
    assert_eq!(in_case("A".repeat(40)), in_case("a".repeat(40)));
}

#[tokio::test]
async fn submits_to_worktree_and_local_commit_reviews_tell_nobody() {
    let fake = Fake::new();
    let delivery = delivery(&fake);
    for target in [
        json!({
            "kind": "worktree", "repo_id": 42, "mapping": "m", "head_sha": "a".repeat(40),
            "fingerprint": "f",
        }),
        json!({"kind": "local_commit", "repo_id": 42, "head_sha": "a".repeat(40)}),
    ] {
        let target = serde_json::from_value(target).unwrap();
        let version = on(target, vec![], json!([submission(1, 5, "approve")]));
        delivery.deliver(version, News::Submission(1)).await;
    }
    assert!(fake.sent().is_empty());
}

#[tokio::test]
async fn a_message_without_comments_is_not_an_approval() {
    let ask = with(
        submission(1, 5, "request_changes"),
        "message",
        json!("start over"),
    );
    for target in [commit(1).review.target, plan_target()] {
        let version = on(
            target,
            vec![],
            json!([with(ask.clone(), "threads", json!(0))]),
        );
        let text = about(&version, 1).await;
        let facts = [
            "by @user5: Request changes",
            "start over",
            "need to be addressed",
        ];
        has(&text, &facts);
        lacks(&text, &["pprove", "comment_id:", "909090909"]);
        let revision = feedback_revision(&version).unwrap();
        has(&text, &[&format!("\"revision\":{revision}")]);
    }
}

#[tokio::test]
async fn an_approval_counts_the_approvers_own_open_comments() {
    let threads = || {
        let mut completed = sent("completed", 5, 1, 1);
        completed["completed"] = json!(true);
        let theirs = [sent("a", 5, 1, 1), sent("b", 5, 1, 1), completed];
        [&theirs[..], &[sent("other", 6, 2, 2)]].concat()
    };
    let submissions = json!([
        submission(1, 5, "comment"),
        submission(2, 6, "request_changes"),
        with(submission(3, 5, "approve"), "threads", json!(0)),
    ]);
    let text = about(&on_commit(threads(), submissions.clone()), 3).await;
    let facts = [
        "Submission 3 by @user5: Approve",
        "Their open comments: 2. Those are optional.",
        "Still open from other submissions: 3 thread(s); read them with reviews_feedback",
        "Request changes by 1 other reviewer(s) still stands.",
    ];
    has(&text, &facts);
    lacks(&text, &["authorize", "Submission 1", "comment_id:"]);
    let text = about(&on(plan_target(), threads(), submissions), 3).await;
    has(&text, &["Approve", "doesn't authorize carrying it out"]);
}

#[tokio::test]
async fn a_comment_says_which_verdict_stands() {
    let mut history = json!([submission(1, 5, "comment")]);
    let text = about(&on_commit(vec![], history.clone()), 1).await;
    has(&text, &["No verdict by @user5 stands"]);
    for (verdict, name) in [
        ("approve", "Approve"),
        ("request_changes", "Request changes"),
    ] {
        let number = history.as_array().unwrap().len() as u64;
        let more = [
            submission(number + 1, 5, verdict),
            submission(number + 2, 5, "comment"),
        ];
        history.as_array_mut().unwrap().extend(more);
        let version = on_commit(vec![], history.clone());
        let text = about(&version, number + 2).await;
        let stands = format!(
            "The earlier {name} by @user5, submission {}, still stands",
            number + 1
        );
        has(&text, &[&stands]);
        // A text about the older comment is written later, when another verdict stands.
        let text = about(&version, 1).await;
        has(
            &text,
            &[&format!("{name}, submission {}, stands now", number + 1)],
        );
    }
}

#[tokio::test]
async fn a_thread_has_all_its_submitted_replies_and_says_what_is_new() {
    let mut replied = sent("replied", 5, 1, 1);
    replied["replies"] = json!([
        reply("r1", reviewer(6), Some(1)),
        reply(
            "r2",
            json!({"kind": "machine", "principal": "the-agent"}),
            None
        ),
        reply("r3", reviewer(6), Some(2)),
        reply("r4", reviewer(5), None),
    ]);
    replied["unsubmitted_by"] = json!(["user5"]);
    let mut reopened = sent("reopened", 6, 1, 1);
    reopened["reopened_in"] = json!(2);
    let mut completed = sent("completed", 6, 1, 2);
    completed["completed"] = json!(true);
    let threads = vec![replied, reopened, completed, sent("fresh", 6, 2, 2)];
    let submissions = json!([
        submission(1, 5, "comment"),
        with(submission(2, 6, "comment"), "threads", json!(4))
    ]);
    let version = on_commit(threads, submissions);
    let text = about(&version, 2).await;
    let parts: Vec<_> = text.split("\n---\n").collect();
    has(
        parts[0],
        &[
            "4 submitted thread(s)",
            "Still open from other submissions: 0",
        ],
    );
    let replies = "comment:\nbody of replied\nreply by @user6:\nbody of r1\n\
                   reply by the-agent:\nbody of r2\nreply by @user6 (new):\nbody of r3\n";
    let facts = ["status: open\n", "part of this thread by @user5\n", replies];
    has(parts[1], &facts);
    lacks(parts[1], &["r4"]);
    has(
        parts[2],
        &["status: open (reopened in submission 2)", "comment:\n"],
    );
    has(parts[3], &["status: completed", "comment (edited"]);
    has(
        parts[4],
        &["status: open\n", "comment (new)", "reviews_reply"],
    );
}

#[tokio::test]
async fn threads_the_text_cannot_show_are_counted() {
    let submissions = json!([
        with(submission(1, 5, "comment"), "threads", json!(4)),
        submission(2, 5, "comment"),
    ]);
    // Of its four threads one is as submission 1 sent it, one was edited by 2 but is still new in
    // 1, one was deleted, and one was sent again by 2 and then deleted.
    let threads = vec![sent("kept", 5, 1, 1), sent("edited", 5, 1, 2)];
    let mut version = on_commit(threads, submissions.clone());
    let deleted = json!([{"id": "x", "last_sent": 1}, {"id": "y", "last_sent": 2}]);
    version.review.ledger = Some(ledger(submissions, deleted));
    let facts = [
        "deleted by the reviewer: 1 thread(s)",
        "deleted since: 1 thread(s)",
        "2 submitted thread(s)",
    ];
    has(&about(&version, 1).await, &facts);
    let everything = SubmissionRange {
        after: None,
        through: 2,
    };
    let text = told(&version, everything).await;
    has(&text, &["Submission 1 by", "deleted by the reviewer: 2"]);
    assert_eq!(text.matches("comment_id: edited").count(), 1);
}

/// 60 submissions with long messages, and a thread of each with 20 replies by its last one.
fn long_history(target: ReviewTarget) -> (ReviewVersion, SubmissionRange) {
    let submissions: Vec<_> = (1..=60)
        .map(|n| {
            let message = format!("message {n} {}", "m".repeat(4 * 1024));
            with(
                submission(n, n, "request_changes"),
                "message",
                json!(message),
            )
        })
        .collect();
    let threads = (1..=60).map(|n| {
        let mut long = numbered(n, n, n, n);
        long["body"] = json!(format!("body {n} {}", "b".repeat(8 * 1024)));
        let replies = (1..=20).map(|r| {
            let mut answer = reply(&format!("r{r}"), reviewer(n), Some(n));
            answer["body"] = json!(format!("answer {r} {}", "r".repeat(1024)));
            answer
        });
        long["replies"] = replies.collect();
        long
    });
    let mut version = on(target, threads.collect(), json!(submissions));
    version.review.comments.push(
        serde_json::from_value(with(sent("earlier", 1, 0, 0), "completed", json!(false))).unwrap(),
    );
    let range = SubmissionRange {
        after: Some(0),
        through: 60,
    };
    (version, range)
}

#[tokio::test]
async fn a_range_over_the_limit_keeps_the_newest_verdicts_and_the_counts() {
    for target in [commit(1).review.target, plan_target()] {
        let (version, range) = long_history(target);
        let text = told(&version, range).await;
        assert!(text.len() <= MACHINE_BYTES, "{}", text.len());
        for n in 11..=60 {
            has(
                &text,
                &[&format!("\nSubmission {n} by @user{n}: Request changes")],
            );
        }
        let revision = feedback_revision(&version).unwrap();
        let facts = [
            "only what 60 submission(s) sent",
            "The 10 earliest submission(s) aren't listed",
            "larger than 64 KiB",
            &format!("\"revision\":{revision}"),
            "Still open from other submissions: 1 thread(s); read them with",
            "60 submitted thread(s)",
            "[cut short:",
            "message 60 m",
            "comment_id: t1\n",
            "other replies aren't shown",
            "answer 20 r",
            " more thread(s)\n",
            "reviews_resolve",
        ];
        has(&text, &facts);
        lacks(&text, &["Submission 10 by"]);
    }
}

/// Threads give way first, so messages that fit beside short threads stay whole.
#[tokio::test]
async fn threads_are_cut_before_messages() {
    let message = format!("{} END", "m".repeat(15 * 1024));
    let mut long = sent("long", 5, 1, 1);
    long["body"] = json!("b".repeat(80 * 1024));
    let ask = with(
        submission(1, 5, "request_changes"),
        "message",
        json!(message),
    );
    let version = on(
        plan_target(),
        vec![long, sent("short", 5, 1, 1)],
        json!([ask]),
    );
    let text = about(&version, 1).await;
    assert!(text.len() <= MACHINE_BYTES, "{}", text.len());
    assert!(text.len() > MACHINE_BYTES - 1024, "{}", text.len());
    has(&text, &[&message, "body of short", "[cut short:"]);
    assert_eq!(text.matches("[cut short:").count(), 1);
}

/// Nothing limits the names in a plan's URL, and prompts repeat it.
#[tokio::test]
async fn a_very_long_plan_url_leaves_room_for_the_feedback() {
    for (names, copies) in [(20, 5), (3 * 1024, 5), (12 * 1024, 1), (70 * 1024, 0)] {
        let plan_url = long_plan_url(names);
        let target = ReviewTarget::Plan {
            plan_url: plan_url.clone(),
        };
        let mut made = with(submission(1, 5, "approve"), "message", json!("fine by me"));
        made["threads"] = json!(1);
        let mut version = on(target, vec![sent("c", 5, 1, 1)], json!([made]));
        version.review.url = format!("http://localhost/plans/{plan_url}");
        let text = about(&version, 1).await;
        assert!(text.len() <= MACHINE_BYTES, "{names}: {}", text.len());
        // As the title, in the page's address, as an argument twice and in the instructions.
        assert_eq!(text.matches(&plan_url).count(), copies, "{names}");
        let facts = [
            "abcDEF/the-plan",
            "by @user5: Approve",
            "fine by me",
            "Their open comments: 1",
            "reviews_feedback {",
            "comment_id: c",
        ];
        has(&text, &facts);

        // The items that threads are on have the plan's URL in theirs.
        let mut on_items = version.clone();
        let mut on_item = sent("c", 5, 1, 1);
        on_item["anchor"]["plan"]["item_url"] = json!(format!("{plan_url}/tasks/t1"));
        on_items.review.comments = vec![serde_json::from_value(on_item).unwrap(); 5];
        let text = about(&on_items, 1).await;
        assert!(text.len() <= MACHINE_BYTES, "{names}: {}", text.len());
        has(
            &text,
            &["by @user5: Approve", "fine by me", "5 submitted thread(s)"],
        );

        // The prompt for a review without a ledger, with a comment and as an approval.
        let base = "http://localhost/".parse().unwrap();
        version.review.ledger = None;
        for selected in [json!([{"id": "c", "content_version": 2}]), json!([])] {
            let counted = selected != json!([]);
            let ready = json!({"5": {"author": reviewer(5), "selected": selected}});
            version.review.reviewers = Some(serde_json::from_value(ready).unwrap());
            let text = feedback_text(&version, &base, None).await.unwrap();
            assert_eq!(text.contains(" submitted comment(s)"), counted, "{names}");
            assert!(text.len() <= MACHINE_BYTES, "{names}: {}", text.len());
            has(
                &text,
                &["abcDEF/the-plan", "generation: g", "reviews_feedback {"],
            );
        }
    }
}

/// Plan URLs of a few KiB fit five times, but then take the room of the comments.
#[tokio::test]
async fn a_long_plan_url_is_given_once_before_anything_is_cut() {
    let plan_url = long_plan_url(8 * 1024);
    let target = ReviewTarget::Plan {
        plan_url: plan_url.clone(),
    };
    let mut comment = sent("c", 5, 1, 1);
    comment["body"] = json!("b".repeat(40 * 1024));
    let made = json!([submission(1, 5, "request_changes")]);
    let mut version = on(target, vec![comment], made);
    let ledger_text = about(&version, 1).await;

    version.review.ledger = None;
    let selected = json!([{"id": "c", "content_version": 2}]);
    let ready = json!({"5": {"author": reviewer(5), "selected": selected}});
    version.review.reviewers = Some(serde_json::from_value(ready).unwrap());
    let base = "http://localhost/".parse().unwrap();
    let selected_text = feedback_text(&version, &base, None).await.unwrap();
    for text in [ledger_text, selected_text] {
        assert!(text.len() <= MACHINE_BYTES, "{}", text.len());
        assert_eq!(text.matches(&plan_url).count(), 1);
        has(&text, &[&"b".repeat(40 * 1024)]);
        lacks(&text, &["[cut short:"]);
    }
}

/// The usual frame leaves enough room to be used, but not enough for all of the feedback.
#[tokio::test]
async fn everything_is_kept_when_it_fits_with_the_plan_url_given_once() {
    let plan_url = long_plan_url(3 * 1024);
    let target = ReviewTarget::Plan {
        plan_url: plan_url.clone(),
    };
    let bodies = ["w", "x", "y", "z"].map(|letter| letter.repeat(13 * 1024));
    let threads = bodies.iter().zip(1..).map(|(body, n)| {
        let comment = numbered(n, 5, 1, 1);
        with(comment, "body", json!(body))
    });
    let made = with(submission(1, 5, "comment"), "threads", json!(4));
    let version = on(target, threads.collect(), json!([made]));
    let text = about(&version, 1).await;
    assert!(text.len() <= MACHINE_BYTES, "{}", text.len());
    assert_eq!(text.matches(&plan_url).count(), 1);
    has(&text, &bodies.each_ref().map(String::as_str));
    lacks(&text, &["[cut short:", "larger than 64 KiB"]);
}

fn on_code(mut comment: Value, quote: &str) -> Value {
    let sha = "a".repeat(40);
    comment["anchor"] = json!({
        "snapshot": {
            "repo": commit(1).review.repository, "source": "github", "base_sha": sha,
            "head_sha": sha, "merge_base_sha": sha, "worktree": null,
        },
        "file": {"status": "modified", "new_path": "src/lib.rs", "binary": false, "large": false},
        "quote": {"side": "new", "start": 3, "end": 4, "text": quote, "blob_id": "b"},
        "url": "http://localhost/review#c",
    });
    comment
}

fn on_plan_lines(mut comment: Value, quote: &str) -> Value {
    comment["anchor"]["plan"]["lines"] = json!({"start": 1, "end": 2});
    comment["anchor"]["plan"]["quote"] = json!({"start": 1, "end": 2, "text": quote});
    comment
}

/// The quotes are of short lines, so that the prefix each line of code gets counts.
#[tokio::test]
async fn long_quotes_are_cut_and_leave_room_for_what_people_wrote() {
    let quote = "q\n".repeat(40 * 1024);
    let body = "b".repeat(50 * 1024);
    for target in [commit(1).review.target, plan_target()] {
        let is_plan = matches!(target, ReviewTarget::Plan { .. });
        let threads = ["c1", "c2"].map(|id| {
            let comment = with(sent(id, 5, 1, 1), "body", json!(body));
            if is_plan {
                on_plan_lines(comment, &quote)
            } else {
                on_code(comment, &quote)
            }
        });
        let made = with(submission(1, 5, "comment"), "threads", json!(2));
        let text = about(&on(target, threads.to_vec(), json!([made])), 1).await;
        assert!(text.len() <= MACHINE_BYTES, "{}", text.len());
        assert_eq!(text.contains(QUOTE_NOTICE), is_plan);
        let parts: Vec<_> = text.split("\n---\n").collect();
        assert_eq!(parts.len(), 3);
        for (part, id) in parts[1..]
            .iter()
            .zip(["comment_id: c1\n", "comment_id: c2\n"])
        {
            has(part, &[id]);
            assert_eq!(part.matches("[cut short:").count(), 2, "{part}");
            let (quoted, written) = part.split_once("\ncomment (new):\n").unwrap();
            assert!(
                quoted.len() < part.len() / 3,
                "{} of {}",
                quoted.len(),
                part.len()
            );
            assert!(written.matches('b').count() > 16 * 1024);
        }
    }
}

/// Whatever the range holds, the text stays within the limit and names the newest submissions.
#[tokio::test]
async fn no_range_goes_over_the_limit() {
    let everything = SubmissionRange {
        after: None,
        through: u64::MAX,
    };
    for (submissions, message, threads) in [
        (300, 40, 0),
        (300, 70, 300),
        (300, 1200, 1),
        (300, 1400, 60),
        (60, 16 * 1024, 0),
        (50, 1300, 20),
        (7, 9 * 1024, 300),
        (1, 16 * 1024, 300),
    ] {
        let case = format!("{submissions} submissions of {message}, {threads} threads");
        let made = |n| {
            let verdict = ["approve", "request_changes", "comment"][n as usize % 3];
            with(
                submission(n, n, verdict),
                "message",
                json!("m".repeat(message)),
            )
        };
        let comments = (0..threads).map(|n| {
            let comment = with(numbered(n, 5, 1, 1), "body", json!("b".repeat(900)));
            on_plan_lines(comment, &"q".repeat(300))
        });
        let submitted: Vec<_> = (1..=submissions).map(made).collect();
        let version = on(plan_target(), comments.collect(), json!(submitted));
        let text = told(&version, everything).await;
        assert!(text.len() <= MACHINE_BYTES, "{case}: {}", text.len());
        for n in submissions.saturating_sub(49).max(1)..=submissions {
            has(&text, &[&format!("\nSubmission {n} by @user{n}: ")]);
        }
        if threads > 0 {
            has(&text, &["comment_id: t0\n", "reviews_resolve"]);
        }
    }
}

/// A text about an older submission, written when many replies came after it.
#[tokio::test]
async fn replies_of_the_submission_are_kept_before_newer_ones() {
    let mut long = sent("c", 5, 1, 1);
    let replies = (0..60).map(|n| {
        let mut answer = reply(
            &format!("r{n}"),
            reviewer(6),
            Some(if n == 20 { 2 } else { 3 }),
        );
        answer["body"] = json!(format!("answer {n} {}", "r".repeat(8 * 1024)));
        answer
    });
    long["replies"] = replies.collect();
    // Others take most of the room.
    let mut threads = vec![long];
    threads.extend((0..40).map(|n| {
        let body = json!("b".repeat(8 * 1024));
        with(numbered(n, 6, 2, 2), "body", body)
    }));
    let submissions = json!([
        submission(1, 5, "comment"),
        submission(2, 6, "comment"),
        submission(3, 6, "comment"),
    ]);
    let text = about(&on_commit(threads, submissions), 2).await;
    has(
        &text,
        &[
            "reply by @user6 (new):\nanswer 20 r",
            "other replies aren't shown",
        ],
    );
    lacks(&text, &["answer 0 ", "answer 56 "]);
}

#[tokio::test]
async fn facts_that_no_longer_hold_are_left_out() {
    let mut reopened = sent("c", 5, 1, 1);
    reopened["reopened_in"] = json!(2);
    reopened["completed"] = json!(true);
    let submissions = json!([submission(1, 5, "comment"), submission(2, 5, "approve")]);
    let version = on_commit(vec![reopened], submissions);
    let text = about(&version, 2).await;
    has(
        &text,
        &["They have no open comments.", "status: completed\n"],
    );
    lacks(&text, &["reopened in", "optional"]);

    // Submission 1 reopened it, and submission 2 only replied.
    let mut replied = sent("c", 5, 0, 0);
    replied["reopened_in"] = json!(1);
    replied["replies"] = json!([reply("r", reviewer(5), Some(2))]);
    let submissions = json!([submission(1, 5, "comment"), submission(2, 5, "comment")]);
    let text = about(&on_commit(vec![replied], submissions), 2).await;
    has(&text, &["comment_id: c\n", "status: open\n"]);
    lacks(&text, &["reopened in"]);

    let base = "http://localhost/".parse().unwrap();
    let nothing = SubmissionRange::only(3);
    let text = submissions_text(&version, &base, None, nothing).await;
    assert_eq!(text, None);
}
