//! Broker-backed enrollment and prepared-configuration contracts.

use super::activation_agent::{enrollment_candidate, prepare_activation_agent};
use super::agent_patch_tests::AgentFixture;
use crate::nats_lease::{NatsLeaseAcquireParams, NatsLeaseConfig, NatsSessionLease};
use crate::nats_session_metadata::{
    experiment_state, ExperimentArm, ExperimentState, SessionInitializer, SessionMetadata,
    SessionMetadataStore, EXPERIMENT_PROPERTY, SESSION_PROPERTIES_NAMESPACE,
};
use futures_util::StreamExt;
use harnx_core::user_principals::UserPrincipals;

async fn acquire_lease(url: &str, key: &str, worker: &str) -> NatsSessionLease {
    let client = async_nats::connect(url).await.unwrap();
    let js = async_nats::jetstream::new(client);
    let config = NatsLeaseConfig {
        ttl: std::time::Duration::from_secs(600),
        renew_interval: std::time::Duration::from_secs(200),
        ..Default::default()
    };
    let bucket = crate::nats_lease::ensure_lease_bucket(&js, &config)
        .await
        .unwrap();
    let mut watch = bucket.watch(config.key_for_session(key)).await.unwrap();
    let lease = NatsSessionLease::acquire(NatsLeaseAcquireParams {
        jetstream: js,
        session_id: key,
        worker_id: worker.into(),
        generation: 1,
        config,
        session_metadata: None,
    })
    .await
    .unwrap()
    .expect("lease must be available");
    let acquisition = loop {
        let entry = watch.next().await.unwrap().unwrap();
        if entry.operation == async_nats::jetstream::kv::Operation::Put {
            break entry.revision;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        while lease.fence_token() <= acquisition {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    lease
}

const DEFINITION: &str = "---\nmodel: openai:test-model\nexperiment:\n  label: trial\n  patches: '.instructions += \" variant\"'\n---\nbaseline\n";

struct Broker {
    store: SessionMetadataStore,
    _server: super::tests::TestNatsServer,
    _dir: tempfile::TempDir,
    url: String,
}

/// `None` (skip) when `nats-server` is not installed.
async fn broker() -> Option<Broker> {
    let (url, server, dir) = super::tests::spawn_test_nats().await?;
    let client = async_nats::connect(&url).await.unwrap();
    let store = SessionMetadataStore::ensure(&async_nats::jetstream::new(client), 1)
        .await
        .unwrap();
    Some(Broker {
        store,
        _server: server,
        _dir: dir,
        url,
    })
}

/// Fields drop in declaration order, so an undestructured value restores the
/// fixture's environment while `_env` still holds the lock.
struct LeasedSession {
    fixture: AgentFixture,
    broker: Broker,
    key: String,
    lease: NatsSessionLease,
    _env: tokio::sync::MutexGuard<'static, ()>,
}

/// A [`DEFINITION`] fixture whose session is stored on a fresh broker and
/// leased by `experiment-worker`. `None` (skip) without `nats-server`.
async fn leased_session() -> Option<LeasedSession> {
    let _env = crate::test_environment::env_lock_async().await;
    let fixture = AgentFixture::open(DEFINITION);
    let broker = broker().await?;
    let metadata = fixture.metadata(&UserPrincipals::default());
    let key = metadata.storage_key();
    broker.store.create(&metadata).await.unwrap().unwrap();
    let lease = acquire_lease(&broker.url, &key, "experiment-worker").await;
    Some(LeasedSession {
        fixture,
        broker,
        key,
        lease,
        _env,
    })
}

fn assigned(arm: ExperimentArm) -> ExperimentState {
    ExperimentState::Assigned {
        label: "trial".into(),
        arm,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_experiment_fenced_cas_winner_is_sticky_across_store_reopen() {
    harnx_core::require_nextest();
    // Bind `_env` first: locals drop in reverse, so the lock outlives `fixture`.
    let Some(LeasedSession {
        _env,
        fixture,
        broker:
            Broker {
                store,
                _server,
                _dir,
                url,
            },
        key,
        lease,
    }) = leased_session().await
    else {
        return;
    };
    let (left, right) = tokio::join!(
        store.settle_pending_experiment(&key, &lease, assigned(ExperimentArm::Baseline)),
        store.settle_pending_experiment(&key, &lease, assigned(ExperimentArm::Variant)),
    );
    let left = left.unwrap();
    let right = right.unwrap();
    assert_eq!(
        experiment_state(&left.metadata).unwrap(),
        experiment_state(&right.metadata).unwrap()
    );
    // Live ownership checks renew the lease. A later observer can advance only
    // the diagnostic metadata fence while returning the same committed cohort.
    let durable = store.get(&key).await.unwrap().unwrap();
    assert_eq!(durable.revision, left.revision.max(right.revision));
    let winner = experiment_state(&left.metadata).unwrap();
    assert_eq!(experiment_state(&durable.metadata).unwrap(), winner);
    // A fresh connection/store/config has no process-local cohort to reuse.
    let client = async_nats::connect(&url).await.unwrap();
    let reopened = SessionMetadataStore::ensure(&async_nats::jetstream::new(client), 1)
        .await
        .unwrap();
    let prepared = prepare_activation_agent(&fixture.global(), &reopened, &key, &lease)
        .await
        .unwrap();
    prepared.agent_setup.unwrap();
    assert_eq!(experiment_state(&prepared.metadata).unwrap(), winner);
    let settled = store
        .settle_pending_experiment(&key, &lease, ExperimentState::None)
        .await
        .unwrap();
    assert_eq!(experiment_state(&settled.metadata).unwrap(), winner);
    store
        .patch_with_fence(&key, lease.fence_token() + 100_000, |_| Ok(()))
        .await
        .unwrap();
    assert!(store
        .settle_pending_experiment(&key, &lease, ExperimentState::None)
        .await
        .is_err());
    assert!(store
        .settle_pending_experiment(&key, &lease, ExperimentState::Pending)
        .await
        .is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_experiment_pending_load_failure_recovers_and_none_legacy_never_enroll() {
    harnx_core::require_nextest();
    // Bind `_env` first: locals drop in reverse, so the lock outlives `fixture`.
    let Some(LeasedSession {
        _env,
        fixture,
        broker:
            Broker {
                store,
                _server,
                _dir,
                url,
            },
        key,
        lease,
    }) = leased_session().await
    else {
        return;
    };
    let path = crate::config::Config::agent_file("tailored");
    std::fs::write(&path, "---\nmodel: [broken\n---\nbroken").unwrap();
    let failed = prepare_activation_agent(&fixture.global(), &store, &key, &lease)
        .await
        .unwrap();
    assert!(failed.agent_setup.is_err());
    assert!(failed.tool_servers().is_empty());
    assert_eq!(
        experiment_state(&store.get(&key).await.unwrap().unwrap().metadata).unwrap(),
        Some(ExperimentState::Pending)
    );
    std::fs::write(&path, "---\nmodel: openai:test-model\n---\nordinary").unwrap();
    let ordinary = prepare_activation_agent(&fixture.global(), &store, &key, &lease)
        .await
        .unwrap();
    ordinary.agent_setup.unwrap();
    assert_eq!(
        experiment_state(&ordinary.metadata).unwrap(),
        Some(ExperimentState::None)
    );
    std::fs::write(&path, DEFINITION).unwrap();
    let terminal = prepare_activation_agent(&fixture.global(), &store, &key, &lease)
        .await
        .unwrap();
    assert_eq!(
        experiment_state(&terminal.metadata).unwrap(),
        Some(ExperimentState::None)
    );
    let mut legacy = SessionMetadata::new(
        "legacy",
        SessionInitializer::named("tailored", Default::default()),
    );
    legacy
        .extensions
        .get_mut(SESSION_PROPERTIES_NAMESPACE)
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove(EXPERIMENT_PROPERTY);
    // Untrusted old values do not confer eligibility.
    legacy.extensions.insert(
        "dev.harnx.experiment".into(),
        serde_json::json!({"state":"pending"}),
    );
    store.create(&legacy).await.unwrap().unwrap();
    let legacy_lease = acquire_lease(&url, &legacy.storage_key(), "legacy-worker").await;
    let prepared = prepare_activation_agent(
        &fixture.global(),
        &store,
        &legacy.storage_key(),
        &legacy_lease,
    )
    .await
    .unwrap();
    prepared.agent_setup.unwrap();
    assert_eq!(experiment_state(&prepared.metadata).unwrap(), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_experiment_prepared_definition_is_stable_and_next_activation_reloads() {
    harnx_core::require_nextest();
    // Bind `_env` first: locals drop in reverse, so the lock outlives `fixture`.
    let Some(LeasedSession {
        _env,
        fixture,
        broker:
            Broker {
                store,
                _server,
                _dir,
                url: _,
            },
        key,
        lease,
    }) = leased_session().await
    else {
        return;
    };
    store
        .settle_pending_experiment(&key, &lease, assigned(ExperimentArm::Variant))
        .await
        .unwrap();
    let prepared = prepare_activation_agent(&fixture.global(), &store, &key, &lease)
        .await
        .unwrap();
    let prompt = prepared
        .per_session
        .read()
        .agent
        .as_ref()
        .unwrap()
        .instructions_template()
        .to_owned();
    assert!(prompt.contains("variant"));
    let path = crate::config::Config::agent_file("tailored");
    for definition in [
        "---\nmodel: openai:test-model\n---\nremoved",
        "---\nmodel: openai:test-model\nexperiment:\n  label: other\n  patches: '.instructions = \"wrong\"'\n---\nmismatch",
        DEFINITION,
    ] {
        std::fs::write(&path, definition).unwrap();
        assert_eq!(prepared.per_session.read().agent.as_ref().unwrap().instructions_template(), prompt);
        let next = prepare_activation_agent(&fixture.global(), &store, &key, &lease).await.unwrap();
        next.agent_setup.unwrap();
        assert_eq!(experiment_state(&next.metadata).unwrap(), Some(assigned(ExperimentArm::Variant)));
        let cfg = next.per_session.read();
        let agent = cfg.agent.as_ref().unwrap();
        assert_eq!(agent.experiment_telemetry().unwrap().applied, definition == DEFINITION);
    }
}

#[test]
fn experiment_sampling_candidates_reach_both_arms_without_changing_labels() {
    harnx_core::require_nextest();
    let _env = crate::test_environment::env_lock();
    let fixture = AgentFixture::open(DEFINITION);
    let config = fixture.global();
    let baseline =
        super::daemon::load_session_agent(&config, &fixture.metadata(&UserPrincipals::default()))
            .unwrap();
    assert_eq!(
        enrollment_candidate(&baseline, false),
        assigned(ExperimentArm::Baseline)
    );
    assert_eq!(
        enrollment_candidate(&baseline, true),
        assigned(ExperimentArm::Variant)
    );
}

/// A successor can own the lease without having advanced the metadata fence.
/// Both stale declaration enrollment and stale terminal-none selection must fail.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_experiment_lost_lease_before_successor_metadata_write_cannot_enroll() {
    harnx_core::require_nextest();
    let _env = crate::test_environment::env_lock_async().await;
    let fixture = AgentFixture::open(DEFINITION);
    let Some(Broker {
        store,
        _server,
        _dir,
        url,
    }) = broker().await
    else {
        return;
    };
    for (index, definition) in [DEFINITION, "---\nmodel: openai:test-model\n---\nordinary"]
        .into_iter()
        .enumerate()
    {
        std::fs::write(crate::config::Config::agent_file("tailored"), definition).unwrap();
        let metadata = SessionMetadata::new(
            format!("lost-lease-{index}"),
            SessionInitializer::named("tailored", Default::default()),
        );
        let key = metadata.storage_key();
        let initial = store.create(&metadata).await.unwrap().unwrap();
        let stale = acquire_lease(&url, &key, "stale").await;
        let client = async_nats::connect(&url).await.unwrap();
        let js = async_nats::jetstream::new(client);
        let cfg = NatsLeaseConfig::default();
        let bucket = crate::nats_lease::ensure_lease_bucket(&js, &cfg)
            .await
            .unwrap();
        let lease_key = cfg.key_for_session(&key);
        // Revoke the broker record, not the local lease: it still thinks it owns it.
        let revision = bucket.entry(&lease_key).await.unwrap().unwrap().revision;
        bucket
            .purge_expect_revision_with_ttl(
                &lease_key,
                revision,
                std::time::Duration::from_secs(30),
            )
            .await
            .unwrap();
        let successor = acquire_lease(&url, &key, "successor").await;
        assert!(stale.is_held());
        let before = store.get(&key).await.unwrap().unwrap();
        assert_eq!(before.revision, initial);
        assert_eq!(
            serde_json::to_value(&before.metadata).unwrap()["worker_fence_token"],
            0
        );
        let error = prepare_activation_agent(&fixture.global(), &store, &key, &stale)
            .await
            .err()
            .expect("stale owner must not settle pending");
        assert!(
            format!("{error:#}").contains("without live session lease ownership"),
            "{error:#}"
        );
        assert!(!stale.is_held());
        let after = store.get(&key).await.unwrap().unwrap();
        assert_eq!(after.revision, before.revision);
        assert_eq!(
            experiment_state(&after.metadata).unwrap(),
            Some(ExperimentState::Pending)
        );
        assert!(successor.revalidate_ownership().await.unwrap());
        // Recovery uses the successor's current definition, never stale terminal none.
        std::fs::write(crate::config::Config::agent_file("tailored"), DEFINITION).unwrap();
        let recovered = prepare_activation_agent(&fixture.global(), &store, &key, &successor)
            .await
            .unwrap();
        recovered.agent_setup.unwrap();
        assert!(
            matches!(experiment_state(&recovered.metadata).unwrap(), Some(ExperimentState::Assigned { label, .. }) if label == "trial")
        );
        successor.release().await.unwrap();
    }
}

const REQUIRED_BY_VARIANT: &str = "---\nmodel: openai:test-model\nvariables:\n  - name: color\n    description: Color\nexperiment:\n  label: trial\n  patches: '.variables = [{name: \"color\", description: \"Color\", default: \"teal\"}]'\n---\ncolor={{ color }}\n";

/// A required variable the baseline cannot supply must not block enrollment:
/// loading leaves it unresolved, the pending session settles, and only the
/// final composed treatment is validated, so the variant can supply it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_experiment_variant_supplies_required_variable_missing_from_baseline() {
    harnx_core::require_nextest();
    let _env = crate::test_environment::env_lock_async().await;
    let fixture = AgentFixture::open(REQUIRED_BY_VARIANT);
    let Some(Broker {
        store,
        _server,
        _dir,
        url,
    }) = broker().await
    else {
        return;
    };
    let session = |id: &str| {
        SessionMetadata::new(
            id,
            SessionInitializer::named("tailored", Default::default()),
        )
    };

    let pending = session("required-pending");
    let key = pending.storage_key();
    store.create(&pending).await.unwrap().unwrap();
    let lease = acquire_lease(&url, &key, "pending-worker").await;
    let prepared = prepare_activation_agent(&fixture.global(), &store, &key, &lease)
        .await
        .unwrap();
    let state = experiment_state(&prepared.metadata).unwrap();
    assert!(
        matches!(&state, Some(ExperimentState::Assigned { label, .. }) if label == "trial"),
        "missing baseline value must not leave the session pending: {state:?}"
    );
    assert_eq!(
        prepared.agent_setup.is_ok(),
        state == Some(assigned(ExperimentArm::Variant)),
        "only the variant can satisfy the required variable"
    );

    for (id, arm) in [
        ("required-variant", ExperimentArm::Variant),
        ("required-baseline", ExperimentArm::Baseline),
    ] {
        let metadata = session(id);
        let key = metadata.storage_key();
        store.create(&metadata).await.unwrap().unwrap();
        let lease = acquire_lease(&url, &key, id).await;
        store
            .settle_pending_experiment(&key, &lease, assigned(arm))
            .await
            .unwrap();
        let prepared = prepare_activation_agent(&fixture.global(), &store, &key, &lease)
            .await
            .unwrap();
        match arm {
            ExperimentArm::Variant => {
                prepared.agent_setup.unwrap();
                let cfg = prepared.per_session.read();
                let agent = cfg.agent.as_ref().unwrap();
                assert_eq!(
                    agent.interpolated_instructions().unwrap().trim(),
                    "color=teal"
                );
            }
            ExperimentArm::Baseline => {
                let error = format!("{:#}", prepared.agent_setup.unwrap_err());
                assert!(error.contains("required"), "{error}");
            }
        }
    }
}

/// Settlement can return metadata newer than the read used to load the
/// baseline. The treatment must use the settled variable values while keeping
/// the already-loaded definition.
#[test]
fn settled_metadata_variables_rebind_loaded_agent_without_reloading_definition() {
    harnx_core::require_nextest();
    let _env = crate::test_environment::env_lock();
    let fixture = AgentFixture::open(
        "---\nmodel: openai:test-model\nvariables:\n  - name: color\n    description: Color\n---\ncolor={{ color }}\n",
    );
    let config = fixture.global();
    let mut loaded_from = fixture.metadata(&UserPrincipals::default());
    loaded_from.variables.insert("color".into(), "blue".into());
    let loaded = super::daemon::load_session_agent(&config, &loaded_from).unwrap();
    // A definition edit after the load must not leak into this activation.
    std::fs::write(
        crate::config::Config::agent_file("tailored"),
        "---\nmodel: openai:test-model\n---\nreloaded\n",
    )
    .unwrap();
    let mut settled = loaded_from.clone();
    settled.variables.insert("color".into(), "green".into());
    super::activation_agent::install_settled_agent(&config, &settled, loaded).unwrap();
    let cfg = config.read();
    let agent = cfg.agent.as_ref().unwrap();
    assert_eq!(
        agent.interpolated_instructions().unwrap().trim(),
        "color=green"
    );
}

/// An agent that declares no variables passes settled metadata variables
/// through unchanged instead of resolving them against an empty definition.
#[test]
fn settled_metadata_variables_pass_through_when_agent_declares_none() {
    harnx_core::require_nextest();
    let _env = crate::test_environment::env_lock();
    let fixture = AgentFixture::open("---\nmodel: openai:test-model\n---\ncolor={{ color }}\n");
    let config = fixture.global();
    let mut loaded_from = fixture.metadata(&UserPrincipals::default());
    loaded_from.variables.insert("color".into(), "blue".into());
    let loaded = super::daemon::load_session_agent(&config, &loaded_from).unwrap();
    assert!(loaded.defined_variables().is_empty());
    let mut settled = loaded_from.clone();
    settled.variables.insert("color".into(), "green".into());
    super::activation_agent::install_settled_agent(&config, &settled, loaded).unwrap();
    let cfg = config.read();
    let agent = cfg.agent.as_ref().unwrap();
    assert_eq!(
        agent.interpolated_instructions().unwrap().trim(),
        "color=green"
    );
}
