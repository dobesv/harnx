// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::support::{Broker, CLUSTER, CLUSTER_WORKER, LOCAL_WORKER};
use harnx_runtime::nats_lease::NatsLeaseConfig;
use harnx_session_delivery::{capture_route, DeliveryRoute, RouteError};

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[tokio::test]
async fn a_local_worker_lease_gives_a_local_route_whatever_the_session_cluster() {
    let b = Broker::start().await;
    b.lease(KEY, LOCAL_WORKER).await;
    for cluster in [None, Some(CLUSTER)] {
        let route = capture_route(&b.js, KEY, cluster).await.unwrap();
        assert_eq!(
            route,
            DeliveryRoute::Local {
                worker_id: LOCAL_WORKER.into()
            }
        );
    }
}

#[tokio::test]
async fn a_cluster_worker_lease_gives_the_configured_cluster() {
    let b = Broker::start().await;
    b.lease(KEY, CLUSTER_WORKER).await;
    let route = capture_route(&b.js, KEY, Some(CLUSTER)).await.unwrap();
    assert_eq!(
        route,
        DeliveryRoute::Cluster {
            cluster: CLUSTER.into()
        }
    );
}

#[tokio::test]
async fn a_cluster_worker_lease_without_a_session_cluster_is_cluster_unset() {
    let b = Broker::start().await;
    b.lease(KEY, CLUSTER_WORKER).await;
    for cluster in [None, Some(""), Some("  ")] {
        let error = capture_route(&b.js, KEY, cluster).await.unwrap_err();
        assert!(matches!(error, RouteError::ClusterUnset), "{error:?}");
    }
}

#[tokio::test]
async fn no_lease_bucket_and_no_lease_are_both_not_leased() {
    let b = Broker::start().await;
    let error = capture_route(&b.js, KEY, Some(CLUSTER)).await.unwrap_err();
    assert!(matches!(error, RouteError::NotLeased), "{error:?}");
    // Looking up must not create the lease bucket.
    let bucket = NatsLeaseConfig::default().bucket;
    assert!(b.js.get_stream(format!("KV_{bucket}")).await.is_err());

    b.lease("another-session", LOCAL_WORKER).await;
    let error = capture_route(&b.js, KEY, Some(CLUSTER)).await.unwrap_err();
    assert!(matches!(error, RouteError::NotLeased), "{error:?}");
}

#[tokio::test]
async fn an_unreadable_lease_is_unavailable_not_missing() {
    let b = Broker::start().await;
    let key = NatsLeaseConfig::default().key_for_session(KEY);
    b.lease_bucket()
        .await
        .put(key, "not json".into())
        .await
        .unwrap();
    let error = capture_route(&b.js, KEY, Some(CLUSTER)).await.unwrap_err();
    assert!(matches!(error, RouteError::Unavailable(_)), "{error:?}");
}

#[test]
fn routes_serialize_with_a_kind_tag() {
    let local = DeliveryRoute::Local {
        worker_id: LOCAL_WORKER.into(),
    };
    let cluster = DeliveryRoute::Cluster {
        cluster: CLUSTER.into(),
    };
    assert_eq!(
        serde_json::to_value(&local).unwrap(),
        serde_json::json!({"kind": "local", "worker_id": LOCAL_WORKER})
    );
    assert_eq!(
        serde_json::to_value(&cluster).unwrap(),
        serde_json::json!({"kind": "cluster", "cluster": CLUSTER})
    );
    assert_eq!(local.cluster(), harnx_runtime::config::LOCAL_CLUSTER_KEY);
    assert_eq!(cluster.cluster(), CLUSTER);
}
