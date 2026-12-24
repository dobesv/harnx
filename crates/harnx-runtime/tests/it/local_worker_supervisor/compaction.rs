//! `.compact session` on a local session, from the frontend command to the
//! frontend's own worker.

use super::*;
use anyhow::{Context, Result};
use harnx_core::session::{CompactOutcome, SessionLogEntry};
use harnx_runtime::commands::run_command_with_output_and_local_worker;
use harnx_runtime::config::{Config, ConfigLock, GlobalConfig, WorkingMode};
use harnx_runtime::nats_session::CompactSubmit;
use harnx_runtime::nats_session_log::NatsSessionLog;
use harnx_runtime::SessionActivationRoute;

const AGENT: &str = "trivial";
const SESSION: &str = "local-compaction";
const TURN_BUDGET: Duration = Duration::from_secs(60);

type LocalWorker = Arc<tokio::sync::Mutex<Option<LocalWorkerSupervisor>>>;

struct Frontend {
    config: GlobalConfig,
    local_worker: LocalWorker,
    log: NatsSessionLog,
    mock: tokio::task::JoinHandle<()>,
    _environment: Vec<EnvGuard>,
    _root: tempfile::TempDir,
}

impl Frontend {
    /// A frontend with one completed turn in a local session, or `None`
    /// without the binaries the test needs.
    async fn start() -> Result<Option<Self>> {
        require_nextest();
        let Some(binary) = skip_without_binaries() else {
            return Ok(None);
        };
        let root = tempfile::tempdir()?;
        let mut environment = isolated_environment(root.path());
        environment.push(EnvGuard::set("HARNX_WORKER_BIN", &binary));
        let (api_base, mock) = start_repeating_mock_openai().await;
        write_compactable_agent_config(root.path(), &api_base)?;

        let mut config = Config::init(WorkingMode::Cmd, false).await?;
        config.apply_frontend_nats_routing();
        let config = Arc::new(ConfigLock::new(config));
        Config::use_agent(&config, AGENT, Some(SESSION), create_abort_signal()).await?;
        let local_worker = LocalWorker::default();
        run(&config, &local_worker, "first prompt").await?;

        let snapshot = config.read().clone();
        let log = NatsSessionLog::new(
            snapshot.nats_jetstream(LOCAL_CLUSTER_KEY).await?,
            harnx_core::session_identity::session_key(Some(AGENT), SESSION),
        );
        Ok(Some(Self {
            config,
            local_worker,
            log,
            mock,
            _environment: environment,
            _root: root,
        }))
    }

    async fn run(&self, line: &str) -> Result<()> {
        run(&self.config, &self.local_worker, line).await
    }

    async fn compact_outcomes(&self) -> Result<Vec<CompactOutcome>> {
        let entries = self.log.load_events_latest_async().await?;
        Ok(entries
            .into_iter()
            .filter_map(|(_, entry)| match entry {
                SessionLogEntry::CompactResult { outcome, .. } => Some(outcome),
                _ => None,
            })
            .collect())
    }

    /// `.compact session`, until a worker has compacted.
    async fn compact(&self) -> Result<()> {
        self.run(".compact session").await?;
        let outcomes = tokio::time::timeout(TURN_BUDGET, async {
            loop {
                let outcomes = self.compact_outcomes().await?;
                if !outcomes.is_empty() {
                    return anyhow::Ok(outcomes);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .context("no worker ran the compaction")??;
        assert_eq!(outcomes, [CompactOutcome::Compacted]);
        Ok(())
    }
}

impl Drop for Frontend {
    fn drop(&mut self) {
        self.mock.abort();
    }
}

/// The trivial agent, with a compaction agent that keeps no recent turns so a
/// single turn is enough to compact. The unrelated cluster is what makes the
/// command take its broker path instead of compacting in memory.
fn write_compactable_agent_config(root: &Path, api_base: &str) -> Result<()> {
    write_trivial_agent_config(root, api_base);
    let agents = root.join("config/agents");
    std::fs::write(
        agents.join("trivial.md"),
        "---\nmodel: mock:test\nstream: false\ncompaction_agent: summarizer\n---\nComplete the turn.\n",
    )?;
    std::fs::write(
        agents.join("summarizer.md"),
        "---\nmodel: mock:test\nstream: false\ncompaction_keep_recent_turns: 0\n---\nSummarize.\n",
    )?;
    let clusters = root.join("config/nats_servers");
    std::fs::create_dir_all(&clusters)?;
    std::fs::write(clusters.join("other.yaml"), "url: nats://127.0.0.1:1\n")?;
    Ok(())
}

async fn run(config: &GlobalConfig, local_worker: &LocalWorker, line: &str) -> Result<()> {
    let mut output = Vec::new();
    tokio::time::timeout(
        TURN_BUDGET,
        run_command_with_output_and_local_worker(
            config,
            create_abort_signal(),
            line,
            &mut output,
            local_worker,
        ),
    )
    .await
    .with_context(|| format!("{line:?} did not finish"))?
    .with_context(|| format!("{line:?} failed"))?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compact_command_runs_on_the_local_worker_and_admits_the_next_prompt() -> Result<()> {
    let Some(frontend) = Frontend::start().await? else {
        return Ok(());
    };
    frontend.compact().await?;
    frontend.run("second prompt").await
}

/// A request whose activation no worker will ever receive holds the session's
/// admission, so every prompt is refused. Compacting again has to get that
/// same request run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compacting_again_revives_a_request_whose_activation_was_lost() -> Result<()> {
    let Some(frontend) = Frontend::start().await? else {
        return Ok(());
    };
    // Nothing consumes the cluster-shared subject of the local cluster.
    let lost = NatsSession::from_global_config(
        NatsSessionConfig {
            cluster: LOCAL_CLUSTER_KEY.to_string(),
            initializer: harnx_runtime::SessionInitializer::named(AGENT, Default::default()),
            session_id: Some(SESSION.to_string()),
            activation_route: SessionActivationRoute::ClusterShared,
        },
        &frontend.config,
        create_abort_signal(),
    )
    .await?
    .with_external_admission()
    .request_compaction(None)
    .await?;
    assert!(matches!(lost, CompactSubmit::Submitted { .. }), "{lost:?}");
    let refused = frontend.run("refused prompt").await.unwrap_err();
    assert!(
        format!("{refused:#}").contains("session busy"),
        "{refused:#}"
    );

    frontend.compact().await?;
    frontend.run("second prompt").await
}
