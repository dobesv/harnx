// SPDX-License-Identifier: MIT OR Apache-2.0

//! Sessions that hand their work off to another one.

use super::{
    super::{
        inbox::support::until,
        prompt::support::{first, reply, thread},
    },
    model::Answer,
    sessions::{summarizer, COMPACTING},
    support::{another_thread, answered, quoted, World},
};
use crate::fake_slack::{permalink, FakeAnswer};
use futures_util::TryStreamExt;
use harnx_core::{
    message::{MessageContent, MessageRole},
    runtime_note::is_reserved_message_id,
    session::SessionLogEntry,
    session_identity::session_key,
};
use harnx_runtime::nats_session_metadata::SESSION_METADATA_BUCKET;
use harnx_slack_gateway::{
    inbox::DmEvent,
    prompt::LISTENER,
    records::{ThreadRecord, BUCKET},
    render::CopyFilter,
    slack::ThreadRef,
};
use serde_json::json;

/// `helper` can hand a session off to `coder`.
pub const HANDING_OFF: &str = "use_tools: coder_session_handoff\n";

pub fn hand_off(session_id: &str) -> Answer {
    let arguments = json!({ "prompt": "take over", "session_id": session_id });
    Answer::whole("Let me pass this on.").with_call("coder_session_handoff", arguments)
}

const LINK: &str =
    "[Open the session](https://harnx.example/agents/coder%40shared/sessions/next-session)";

/// What a thread shows of the turn that hands its session off to `next-session`, which `shown_in`
/// follows.
fn handed_off(prompt: &str, shown_in: Option<&ThreadRef>) -> String {
    answered(prompt, &passed_on(shown_in))
}

/// The same without the prompt.
fn passed_on(shown_in: Option<&ThreadRef>) -> String {
    let link = shown_in.map(|thread| format!(" [Open the thread]({})", permalink(thread)));
    let link = link.unwrap_or_default();
    format!("Let me pass this on.\n\n_Handed off to coder._{link} {LINK}")
}

/// The first message of a thread for `next-session`.
fn root() -> String {
    format!("_Handed off from helper to coder._ {LINK}")
}

/// How such a thread shows the hand-off's prompt and the answer to it.
fn taken_over(answer: &str) -> String {
    format!("> *From helper:* take over\n\n{answer}")
}

fn next_session() -> ThreadRecord {
    ThreadRecord {
        agent: "coder".into(),
        session_id: "next-session".into(),
        storage_key: session_key(Some("coder"), "next-session"),
        user: "U1".into(),
        team: "T1".into(),
        session_created: true,
        ..Default::default()
    }
}

impl World {
    /// Wait until the app has started a thread.
    async fn new_thread(&self) -> ThreadRef {
        until("there is a new thread", async || {
            !self.slack.own_threads().is_empty()
        })
        .await;
        self.slack.own_threads().remove(0)
    }

    /// Wait until `next-session` has answered as many hand-offs.
    async fn wait_for_handoffs(&self, count: usize) {
        self.wait_for_turn(&next_session(), count).await;
    }

