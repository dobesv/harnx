//! Empty "this session started running" notices, one stream for every
//! listener. Only the newest notice per listener and session is kept: once a
//! newer one is stored, an older one is never delivered again, acked or not.

use crate::nats_session_log::transient_first_publish;
use crate::nats_session_metadata::validate_listener_name;
use crate::stream_request_timeouts::{creation_timed_out, creation_transient, RequestTimeouts};
use anyhow::{ensure as require, Context as _, Result};
use async_nats::jetstream::{
    self,
    consumer::{pull, AckPolicy, Consumer, DeliverPolicy},
    stream::{
        Config, ConsumerError, ConsumerErrorKind, DiscardPolicy, RetentionPolicy, StorageType,
    },
    ErrorCode,
};
use harnx_nats_common::recovery::{retry_until, RECOVERY_TIMEOUT};
use std::time::Duration;
use tokio::time::Instant;

pub const STREAM: &str = "HARNX_SESSION_NOTICES";
const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

const SUBJECT_PREFIX: &str = "harnx.session_notices.";
const ACK_WAIT: Duration = Duration::from_secs(30);

/// The subject of `listener`'s notices about the session `storage_key`.
fn subject(listener: &str, storage_key: &str) -> Result<String> {
    validate_listener_name(listener)?;
    // Anything but one plain token could match other sessions' subjects.
    require!(
        !storage_key.is_empty()
            && storage_key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "invalid session storage key '{storage_key}'"
    );
    Ok(format!("{SUBJECT_PREFIX}{listener}.{storage_key}"))
}

/// The storage key a notice's subject names.
pub fn storage_key_of(subject: &str) -> Option<&str> {
    let (_listener, storage_key) = subject.strip_prefix(SUBJECT_PREFIX)?.split_once('.')?;
    (!storage_key.is_empty() && !storage_key.contains('.')).then_some(storage_key)
}

/// Limits retention, not work-queue: a listener with no consumer yet must not
/// lose its notices.
fn config(replicas: usize) -> Config {
    Config {
        name: STREAM.into(),
        subjects: vec![format!("{SUBJECT_PREFIX}*.*")],
        retention: RetentionPolicy::Limits,
        discard: DiscardPolicy::Old,
        max_messages_per_subject: 1,
        max_age: MAX_AGE,
        storage: StorageType::File,
        num_replicas: replicas,
        ..Default::default()
    }
}

/// Open the notice stream, creating it with `replicas` copies when missing.
/// An existing stream keeps the replicas it has.
///
/// No handle is returned: it would carry the short timeout of the attempt that
/// opened the stream into everything made from it.
async fn ensure(js: &jetstream::Context, replicas: usize, deadline: Instant) -> Result<()> {
    let requested = config(replicas);
    let timeouts = RequestTimeouts::default();
    // A lookup racing the stream's creation can go unanswered.
    let stream = retry_until(
        deadline,
        || {
            let js = timeouts.context(js);
            let config = requested.clone();
            let timeouts = &timeouts;
            async move {
                let result = js.get_or_create_stream(config).await;
                timeouts.observe(result.as_ref().is_err_and(creation_timed_out));
                result
            }
        },
        creation_transient,
    )
    .await
    .with_context(|| format!("Failed to create or open stream '{STREAM}'"))?;
    validate(&stream.cached_info().config)
}

fn validate(found: &Config) -> Result<()> {
    let wanted = config(found.num_replicas);
    require!(
        found.subjects == wanted.subjects
            && found.retention == wanted.retention
            && found.discard == wanted.discard
            && found.max_messages_per_subject == wanted.max_messages_per_subject,
        "stream '{STREAM}' exists with an incompatible configuration: \
         subjects {:?}, retention {:?}, discard {:?}, max_messages_per_subject {}",
        found.subjects,
        found.retention,
        found.discard,
        found.max_messages_per_subject
    );
    Ok(())
}

/// Tell `listener` to look at the session `storage_key`. Workers do this when
/// they start running it. A listener does it for a session it wants to come
/// back to. This takes at most 15 seconds, retries included.
///
/// `replicas` is the cluster's configured count. It counts only for whoever
/// creates the stream.
pub async fn publish(
    js: &jetstream::Context,
    replicas: usize,
    listener: &str,
    storage_key: &str,
) -> Result<()> {
    let subject = subject(listener, storage_key)?;
    let deadline = Instant::now() + RECOVERY_TIMEOUT;
    ensure(js, replicas, deadline).await?;
    // Sending it twice is harmless, because the second replaces the first.
    retry_until(
        deadline,
        || async { js.publish(subject.clone(), Default::default()).await?.await },
        // The stream was just there, so "no stream" means that nobody answers
        // for it at the moment.
        transient_first_publish,
    )
    .await
    .with_context(|| format!("JetStream did not ack session notice '{subject}'"))?;
    Ok(())
}

