//! A worker tells each of a session's listeners when it starts a run, and a
//! notice that cannot be sent never gets in the run's way.

use crate::{common::NatsServerHandle, worker};
use anyhow::{Context, Result};
use async_nats::jetstream::{
    self,
    consumer::{pull, Consumer},
    context::GetStreamErrorKind,
    ErrorCode,
};
use futures_util::StreamExt;
use harnx_core::{
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_runtime::{
    nats_session_metadata::{
        SessionInitializer, SessionMetadata, SessionMetadataStore, SESSION_LISTENERS_NAMESPACE,
    },
    session_follower::{FollowItem, SessionFollower, SessionPosition},
    session_notices,
    utils::create_abort_signal,
    NatsSession, NatsSessionConfig, SessionActivationRoute,
};
use serde_json::json;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio_util::task::AbortOnDropHandle;
use worker::{EnvGuard, CI_SAFE_TIMEOUT};

const SESSION_ID: &str = "listened-session";
const LISTENER: &str = "test";

struct Fixture {
    _server: NatsServerHandle,
    _root: tempfile::TempDir,
    _guards: Vec<EnvGuard>,
    _daemon: AbortOnDropHandle<Result<()>>,
    client: async_nats::Client,
    js: jetstream::Context,
    calls: Arc<AtomicUsize>,
}

impl Fixture {
    async fn new() -> Result<Option<Self>> {
        let Some(server) = worker::require_nats_server().await? else {
            return Ok(None);
        };
        let root = tempfile::tempdir()?;
        let guards = vec![
            EnvGuard::set(
                "HARNX_CONFIG_DIR",
                root.path().to_str().context("config path")?,
            ),
            EnvGuard::set("HARNX_NATS_SERVER", "local"),
            EnvGuard::set("HARNX_NATS_URL", server.url()),
            EnvGuard::set("HARNX_NATS_TOKEN", ""),
        ];
        let config = worker::local_nats_runtime_config(server.url());
        let client = async_nats::connect(server.url()).await?;
        let js = jetstream::new(client.clone());
        let calls = Arc::new(AtomicUsize::new(0));
        let daemon = worker::spawn_worker_daemon_with_call_fn(
            config,
            "worker-session-listeners",
            worker::counting_stub_call_fn(calls.clone()),
        )
        .await?;
        Ok(Some(Self {
            _server: server,
            _root: root,
            _guards: guards,
            _daemon: AbortOnDropHandle::new(daemon),
            client,
            js,
            calls,
        }))
    }

    fn initializer() -> SessionInitializer {
        SessionInitializer::inline(
            "inline instructions",
            Default::default(),
            Default::default(),
        )
    }

    async fn create(&self, metadata: SessionMetadata) -> Result<()> {
        let store = SessionMetadataStore::ensure(&self.js, 1).await?;
        store
            .create(&metadata)
            .await?
            .context("the session is new")?;
        Ok(())
    }

    async fn create_listened(&self) -> Result<()> {
        let init = Self::initializer().with_listener(LISTENER)?;
        self.create(SessionMetadata::new(SESSION_ID, init)).await
    }

    /// Send a prompt the way a frontend does, returning the session's key.
    async fn prompt(&self, text: &str) -> Result<String> {
        let session = NatsSession::new(
            NatsSessionConfig {
                cluster: "local".to_string(),
                initializer: Self::initializer(),
                session_id: Some(SESSION_ID.to_string()),
                activation_route: SessionActivationRoute::ClusterShared,
            },
            self.client.clone(),
            self.js.clone(),
            create_abort_signal(),
        )
        .await?
        .with_external_admission();
        session.enqueue_text(text).await?.into_activation_result()?;
        Ok(session.storage_key().to_string())
    }

    /// Wait for the model to have run `calls` times and the worker to have let
    /// go of the session.
    async fn wait_for_run(&self, calls: usize) -> Result<()> {
        worker::wait_until(CI_SAFE_TIMEOUT, || {
            self.calls.load(Ordering::SeqCst) == calls
        })
        .await?;
        worker::wait_for_worker_session_cleanup(&self.js, SESSION_ID).await
    }

    async fn listen(&self) -> Result<Consumer<pull::Config>> {
        session_notices::consumer(&self.js, 1, LISTENER).await
    }
}

/// Take the next notice and return the session key it names.
async fn next_notice(consumer: &Consumer<pull::Config>) -> Result<String> {
    let mut messages = consumer.messages().await?;
    let message = tokio::time::timeout(CI_SAFE_TIMEOUT, messages.next())
        .await
        .context("no session notice arrived")?
        .context("notice subscription closed")??;
    message
        .double_ack()
        .await
        .map_err(|error| anyhow::anyhow!(error))?;
    let key = session_notices::storage_key_of(&message.subject).context("notice subject")?;
    Ok(key.to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_notifies_the_sessions_listener() -> Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let consumer = f.listen().await?;
    let other = session_notices::consumer(&f.js, 1, "other").await?;
    let init = Fixture::initializer()
        .with_listener(LISTENER)?
        .with_listener("other")?;
    f.create(SessionMetadata::new(SESSION_ID, init)).await?;
    let key = f.prompt("hi").await?;
    assert_eq!(next_notice(&consumer).await?, key);
    assert_eq!(next_notice(&other).await?, key);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_to_an_idle_session_notifies_again() -> Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let consumer = f.listen().await?;
    f.create_listened().await?;
    let key = f.prompt("hi").await?;
    assert_eq!(next_notice(&consumer).await?, key);
    f.wait_for_run(1).await?;
    f.prompt("again").await?;
    assert_eq!(next_notice(&consumer).await?, key);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_without_listeners_sends_nothing() -> Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    f.create(SessionMetadata::new(SESSION_ID, Fixture::initializer()))
        .await?;
    f.prompt("hi").await?;
    f.wait_for_run(1).await?;
    let error =
        f.js.get_stream(session_notices::STREAM)
            .await
            .err()
            .context("nothing creates the notice stream")?;
    assert!(
        matches!(
            error.kind(),
            GetStreamErrorKind::JetStream(error) if error.error_code() == ErrorCode::STREAM_NOT_FOUND
        ),
        "{error:#}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broken_notice_stream_does_not_stop_the_run() -> Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    f.js.create_stream(jetstream::stream::Config {
        name: session_notices::STREAM.into(),
        subjects: vec!["harnx.session_notices.*.*".into()],
        max_messages_per_subject: 5,
        ..Default::default()
    })
    .await?;
    f.create_listened().await?;
    f.prompt("hi").await?;
    f.wait_for_run(1).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_listener_list_does_not_stop_the_run() -> Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let mut metadata = SessionMetadata::new(SESSION_ID, Fixture::initializer());
    metadata.extensions.insert(
        SESSION_LISTENERS_NAMESPACE.to_string(),
        json!({"version": 2, "names": [LISTENER]}),
    );
    f.create(metadata).await?;
    f.prompt("hi").await?;
    f.wait_for_run(1).await
}

/// The role and text of an entry that is a message of plain text.
fn message_of(entry: &SessionLogEntry) -> Option<(MessageRole, &str)> {
    match entry {
        SessionLogEntry::Message {
            role,
            content: MessageContent::Text(text),
            ..
        } => Some((*role, text)),
        _ => None,
    }
}

/// Follow the session `key` from `from` until it is idle. Returns its entries
/// with their numbers, and the position after them.
async fn follow_until_idle(
    f: &Fixture,
    key: &str,
    from: SessionPosition,
) -> Result<(Vec<(u64, SessionLogEntry)>, SessionPosition)> {
    let mut follower = SessionFollower::open(f.js.clone(), key, from).await?;
    let mut entries = Vec::new();
    tokio::time::timeout(CI_SAFE_TIMEOUT, async {
        loop {
            match follower.next().await? {
                FollowItem::Entry { number, entry } => entries.push((number, *entry)),
                FollowItem::Live(_) => {}
                FollowItem::Idle => return anyhow::Ok(()),
            }
        }
    })
    .await
    .context("the session never went idle")??;
    Ok((entries, follower.position()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_notice_leads_to_the_whole_reply() -> Result<()> {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let consumer = f.listen().await?;
    f.create_listened().await?;
    f.prompt("hi").await?;
    let key = next_notice(&consumer).await?;
    let (entries, saved) = follow_until_idle(&f, &key, SessionPosition::default()).await?;
    let messages: Vec<_> = entries.iter().filter_map(|(_, e)| message_of(e)).collect();
    assert!(messages.contains(&(MessageRole::User, "hi")), "{entries:?}");
    assert!(
        messages.contains(&(MessageRole::Assistant, "done")),
        "{entries:?}"
    );

    f.prompt("again").await?;
    assert_eq!(next_notice(&consumer).await?, key);
    let (entries, _) = follow_until_idle(&f, &key, saved.clone()).await?;
    let first = entries.first().context("the second run wrote entries")?;
    assert_eq!(first.0, saved.entry + 1);
    Ok(())
}
