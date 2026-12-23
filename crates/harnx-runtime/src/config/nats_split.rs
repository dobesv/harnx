//! NATS cluster config loading and connection helpers.
use super::*;
use anyhow::{bail, Context, Result};
use async_nats::jetstream;
use harnx_core::agent_config::AgentRole;
use harnx_nats_common::connect::{
    redacted_url, NatsEndpoint, HARNX_NATS_PASSWORD_ENV, HARNX_NATS_USER_ENV,
};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, path::Path};

use crate::nats_local_server::{connect_local_broker, LocalBrokerStatus};

type ResolvedNatsConnection<'a> = (Cow<'a, NatsServerConfig>, async_nats::Client);

/// Runtime role controlling the default NATS route for front-ends.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum NatsRouting {
    /// Worker/child routing that honors an injected local broker handoff.
    #[default]
    Default,
    /// Front-end routing that self-hosts the managed broker and worker for `__local__`.
    FrontendLocal,
    /// Front-end is a pure client of the named cluster; `__local__` is unavailable.
    Cluster(String),
}

/// Resolve the named-cluster selection from [`HARNX_NATS_SERVER_ENV`].
///
/// This is intentionally separate from the `HARNX_NATS_URL`/`HARNX_NATS_TOKEN`
/// handoff. Unset remains [`NatsRouting::Default`]; frontend bootstrap promotes
/// that result to [`NatsRouting::FrontendLocal`] while workers keep `Default`.
pub fn nats_routing_from_env() -> NatsRouting {
    std::env::var(HARNX_NATS_SERVER_ENV)
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .map_or(NatsRouting::Default, NatsRouting::Cluster)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteAgentEntry {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub role: AgentRole,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NatsServerConfig {
    #[serde(default)]
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// The NATS user to log in as, together with `password`. Not a harnx
    /// identity: that is `user_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Default identity for sessions created on this cluster, below explicit or inherited identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// JetStream replica count for buckets harnx creates on this cluster.
    /// Defaults to 1 when absent; see `docs/nats-ha.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replicas: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_cert: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_ca: Option<String>,
    /// Whether to ignore the peer addresses a clustered broker advertises in
    /// its INFO. Absent defers to the transport: ignored on a `ws://`/`wss://`
    /// URL, where those addresses bypass the WebSocket entry point, and
    /// honoured on `nats://`/`tls://`, where discovery is how a client finds
    /// the rest of the cluster. See `docs/nats-ha.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_discovered_servers: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<RemoteAgentEntry>,
}

impl NatsServerConfig {
    pub fn set_name(&mut self, name: impl Into<String>) {
        self.name = name.into();
    }

    /// The JetStream replica count to actually use for this cluster's
    /// buckets: the configured value, or 1 when unset.
    pub fn resolved_replicas(&self) -> usize {
        self.replicas.unwrap_or(1)
    }
}

/// Resolve the shared auto-managed plaintext broker without consulting operator env.
pub(crate) async fn resolve_managed_local_nats_server_config() -> Result<NatsServerConfig> {
    let (_, server, _) = connect_local_broker(None).await?;
    Ok(managed_local_config(server))
}

fn managed_local_config(server: LocalBrokerStatus) -> NatsServerConfig {
    NatsServerConfig {
        user_id: None,
        name: LOCAL_CLUSTER_KEY.to_string(),
        url: server.url,
        token: Some(server.token),
        user: None,
        password: None,
        replicas: None,
        tls: None,
        tls_cert: None,
        tls_key: None,
        tls_ca: None,
        ignore_discovered_servers: None,
        agents: vec![],
    }
}

/// Resolve connection details for the reserved shared-local cluster.
///
/// Front-ends and worker subprocesses use this helper as their single source
/// of dynamic config. A complete environment handoff takes precedence; without
/// one, details come from the auto-managed shared broker.
pub async fn resolve_local_nats_server_config() -> Result<NatsServerConfig> {
    match nats_server_from_env()? {
        Some(server) => Ok(server),
        None => resolve_managed_local_nats_server_config().await,
    }
}

/// The broker this process was handed in `HARNX_NATS_*`, or `None` when it was
/// handed none. Only a complete handoff can mean "this is a real cluster an
/// operator configured", so a URL with no login, or a login with no URL, is an
/// error. An operator whose broker needs no login says so with a token the
/// broker ignores.
///
/// Reads the variables through `NatsEndpoint::from_env`: a worker resolving its
/// own discovery client and the child tool and hook servers it spawns must
/// agree on the login, TLS and replicas, or the children can't reach the
/// broker, and an operator's typo has to fail loudly in both.
pub(crate) fn nats_server_from_env() -> Result<Option<NatsServerConfig>> {
    if std::env::var(HARNX_NATS_URL_ENV).is_err() {
        if let Some(name) = login_variable_set() {
            bail!("{name} is set without {HARNX_NATS_URL_ENV}");
        }
        return Ok(None);
    }
    let endpoint = NatsEndpoint::from_env()?;
    if !endpoint.has_login() {
        bail!(
            "{HARNX_NATS_URL_ENV} is set without a login: set {HARNX_NATS_TOKEN_ENV} (any value, \
             if the broker needs none), or {HARNX_NATS_USER_ENV} and {HARNX_NATS_PASSWORD_ENV}"
        );
    }
    Ok(Some(NatsServerConfig {
        user_id: None,
        name: LOCAL_CLUSTER_KEY.to_string(),
        url: endpoint.url,
        token: endpoint.token,
        user: endpoint.user,
        password: endpoint.password,
        replicas: endpoint.replicas,
        tls: endpoint.tls,
        tls_cert: endpoint.tls_cert,
        tls_key: endpoint.tls_key,
        tls_ca: endpoint.tls_ca,
        ignore_discovered_servers: endpoint.ignore_discovered_servers,
        agents: vec![],
    }))
}

/// The first login variable in this process's environment.
fn login_variable_set() -> Option<&'static str> {
    [
        HARNX_NATS_TOKEN_ENV,
        HARNX_NATS_USER_ENV,
        HARNX_NATS_PASSWORD_ENV,
    ]
    .into_iter()
    .find(|name| std::env::var_os(name).is_some())
}

impl Config {
    /// Identity default for a new session on `server`. Explicit initializer
    /// properties take precedence. Blank defaults are ignored; opaque IDs aren't trimmed.
    pub fn default_user_id(&self, server: Option<&NatsServerConfig>) -> Option<String> {
        server
            .filter(|server| server.name != LOCAL_CLUSTER_KEY)
            .and_then(|server| server.user_id.as_ref())
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                self.user_id
                    .as_ref()
                    .filter(|value| !value.trim().is_empty())
            })
            .cloned()
    }

    /// The operator identity CLI/TUI credential commands act for: the same
    /// default `harnx list`/session stamping uses, resolved for a cluster key.
    pub fn default_user_id_for_cluster(&self, cluster: &str) -> Option<String> {
        self.default_user_id(
            self.nats_servers
                .iter()
                .find(|server| server.name == cluster),
        )
    }

    pub fn load_nats_servers_from_dir(dir: &Path) -> Result<Vec<NatsServerConfig>> {
        if !dir.exists() {
            return Ok(vec![]);
        }

        let mut servers = Vec::new();
        for path in Self::sorted_yaml_files(dir)? {
            let stem = match path.file_stem().and_then(|s| s.to_str()) {
                Some(stem) if !stem.is_empty() => stem.to_string(),
                _ => continue,
            };

            let content = std::fs::read_to_string(&path)
                .with_context(|| format!("Failed to read NATS server config {}", path.display()))?;
            let mut server: NatsServerConfig =
                serde_yaml::from_str(&content).with_context(|| {
                    format!("Failed to parse NATS server config {}", path.display())
                })?;
            server.set_name(stem);
            Self::expand_nats_server_envs(&mut server);
            servers.push(server);
        }

        Ok(servers)
    }

    pub fn nats_server(&self, cluster_key: &str) -> Result<&NatsServerConfig> {
        self.nats_servers
            .iter()
            .find(|server| server.name == cluster_key)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "unknown NATS cluster '{}' (expected nats_servers/{}.yaml)",
                    cluster_key,
                    cluster_key
                )
            })
    }

    /// Apply the front-end-only NATS routing role from the process environment.
    pub fn apply_frontend_nats_routing(&mut self) {
        self.nats_routing = match nats_routing_from_env() {
            NatsRouting::Default => NatsRouting::FrontendLocal,
            routing => routing,
        };
        match &self.nats_routing {
            NatsRouting::FrontendLocal
                if std::env::var_os(HARNX_NATS_URL_ENV).is_some()
                    && std::env::var_os(HARNX_NATS_TOKEN_ENV).is_some() =>
            {
                log::info!(
                    "{HARNX_NATS_URL_ENV}/{HARNX_NATS_TOKEN_ENV} are ignored for frontend local routing; the local worker receives the elected broker endpoint"
                );
            }
            NatsRouting::Cluster(cluster) => {
                log::info!(
                    "routing bare agents to NATS cluster '{}'; local agents disabled",
                    cluster
                );
            }
            NatsRouting::Default | NatsRouting::FrontendLocal => {}
        }
    }

    /// Cluster key used when an agent reference doesn't name one explicitly.
    pub fn default_cluster_key(&self) -> &str {
        match &self.nats_routing {
            NatsRouting::Default | NatsRouting::FrontendLocal => LOCAL_CLUSTER_KEY,
            NatsRouting::Cluster(cluster) => cluster,
        }
    }

    /// Returns `Some(cluster)` when in cluster-client mode, `None` otherwise.
    ///
    /// Use for display normalization: agents on the default cluster are shown
    /// without the `@<cluster>` suffix since it's implied by the routing.
    pub fn default_cluster_for_display(&self) -> Option<&str> {
        match &self.nats_routing {
            NatsRouting::Cluster(cluster) => Some(cluster),
            NatsRouting::Default | NatsRouting::FrontendLocal => None,
        }
    }

    /// Resolve one cluster's config, whether it's a reserved dynamic identity
    /// (`LOCAL_CLUSTER_KEY`) or a `nats_servers/<cluster_key>.yaml` entry.
    ///
    /// `pub(crate)` rather than private: `nats_worker::daemon` needs the
    /// resolved `replicas` value before it connects, not just a client.
    pub(crate) async fn resolve_nats_server<'a>(
        &'a self,
        cluster_key: &str,
    ) -> Result<Cow<'a, NatsServerConfig>> {
        if cluster_key == LOCAL_CLUSTER_KEY {
            // Reserved dynamic identity wins even if a file named
            // nats_servers/__local__.yaml was loaded. Workers keep the default
            // role so their injected HARNX_NATS_URL/TOKEN handoff reaches this path.
            return match &self.nats_routing {
                NatsRouting::Default => {
                    Ok(Cow::Owned(resolve_local_nats_server_config().await?))
                }
                NatsRouting::FrontendLocal => Ok(Cow::Owned(
                    resolve_managed_local_nats_server_config().await?,
                )),
                NatsRouting::Cluster(cluster) => bail!(
                    "local agents are unavailable when {HARNX_NATS_SERVER_ENV} is set (cluster '{cluster}'); address an agent as <agent>@{cluster} or unset {HARNX_NATS_SERVER_ENV}"
                ),
            };
        }
        self.nats_server(cluster_key).map(Cow::Borrowed)
    }

    /// The JetStream replica count to use for this cluster's buckets.
    ///
    /// Resolves the reserved `__local__` identity the same way
    /// [`Config::nats_client`] does, so it also covers front-end local
    /// routing of `__local__` to a managed or external cluster. Unlike
    /// `nats_server(cluster).resolved_replicas()`, it does not fail for
    /// `__local__`.
    pub async fn resolve_nats_replicas(&self, cluster_key: &str) -> Result<usize> {
        Ok(self
            .resolve_nats_server(cluster_key)
            .await?
            .resolved_replicas())
    }

    /// Type-erased box: resolving the local cluster may start or join the
    /// shared broker, and the connect chain's future (async-nats connect
    /// into the rustls ECH types) is deep enough that a concrete future
    /// here pushes dependent crates' auto-trait evaluation past the
    /// recursion limit (E0275). Erasing the type cuts that chain for every
    /// caller. `Client` is owned, so no borrow escapes the box.
    ///
    /// Every call opens a fresh connection unless the process called
    /// [`share_nats_clients`](super::share_nats_clients) (only `harnx serve`
    /// does), which shares one client per distinct named-cluster server.
    /// Managed-local connections are never shared. Fine for
    /// one-shot startup connects; hot paths (per-lookup freshness probes,
    /// per-dispatch, per-completion checks) must reuse an existing client
    /// (`jetstream::Context` or provider snapshot) instead. A connect costs
    /// hundreds of milliseconds (~213 ms measured locally), and PR #2835's
    /// per-probe connects added ~1.3 s to delegated child dispatch — enough
    /// to push a macOS CI test past its inherited 5 s deadline.
    pub fn nats_client<'a>(
        &'a self,
        cluster_key: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<async_nats::Client>> + Send + 'a>>
    {
        self.nats_client_with_abort(cluster_key, None)
    }

    /// Open a client with optional wait-only cancellation. Managed-local
    /// acquisition and recovery remain owned by the process broker scope.
    pub fn nats_client_with_abort<'a>(
        &'a self,
        cluster_key: &'a str,
        abort: Option<&'a AbortSignal>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<async_nats::Client>> + Send + 'a>>
    {
        Box::pin(async move {
            let (_, client) = self.resolve_nats_connection(cluster_key, abort).await?;
            Ok(client)
        })
    }

    // Keep async-nats's dial future out of the frame of session creation and
    // other callers. Those paths run on small worker stacks in debug builds.
    pub(crate) fn resolve_nats_connection<'a>(
        &'a self,
        cluster_key: &'a str,
        abort: Option<&'a AbortSignal>,
    ) -> futures_util::future::BoxFuture<'a, Result<ResolvedNatsConnection<'a>>> {
        Box::pin(async move {
            if let Some((config, client)) = self.prepare_managed_local(cluster_key, abort).await? {
                return Ok((Cow::Owned(config), client));
            }
            // Named clusters and explicit worker handoffs keep their original
            // connection behavior, including on resume after a turn abort.
            let server = self.resolve_nats_server(cluster_key).await?;
            let client = if super::shared_nats_clients::nats_clients_shared() {
                super::shared_nats_clients::shared_nats_client(&server, || {
                    let owned = server.clone().into_owned();
                    async move { Self::connect_nats_server(&owned).await }
                })
                .await
            } else {
                Self::connect_nats_server(&server).await
            }
            .with_context(|| {
                format!(
                    "Failed to connect to NATS cluster '{}' at '{}'",
                    cluster_key,
                    redacted_url(&server.url)
                )
            })?;
            Ok((server, client))
        })
    }

    /// Acquire an authenticated client before a bounded operation. Pass this
    /// same client into the operation so there is no second readiness race.
    /// Named clusters and explicit worker handoffs keep their original budget.
    pub(super) async fn prepare_managed_local(
        &self,
        cluster: &str,
        abort: Option<&AbortSignal>,
    ) -> Result<Option<(NatsServerConfig, async_nats::Client)>> {
        if cluster != LOCAL_CLUSTER_KEY || !self.uses_managed_local() {
            return Ok(None);
        }
        let (_, server, client) = connect_local_broker(abort).await?;
        Ok(Some((managed_local_config(server), client)))
    }

    fn uses_managed_local(&self) -> bool {
        match self.nats_routing {
            NatsRouting::FrontendLocal => true,
            NatsRouting::Default => {
                std::env::var(HARNX_NATS_URL_ENV).is_err() && login_variable_set().is_none()
            }
            NatsRouting::Cluster(_) => false,
        }
    }

    pub async fn nats_jetstream(&self, cluster_key: &str) -> Result<jetstream::Context> {
        let client = self.nats_client(cluster_key).await?;
        Ok(jetstream::new(client))
    }

    pub async fn connect_nats_server(server: &NatsServerConfig) -> Result<async_nats::Client> {
        NatsEndpoint::from(server).connect().await.with_context(|| {
            format!(
                "Failed to connect to NATS cluster at '{}'",
                redacted_url(&server.url)
            )
        })
    }

    pub async fn nats_kv_bucket(
        &self,
        cluster_key: &str,
        bucket: &str,
    ) -> Result<jetstream::kv::Store> {
        let js = self.nats_jetstream(cluster_key).await?;
        js.get_key_value(bucket)
            .await
            .with_context(|| format!("Failed to open NATS KV bucket '{}'", bucket))
    }

    pub(super) fn expand_nats_server_envs(server: &mut NatsServerConfig) {
        for (_, value) in env_expanded_fields_mut(server) {
            if let Some(value) = value {
                *value = expand_env_string(value);
            }
        }
    }

    /// Each field of `server`, as written before expansion, that loading
    /// would leave unexpanded, by key, with the variables it names that
    /// aren't set in this process and have no `:-` default.
    pub(crate) fn unset_nats_server_envs(
        server: &NatsServerConfig,
    ) -> Vec<(&'static str, Vec<String>)> {
        let mut server = server.clone();
        env_expanded_fields_mut(&mut server)
            .into_iter()
            .filter_map(|(key, value)| Some((key, unset_env_vars(value?))))
            .filter(|(_, unset)| !unset.is_empty())
            .collect()
    }
}

