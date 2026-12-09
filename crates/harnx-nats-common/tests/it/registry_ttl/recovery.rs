use super::*;
use futures_util::StreamExt;

const BUCKET: &str = "lost_ack";

/// A broker whose direct gets for the bucket reach an empty stream, which
/// answers "not found" as a follower that hasn't applied a write does.
fn lagging_replica_config() -> String {
    format!(
        r#"mappings = {{
  "$JS.API.DIRECT.GET.KV_{BUCKET}": "$JS.API.DIRECT.GET.STALE_REPLICA"
  "$JS.API.DIRECT.GET.KV_{BUCKET}.>": "$JS.API.DIRECT.GET.STALE_REPLICA.>"
}}
"#
    )
}

struct LostAck {
    js: jetstream::Context,
    store: jetstream::kv::Store,
    /// Sends its writes through the proxy, which applies one and loses its ack.
    fault_store: jetstream::kv::Store,
    revision: u64,
    proxy: tokio::task::JoinHandle<Result<u64>>,
}

/// A bucket holding `operation = "before"`, plus a store handle whose writes
/// go to `fault.operation`, where the returned subscription intercepts them.
struct FaultRoute {
    client: async_nats::Client,
    js: jetstream::Context,
    store: jetstream::kv::Store,
    fault_store: jetstream::kv::Store,
    revision: u64,
    requests: async_nats::Subscriber,
}

/// `js_timeout` bounds every JetStream request, including how long a caller
/// waits for the ack the fault proxy withholds.
async fn fault_route(server: &NatsServerHandle, js_timeout: Duration) -> Result<FaultRoute> {
    let client = async_nats::ConnectOptions::new()
        .token(TOKEN.into())
        .connect(&server.url)
        .await?;
    let mut js = jetstream::new(client.clone());
    js.set_timeout(js_timeout);
    let store = js
        .create_key_value(jetstream::kv::Config {
            bucket: BUCKET.into(),
            ..Default::default()
        })
        .await?;
    let revision = store.create("operation", "before".into()).await?;
    let mut fault_store = store.clone();
    fault_store.put_prefix = Some("fault.".into());
    let requests = client.subscribe("fault.operation").await?;
    client.flush().await?;
    Ok(FaultRoute {
        client,
        js,
        store,
        fault_store,
        revision,
        requests,
    })
}

/// Create the key, then route the next write to it through a proxy that
/// applies it once and never answers the caller.
async fn lose_next_ack(server: &NatsServerHandle) -> Result<LostAck> {
    let FaultRoute {
        client: _,
        js,
        store,
        fault_store,
        revision,
        mut requests,
    } = fault_route(server, Duration::from_millis(100)).await?;
    let actual_js = js.clone();
    let proxy = tokio::spawn(async move {
        let request = requests.next().await.context("CAS request")?;
        let ack = actual_js
            .publish_with_headers(
                format!("$KV.{BUCKET}.operation"),
                request.headers.unwrap_or_default(),
                request.payload,
            )
            .await?
            .await?;
        // Apply once, but deliberately lose its response to the original caller.
        assert!(
            tokio::time::timeout(Duration::from_millis(500), requests.next())
                .await
                .is_err(),
            "ambiguous mutation was replayed"
        );
        Ok::<_, anyhow::Error>(ack.sequence)
    });
    Ok(LostAck {
        js,
        store,
        fault_store,
        revision,
        proxy,
    })
}

#[tokio::test]
async fn lost_cas_ack_is_reconciled_without_repeating_the_mutation() -> Result<()> {
    harnx_core::require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let lost = lose_next_ack(&server).await?;
    let observed = harnx_nats_common::cas::update(
        &lost.fault_store,
        "operation".into(),
        "after".into(),
        lost.revision,
    )
    .await?;
    assert_eq!(observed, lost.proxy.await??);
    assert_eq!(
        lost.store
            .get("operation")
            .await?
            .context("stored mutation")?
            .as_ref(),
        b"after"
    );
    let conflict = harnx_nats_common::cas::update(
        &lost.store,
        "operation".into(),
        "wrong".into(),
        lost.revision,
    )
    .await
    .unwrap_err();
    assert_eq!(
        conflict.kind(),
        jetstream::kv::UpdateErrorKind::WrongLastRevision
    );
    Ok(())
}

