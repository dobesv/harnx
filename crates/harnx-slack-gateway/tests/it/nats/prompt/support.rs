// SPDX-License-Identifier: MIT OR Apache-2.0

use super::super::inbox::support::Broker;
use crate::{
    fake_slack::FakeSlack,
    support::{settings, ConfigDir},
};
use harnx_core::{
    abort::create_abort_signal,
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_runtime::{
    config::Config, nats_session_log::NatsSessionLog, nats_session_metadata::SessionMetadata,
    session_notices::STREAM as NOTICES,
};
use harnx_slack_gateway::{
    cli::Settings,
    harnx::Harnx,
    inbox::{Attempt, DmEvent, HandleDm, Handled},
    person::People,
    prompt::DmHandler,
    records::{Records, SyncRecord, ThreadRecord, BUCKET},
    slack::{Slack, ThreadRef},
};
use std::{sync::Arc, time::Duration};

/// The prompts of the cluster `shared` that wait for a worker.
pub const ACTIVATIONS: &str = "cluster.shared.sessions.notify";

/// What a gateway starts with. By default `U1` may use `helper` and `coder`.
pub struct Setup {
    pub broker_config: String,
    pub access: Option<&'static str>,
    pub users: Option<&'static str>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            broker_config: String::new(),
            access: Some("rules:\n  - agents: [helper, coder]\n    users: ['slack:T1:U1']\n"),
            users: None,
        }
    }
}

/// A gateway's DM handler with a broker, a fake Slack and no worker. The agents `helper`, `coder`
/// and `secret` are installed.
pub struct Gateway {
    pub broker: Broker,
    pub slack: FakeSlack,
    pub harnx: Arc<Harnx>,
    pub records: Records,
    pub handler: Arc<DmHandler>,
    pub config: ConfigDir,
}

impl Gateway {
    pub async fn start() -> Option<Self> {
        Self::with(Setup::default()).await
    }

    /// `None` when `nats-server` is missing.
    pub async fn with(setup: Setup) -> Option<Self> {
        Self::with_relay(setup, async |_| ()).await
    }

    /// The same, but first start something that passes on what the broker's config diverts.
    pub async fn with_relay(
        setup: Setup,
        start_relay: impl AsyncFnOnce(async_nats::Client),
    ) -> Option<Self> {
        let broker = Broker::with_config(&setup.broker_config).await?;
        start_relay(broker.js.client()).await;
        let config = ConfigDir::new();
        for agent in ["helper", "coder", "secret"] {
            config.write(format!("agents/{agent}.md"), "Help.\n");
        }
        config.write_cluster("shared", broker.server.url());
        let files = [("access.yaml", setup.access), ("users.yaml", setup.users)];
        for (name, content) in files {
            if let Some(content) = content {
                config.write(name, content);
            }
        }
        let slack = FakeSlack::start().await;
        let harnx = Harnx::connect(&settings(), create_abort_signal()).await;
        let harnx = Arc::new(harnx.unwrap());
        let records = Records::open(&harnx.js, 1).await.unwrap();
        let handler = Arc::new(new_handler(&harnx, &slack, &records));
        Some(Self {
            broker,
            slack,
            harnx,
            records,
            handler,
            config,
        })
    }

    /// The same gateway, except that it gives up a stuck step after `limit`.
    pub fn impatient_handler(&self, limit: Duration) -> DmHandler {
        new_handler(&self.harnx, &self.slack, &self.records).with_step_limit(limit)
    }

    /// The same gateway, to which every record seems to be old.
    pub fn renewing_handler(&self) -> DmHandler {
        let records = self.records.clone().with_renewal_age(Duration::ZERO);
        new_handler(&self.harnx, &self.slack, &records)
    }

    /// The version of the thread's record for this session.
    pub async fn sync_revision(&self, session: &ThreadRecord) -> u64 {
        let key = format!("sync.{}.D1.1700000000-000100", session.storage_key);
        let bucket = self.harnx.js.get_key_value(BUCKET).await.unwrap();
        bucket.entry(key).await.unwrap().unwrap().revision
    }

    pub async fn handle(&self, event: &DmEvent) -> Handled {
        self.handler.handle(event.clone(), Attempt::Normal).await
    }

    pub async fn handle_last(&self, event: &DmEvent) -> Handled {
        self.handler.handle(event.clone(), Attempt::Last).await
    }

    /// Handle a message, which must work.
    pub async fn pass_on(&self, event: &DmEvent) {
        assert_eq!(self.handle(event).await, Handled::Done);
    }

    /// The app's messages in the thread.
    pub fn answers(&self) -> Vec<String> {
        self.slack.thread_text(&thread())
    }

    /// The status the thread shows, with every change of it.
    pub fn statuses(&self) -> Vec<String> {
        let calls = self.slack.calls("agents.sessions.setStatus");
        let status = calls
            .iter()
            .map(|call| call["status"].as_str().unwrap().to_owned());
        status.collect()
    }