    /// The last status that was set for the thread.
    fn status_of(&self, thread: &ThreadRef) -> String {
        let calls = self.slack.calls("agents.sessions.setStatus");
        let mut calls = calls.iter().rev();
        let last = calls.find(|call| call["thread_ts"] == thread.ts).unwrap();
        last["status"].as_str().unwrap().to_owned()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handoff_opens_a_thread_for_the_new_session() {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    let _replica = world.replica().await;
    world.model.plan(hand_off("next-session"));
    world.model.plan(Answer::whole("I have it."));
    world.pass_on(&first("go")).await;
    let old = world.gateway.session().await;
    let new = world.new_thread().await;
    let shown = taken_over("I have it.");
    world.wait_for_text_of(&new, &[&root(), &shown]).await;
    let note = passed_on(Some(&new));
    world.wait_for_answers(&[&note]).await;
    world.wait_until_done().await;
    assert_eq!(world.gateway.session().await, old);
    let expected = ThreadRecord {
        first_message: new.ts.clone(),
        ..next_session()
    };
    let recorded = world.records.thread(&new).await.unwrap();
    assert_eq!(recorded, Some(expected));
    for thread in [&thread(), &new] {
        assert_eq!(world.status_of(thread), "active");
    }

    // Each thread goes on with its own session.
    let in_new = DmEvent {
        thread: new.clone(),
        ts: "1800000060.000100".into(),
        ..reply("harnx/helper: is this a prefix?")
    };
    world.model.plan(Answer::whole("No."));
    world.pass_on(&in_new).await;
    world
        .wait_for_text_of(&new, &[&root(), &shown, "No."])
        .await;
    world.model.plan(Answer::whole("Still here."));
    world.pass_on(&reply("and you?")).await;
    world.wait_for_answers(&[&note, "Still here."]).await;
    world.wait_until_done().await;
    let asked = |session: ThreadRecord| {
        let world = &world;
        async move {
            let prompts = world.prompts(&session.storage_key).await.into_iter();
            // harnx adds notes about the time that the turn has.
            let prompts = prompts.filter(|(id, _)| !is_reserved_message_id(id));
            prompts.map(|(_, text)| text).collect::<Vec<_>>()
        }
    };
    assert_eq!(asked(old).await, ["go", "and you?"]);
    let expected = ["take over", "harnx/helper: is this a prefix?"];
    assert_eq!(asked(next_session()).await, expected);
    world
        .wait_for_text_of(&new, &[&root(), &shown, "No."])
        .await;
    for thread in [&thread(), &new] {
        assert_eq!(world.status_of(thread), "active");
    }
    assert_eq!(world.slack.own_threads(), [new]);
    assert_eq!(world.slack.overlapping_writes(), []);
}

/// The replica that took the message died after it had stored the prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_handled_again_after_a_handoff_changes_nothing() {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    let _replica = world.replica().await;
    world.model.plan(hand_off("next-session"));
    world.pass_on(&first("go")).await;
    let new = world.new_thread().await;
    let shown = taken_over("Done.");
    world.wait_for_text_of(&new, &[&root(), &shown]).await;
    let note = passed_on(Some(&new));
    world.wait_for_answers(&[&note]).await;
    world.wait_until_done().await;

    world.pass_on(&first("go")).await;
    world.wait_until_done().await;
    assert_eq!(world.answers(), [note]);
    assert_eq!(world.slack.thread_text(&new), [root(), shown]);
    assert_eq!(world.slack.own_threads(), [new]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_harnx_names_gets_a_thread() {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    let arguments = json!({ "prompt": "take over" });
    let unnamed = Answer::whole("Go on.").with_call("coder_session_handoff", arguments);
    world.model.plan(unnamed);
    world.model.plan(Answer::whole("I have it."));
    world.prompt(&session, "go").await;
    let new = world.new_thread().await;
    until("the new session answers", async || {
        let texts = world.slack.thread_text(&new);
        texts.last() == Some(&taken_over("I have it."))
    })
    .await;
    let recorded = world.records.thread(&new).await.unwrap().unwrap();
    assert_eq!(recorded.agent, "coder");
    assert!(!recorded.session_id.is_empty());
}

/// harnx ties a prompt that joins a turn to the prompt that began it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_that_joins_the_handoffs_turn_is_not_taken_for_it() {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world.model.plan(hand_off("next-session"));
    world.model.plan(Answer::live(&["I have it."]));
    world.prompt(&session, "go").await;
    until("the new session's turn runs", async || {
        world.model.calls() == 2
    })
    .await;
    world.prompt(&next_session(), "be quick").await;
    world.model.go_on(2);
    world.wait_for_handoffs(1).await;
    world.wait_for_turn(&session, 1).await;
    // An imported prompt can have an ID that no key in NATS may contain.
    let imported = SessionLogEntry::Message {
        id: Some("an ID: with spaces".into()),
        role: MessageRole::User,
        content: MessageContent::Text("from a file".into()),
        timestamp: None,
        fence_token: None,
    };
    let log = world.log(&next_session().storage_key);
    log.append_event_async(&imported).await.unwrap();

    let _replica = world.replica().await;
    world.notify(&session.storage_key).await;
    let new = world.new_thread().await;
    world.wait_until_done().await;
    let shown = world.slack.thread_text(&new).join("\n");
    let quotes: Vec<_> = shown.lines().filter(|line| line.starts_with('>')).collect();
    let first = "> *From helper:* take over";
    assert_eq!(quotes, [first, &quoted("be quick"), &quoted("from a file")]);
}

/// The second hand-off comes in the turn that the first one began.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_handoff_of_a_chain_opens_a_thread() {
    let handing_on = "use_tools: helper_session_handoff\n";
    let Some(world) = World::with_agents(HANDING_OFF, handing_on).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    let arguments = json!({ "prompt": "finish it", "session_id": "last-session" });
    let hand_on = Answer::whole("Not mine.").with_call("helper_session_handoff", arguments);
    world.model.plan(hand_off("next-session"));
    world.model.plan(hand_on);
    world.model.plan(Answer::whole("It is finished."));
    world.prompt(&session, "go").await;

    until("there are two new threads", async || {
        world.slack.own_threads().len() == 2
    })
    .await;
    let [next, last] = world.slack.own_threads().try_into().unwrap();
    let link =
        "[Open the session](https://harnx.example/agents/helper%40shared/sessions/last-session)";
    let to_last = format!("[Open the thread]({}) {link}", permalink(&last));
    let in_next = taken_over(&format!("Not mine.\n\n_Handed off to helper._ {to_last}"));
    let in_last = "> *From coder:* finish it\n\nIt is finished.";
    let root_of_last = format!("_Handed off from coder to helper._ {link}");
    world
        .wait_for_answers(&[&handed_off("go", Some(&next))])
        .await;
    world.wait_for_text_of(&next, &[&root(), &in_next]).await;
    world
        .wait_for_text_of(&last, &[&root_of_last, in_last])
        .await;
    world.wait_until_done().await;
    assert_eq!(world.slack.own_threads(), [next.clone(), last.clone()]);
    for (thread, agent) in [(&next, "coder"), (&last, "helper")] {
        let recorded = world.records.thread(thread).await.unwrap().unwrap();
        assert_eq!(recorded.agent, agent);
        assert_eq!(world.status_of(thread), "active");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_session_is_shown_from_the_handoff_on() {
    let _summarizer = summarizer().await;
    let Some(world) = World::with_agents(HANDING_OFF, COMPACTING).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let next = next_session();
    for turn in 1..=2 {
        world.prompt(&next, "an old question").await;
        world.wait_for_turn(&next, turn).await;
    }
    let _replica = world.replica().await;
    world.model.plan(hand_off("next-session"));
    world.model.plan(Answer::whole("I have it."));
    world.prompt(&session, "go").await;
    let new = world.new_thread().await;
    let shown = format!("{}{}", root(), taken_over("I have it."));
    let shows = async |expected: &str| {
        until("the new thread shows the session", async || {
            world.slack.thread_text(&new).concat() == expected
        })
        .await;
    };
    shows(&shown).await;
    // Or the next prompt would join the message.
    world.wait_for_turn(&next, 3).await;

    // A compaction writes what came before to the log again.
    let mut expected = shown;
    for turn in 4..=5 {
        world.prompt(&next, "more").await;
        world.wait_for_turn(&next, turn).await;
        expected += &answered("more", "Done.");
    }
    shows(&expected).await;
    world.wait_until_done().await;
    assert_eq!(world.slack.thread_text(&new).concat(), expected);
    let entries = world.log(&next.storage_key).load_events_async().await;
    let entries = entries.unwrap();
    let mut copies = CopyFilter::default();
    let is_copied: Vec<_> = entries
        .iter()
        .map(|(_, entry)| copies.is_copy(entry))
        .collect();
    let is_handoff = |entry: &SessionLogEntry| {
        let SessionLogEntry::Message { content, .. } = entry else {
            return false;
        };
        content.to_text() == "take over"
    };
    let start = entries.iter().position(|(_, entry)| is_handoff(entry));
    assert!(is_copied[start.unwrap()..].contains(&true));
}

/// The entries before the hand-off fill more than one page of the log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handoff_after_a_lot_of_data_is_found() {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let next = next_session();
    world.prompt(&next, "an old question").await;
    world.wait_for_turn(&next, 1).await;
    let log = world.log(&next.storage_key);
    for number in 0..10 {
        let urls = [(format!("url-{number}"), "x".repeat(900_000))].into();
        let entry = SessionLogEntry::DataUrls { urls };
        log.append_event_async(&entry).await.unwrap();
    }
    let _replica = world.replica().await;
    world.model.plan(hand_off("next-session"));
    world.model.plan(Answer::whole("I have it."));
    world.prompt(&session, "go").await;
    let new = world.new_thread().await;
    let shown = taken_over("I have it.");
    world.wait_for_text_of(&new, &[&root(), &shown]).await;
}

/// Another session hands off to the same one before the gateway gets to the first hand-off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_starts_with_the_handoff_of_its_own_session() {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let another = ThreadRecord {
        session_id: "session-2".into(),
        storage_key: session_key(Some("helper"), "session-2"),
        ..session.clone()
    };
    for (number, source) in [&session, &another].into_iter().enumerate() {
        world.model.plan(hand_off("next-session"));
        world.prompt(source, "go").await;
        world.wait_for_handoffs(number + 1).await;
    }
    let _replica = world.replica().await;
    world.notify(&session.storage_key).await;
    let new = world.new_thread().await;
    let second = answered("take over", "Done.");
    let shown = [root(), taken_over("Done."), second];
    let shown = shown.each_ref().map(String::as_str);
    world.wait_for_text_of(&new, &shown).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_with_a_thread_in_the_channel_keeps_it() {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let known = another_thread(1);
    world
        .session_for(known.clone(), "coder", "next-session")
        .await;
    let _replica = world.replica().await;
    let mut notes = Vec::new();
    let mut shown = Vec::new();
    for prompt in ["go", "again"] {
        world.model.plan(hand_off("next-session"));
        world.model.plan(Answer::whole("I have it."));
        world.prompt(&session, prompt).await;
        notes.push(handed_off(prompt, Some(&known)));
        shown.push(answered("take over", "I have it."));
        let [notes, shown] =
            [&notes, &shown].map(|texts| texts.iter().map(String::as_str).collect::<Vec<_>>());
        world.wait_for_answers(&notes).await;
        world.wait_for_text_of(&known, &shown).await;
        world.wait_until_done().await;
    }
    assert_eq!(world.slack.own_threads(), []);
}

/// Someone else may not be able to open that thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_in_another_channel_does_not_count() {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let elsewhere = ThreadRef {
        channel: "D2".into(),
        ..another_thread(1)
    };
    world.session_for(elsewhere, "coder", "next-session").await;
    let _replica = world.replica().await;
    world.model.plan(hand_off("next-session"));
    world.prompt(&session, "go").await;
    let new = world.new_thread().await;
    assert_eq!(new.channel, "D1");
    world
        .wait_for_text_of(&new, &[&root(), &taken_over("Done.")])
        .await;
    world
        .wait_for_answers(&[&handed_off("go", Some(&new))])
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handoff_back_uses_the_first_thread() {
    let handing_back = "use_tools: helper_session_handoff\n";
    let Some(world) = World::with_agents(HANDING_OFF, handing_back).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world.model.plan(hand_off("next-session"));
    world.prompt(&session, "go").await;
    let new = world.new_thread().await;
    let there = taken_over("Done.");
    world.wait_for_text_of(&new, &[&root(), &there]).await;
    let here = handed_off("go", Some(&new));
    world.wait_for_answers(&[&here]).await;
    world.wait_until_done().await;

    let arguments = json!({ "prompt": "your turn", "session_id": "session-1" });
    let back = Answer::whole("I am done.").with_call("helper_session_handoff", arguments);
    world.model.plan(back);
    world.model.plan(Answer::whole("Thanks."));
    world.prompt(&next_session(), "give it back").await;
    let answer = answered("your turn", "Thanks.");
    world.wait_for_answers(&[&here, &answer]).await;
    let note = format!(
        "I am done.\n\n_Handed off to helper._ [Open the thread]({}) \
         [Open the session](https://harnx.example/agents/helper%40shared/sessions/session-1)",
        permalink(&thread())
    );
    let note = answered("give it back", &note);
    world
        .wait_for_text_of(&new, &[&root(), &there, &note])
        .await;
    world.wait_until_done().await;
    assert_eq!(world.slack.own_threads(), [new]);
}

