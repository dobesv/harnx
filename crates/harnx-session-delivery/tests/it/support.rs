// SPDX-License-Identifier: MIT OR Apache-2.0

use async_nats::jetstream;
use harnx_core::session::SessionLogEntry;
use harnx_runtime::{
    config::LOCAL_CLUSTER_KEY,
    nats_lease::{LeaseRecord, NatsLeaseConfig},
    nats_session_log::{stream_name_for_session, NatsSessionLog},
    nats_session_metadata::{SessionMetadataStore, SESSION_METADATA_BUCKET},
    session_log_layout::SessionLogLayout,
    NatsSession, NatsSessionConfig, SessionInitializer,
};
use harnx_session_delivery::{session_metadata, DeliveryRoute, DeliveryTarget, SessionDelivery};
use harnx_test_bins::NatsServerHandle;
use std::time::Duration;

pub const LOCAL_WORKER: &str = "local-delivery-test";
pub const CLUSTER_WORKER: &str = "worker-a";
pub const CLUSTER: &str = "east";
/// A storage key with no session behind it.
pub const MISSING: &str = "0000000000000000000000000000000000000000000000000000000000000000";

pub struct Broker {
    _server: NatsServerHandle,
    pub client: async_nats::Client,
    pub js: jetstream::Context,
    pub delivery: SessionDelivery,
}

impl Broker {
    pub async fn start() -> Self {
        let server = harnx_test_bins::spawn_nats_server()
            .await
            .unwrap()
            .expect("nats-server must be on PATH for harnx-session-delivery tests");
        let client = async_nats::connect(server.url()).await.unwrap();
        Self {
            _server: server,
            js: jetstream::new(client.clone()),
            delivery: SessionDelivery::new(client.clone(), 1),
            client,
        }
    }

    /// Creates a session the way a frontend does and returns it.
    pub async fn open(
        &self,
        cluster: &str,
        route: &DeliveryRoute,
        layout: SessionLogLayout,
    ) -> NatsSession {
        let initializer = SessionInitializer::named("pantheon/atlas", Default::default())
            .with_log_layout(layout)
            .unwrap();
        NatsSession::new(
            NatsSessionConfig {
                cluster: cluster.to_owned(),
                initializer,
                session_id: None,
                activation_route: route.activation_route(),
            },
            self.client.clone(),
            self.js.clone(),
            harnx_core::abort::create_abort_signal(),
        )
        .await
        .unwrap()
    }

    /// A new session on `route` and the delivery target naming it.
    pub async fn session(&self, route: DeliveryRoute, layout: SessionLogLayout) -> DeliveryTarget {
        let session = self.open(route.cluster(), &route, layout).await;
        self.target(session.storage_key(), route).await
    }

    /// The delivery target for the existing session under `storage_key`.
    pub async fn target(&self, storage_key: &str, route: DeliveryRoute) -> DeliveryTarget {
        let metadata = session_metadata(&self.js, storage_key)
            .await
            .unwrap()
            .expect("the session has a metadata record");
        DeliveryTarget {
            storage_key: storage_key.to_owned(),
            session_id: metadata.session_id,
            agent: Some("pantheon/atlas".into()),
            session_created_at: metadata.created_at,
            route,
        }
    }

    /// The worker lease bucket, created if needed.
    pub async fn lease_bucket(&self) -> jetstream::kv::Store {
        let bucket = NatsLeaseConfig::default().bucket;
        self.js
            .create_key_value(jetstream::kv::Config {
                bucket,
                ..Default::default()
            })
            .await
            .unwrap()
    }

    /// Records `worker_id` as holding the session's lease, as a worker's lease loop does.
    pub async fn lease(&self, storage_key: &str, worker_id: &str) {
        let lease = LeaseRecord {
            execution_id: None,
            worker_id: worker_id.to_owned(),
            generation: 1,
            acquired_at: chrono::Utc::now().to_rfc3339(),
            holder: None,
        };
        let key = NatsLeaseConfig::default().key_for_session(storage_key);
        let value = serde_json::to_vec(&lease).unwrap();
        self.lease_bucket()
            .await
            .put(key, value.into())
            .await
            .unwrap();
    }

