// SPDX-License-Identifier: MIT OR Apache-2.0

//! Replies that several replicas write, of which each knows only the saved record.

use super::*;
use crate::markdown::{shown, Random};

/// What makes a message take no more text.
#[derive(Clone, Copy, Debug)]
enum End {
    Age,
    Expiry,
    /// Slack doesn't take blank text on its own.
    BlankRefused,
}

/// Send each piece from another replica, the second one when the message has ended.
async fn send_in_turns(slack: &Fixture, end: End, pieces: [&str; 3]) -> Vec<String> {
    let known = slack.messages().len();
    let mut reply = slack.reply();
    send(&mut reply, pieces[0]).await;
    let mut open = saved(&reply).unwrap();
    match end {
        End::Age => open = aged(open, TimeDelta::minutes(9)),
        End::Expiry => slack.fake.expire_streams(),
        End::BlankRefused => slack.fake.fail_next(APPEND, FakeAnswer::Code("no_text")),
    }
    let mut reply = slack.resume(Some(open));
    send(&mut reply, pieces[1]).await;
    assert_eq!(reply.unsent(), "");
    let mut reply = slack.resume(saved(&reply));
    send(&mut reply, pieces[2]).await;
    reply.end().await.unwrap();
    slack.messages().split_off(known)
}

#[tokio::test]
async fn the_next_replica_knows_what_needed_no_message() {
    use End::{Age, BlankRefused, Expiry};
    let slack = Fixture::new().await;
    for (ends, pieces, last) in [
        (
            &[Age, Expiry, BlankRefused][..],
            ["Run:\n```sh", "\n", "ls -la\npwd\n```\n"],
            "```sh\nls -la\npwd\n```\n",
        ),
        (
            &[Age, Expiry, BlankRefused],
            ["```sh\nls\n```", "\n\n", "Next paragraph."],
            "Next paragraph.",
        ),
        (
            &[Age, Expiry],
            ["```sh\nls\n", "```\n\n", "Next paragraph."],
            "Next paragraph.",
        ),
        (
            &[Age, Expiry, BlankRefused],
            ["- a\n", "  ", "- b"],
            "  - b",
        ),
    ] {
        for end in ends {
            let messages = send_in_turns(&slack, *end, pieces).await;
            assert_eq!(messages.len(), 2, "{end:?}: {messages:?}");
            assert_eq!(messages[1], last, "{end:?}: {messages:?}");
        }
    }
}

#[tokio::test]
async fn a_full_message_is_closed_by_what_is_left() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    let line = line_of_code();
    // Room for the fence, but not for the lines after it.
    let code = format!("```sh\n{}{}\n", line.repeat(109), "x".repeat(88));
    send(&mut reply, &code).await;
    assert_eq!(slack.count(STOP), 0);
    send(&mut reply, &format!("```{}", "\n".repeat(20))).await;
    assert_eq!(reply.unsent(), "");
    let mut reply = slack.resume(saved(&reply));
    send(&mut reply, "Next paragraph.").await;
    let messages = slack.messages();
    assert_eq!(messages.len(), 2);
    assert!(messages[0].trim_end().ends_with("x\n```"));
    assert_eq!(messages[1], "Next paragraph.");
}

#[tokio::test]
async fn the_end_of_a_reply_closes_its_code_block() {
    let slack = Fixture::new().await;
    let mut reply = slack.reply();
    send(&mut reply, "```sh\nls\n").await;
    let open = aged(saved(&reply).unwrap(), TimeDelta::minutes(9));
    let mut reply = slack.resume(Some(open));
    reply.push("```\n");
    reply.end().await.unwrap();
    assert!(reply.open_message().is_none());
    assert_eq!(slack.messages(), ["```sh\nls\n```"]);
}

/// Text in random pieces, while messages end and replicas take over at random.
#[tokio::test]
async fn replicas_write_the_text_as_if_they_were_one() {
    let slack = Fixture::new().await;
    for seed in 1..=100 {
        let mut random = Random::new(seed);
        let text = random.text();
        let thread = ThreadRef {
            channel: "D1".into(),
            ts: format!("1700000000.{seed:06}"),
        };
        let mut reply = slack.reply_in(&thread, None);
        let mut waiting = text.as_str();
        while !waiting.is_empty() {
            let piece: String = waiting.chars().take(1 + random.below(30)).collect();
            waiting = &waiting[piece.len()..];
            disturb(&slack, &mut random, &piece);
            send(&mut reply, &piece).await;
            assert_eq!(reply.unsent(), "", "seed {seed}");
            // After a posted message there is no record of the place.
            if let Some(mut open) = saved(&reply) {
                if random.below(4) == 0 {
                    open = aged(open, TimeDelta::minutes(9));
                }
                reply = slack.reply_in(&thread, Some(open));
            }
        }
        reply.end().await.unwrap();
        let messages = slack.fake.thread_text(&thread);
        assert_eq!(
            shown(&messages),
            shown(std::slice::from_ref(&text)),
            "seed {seed}: {text}\n{messages:#?}"
        );
    }
    assert!(slack.count(POST) > 10 && slack.count(START) > 100);
}

/// Let something go wrong with the next call, sometimes.
pub(super) fn disturb(slack: &Fixture, random: &mut Random, piece: &str) {
    let fail = |method, code| slack.fake.fail_next(method, FakeAnswer::Code(code));
    match random.below(20) {
        0 => slack.fake.expire_streams(),
        1 => fail(APPEND, "internal_error"),
        2 => fail(APPEND, "msg_too_long"),
        3 => fail(APPEND, "streaming_mode_mismatch"),
        4 => fail(START, "missing_scope"),
        5 => fail(STOP, "internal_error"),
        _ if piece.trim().is_empty() => fail(APPEND, "no_text"),
        _ => {}
    }
}