/// Nobody knows of the thread that the message began, so there is another one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_after_the_first_message_leaves_no_answer_out() {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let replica = world.replica().await;
    world.slack.fail_next("chat.postMessage", FakeAnswer::Lost);
    world.model.plan(hand_off("next-session"));
    world.prompt(&session, "go").await;
    world.new_thread().await;
    replica.kill();

    let _next = world.replica().await;
    world.notify(&session.storage_key).await;
    until("there is another thread", async || {
        world.slack.own_threads().len() == 2
    })
    .await;
    let [lost, new] = world.slack.own_threads().try_into().unwrap();
    world
        .wait_for_text_of(&new, &[&root(), &taken_over("Done.")])
        .await;
    world
        .wait_for_answers(&[&handed_off("go", Some(&new))])
        .await;
    world.wait_until_done().await;
    assert_eq!(world.slack.thread_text(&lost), [root()]);
    assert_eq!(world.slack.own_threads().len(), 2);
}

/// The sync record is there, but nobody has told the new session about the gateway.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_after_the_sync_record_opens_no_other_thread() {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let replica = world.replica().await;
    world.slack.fail_next("chat.getPermalink", FakeAnswer::Hang);
    world.model.plan(hand_off("next-session"));
    world.prompt(&session, "go").await;
    let new = world.new_thread().await;
    let shown = taken_over("Done.");
    world.wait_for_text_of(&new, &[&root(), &shown]).await;
    let next = next_session();
    // Or the next replica repeats the last piece.
    until("the end of the answer is saved", async || {
        let threads = world.records.sync_threads(&next.storage_key).await;
        threads.unwrap().records[0].message.is_none()
    })
    .await;
    assert_eq!(world.slack.calls("chat.getPermalink").len(), 1);
    replica.kill();
    let metadata = &world.harnx.metadata;
    let removing = metadata.remove_session_listener(&next.storage_key, LISTENER);
    removing.await.unwrap();

    let _next = world.replica().await;
    world.notify(&session.storage_key).await;
    let note = handed_off("go", Some(&new));
    world.wait_for_answers(&[&note]).await;
    world.prompt(&next, "more").await;
    let more = answered("more", "Done.");
    world
        .wait_for_text_of(&new, &[&root(), &shown, &more])
        .await;
    world.wait_until_done().await;
    assert_eq!(world.answers(), [note]);
    assert!(world.listens(&next).await);
    assert_eq!(world.slack.thread_text(&new), [root(), shown, more]);
    assert_eq!(world.slack.own_threads(), [new]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handoff_is_shown_once_when_the_replica_dies_after_it() {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let known = another_thread(1);
    world
        .session_for(known.clone(), "coder", "next-session")
        .await;
    let replica = world.replica().await;
    world.slack.fail_next("chat.stopStream", FakeAnswer::Hang);
    world.model.plan(hand_off("next-session"));
    // Nothing else ends a message until the hand-off is shown.
    world.model.plan(Answer::live(&["I have it."]));
    world.prompt(&session, "go").await;
    let next = next_session().storage_key;
    let is_at_the_end = async || {
        let records = world.records.sync_threads(&next).await.unwrap().records;
        let is_quoted = records[0].message.is_some();
        is_quoted && world.slack.calls("chat.stopStream").len() == 1
    };
    until("the message is finished", is_at_the_end).await;
    replica.kill();

    let _next = world.replica().await;
    world.notify(&session.storage_key).await;
    world.model.go_on(2);
    world
        .wait_for_text_of(&known, &[&answered("take over", "I have it.")])
        .await;
    world.wait_until_done().await;
    assert_eq!(world.answers(), [handed_off("go", Some(&known))]);
    assert_eq!(world.slack.own_threads(), []);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_that_slack_gives_no_link_to_is_opened_anyway() {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    let refused = FakeAnswer::Code("message_not_found");
    world.slack.fail_next("chat.getPermalink", refused);
    world.model.plan(hand_off("next-session"));
    world.prompt(&session, "go").await;
    let new = world.new_thread().await;
    world
        .wait_for_text_of(&new, &[&root(), &taken_over("Done.")])
        .await;
    world.wait_for_answers(&[&handed_off("go", None)]).await;
    world.wait_until_done().await;
    assert_eq!(world.slack.calls("chat.getPermalink").len(), 1);
}

/// It belongs to someone else, and only an admin may use that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_the_person_may_not_use_gets_no_thread() {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    world.open_session_of("U2", "coder", "next-session").await;
    let session = world.followed_session("helper", "session-1").await;
    let _replica = world.replica().await;
    world.model.plan(hand_off("next-session"));
    world.prompt(&session, "go").await;
    world.wait_for_handoffs(1).await;
    let shown = handed_off("go", None);
    world.wait_for_answers(&[&shown]).await;
    world.wait_until_done().await;
    assert_eq!(world.answers(), [shown]);
    assert_eq!(world.slack.own_threads(), []);
    assert!(!world.listens(&next_session()).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_session_gets_no_thread() {
    only_a_note_after(async |world, next| world.delete_session(next).await).await;
}

/// Nothing in it is from the hand-off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_was_created_again_gets_no_thread() {
    only_a_note_after(async |world, next| {
        world.delete_session(next).await;
        world.open_session(&next.agent, &next.session_id).await;
    })
    .await;
}

/// A newer version of harnx may have written it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_that_cannot_be_read_gets_no_thread() {
    only_a_note_after(async |world, next| world.add_unreadable_entry(next).await).await;
}

/// The same for the record that says which hand-off a prompt comes from.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_whose_admission_cannot_be_read_gets_no_thread() {
    only_a_note_after(async |world, next| world.break_admissions(next).await).await;
}

