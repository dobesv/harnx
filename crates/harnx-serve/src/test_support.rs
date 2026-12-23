use harnx_runtime::config::{Config, WorkingMode};
mod log_layout;
pub use log_layout::{assert_no_transcript, create_legacy_session, recorded_log_location};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        LazyLock, Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

static TEST_CONFIG_DIR_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
static TEST_CONFIG_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Worker-owned deadline receipt for deterministic terminal propagation tests.
pub fn timeout_terminal_message() -> String {
    harnx_runtime::TimeoutTerminal {
        scope: harnx_runtime::TimeoutScope::OuterRun,
        deadline: chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc),
        run_id: "timeout-test-run".into(),
        invocation_id: "timeout-test-invocation".into(),
    }
    .message()
}
pub struct TestConfigSandbox {
    _lock: std::sync::MutexGuard<'static, ()>,
    root: PathBuf,
    data_dir: PathBuf,
    state_dir: PathBuf,
    vars: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl TestConfigSandbox {
    // `new()` mutates global env vars and cwd-sensitive fixture layout; implicit Default would be surprising.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        let lock = TEST_CONFIG_DIR_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let root = unique_test_config_dir("test-support");
        let data_dir = root.join("data");
        let state_dir = root.join("state");

        fs::create_dir_all(root.join("clients")).expect("create clients dir");
        fs::create_dir_all(root.join("agents")).expect("create agents dir");
        fs::create_dir_all(&data_dir).expect("create data dir");
        fs::create_dir_all(&state_dir).expect("create state dir");
        fs::write(root.join("config.yaml"), "model: openai:gpt-4o\n").expect("write config");
        fs::write(
            root.join("clients/openai.yaml"),
            concat!(
                "type: openai\n",
                "api_key: sk-test\n",
                "models:\n",
                "  - name: gpt-4o\n",
                "    type: chat\n",
                "    max_input_tokens: 4096\n"
            ),
        )
        .expect("write openai client");

        let vars = vec![
            ("HARNX_CONFIG_DIR", std::env::var_os("HARNX_CONFIG_DIR")),
            ("HARNX_DATA_DIR", std::env::var_os("HARNX_DATA_DIR")),
            ("HARNX_STATE_DIR", std::env::var_os("HARNX_STATE_DIR")),
            // Saved so the `remove_var` below is restored on drop rather than
            // leaking the deletion to the rest of the process.
            ("HARNX_CONFIG_FILE", std::env::var_os("HARNX_CONFIG_FILE")),
            ("HARNX_WORKER_BIN", std::env::var_os("HARNX_WORKER_BIN")),
            ("HARNX_NATS_URL", std::env::var_os("HARNX_NATS_URL")),
            ("HARNX_NATS_TOKEN", std::env::var_os("HARNX_NATS_TOKEN")),
        ];
        unsafe {
            std::env::set_var("HARNX_CONFIG_DIR", &root);
            std::env::set_var("HARNX_DATA_DIR", &data_dir);
            std::env::set_var("HARNX_STATE_DIR", &state_dir);
            std::env::remove_var("HARNX_CONFIG_FILE");
        }

        Self {
            _lock: lock,
            root,
            data_dir,
            state_dir,
            vars,
        }
    }

    pub fn write_agent(&self, name: &str, prompt: &str) {
        self.write_agent_with_front_matter(name, "model: openai:gpt-4o", prompt);
    }

    /// Write the `users.yaml` the server loads user aliases from at build
    /// time. Only meaningful before `Server` is built: the alias snapshot is
    /// immutable after startup.
    // qual:test_helper — only the in-crate session-claim race tests use it.
    pub fn write_user_aliases(&self, body: &str) {
        fs::write(self.root.join("users.yaml"), body).expect("write users.yaml");
    }

    pub fn write_agent_with_front_matter(&self, name: &str, front_matter: &str, prompt: &str) {
        let body = format!("---\n{front_matter}\n---\n{prompt}\n");
        fs::write(self.root.join("agents").join(format!("{name}.md")), body).expect("write agent");
    }

    pub fn write_mock_openai_client(&self, api_base: &str) {
        const DEFAULT_TEST_CONTEXT: usize = 32_000;
        self.write_mock_openai_client_with_limit(api_base, DEFAULT_TEST_CONTEXT);
    }