    /// Replaces the target's session record with one created a second later, as when the
    /// session is deleted and created again under the same id. Reopening through
    /// `NatsSession::new` is refused while the old transcript exists, so the record is
    /// rewritten directly.
    pub async fn recreate(&self, target: &DeliveryTarget) {
        let mut metadata = session_metadata(&self.js, &target.storage_key)
            .await
            .unwrap()
            .expect("the session exists before it is recreated");
        metadata.created_at = target.session_created_at + chrono::Duration::seconds(1);
        let store = SessionMetadataStore::ensure(&self.js, 1).await.unwrap();
        store
            .purge_session_prefix(&target.storage_key)
            .await
            .unwrap();
        let created = store.create(&metadata).await.unwrap();
        assert!(created.is_some(), "the purged record was recreated");
    }

    /// The admission ids and texts of the user messages in a session's log.
    pub async fn user_messages(&self, storage_key: &str) -> Vec<(String, String)> {
        let entries = NatsSessionLog::new(self.js.clone(), storage_key)
            .load_events_latest_async()
            .await
            .unwrap();
        let mut messages = Vec::new();
        for (_, entry) in entries {
            if let SessionLogEntry::Message {
                id: Some(id),
                role,
                content,
                ..
            } = entry
            {
                if role.is_user() {
                    messages.push((id, content.to_text()));
                }
            }
        }
        messages
    }

    /// Asserts `storage_key` has neither a metadata record nor a transcript stream.
    pub async fn assert_no_session(&self, storage_key: &str) {
        let metadata = session_metadata(&self.js, storage_key).await.unwrap();
        assert!(metadata.is_none(), "{storage_key} has a metadata record");
        assert!(
            !self.transcript_stream_exists(storage_key).await,
            "{storage_key} has a transcript stream"
        );
    }

    pub async fn metadata_bucket_exists(&self) -> bool {
        self.js
            .get_stream(format!("KV_{SESSION_METADATA_BUCKET}"))
            .await
            .is_ok()
    }

    pub async fn transcript_stream_exists(&self, storage_key: &str) -> bool {
        self.js
            .get_stream(stream_name_for_session(storage_key))
            .await
            .is_ok()
    }

    pub async fn subscribe(&self, subject: String) -> async_nats::Subscriber {
        let subscriber = self.client.subscribe(subject).await.unwrap();
        self.client.flush().await.unwrap();
        subscriber
    }
}

/// A target whose session was never created.
pub fn missing_target() -> DeliveryTarget {
    DeliveryTarget {
        storage_key: MISSING.into(),
        session_id: "gone".into(),
        agent: None,
        session_created_at: chrono::Utc::now(),
        route: local_route(),
    }
}

pub fn local_route() -> DeliveryRoute {
    DeliveryRoute::Local {
        worker_id: LOCAL_WORKER.into(),
    }
}

pub fn cluster_route() -> DeliveryRoute {
    DeliveryRoute::Cluster {
        cluster: CLUSTER.into(),
    }
}

pub fn local_notify_subject() -> String {
    format!("session_scope.{LOCAL_CLUSTER_KEY}.workers.{LOCAL_WORKER}.sessions.notify")
}

pub fn shared_notify_subject(cluster: &str) -> String {
    format!("cluster.{cluster}.sessions.notify")
}

/// Whether `subscriber` receives a message within `wait`.
pub async fn receives(subscriber: &mut async_nats::Subscriber, wait: Duration) -> Option<String> {
    use futures_util::StreamExt;
    tokio::time::timeout(wait, subscriber.next())
        .await
        .ok()
        .flatten()
        .map(|message| String::from_utf8_lossy(&message.payload).into_owned())
}
