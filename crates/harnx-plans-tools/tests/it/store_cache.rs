//! `PlansToolset` opens and checks the plans bucket once, shares it with its
//! clones, and doesn't keep a failure: a call made while the broker is down
//! fails recoverably and a later one succeeds.

use super::{PlansToolset, TestContext, ToolInvocation, ToolInvocationContext};
use harnx_toolset::{ToolInvokeError, Toolset};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

/// `ensure_plans_bucket` requests the bucket's stream info without a body to
/// open and reconcile it. A key listing sends the same request with a
/// `subjects_filter`, so those aren't counted.
const STREAM_INFO: &str = "$JS.API.STREAM.INFO.KV_harnx_plans";

struct EnsureCounter {
    jetstream: async_nats::jetstream::Context,
    subscriber: async_nats::Subscriber,
    count: usize,
}

impl EnsureCounter {
    async fn start(jetstream: &async_nats::jetstream::Context) -> Self {
        let subscriber = jetstream
            .client()
            .subscribe(STREAM_INFO)
            .await
            .expect("subscribe to stream info requests");
        let counter = Self {
            jetstream: jetstream.clone(),
            subscriber,
            count: 0,
        };
        // A round trip, not just a flush, so the broker has registered the
        // subscription before the first counted request (testing.md).
        counter.round_trip().await;
        counter
    }

    async fn round_trip(&self) {
        self.jetstream
            .query_account()
            .await
            .expect("account info round trip");
    }

    /// The broker sends this connection every request copy made so far
    /// before the round trip's reply, and the client hands them to the
    /// subscriber in that order, so after it they're all ready to drain.
    async fn count(&mut self) -> usize {
        use futures_util::{FutureExt, StreamExt};
        self.round_trip().await;
        while let Some(Some(message)) = self.subscriber.next().now_or_never() {
            if !String::from_utf8_lossy(&message.payload).contains("subjects_filter") {
                self.count += 1;
            }
        }
        self.count
    }
}

async fn list_plans(toolset: &PlansToolset) -> Result<Value, ToolInvokeError> {
    toolset
        .invoke_with_context(ToolInvocation {
            tool: "list_plans".to_string(),
            args: json!({}),
            context: ToolInvocationContext::default(),
            cancel: CancellationToken::new(),
        })
        .await
}

#[tokio::test]
async fn nats_repeated_calls_and_clones_ensure_the_bucket_once() {
    let context = TestContext::start()
        .await
        .expect("installed pinned nats-server required");
    // The bucket exists before counting starts, so every ensure makes the
    // same requests.
    let _ = list_plans(&PlansToolset::with_nats_url(context._nats.url())).await;
    let mut counter = EnsureCounter::start(&context.jetstream).await;

    list_plans(&context.toolset).await.expect("first call");
    let after_first = counter.count().await;
    assert!(after_first > 0, "the first call ensures the bucket");

    list_plans(&context.toolset).await.expect("second call");
    list_plans(&context.toolset.clone())
        .await
        .expect("call on a clone");
    assert_eq!(
        counter.count().await,
        after_first,
        "later calls and clones reuse the store"
    );

    // A separate toolset has its own cache, which shows the counter sees an
    // ensure on an existing bucket.
    list_plans(&PlansToolset::with_nats_url(context._nats.url()))
        .await
        .expect("call on a new toolset");
    assert_eq!(counter.count().await, 2 * after_first);
}

#[tokio::test]
async fn nats_store_is_not_kept_while_replicas_fall_short() {
    let context = TestContext::start()
        .await
        .expect("installed pinned nats-server required");
    // One server can't hold three replicas, so the bucket stays at the one
    // it was created with and every call must ensure it again.
    let _ = list_plans(&PlansToolset::with_nats_url(context._nats.url())).await;
    let short = PlansToolset::with_client(context.jetstream.client(), 3);
    let mut counter = EnsureCounter::start(&context.jetstream).await;

    let first = list_plans(&short).await.expect("first call");
    assert_ne!(first["isError"], true, "{first}");
    let after_first = counter.count().await;
    assert!(after_first > 0, "the first call ensures the bucket");

    let second = list_plans(&short).await.expect("second call");
    assert_ne!(second["isError"], true, "{second}");
    assert_eq!(
        counter.count().await,
        2 * after_first,
        "a store short of its replicas isn't cached"
    );
}

#[tokio::test]
async fn nats_call_without_broker_is_recoverable_and_retried_once_it_starts() {
    // Reserve a free port, then release it so nothing is listening yet.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("reserve a port")
        .port();
    let toolset = PlansToolset::with_nats_url(format!("nats://127.0.0.1:{port}"));
    match list_plans(&toolset).await {
        Err(ToolInvokeError::Recoverable(message)) => {
            assert!(message.contains("connect to NATS"), "{message}")
        }
        other => panic!("expected a recoverable error, got {other:?}"),
    }

    let Some(_nats) = harnx_test_bins::spawn_nats_server_on_port(port)
        .await
        .expect("start nats-server")
    else {
        panic!("installed pinned nats-server required");
    };
    let listed = list_plans(&toolset.clone())
        .await
        .expect("the error wasn't kept");
    assert_ne!(listed["isError"], true, "{listed}");
}