    pub fn write_mock_openai_client_with_limit(&self, api_base: &str, input_limit: usize) {
        fs::write(
            self.root.join("config.yaml"),
            "save: false\nstream: true\nclient: mock\nmodel: mock:test\n",
        )
        .expect("write mock global config");
        fs::write(
            self.root.join("clients/mock.yaml"),
            format!(
                "type: openai-compatible\nname: mock\napi_base: {api_base:?}\napi_key: test-key\nmodels:\n  - name: test\n    max_input_tokens: {input_limit}\n    max_output_tokens: 1024\n"
            ),
        )
        .expect("write mock client config");
    }

    pub fn write_nats_server(&self, name: &str, body: &str) {
        let directory = self.root.join("nats_servers");
        fs::create_dir_all(&directory).expect("create NATS server config directory");
        fs::write(directory.join(format!("{name}.yaml")), body).expect("write NATS server config");
    }

    pub fn config(&self) -> Config {
        let prev = std::env::current_dir().expect("cwd");
        std::env::set_current_dir(&self.root).expect("switch cwd");
        let result = futures::executor::block_on(Config::init(WorkingMode::Cmd, false));
        std::env::set_current_dir(prev).expect("restore cwd");
        result.expect("load config")
    }
}

impl Drop for TestConfigSandbox {
    fn drop(&mut self) {
        for (key, value) in self.vars.iter().rev() {
            unsafe {
                if let Some(value) = value {
                    std::env::set_var(key, value);
                } else {
                    std::env::remove_var(key);
                }
            }
        }
        let _ = fs::remove_dir_all(&self.data_dir);
        let _ = fs::remove_dir_all(&self.state_dir);
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub struct NatsSessionSeed<'a> {
    pub agent: &'a str,
    pub session_id: &'a str,
    pub messages: &'a [harnx_core::message::Message],
}

/// Read the identity the serve handoff path would pass to its target prompt.
/// Integration tests use this with an isolated broker to verify stored identity
/// propagation without starting a worker or external model provider.
// qual:test_helper
pub async fn handoff_identity_for_test(
    config: &Config,
    cluster: &str,
    agent: &str,
    session_id: &str,
) -> anyhow::Result<(
    Option<String>,
    Option<harnx_core::user_principals::UserPrincipals>,
)> {
    let key = crate::session_actor::SessionKey::new(
        crate::session_actor::ResolvedAgentTarget::new(agent, cluster),
        session_id,
    );
    crate::session_actor::lookup_identity_for_tests(config, &key).await
}

/// Return whether the optional NATS test dependency is available.
///
/// Create the `TestConfigSandbox` before calling this, not after: the shared
/// local broker is located and registered through
/// `config_paths::nats_runtime_ports_file()`, which resolves under the state
/// dir the sandbox installs. A sandbox created after this call redirects the
/// config to a different state dir than the one the broker was registered
/// under, so the test either spawns a second broker or connects to the wrong
/// one.
pub async fn ensure_test_nats() -> bool {
    if let Err(error) =
        crate::ensure_frontend_nats_owner(harnx_runtime::config::LOCAL_CLUSTER_KEY).await
    {
        if error.to_string().contains("nats-server binary not found") {
            eprintln!("skipping NATS-backed harnx-serve test: {error}");
            return false;
        }
        panic!("local NATS owner: {error:#}");
    }
    true
}

/// Seed the local NATS store with a complete session for control-plane tests.
///
/// Returns `false` when the optional `nats-server` test dependency is not
/// installed, allowing NATS-backed tests to follow the workspace convention
/// of skipping on platforms whose CI jobs do not provide the binary.
pub async fn seed_nats_session(config: &Config, seed: NatsSessionSeed<'_>) -> bool {
    use harnx_core::session::SessionLogEntry;
    use harnx_runtime::{
        config::LOCAL_CLUSTER_KEY,
        nats_session_log::NatsSessionLog,
        nats_session_metadata::{SessionMetadata, SessionMetadataStore},
        SessionInitializer,
    };

    if !ensure_test_nats().await {
        return false;
    }
    let mut scoped = config.clone();
    scoped.use_agent_by_name(seed.agent).expect("seed agent");
    let jetstream = config
        .nats_jetstream(LOCAL_CLUSTER_KEY)
        .await
        .expect("local NATS context");
    let metadata_store = SessionMetadataStore::ensure(&jetstream, 1)
        .await
        .expect("session metadata store");
    metadata_store
        .create(&SessionMetadata::new(
            seed.session_id,
            SessionInitializer::from_config(&scoped).expect("session initializer"),
        ))
        .await
        .expect("create session metadata");
    let log = NatsSessionLog::new(
        jetstream.clone(),
        harnx_core::session_identity::session_key(Some(seed.agent), seed.session_id),
    )
    .with_replicas(1);
    for message in seed.messages {
        log.append_event_async(&SessionLogEntry::Message {
            id: message.id.clone(),
            role: message.role,
            content: message.content.clone(),
            timestamp: message.log_timestamp,
            fence_token: None,
        })
        .await
        .expect("append session message");
    }
    true
}

/// Select the `plain` sandbox agent and create empty NATS metadata for
/// `session`. Returns the scoped config and its local JetStream context.
/// The caller must already have checked `ensure_test_nats`.
// qual:test_helper
// qual:allow(complexity, error_handling) reason: "test setup failures should identify the failed step"
pub async fn create_plain_nats_session(
    sandbox: &TestConfigSandbox,
    session: &str,
) -> (Config, harnx_runtime::nats_event_sink::JetstreamContext) {
    use harnx_runtime::{
        config::LOCAL_CLUSTER_KEY,
        nats_session_metadata::{SessionMetadata, SessionMetadataStore},
        SessionInitializer,
    };

    sandbox.write_agent("plain", "Read history.");
    let mut config = sandbox.config();
    config
        .use_agent_by_name("plain")
        .expect("select plain sandbox agent");
    let js = config
        .nats_jetstream(LOCAL_CLUSTER_KEY)
        .await
        .expect("connect to local JetStream");
    SessionMetadataStore::ensure(&js, 1)
        .await
        .expect("create session metadata store")
        .create(&SessionMetadata::new(
            session,
            SessionInitializer::from_config(&config).expect("create session initializer"),
        ))
        .await
        .expect("create session metadata");
    (config, js)
}

pub fn unique_test_config_dir(scope: &str) -> PathBuf {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time after unix epoch")
        .as_nanos();
    let counter = TEST_CONFIG_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    canonicalize_for_env(std::env::temp_dir().join(format!(
        "harnx-serve-{scope}-{}-{timestamp}-{counter}",
        std::process::id()
    )))
}

fn canonicalize_for_env(path: PathBuf) -> PathBuf {
    path.parent()
        .and_then(canonicalize_existing_dir)
        .map(|parent| {
            parent.join(
                path.file_name()
                    .expect("temp dir path should include final component"),
            )
        })
        .unwrap_or(path)
}

fn canonicalize_existing_dir(path: &Path) -> Option<PathBuf> {
    fs::canonicalize(path).ok()
}

#[cfg(test)]
pub(crate) async fn wait_for_state(
    handle: &crate::session_actor::SessionHandle,
    description: &str,
    predicate: impl Fn(&crate::session_actor::SessionState) -> bool,
) -> crate::session_actor::SessionInfo {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            handle
                .tx
                .send(crate::session_actor::SessionCommand::Get { reply: reply_tx })
                .await
                .expect("send get");
            let info = reply_rx.await.expect("recv get reply");
            if predicate(&info.state) {
                return info;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for session to become {description}"))
}

/// Assert a closed SSE body has one terminal event and retains deadline details.
pub fn assert_sse_interrupt_terminal(body: &[u8], timeout: bool) {
    let events: Vec<serde_json::Value> = std::str::from_utf8(body)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str(data).unwrap())
        .collect();
    assert!(
        events.iter().any(|event| event["type"] == "RUN_STARTED"),
        "{events:?}"
    );
    let terminals: Vec<_> = events
        .iter()
        .filter(|event| matches!(event["type"].as_str(), Some("RUN_ERROR" | "RUN_FINISHED")))
        .collect();
    assert_eq!(terminals.len(), 1, "{events:?}");
    assert_eq!(
        terminals[0]["type"],
        if timeout { "RUN_ERROR" } else { "RUN_FINISHED" },
        "{events:?}"
    );
    if timeout {
        assert!(
            harnx_runtime::parse_timeout_terminal(terminals[0]["message"].as_str().unwrap())
                .is_some(),
            "{events:?}"
        );
    }
}