/// The consumer every process serving `listener` pulls its notices from.
/// `replicas` and the time this takes are as for [`publish`].
///
/// Ack a notice only once its session was followed to
/// [`FollowItem::Idle`](crate::session_follower::FollowItem::Idle) or is known
/// to be gone. Until then it is delivered again 30 seconds after the last
/// delivery or progress ack, for up to 7 days. To stop earlier, save the
/// position, [`publish`] a fresh notice, then ack this one: a nak does nothing
/// once a newer notice has replaced it. "Following a session from another
/// process" in docs/development/sessions.md has the whole procedure.
pub async fn consumer(
    js: &jetstream::Context,
    replicas: usize,
    listener: &str,
) -> Result<Consumer<pull::Config>> {
    validate_listener_name(listener)?;
    let deadline = Instant::now() + RECOVERY_TIMEOUT;
    ensure(js, replicas, deadline).await?;
    // Creating an existing consumer again updates it and keeps its position.
    let config = pull::Config {
        durable_name: Some(listener.to_string()),
        filter_subject: format!("{SUBJECT_PREFIX}{listener}.*"),
        deliver_policy: DeliverPolicy::All,
        ack_policy: AckPolicy::Explicit,
        ack_wait: ACK_WAIT,
        max_deliver: -1,
        ..Default::default()
    };
    retry_until(
        deadline,
        || js.create_consumer_on_stream(config.clone(), STREAM),
        consumer_transient,
    )
    .await
    .with_context(|| format!("Failed to create session notice consumer '{listener}'"))
}