/// Only a read of the key can tell whether a write whose ack was lost
/// landed. A follower that hasn't applied it reports the key missing, which
/// left a write that had landed unconfirmed.
#[tokio::test]
async fn lost_cas_ack_is_confirmed_while_replicas_lag() -> Result<()> {
    harnx_core::require_nextest();
    let Some(server) = spawn_configured_nats_server(Some(&lagging_replica_config())).await? else {
        return Ok(());
    };
    let lost = lose_next_ack(&server).await?;
    lost.js
        .create_stream(jetstream::stream::Config {
            name: "STALE_REPLICA".into(),
            subjects: vec!["harnx.test.stale-replica".into()],
            allow_direct: true,
            storage: jetstream::stream::StorageType::Memory,
            ..Default::default()
        })
        .await?;
    anyhow::ensure!(
        lost.store.get("operation").await?.is_none(),
        "a direct get saw a write the stale replica never applied"
    );

    let observed = harnx_nats_common::cas::update(
        &lost.fault_store,
        "operation".into(),
        "after".into(),
        lost.revision,
    )
    .await?;
    assert_eq!(observed, lost.proxy.await??);
    Ok(())
}

struct DroppedFirstWrite {
    store: jetstream::kv::Store,
    /// Sends its writes through a proxy that silently drops the first one
    /// and forwards every later one.
    fault_store: jetstream::kv::Store,
    revision: u64,
    publishes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    _proxy: tokio::task::JoinHandle<()>,
}

/// Long enough that a forwarded resend is acknowledged under CI load; the
/// short lost-ack timeout could expire the resend too and turn it into a
/// third, conflicting publish.
const DROPPED_WRITE_JS_TIMEOUT: Duration = Duration::from_secs(2);

/// The first write never reaches the stream and is never answered, so
/// read-back finds the revision unchanged and `cas::update_checked` resends.
async fn drop_first_write(server: &NatsServerHandle) -> Result<DroppedFirstWrite> {
    use std::sync::atomic::Ordering;
    let FaultRoute {
        client,
        js: _,
        store,
        fault_store,
        revision,
        mut requests,
    } = fault_route(server, DROPPED_WRITE_JS_TIMEOUT).await?;
    let publishes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = publishes.clone();
    let proxy = tokio::spawn(async move {
        while let Some(request) = requests.next().await {
            if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                continue;
            }
            let ack = client
                .request_with_headers(
                    format!("$KV.{BUCKET}.operation"),
                    request.headers.clone().unwrap_or_default(),
                    request.payload.clone(),
                )
                .await
                .expect("forward write");
            client
                .publish(request.reply.expect("write reply"), ack.payload)
                .await
                .expect("proxy reply");
        }
    });
    Ok(DroppedFirstWrite {
        store,
        fault_store,
        revision,
        publishes,
        _proxy: proxy,
    })
}

/// Authority lost after the first publish must stop the same-revision resend,
/// not only the first write.
#[tokio::test]
async fn checked_cas_rechecks_authority_before_same_revision_resend() -> Result<()> {
    use harnx_nats_common::cas::{update_checked, CheckedUpdateError};
    use std::sync::atomic::{AtomicUsize, Ordering};
    harnx_core::require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let dropped = drop_first_write(&server).await?;
    let checks = AtomicUsize::new(0);
    let error = update_checked(
        &dropped.fault_store,
        "operation".into(),
        "after".into(),
        dropped.revision,
        || {
            let call = checks.fetch_add(1, Ordering::SeqCst);
            async move {
                if call == 0 {
                    Ok(())
                } else {
                    Err("authority lost")
                }
            }
        },
    )
    .await
    .expect_err("resend must not publish without authority");
    assert!(
        matches!(error, CheckedUpdateError::Check("authority lost")),
        "{error:?}"
    );
    assert_eq!(
        checks.load(Ordering::SeqCst),
        2,
        "checked first write and resend"
    );
    assert_eq!(
        dropped.publishes.load(Ordering::SeqCst),
        1,
        "no resend after refused check"
    );
    assert_eq!(
        dropped
            .store
            .get("operation")
            .await?
            .context("original value")?
            .as_ref(),
        b"before"
    );
    Ok(())
}

/// With authority intact, the checked resend commits as `cas::update` does.
#[tokio::test]
async fn checked_cas_resends_after_dropped_write_when_check_passes() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    harnx_core::require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        return Ok(());
    };
    let dropped = drop_first_write(&server).await?;
    let checks = AtomicUsize::new(0);
    let committed = harnx_nats_common::cas::update_checked(
        &dropped.fault_store,
        "operation".into(),
        "after".into(),
        dropped.revision,
        || {
            checks.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Ok::<(), &str>(()))
        },
    )
    .await
    .expect("resend commits");
    assert!(committed > dropped.revision);
    // The dropped write forces at least one resend; every publish, and only
    // a publish, is preceded by a check.
    let publishes = dropped.publishes.load(Ordering::SeqCst);
    assert!(publishes >= 2, "dropped write was resent: {publishes}");
    assert_eq!(checks.load(Ordering::SeqCst), publishes);
    assert_eq!(
        dropped
            .store
            .get("operation")
            .await?
            .context("stored mutation")?
            .as_ref(),
        b"after"
    );
    Ok(())
}