    pub async fn thread_record(&self) -> Option<ThreadRecord> {
        self.records.thread(&thread()).await.unwrap()
    }

    /// The thread's record, which must be there.
    pub async fn session(&self) -> ThreadRecord {
        self.thread_record().await.expect("the thread has a record")
    }

    pub async fn sync_records(&self) -> Vec<SyncRecord> {
        let key = self.session().await.storage_key;
        self.records.sync_threads(&key).await.unwrap().records
    }

    pub async fn metadata(&self, storage_key: &str) -> Option<SessionMetadata> {
        let record = self.harnx.metadata.get(storage_key).await.unwrap();
        record.map(|record| record.metadata)
    }

    /// The ID and text of each prompt in a session.
    pub async fn prompts(&self, storage_key: &str) -> Vec<(String, String)> {
        let entries = self.log(storage_key).load_events_latest_async().await;
        let entries = entries.unwrap().into_iter();
        let prompts = entries.filter_map(|(_, entry)| match entry {
            SessionLogEntry::Message {
                id: Some(id),
                role: MessageRole::User,
                content: MessageContent::Text(text),
                ..
            } => Some((id, text)),
            _ => None,
        });
        prompts.collect()
    }

    pub fn log(&self, storage_key: &str) -> NatsSessionLog {
        NatsSessionLog::new(self.harnx.js.clone(), storage_key)
    }

    /// End the turn that runs the session's prompts, as a worker does.
    pub async fn end_turn(&self, storage_key: &str) {
        let log = self.log(storage_key);
        let (last, _) = log.last_entry_async().await.unwrap().unwrap();
        let end = SessionLogEntry::TurnEnd {
            context_tokens: None,
            through_seq: last,
            fence_token: 1,
            timestamp: None,
            usage: None,
        };
        log.append_event_async(&end).await.unwrap();
    }

    pub async fn delete_session(&self, record: &ThreadRecord) {
        let config = Config::load_from_file(&Config::config_file()).unwrap();
        let deleted = harnx_runtime::nats_admin::delete_remote_session(
            &config,
            "shared",
            &record.agent,
            &record.session_id,
        );
        deleted.await.unwrap();
        assert!(self.metadata(&record.storage_key).await.is_none());
    }

    /// Make the broker refuse every new version of the gateway's records.
    pub async fn refuse_records(&self) {
        let stream = self.harnx.js.get_stream(format!("KV_{BUCKET}")).await;
        let mut config = stream.unwrap().cached_info().config.clone();
        config.max_message_size = 1;
        self.harnx.js.update_stream(config).await.unwrap();
    }

    /// Whether the listener has a notice about the session.
    pub async fn has_notice(&self, storage_key: &str) -> bool {
        let stream = self.harnx.js.get_stream(NOTICES).await.unwrap();
        let subject = format!("harnx.session_notices.slack.{storage_key}");
        let notice = stream.get_last_raw_message_by_subject(&subject).await;
        notice.is_ok()
    }
}

/// Access as the configuration directory says.
pub fn people(harnx: &Harnx) -> Arc<People> {
    Arc::new(People::new(
        harnx_runtime::access::load_access_rules(None).unwrap(),
        harnx_runtime::users::load_user_aliases().unwrap(),
        harnx.metadata.clone(),
    ))
}

fn new_handler(harnx: &Arc<Harnx>, slack: &FakeSlack, records: &Records) -> DmHandler {
    let settings = Settings {
        slack_api_url: Some(slack.url.clone()),
        ..settings()
    };
    DmHandler::new(
        harnx.clone(),
        Slack::new(&settings).unwrap(),
        records.clone(),
        people(harnx),
        settings.default_agent,
    )
}

/// The thread of every message here.
pub fn thread() -> ThreadRef {
    ThreadRef {
        channel: "D1".into(),
        ts: "1700000000.000100".into(),
    }
}

/// The message from `U1` that starts the thread.
pub fn first(text: &str) -> DmEvent {
    DmEvent {
        event_id: "E1".into(),
        team: "T1".into(),
        user: "U1".into(),
        thread: thread(),
        ts: thread().ts,
        text: text.into(),
        has_files: false,
    }
}

/// The ID of its prompt.
pub const FIRST: &str = "slack-D1-1700000000-000100";

/// The second message in the thread.
pub fn reply(text: &str) -> DmEvent {
    DmEvent {
        event_id: "E2".into(),
        ts: "1700000060.000200".into(),
        ..first(text)
    }
}

pub const REPLY: &str = "slack-D1-1700000060-000200";

/// Prompts with these IDs and texts.
pub fn stored(prompts: &[(&str, &str)]) -> Vec<(String, String)> {
    let prompts = prompts.iter();
    prompts
        .map(|(id, text)| (id.to_string(), text.to_string()))
        .collect()
}