/// A newer replica may have opened a thread already.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_with_an_unreadable_sync_record_gets_no_thread() {
    only_a_note_after(async |world, next| {
        let bucket = world.harnx.js.get_key_value(BUCKET).await.unwrap();
        let key = format!("sync.{}.D1.1700000500-000001", next.storage_key);
        bucket.put(key, "{\"agent\": 7}".into()).await.unwrap();
    })
    .await;
}

/// Hand a thread's session off to a new one, and then do something to that.
async fn only_a_note_after(change: impl AsyncFnOnce(&World, &ThreadRecord)) {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    world.model.plan(hand_off("next-session"));
    world.prompt(&session, "go").await;
    world.wait_for_handoffs(1).await;
    change(&world, &next_session()).await;
    world.wait_for_turn(&session, 1).await;
    world.prompt(&session, "still there?").await;
    world.wait_for_turn(&session, 2).await;

    let _replica = world.replica().await;
    world.notify(&session.storage_key).await;
    let shown = [handed_off("go", None), answered("still there?", "Done.")];
    world.wait_for_answers(&[&shown[0], &shown[1]]).await;
    world.wait_until_done().await;
    assert_eq!(world.answers(), shown);
    assert_eq!(world.slack.own_threads(), []);
    assert_eq!(world.gateway.session().await, session);
}

