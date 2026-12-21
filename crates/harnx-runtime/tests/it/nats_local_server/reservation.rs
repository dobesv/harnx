use super::*;
use anyhow::{Context, Result};
use harnx_runtime::config::{Agent, AgentConfig, Config, ConfigLock, NatsRouting};
use harnx_runtime::nats_local_server::LocalBrokerScope;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A frontend on the managed local broker whose agent's name is one byte
/// over the longest a cohort stream label allows.
fn unnamable_agent_frontend() -> (Config, String) {
    let name = "a".repeat(101);
    let mut config = Config::default();
    let mut agent = AgentConfig::from_prompt("");
    agent.set_name(&name);
    config.agent = Some(Agent::new(agent));
    config.nats_routing = NatsRouting::FrontendLocal;
    (config, name)
}

/// The local cluster retries a reservation while the broker it just started
/// settles, but an agent whose name can't form a stream label is refused on
/// every attempt: the refusal comes back at once, naming the agent and the
/// rule, instead of the reservation timeout 15 seconds later.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_local_server_reserve_refuses_an_unnamable_agent_at_once() -> Result<()> {
    require_nextest();
    if skip_without_nats_server() {
        return Ok(());
    }
    let (_directory, _guard) = isolated_data_dir();
    let mut scope = LocalBrokerScope::begin(Arc::new(|_| {}))?;
    let (config, name) = unnamable_agent_frontend();
    // Start the broker first, so the time measured is the reservation's.
    config
        .nats_jetstream(harnx_runtime::config::LOCAL_CLUSTER_KEY)
        .await?;
    let config = Arc::new(ConfigLock::new(config));

    let started = Instant::now();
    let error = tokio::time::timeout(
        Duration::from_secs(10),
        Config::reserve_new_session_id(&config),
    )
    .await
    .context("the reservation never returned")?
    .expect_err("an unnamable agent's session must be refused");
    let elapsed = started.elapsed();

    let message = format!("{error:#}");
    assert!(
        message.contains(&format!("cannot create a session for agent '{name}'")),
        "{message}"
    );
    assert!(message.contains("longer than 100 bytes"), "{message}");
    assert!(
        elapsed < Duration::from_secs(3),
        "the refusal took {elapsed:?}: {message}"
    );
    scope.shutdown().await?;
    Ok(())
}
