use super::*;
use crate::{
    local_events::LocalEvent,
    local_observer::LocalObserver,
    session_actor_types::SubscribeResult,
    sse_output::{OutputChunk, OutputStream},
    transcript_snapshot::SnapshotFeatures,
};
use futures_util::StreamExt;
use harnx_core::session::SessionLogEntry;
use harnx_runtime::nats_session_log::NatsSessionLog;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::Mutex as StdMutex;

mod attachments;
mod fallback;
mod interaction;
mod rollback;

struct Fixture {
    actor: SessionActor,
    handle: SessionHandle,
    config: Config,
    key: SessionKey,
    log: NatsSessionLog,
    _sandbox: TestConfigSandbox,
}

impl Fixture {
    async fn new(entries: &[SessionLogEntry]) -> Self {
        Self::create(entries, false).await
    }

    /// A session on the legacy layout, for tests that delete one message
    /// from the middle of the log, which a cohort stream refuses.
    async fn legacy(entries: &[SessionLogEntry]) -> Self {
        Self::create(entries, true).await
    }

    async fn create(entries: &[SessionLogEntry], legacy: bool) -> Self {
        harnx_core::require_nextest();
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "Observe local refresh tickets.");
        let config = sandbox.config();
        let key = SessionKey::local("plain", uuid::Uuid::new_v4().to_string());
        if legacy {
            assert!(
                crate::test_support::ensure_test_nats().await,
                "R9 requires real NATS"
            );
            crate::test_support::create_legacy_session(&config, "plain", key.session())
                .await
                .unwrap();
        } else {
            let seed = NatsSessionSeed {
                agent: "plain",
                session_id: key.session(),
                messages: &[],
            };
            assert!(
                seed_nats_session(&config, seed).await,
                "R9 requires real NATS"
            );
        }
        let log = NatsSessionLog::new(
            config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap(),
            key.storage_key(),
        )
        .with_replicas(1);
        for entry in entries {
            log.append_event_async(entry).await.unwrap();
        }
        let registry = SessionRegistry::new(config.clone());
        let (mut actor, handle) = make_session_actor(
            key.clone(),
            registry.map.clone(),
            Duration::from_secs(30),
            SessionActorConfig {
                base_config: config.clone(),
                call_fn: None,
                local_worker: Arc::new(Mutex::new(None)),
            },
        );
        registry.map.insert(key.clone(), handle.clone());
        actor.refresh_history_snapshot().await;
        assert!(actor.observer.is_some());
        Self {
            actor,
            handle,
            config,
            key,
            log,
            _sandbox: sandbox,
        }
    }

    async fn append(&self, entry: SessionLogEntry) -> u64 {
        self.log.append_event_async(&entry).await.unwrap()
    }

    async fn read(&self) -> Arc<LocalObserver> {
        Arc::new(
            LocalObserver::load(&self.config, &self.key, None)
                .await
                .unwrap(),
        )
    }

    async fn stream(
        &self,
        subscription: SubscribeResult,
        prompted: bool,
    ) -> (OutputStream, crate::ag_ui::SharedLiveStreamGuard) {
        crate::ag_ui_local::build(
            self.handle.clone(),
            subscription,
            crate::ag_ui_local::LocalRun {
                prompted,
                watched_message: None,
                features: SnapshotFeatures::WITH_HISTORY_REASONING,
                run_id: "run".into(),
                thread_id: "thread".into(),
            },
        )
        .await
        .unwrap()
    }

    async fn events(&self, subscription: SubscribeResult, prompted: bool) -> Vec<Value> {
        let (stream, guard) = self.stream(subscription, prompted).await;
        events(stream, guard).await
    }

    fn finish(&self) {
        self.actor
            .broadcast_tx
            .send(super::local_output::terminal())
            .unwrap();
    }

    fn ticket(&self, event: LocalEvent) {
        self.actor.broadcast_tx.output(event);
    }

    async fn delete(&self, seq: u64) {
        let js = self.config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap();
        let stream = js
            .get_stream(harnx_runtime::nats_session_log::stream_name_for_session(
                &self.key.storage_key(),
            ))
            .await
            .unwrap();
        assert!(stream.delete_message(seq).await.unwrap());
    }
}

fn entry(value: Value) -> SessionLogEntry {
    serde_json::from_value(value).unwrap()
}

fn message() -> SessionLogEntry {
    entry(
        json!({"type":"message", "id":"history", "role":"assistant", "content":"durable history"}),
    )
}

fn image_message() -> SessionLogEntry {
    entry(
        json!({"type":"message", "id":"local-image", "role":"user", "content":[
            {"type":"text", "text":"Look at this image"},
            {"type":"image_url", "image_url":{"url":"cid:media:local-image"}}
        ]}),
    )
}

fn parse(bytes: &[u8]) -> Vec<Value> {
    std::str::from_utf8(bytes)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn response(
    stream: OutputStream,
    guard: crate::ag_ui::SharedLiveStreamGuard,
) -> crate::AppResponse {
    super::local_output::response(stream, guard)
}

async fn events(stream: OutputStream, guard: crate::ag_ui::SharedLiveStreamGuard) -> Vec<Value> {
    super::local_output::frames(response(stream, guard)).await
}

async fn body_error(
    stream: OutputStream,
    guard: crate::ag_ui::SharedLiveStreamGuard,
) -> (Vec<Value>, String) {
    let response = response(stream, guard);
    assert_eq!(response.status(), http::StatusCode::OK);
    let mut body = response.into_body();
    tokio::time::timeout(Duration::from_secs(30), async move {
        let mut bytes = Vec::new();
        while let Some(frame) = body.frame().await {
            match frame {
                Ok(frame) => {
                    if let Ok(data) = frame.into_data() {
                        bytes.extend_from_slice(&data);
                    }
                }
                Err(error) => return (parse(&bytes), error.to_string()),
            }
        }
        panic!(
            "expected committed body error, got {}",
            String::from_utf8_lossy(&bytes)
        );
    })
    .await
    .unwrap()
}

// Observe semantic unit boundaries without replacing production's delivery owner.
fn capture_units(stream: OutputStream) -> (OutputStream, Arc<StdMutex<Vec<Vec<u8>>>>) {
    let units = Arc::new(StdMutex::new(Vec::new()));
    let captured = units.clone();
    let mut bytes = Vec::new();
    let stream = stream.map(move |chunk: std::io::Result<OutputChunk>| {
        if let Ok(chunk) = &chunk {
            bytes.extend_from_slice(&chunk.bytes);
            if chunk.unit_end {
                captured.lock().unwrap().push(std::mem::take(&mut bytes));
            }
        }
        chunk
    });
    (Box::pin(stream), units)
}

async fn other_observer(f: &Fixture, entries: &[SessionLogEntry]) -> Arc<LocalObserver> {
    let key = SessionKey::local("plain", uuid::Uuid::new_v4().to_string());
    assert!(
        seed_nats_session(
            &f.config,
            NatsSessionSeed {
                agent: "plain",
                session_id: key.session(),
                messages: &[],
            }
        )
        .await
    );
    let log = NatsSessionLog::new(
        f.config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap(),
        key.storage_key(),
    )
    .with_replicas(1);
    for entry in entries {
        log.append_event_async(entry).await.unwrap();
    }
    Arc::new(LocalObserver::load(&f.config, &key, None).await.unwrap())
}