/// The gateway's own cluster has a session of that name too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_on_another_cluster_gets_no_thread() {
    let Some(world) = World::with_helper(HANDING_OFF).await else {
        return;
    };
    let session = world.followed_session("helper", "session-1").await;
    let known = another_thread(1);
    world.session_for(known, "coder", "next-session").await;
    world.prompt(&session, "go").await;
    world.wait_for_turn(&session, 1).await;
    let elsewhere = SessionLogEntry::HandoffCommitted {
        target_agent: "coder@other".into(),
        target_session_id: "next-session".into(),
        handoff_tool_call_id: Some("call-coder_session_handoff".into()),
    };
    let log = world.log(&session.storage_key);
    log.append_event_async(&elsewhere).await.unwrap();

    let _replica = world.replica().await;
    world.notify(&session.storage_key).await;
    let note = "_Handed off to coder@other._ \
        [Open the session](https://harnx.example/agents/coder%40other/sessions/next-session)";
    world
        .wait_for_answers(&[&answered("go", "Done."), note])
        .await;
    world.wait_until_done().await;
    assert_eq!(world.slack.own_threads(), []);
}

impl World {
    async fn break_admissions(&self, session: &ThreadRecord) {
        let bucket = self.harnx.js.get_key_value(SESSION_METADATA_BUCKET).await;
        let bucket = bucket.unwrap();
        let keys: Vec<String> = bucket.keys().await.unwrap().try_collect().await.unwrap();
        let prefix = format!("sessions/{}/admissions/", session.storage_key);
        let ours: Vec<_> = keys.iter().filter(|key| key.starts_with(&prefix)).collect();
        assert_eq!(ours.len(), 1);
        bucket.put(ours[0], "{}".into()).await.unwrap();
    }
}