/// Whether creating a consumer on a stream that was just there may succeed
/// when repeated. "No such stream" then comes from a server that hasn't
/// learned of it yet.
fn consumer_transient(error: &ConsumerError) -> bool {
    match error.kind() {
        ConsumerErrorKind::TimedOut | ConsumerErrorKind::Request => true,
        ConsumerErrorKind::JetStream(error) => [
            ErrorCode::CLUSTER_NOT_AVAILABLE,
            ErrorCode::STREAM_OFFLINE,
            ErrorCode::STREAM_NOT_FOUND,
        ]
        .contains(&error.error_code()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nats_session_log::cohort_test_support::{
        broker, refuse_consumers, refusing_consumers_on, subscribe_registered,
    };
    use crate::nats_test_common::spawn_configured_nats_server;
    use futures_util::StreamExt;

    async fn fetch(consumer: &Consumer<pull::Config>, max: usize) -> Vec<jetstream::Message> {
        let mut batch = consumer
            .fetch()
            .max_messages(max)
            .expires(Duration::from_secs(1))
            .messages()
            .await
            .unwrap();
        let mut messages = Vec::new();
        while let Some(message) = batch.next().await {
            messages.push(message.unwrap());
        }
        messages
    }

    async fn notify(js: &jetstream::Context, listener: &str, storage_key: &str) {
        publish(js, 1, listener, storage_key).await.unwrap();
    }

    async fn listen(js: &jetstream::Context, listener: &str) -> Consumer<pull::Config> {
        consumer(js, 1, listener).await.unwrap()
    }

    #[test]
    fn a_subject_names_the_listener_and_session() {
        assert_eq!(
            subject("slack", "abc123").unwrap(),
            "harnx.session_notices.slack.abc123"
        );
        assert_eq!(
            storage_key_of("harnx.session_notices.slack.abc123"),
            Some("abc123")
        );
        assert_eq!(storage_key_of("harnx.session_notices.slack"), None);
        assert_eq!(storage_key_of("sessions.abc123.events"), None);
        assert!(subject("a.b", "abc123").is_err());
        for storage_key in ["", "a.b", "*", ">", "a b"] {
            assert!(subject("slack", storage_key).is_err(), "{storage_key:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn repeated_notices_collapse_into_one() {
        let Some((_server, js)) = broker().await else {
            return;
        };
        let consumer = listen(&js, "slack").await;
        for _ in 0..3 {
            notify(&js, "slack", "abc").await;
        }
        assert_eq!(fetch(&consumer, 10).await.len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_notice_sent_while_one_is_being_handled_is_delivered() {
        let Some((_server, js)) = broker().await else {
            return;
        };
        let mut consumer = listen(&js, "slack").await;
        notify(&js, "slack", "abc").await;
        let first = fetch(&consumer, 10).await;
        assert_eq!(first.len(), 1);
        notify(&js, "slack", "abc").await;
        let second = fetch(&consumer, 10).await;
        assert_eq!(second.len(), 1);
        for message in first.iter().chain(&second) {
            message.double_ack().await.unwrap();
        }
        assert_eq!(consumer.info().await.unwrap().num_ack_pending, 0);
        assert!(fetch(&consumer, 10).await.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn each_listener_gets_its_own_notice() {
        let Some((_server, js)) = broker().await else {
            return;
        };
        let one = listen(&js, "one").await;
        let two = listen(&js, "two").await;
        notify(&js, "one", "abc").await;
        notify(&js, "two", "abc").await;
        assert_eq!(fetch(&one, 10).await.len(), 1);
        assert_eq!(fetch(&two, 10).await.len(), 1);
    }

    /// The second handle is made while the first holds a notice, so this also
    /// shows that making it again leaves the consumer's position alone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_processes_share_a_listeners_notices() {
        let Some((_server, js)) = broker().await else {
            return;
        };
        let first = listen(&js, "slack").await;
        notify(&js, "slack", "abc").await;
        notify(&js, "slack", "def").await;
        let mut messages = fetch(&first, 1).await;
        let second = listen(&js, "slack").await;
        messages.extend(fetch(&second, 10).await);
        let keys: Vec<_> = messages
            .iter()
            .filter_map(|message| storage_key_of(&message.subject))
            .collect();
        assert_eq!(keys, ["abc", "def"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_notice_sent_before_the_consumer_exists_is_delivered() {
        let Some((_server, js)) = broker().await else {
            return;
        };
        notify(&js, "slack", "abc").await;
        let consumer = listen(&js, "slack").await;
        assert_eq!(fetch(&consumer, 10).await.len(), 1);
    }

    /// Opening the stream retries with short request timeouts, which must not
    /// stay on the consumer and its messages. `Debug` is the only way to see
    /// a context's timeout.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn notices_keep_the_callers_request_timeout() {
        let Some((_server, mut js)) = broker().await else {
            return;
        };
        js.set_timeout(Duration::from_secs(30));
        let consumer = listen(&js, "slack").await;
        notify(&js, "slack", "abc").await;
        let messages = fetch(&consumer, 1).await;
        let context = format!("{:?}", messages[0].context);
        assert!(context.contains(" timeout: Some(30s)"), "{context}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_incompatible_stream_is_refused() {
        let Some((_server, js)) = broker().await else {
            return;
        };
        js.create_stream(jetstream::stream::Config {
            name: STREAM.into(),
            subjects: vec!["harnx.session_notices.*.*".into()],
            max_messages_per_subject: 5,
            ..Default::default()
        })
        .await
        .unwrap();
        let started = Instant::now();
        let error = publish(&js, 1, "slack", "abc").await.unwrap_err();
        assert!(started.elapsed() < RECOVERY_TIMEOUT / 2, "it was retried");
        let error = format!("{error:#}");
        assert!(error.contains(STREAM), "{error}");
        assert!(error.contains("incompatible"), "{error}");
    }

    /// Where [`publish_while_nobody_answers`] diverts requests.
    const DIVERTED: &str = "harnx.test.diverted";

    /// Send a notice through a broker that diverts `subject` to a subject with
    /// no responder, as during a leader election, until one turns up half a
    /// second later and gives `answer` to every request.
    async fn publish_while_nobody_answers(subject: &str, answer: &'static str) -> Result<()> {
        let config = format!("mappings: {{ \"{subject}\": \"{DIVERTED}\" }}\n");
        let Some(server) = spawn_configured_nats_server(&config).await.unwrap() else {
            return Ok(());
        };
        let client = async_nats::connect(server.url()).await.unwrap();
        let js = jetstream::new(client.clone());
        let responder = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let mut requests = subscribe_registered(&client, DIVERTED).await;
            while let Some(request) = requests.next().await {
                let reply = request.reply.expect("a request wants an answer");
                client.publish(reply, answer.into()).await.unwrap();
            }
        };
        tokio::select! {
            published = publish(&js, 1, "slack", "abc") => published,
            () = responder => unreachable!("the subscription stays open"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_publish_nobody_answers_is_tried_again() {
        let subject = subject("slack", "abc").unwrap();
        let ack = r#"{"stream":"HARNX_SESSION_NOTICES","seq":1}"#;
        publish_while_nobody_answers(&subject, ack).await.unwrap();
    }

    /// The answer in the end is that there is no stream, so it is created.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stream_lookup_nobody_answers_is_tried_again() {
        let missing = r#"{"type":"io.nats.jetstream.api.v1.stream_info_response","error":{"code":404,"err_code":10059,"description":"stream not found"}}"#;
        publish_while_nobody_answers(&format!("$JS.API.STREAM.INFO.{STREAM}"), missing)
            .await
            .unwrap();
    }

    /// It would refuse a session's second notice, where the newer one has to
    /// replace the older.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stream_that_refuses_newer_notices_is_refused() {
        let Some((_server, js)) = broker().await else {
            return;
        };
        js.create_stream(Config {
            discard: DiscardPolicy::New,
            discard_new_per_subject: true,
            ..config(1)
        })
        .await
        .unwrap();
        let error = publish(&js, 1, "slack", "abc").await.unwrap_err();
        assert!(format!("{error:#}").contains("incompatible"), "{error:#}");
    }

    /// Nobody answers for half a second. The answer after that is final.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_consumer_creation_nobody_answers_is_tried_again() {
        let config = refusing_consumers_on(STREAM);
        let Some(server) = spawn_configured_nats_server(&config).await.unwrap() else {
            return;
        };
        let client = async_nats::connect(server.url()).await.unwrap();
        let js = jetstream::new(client.clone());
        let refuse_later = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            refuse_consumers(&client).await
        };
        let (created, refused) = tokio::join!(consumer(&js, 1, "slack"), refuse_later);
        let error = format!("{:#}", created.unwrap_err());
        assert!(error.contains("maximum consumers"), "{error}");
        assert_eq!(refused.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