/// Convert a config-file cluster entry into the connect-options builder
/// shared with the standalone tool servers.
impl From<&NatsServerConfig> for NatsEndpoint {
    fn from(server: &NatsServerConfig) -> Self {
        Self {
            name: server.name.clone(),
            url: server.url.clone(),
            token: server.token.clone(),
            user: server.user.clone(),
            password: server.password.clone(),
            replicas: server.replicas,
            tls: server.tls,
            tls_cert: server.tls_cert.clone(),
            tls_key: server.tls_key.clone(),
            tls_ca: server.tls_ca.clone(),
            ignore_discovered_servers: server.ignore_discovered_servers,
        }
    }
}

/// The fields of a NATS server config whose `$VAR` references are expanded
/// when the file loads, by key.
fn env_expanded_fields_mut(
    server: &mut NatsServerConfig,
) -> [(&'static str, Option<&mut String>); 8] {
    [
        ("url", Some(&mut server.url)),
        ("token", server.token.as_mut()),
        ("user", server.user.as_mut()),
        ("password", server.password.as_mut()),
        ("user_id", server.user_id.as_mut()),
        ("tls_cert", server.tls_cert.as_mut()),
        ("tls_key", server.tls_key.as_mut()),
        ("tls_ca", server.tls_ca.as_mut()),
    ]
}

fn expand_env_string(value: &str) -> String {
    shellexpand::env(value).map_or_else(|_| value.to_string(), |expanded| expanded.into_owned())
}

/// The variables `expand_env_string` would fail on, in order. Expansion
/// stops at the first, so each one found is treated as set on the next pass
/// to reach the rest.
fn unset_env_vars(value: &str) -> Vec<String> {
    let mut unset: Vec<String> = Vec::new();
    while let Err(error) = shellexpand::env_with_context(value, |name| {
        if unset.iter().any(|found| found == name) {
            return Ok(Some(String::new()));
        }
        std::env::var(name).map(Some)
    }) {
        unset.push(error.var_name);
    }
    unset
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::{env_lock, env_lock_async, EnvGuard};
    use harnx_nats_common::connect::HARNX_NATS_TLS_ENV;

    /// Assert a resolved server matches the expected dynamic-local identity
    /// (reserved name, url, token) and routes through the authenticated path.
    /// Uses a single tuple comparison so the check reads as one assertion.
    fn assert_authenticated_local_server(server: &NatsServerConfig, url: &str, token: &str) {
        let actual = (
            server.name.as_str(),
            server.url.as_str(),
            server.token.as_deref(),
        );
        assert_eq!(actual, (LOCAL_CLUSTER_KEY, url, Some(token)));
    }

    fn assert_managed_local_server(server: &NatsServerConfig, operator_url: &str) {
        assert_ne!(server.url, operator_url);
        assert!(server.url.starts_with("nats://"));
        let transport = (
            server.name.as_str(),
            server.token.is_some(),
            server.replicas,
            server.tls,
            server.tls_cert.as_deref(),
            server.tls_key.as_deref(),
            server.tls_ca.as_deref(),
            server.ignore_discovered_servers,
        );
        assert_eq!(
            transport,
            (LOCAL_CLUSTER_KEY, true, None, None, None, None, None, None)
        );
    }

    fn nats_server_available() -> bool {
        std::env::var_os("NATS_SERVER_BIN")
            .map(std::path::PathBuf::from)
            .is_some_and(|path| path.is_file())
            || which::which("nats-server").is_ok()
    }

    /// Assert a resolved server is a borrowed file-backed cluster entry with
    /// the expected name/url/token. One tuple comparison plus the borrow check
    /// keeps the call site to a single logical assertion. Takes the `Cow` by
    /// value so it can check the borrow without a `&Cow` (clippy::ptr_arg).
    fn assert_borrowed_named_server(
        server: Cow<'_, NatsServerConfig>,
        name: &str,
        url: &str,
        token: &str,
    ) {
        assert!(
            matches!(server, Cow::Borrowed(_)),
            "named cluster must borrow the loaded config, not own a dynamic one"
        );
        let actual = (
            server.name.as_str(),
            server.url.as_str(),
            server.token.as_deref(),
        );
        assert_eq!(actual, (name, url, Some(token)));
    }

    /// Assert an error message mentions each expected substring. Keeps the
    /// per-test assertion blocks small and states intent in one call.
    fn assert_error_mentions(error: &str, expected: &[&str]) {
        for needle in expected {
            assert!(
                error.contains(needle),
                "expected error to mention {needle:?}, got: {error}"
            );
        }
    }

    #[test]
    fn default_user_id_prefers_destination_cluster_and_ignores_blank_defaults() {
        harnx_core::require_nextest();
        let mut config = Config {
            data: ConfigData {
                user_id: Some("global-owner".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut server: NatsServerConfig = serde_yaml::from_str(
            "name: destination\nurl: nats://localhost:4222\nuser_id: cluster-owner\n",
        )
        .unwrap();
        assert_eq!(
            config.default_user_id(Some(&server)).as_deref(),
            Some("cluster-owner")
        );
        assert_eq!(
            config.default_user_id(None).as_deref(),
            Some("global-owner")
        );
        for blank in [None, Some("".into()), Some(" \t ".into())] {
            server.user_id = blank;
            assert_eq!(
                config.default_user_id(Some(&server)).as_deref(),
                Some("global-owner")
            );
        }
        server.user_id = Some("cluster-owner".into());
        server.name = LOCAL_CLUSTER_KEY.into();
        assert_eq!(
            config.default_user_id(Some(&server)).as_deref(),
            Some("global-owner")
        );
        config.user_id = Some(" \t ".into());
        assert_eq!(config.default_user_id(None), None);
        assert_eq!(config.default_user_id(Some(&server)), None);

        server.name = "destination".into();
        server.user_id = Some(" opaque owner ".into());
        config.nats_servers.push(server);
        assert_eq!(
            config.default_user_id_for_cluster("destination").as_deref(),
            Some(" opaque owner ")
        );
        assert_eq!(config.default_user_id_for_cluster("absent"), None);
    }

    #[test]
    fn routing_role_resolves_from_environment() {
        harnx_core::require_nextest();
        let _lock = env_lock();
        let _unset = EnvGuard::remove(HARNX_NATS_SERVER_ENV);
        assert_eq!(nats_routing_from_env(), NatsRouting::Default);

        {
            let _remote = EnvGuard::new(HARNX_NATS_SERVER_ENV, "  remote  ");
            assert_eq!(
                nats_routing_from_env(),
                NatsRouting::Cluster("remote".to_string())
            );
        }

        let _whitespace = EnvGuard::new(HARNX_NATS_SERVER_ENV, " \t ");
        assert_eq!(nats_routing_from_env(), NatsRouting::Default);
    }

    #[test]
    fn frontend_routing_defaults_to_managed_local_and_preserves_cluster_mode() {
        harnx_core::require_nextest();
        let _lock = env_lock();
        let _unset = EnvGuard::remove(HARNX_NATS_SERVER_ENV);
        let mut config = Config::default();
        config.apply_frontend_nats_routing();
        assert_eq!(config.nats_routing, NatsRouting::FrontendLocal);

        let _cluster = EnvGuard::new(HARNX_NATS_SERVER_ENV, "remote");
        config.apply_frontend_nats_routing();
        assert_eq!(
            config.nats_routing,
            NatsRouting::Cluster("remote".to_string())
        );
    }

    #[test]
    fn routing_role_selects_default_cluster_key() {
        let default_config = Config::default();
        assert_eq!(default_config.default_cluster_key(), LOCAL_CLUSTER_KEY);

        let frontend_config = Config {
            nats_routing: NatsRouting::FrontendLocal,
            ..Config::default()
        };
        assert_eq!(frontend_config.default_cluster_key(), LOCAL_CLUSTER_KEY);

        let cluster_config = Config {
            nats_routing: NatsRouting::Cluster("remote".to_string()),
            ..Config::default()
        };
        assert_eq!(cluster_config.default_cluster_key(), "remote");
    }

    #[tokio::test]
    async fn frontend_local_ignores_operator_handoff_and_default_without_handoff_is_managed() {
        harnx_core::require_nextest();
        if !nats_server_available() {
            eprintln!("skipping: nats-server binary not found");
            return;
        }
        let _lock = env_lock_async().await;
        let root = tempfile::tempdir().expect("isolated local broker environment");
        let config_dir = root.path().join("config");
        let data_dir = root.path().join("data");
        let state_dir = root.path().join("state");
        for directory in [&config_dir, &data_dir, &state_dir] {
            std::fs::create_dir_all(directory).expect("create isolated broker directory");
        }
        let _config_dir = EnvGuard::new("HARNX_CONFIG_DIR", &config_dir);
        let _data_dir = EnvGuard::new("HARNX_DATA_DIR", &data_dir);
        let _state_dir = EnvGuard::new("HARNX_STATE_DIR", &state_dir);
        let operator_url = "tls://operator.example:4222";
        let _url = EnvGuard::new(HARNX_NATS_URL_ENV, operator_url);
        let _token = EnvGuard::new(HARNX_NATS_TOKEN_ENV, "operator-token");
        let _tls = EnvGuard::new(HARNX_NATS_TLS_ENV, "true");
        let frontend = Config {
            nats_routing: NatsRouting::FrontendLocal,
            ..Config::default()
        };

        let resolved = frontend
            .resolve_nats_server(LOCAL_CLUSTER_KEY)
            .await
            .expect("frontend local routing must ignore operator handoff");
        assert_managed_local_server(&resolved, operator_url);

        let _without_url = EnvGuard::remove(HARNX_NATS_URL_ENV);
        let _without_token = EnvGuard::remove(HARNX_NATS_TOKEN_ENV);
        let default_config = Config::default();
        let resolved = default_config
            .resolve_nats_server(LOCAL_CLUSTER_KEY)
            .await
            .expect("default routing without a handoff must use managed local broker");
        assert_managed_local_server(&resolved, operator_url);
    }

    #[tokio::test]
    async fn local_cluster_resolution_obeys_routing_role() {
        harnx_core::require_nextest();
        let cluster_config = Config {
            nats_routing: NatsRouting::Cluster("remote".to_string()),
            ..Config::default()
        };
        let error = cluster_config
            .resolve_nats_server(LOCAL_CLUSTER_KEY)
            .await
            .expect_err("cluster routing must disable the reserved local route");
        assert_error_mentions(&error.to_string(), &["remote", "<agent>@remote"]);

        let _lock = env_lock_async().await;
        let _url = EnvGuard::new(HARNX_NATS_URL_ENV, "nats://127.0.0.1:4555");
        let _token = EnvGuard::new(HARNX_NATS_TOKEN_ENV, "handoff-token");
        let _replicas = EnvGuard::remove(HARNX_NATS_REPLICAS_ENV);
        let default_config = Config::default();
        let local = default_config
            .resolve_nats_server(LOCAL_CLUSTER_KEY)
            .await
            .expect("default routing must retain dynamic local resolution");
        assert_authenticated_local_server(&local, "nats://127.0.0.1:4555", "handoff-token");
    }

    #[tokio::test]
    async fn named_cluster_resolution_is_unaffected_by_routing_role() {
        harnx_core::require_nextest();
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("other.yaml"),
            "url: nats://other.example:4222\ntoken: other-token\n",
        )
        .unwrap();
        let config = Config {
            nats_servers: Config::load_nats_servers_from_dir(directory.path()).unwrap(),
            nats_routing: NatsRouting::Cluster("remote".to_string()),
            ..Config::default()
        };

        let server = config.resolve_nats_server("other").await.unwrap();

        assert_borrowed_named_server(server, "other", "nats://other.example:4222", "other-token");
    }

    #[test]
    fn clone_and_session_fork_inherit_routing_role() {
        let config = Config {
            nats_routing: NatsRouting::Cluster("remote".to_string()),
            ..Config::default()
        };

        assert_eq!(config.clone().nats_routing, config.nats_routing);
        assert_eq!(
            config.fork_session_scope().nats_routing,
            config.nats_routing
        );
    }

    #[tokio::test]
    async fn local_cluster_env_handoff_builds_authenticated_dynamic_config() {
        harnx_core::require_nextest();
        let _lock = env_lock_async().await;
        let _url = EnvGuard::new(
            HARNX_NATS_URL_ENV,
            std::path::Path::new("nats://127.0.0.1:4555"),
        );
        let _token = EnvGuard::new(HARNX_NATS_TOKEN_ENV, std::path::Path::new("handoff-token"));

        let server = resolve_local_nats_server_config().await.unwrap();

        assert_authenticated_local_server(&server, "nats://127.0.0.1:4555", "handoff-token");
    }

    /// An operator's typo in `HARNX_NATS_REPLICAS` (e.g. "3x") must fail
    /// startup loudly, not silently resolve to a single-replica bucket.
    #[tokio::test]
    async fn local_cluster_env_handoff_rejects_an_unparseable_replicas_value() {
        harnx_core::require_nextest();
        let _lock = env_lock_async().await;
        let _url = EnvGuard::new(
            HARNX_NATS_URL_ENV,
            std::path::Path::new("nats://127.0.0.1:4555"),
        );
        let _token = EnvGuard::new(HARNX_NATS_TOKEN_ENV, std::path::Path::new("handoff-token"));
        let _replicas = EnvGuard::new(HARNX_NATS_REPLICAS_ENV, std::path::Path::new("3x"));

        let error = resolve_local_nats_server_config()
            .await
            .expect_err("an unparseable replicas value must not default to 1");

        assert_error_mentions(&error.to_string(), &["HARNX_NATS_REPLICAS"]);
    }

    /// A worker on a TLS cluster must be able to discover tool servers
    /// over TLS too: `resolve_local_nats_server_config` backs
    /// `NatsToolProvider` discovery (calls
    /// `config.nats_client(LOCAL_CLUSTER_KEY)`), so it must read the same
    /// `HARNX_NATS_TLS*` variables `NatsEndpoint::from_env` does, or that
    /// discovery silently stays plaintext regardless of cluster config.
    #[tokio::test]
    async fn local_cluster_env_handoff_carries_tls_settings() {
        harnx_core::require_nextest();
        let _lock = env_lock_async().await;
        let _url = EnvGuard::new(
            HARNX_NATS_URL_ENV,
            std::path::Path::new("tls://127.0.0.1:4555"),
        );
        let _token = EnvGuard::new(HARNX_NATS_TOKEN_ENV, std::path::Path::new("handoff-token"));
        let _tls = EnvGuard::new("HARNX_NATS_TLS", std::path::Path::new("true"));
        let _cert = EnvGuard::new(
            "HARNX_NATS_TLS_CERT",
            std::path::Path::new("/tmp/client-cert.pem"),
        );
        let _key = EnvGuard::new(
            "HARNX_NATS_TLS_KEY",
            std::path::Path::new("/tmp/client-key.pem"),
        );
        let _ca = EnvGuard::new("HARNX_NATS_TLS_CA", std::path::Path::new("/tmp/ca.pem"));

        let server = resolve_local_nats_server_config().await.unwrap();

        let actual = (
            server.tls,
            server.tls_cert.as_deref(),
            server.tls_key.as_deref(),
            server.tls_ca.as_deref(),
        );
        assert_eq!(
            actual,
            (
                Some(true),
                Some("/tmp/client-cert.pem"),
                Some("/tmp/client-key.pem"),
                Some("/tmp/ca.pem"),
            )
        );
    }

    /// On a broker that names its users, a user is the whole login: a worker
    /// must not also need a token that nothing checks.
    #[tokio::test]
    async fn local_cluster_env_handoff_takes_a_user_instead_of_a_token() {
        harnx_core::require_nextest();
        let _lock = env_lock_async().await;
        let _url = EnvGuard::new(HARNX_NATS_URL_ENV, "nats://127.0.0.1:4555");
        let _no_token = EnvGuard::remove(HARNX_NATS_TOKEN_ENV);
        {
            let _user = EnvGuard::new(HARNX_NATS_USER_ENV, "app");
            let _password = EnvGuard::new(HARNX_NATS_PASSWORD_ENV, "hunter2");
            let server = resolve_local_nats_server_config().await.unwrap();
            assert_eq!(server.user.as_deref(), Some("app"));
            assert_eq!(server.password.as_deref(), Some("hunter2"));
            assert_eq!(server.token, None);
        }

        let error = resolve_local_nats_server_config().await.unwrap_err();
        assert_error_mentions(
            &format!("{error:#}"),
            &[HARNX_NATS_TOKEN_ENV, HARNX_NATS_USER_ENV],
        );

        let in_url = "nats://app:hunter2@127.0.0.1:4555";
        let _url = EnvGuard::new(HARNX_NATS_URL_ENV, in_url);
        let server = resolve_local_nats_server_config().await.unwrap();
        assert_eq!(server.url, in_url);

        let _no_url = EnvGuard::remove(HARNX_NATS_URL_ENV);
        let _user = EnvGuard::new(HARNX_NATS_USER_ENV, "app");
        assert!(!Config::default().uses_managed_local());
        let error = resolve_local_nats_server_config().await.unwrap_err();
        assert_error_mentions(
            &format!("{error:#}"),
            &[HARNX_NATS_USER_ENV, HARNX_NATS_URL_ENV],
        );
    }

    #[tokio::test]
    async fn local_cluster_dynamic_resolution_wins_over_reserved_yaml_entry() {
        harnx_core::require_nextest();
        let _lock = env_lock_async().await;
        let _url = EnvGuard::new(
            HARNX_NATS_URL_ENV,
            std::path::Path::new("nats://127.0.0.1:4666"),
        );
        let _token = EnvGuard::new(HARNX_NATS_TOKEN_ENV, std::path::Path::new("dynamic-token"));
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("__local__.yaml"),
            "url: nats://static.invalid:4222\ntoken: static-token\n",
        )
        .unwrap();
        let config = Config {
            nats_servers: Config::load_nats_servers_from_dir(directory.path()).unwrap(),
            ..Config::default()
        };
        assert_eq!(
            config.nats_server(LOCAL_CLUSTER_KEY).unwrap().url,
            "nats://static.invalid:4222"
        );

        let server = config.resolve_nats_server(LOCAL_CLUSTER_KEY).await.unwrap();

        assert_eq!(server.url, "nats://127.0.0.1:4666");
        assert_eq!(server.token.as_deref(), Some("dynamic-token"));
        assert!(matches!(server, Cow::Owned(_)));
    }

    #[test]
    fn expand_nats_server_envs_expands_secret_fields() {
        let _lock = env_lock();
        let _token = EnvGuard::new("NATS_TOKEN", std::path::Path::new("secret-token"));
        let _user = EnvGuard::new("NATS_USER", std::path::Path::new("app"));
        let _password = EnvGuard::new("NATS_PASSWORD", std::path::Path::new("hunter2"));
        let _cert = EnvGuard::new("NATS_CERT", std::path::Path::new("/tmp/client-cert.pem"));
        let _key = EnvGuard::new("NATS_KEY", std::path::Path::new("/tmp/client-key.pem"));
        let _ca = EnvGuard::new("NATS_CA", std::path::Path::new("/tmp/ca.pem"));

        let mut server = NatsServerConfig {
            user_id: None,
            name: "local".into(),
            url: "nats://${NATS_TOKEN}@localhost:4222".into(),
            token: Some("${NATS_TOKEN}".into()),
            user: Some("${NATS_USER}".into()),
            password: Some("${NATS_PASSWORD}".into()),
            replicas: None,
            tls: Some(true),
            tls_cert: Some("${NATS_CERT}".into()),
            tls_key: Some("${NATS_KEY}".into()),
            tls_ca: Some("${NATS_CA}".into()),
            ignore_discovered_servers: None,
            agents: vec![],
        };
        Config::expand_nats_server_envs(&mut server);

        assert_eq!(server.url, "nats://secret-token@localhost:4222");
        assert_eq!(server.token.as_deref(), Some("secret-token"));
        assert_eq!(server.user.as_deref(), Some("app"));
        assert_eq!(server.password.as_deref(), Some("hunter2"));
        assert_eq!(server.tls_cert.as_deref(), Some("/tmp/client-cert.pem"));
        assert_eq!(server.tls_key.as_deref(), Some("/tmp/client-key.pem"));
        assert_eq!(server.tls_ca.as_deref(), Some("/tmp/ca.pem"));
    }

    #[test]
    fn nats_server_config_parses_agents_list_with_description_and_role() {
        let config: NatsServerConfig = serde_yaml::from_str(
            r#"
url: nats://localhost:4222
agents:
  - name: forge-atlas
    description: Handles heavy planning
    role: subagent
"#,
        )
        .unwrap();

        assert_eq!(config.url, "nats://localhost:4222");
        assert_eq!(config.agents.len(), 1);
        assert_eq!(config.agents[0].name, "forge-atlas");
        assert_eq!(
            config.agents[0].description.as_deref(),
            Some("Handles heavy planning")
        );
        assert_eq!(config.agents[0].role, AgentRole::Subagent);
    }

    #[test]
    fn nats_server_config_parses_agents_defaults_for_missing_fields() {
        let config: NatsServerConfig = serde_yaml::from_str(
            r#"
url: nats://localhost:4222
agents:
  - name: no-description
    role: subagent
  - name: no-role
    description: Defaults role to assistant
"#,
        )
        .unwrap();

        assert_eq!(config.agents.len(), 2);
        assert_eq!(config.agents[0].name, "no-description");
        assert_eq!(config.agents[0].description, None);
        assert_eq!(config.agents[0].role, AgentRole::Subagent);
        assert_eq!(config.agents[1].name, "no-role");
        assert_eq!(
            config.agents[1].description.as_deref(),
            Some("Defaults role to assistant")
        );
        assert_eq!(config.agents[1].role, AgentRole::Assistant);
    }

    #[test]
    fn parses_replicas_from_cluster_config() {
        let server: NatsServerConfig =
            serde_yaml::from_str("url: nats://localhost:4222\nreplicas: 3\n")
                .expect("parse cluster config");
        assert_eq!(server.replicas, Some(3));
    }

    #[test]
    fn replicas_defaults_to_none_when_absent() {
        let server: NatsServerConfig =
            serde_yaml::from_str("url: nats://localhost:4222\n").expect("parse");
        assert_eq!(server.replicas, None);
    }

    #[test]
    fn resolved_replicas_defaults_to_one_when_absent() {
        let server: NatsServerConfig =
            serde_yaml::from_str("url: nats://localhost:4222\n").expect("parse");
        assert_eq!(server.resolved_replicas(), 1);
    }

    #[test]
    fn resolved_replicas_uses_configured_value() {
        let server: NatsServerConfig =
            serde_yaml::from_str("url: nats://localhost:4222\nreplicas: 3\n").expect("parse");
        assert_eq!(server.resolved_replicas(), 3);
    }

    #[test]
    fn nats_server_config_parses_without_agents_key_for_back_compat() {
        let config: NatsServerConfig = serde_yaml::from_str(
            r#"
url: nats://localhost:4222
tls: false
"#,
        )
        .unwrap();

        assert_eq!(config.url, "nats://localhost:4222");
        assert!(config.agents.is_empty());
    }

    // The TLS/mTLS rejection cases themselves now live with the builder in
    // `harnx-nats-common::connect` (see `connect_options.rs`); this test only
    // checks that `connect_nats_server` still routes through it correctly.
    #[tokio::test]
    async fn connect_nats_server_rejects_partial_client_cert_config() {
        harnx_core::require_nextest();
        let server = NatsServerConfig {
            user_id: None,
            name: "mtls".into(),
            url: "tls://localhost:4222".into(),
            token: None,
            user: None,
            password: None,
            replicas: None,
            tls: Some(true),
            tls_cert: Some("/tmp/client-cert.pem".into()),
            tls_key: None,
            tls_ca: None,
            ignore_discovered_servers: None,
            agents: vec![],
        };

        // `{:#}` prints the full anyhow chain; `connect_nats_server` wraps the
        // builder's error in its own "Invalid auth/TLS config" context, so a
        // plain `.to_string()` would only show that outer message.
        let error = format!(
            "{:#}",
            Config::connect_nats_server(&server).await.unwrap_err()
        );
        assert_error_mentions(&error, &["tls_cert", "tls_key", "mtls"]);
    }
}
