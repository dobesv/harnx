//! Test-only JetStream API proxy that fails selected requests.
//!
//! Reads through the proxy's `context` reach the real broker unless `fail`
//! returns true for the API suffix (for example `STREAM.MSG.GET.<name>`) and
//! the request payload, in which case the caller gets a JetStream error. Its
//! code, 10999, is one no session log reader retries: a cohort log's reads
//! retry the transient 10008 for many seconds, which would hide the fault.
//! A consumer's pull is never failed: it goes on to the broker with the
//! puller's own reply subject, where the broker delivers the pulled
//! messages one by one under their stored subjects.

use harnx_runtime::nats_event_sink::JetstreamContext;
use std::sync::Arc;

type Rule = dyn Fn(&str, &[u8]) -> bool + Send + Sync;

pub(super) struct FaultProxy {
    pub context: JetstreamContext,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FaultProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FaultProxy {
    pub async fn start(
        client: async_nats::Client,
        fail: impl Fn(&str, &[u8]) -> bool + Send + Sync + 'static,
    ) -> Self {
        let prefix = format!("fault_proxy_{}", uuid::Uuid::new_v4().simple());
        let context = async_nats::jetstream::with_prefix(client.clone(), &prefix);
        let mut requests = client.subscribe(format!("{prefix}.>")).await.unwrap();
        client.flush().await.unwrap();
        let fail: Arc<Rule> = Arc::new(fail);
        let task = tokio::spawn(async move {
            while let Some(request) = futures_util::StreamExt::next(&mut requests).await {
                let client = client.clone();
                let suffix = request
                    .subject
                    .as_str()
                    .strip_prefix(&prefix)
                    .unwrap()
                    .to_owned();
                if suffix.starts_with(".CONSUMER.MSG.NEXT.") {
                    client
                        .publish_with_reply(
                            format!("$JS.API{suffix}"),
                            request.reply.unwrap(),
                            request.payload,
                        )
                        .await
                        .unwrap();
                    continue;
                }
                // Decide in arrival order; only the broker round trip runs concurrently.
                let injected = fail(suffix.trim_start_matches('.'), &request.payload);
                tokio::spawn(async move {
                    let payload = if injected {
                        serde_json::to_vec(&serde_json::json!({
                            "error": {
                                "code": 500,
                                "err_code": 10999,
                                "description": "injected jetstream failure"
                            }
                        }))
                        .unwrap()
                        .into()
                    } else {
                        client
                            .request(format!("$JS.API{suffix}"), request.payload)
                            .await
                            .unwrap()
                            .payload
                    };
                    client
                        .publish(request.reply.unwrap(), payload)
                        .await
                        .unwrap();
                });
            }
        });
        Self { context, task }
    }
}
