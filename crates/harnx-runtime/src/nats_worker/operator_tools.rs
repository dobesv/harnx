//! Idle-session operator RPC. Reuses worker providers, server claims and middleware;
//! does not acquire an inference turn or append a user prompt.

use super::daemon_runtime::WorkerRuntime;
use super::server_reconciler::ServerReconciler;
use crate::operator_tools::{OperatorToolMessage, OperatorToolReply, OperatorToolRequest};
use anyhow::{ensure, Context, Result};
use futures_util::StreamExt;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::task::AbortOnDropHandle;

const MAX_PENDING: usize = 32;

pub(super) async fn subscribe(runtime: Arc<WorkerRuntime>) -> Result<AbortOnDropHandle<()>> {
    let subject = crate::operator_tools::subject(&runtime.cluster, &runtime.activation_route)?;
    let mut requests = match runtime.activation_route {
        super::SessionActivationRoute::ClusterShared => {
            runtime
                .client
                .queue_subscribe(subject, "operator-tool-workers".into())
                .await?
        }
        _ => runtime.client.subscribe(subject).await?,
    };
    runtime.client.flush().await?;
    Ok(AbortOnDropHandle::new(tokio::spawn(async move {
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = runtime.shutdown.cancelled() => break,
                Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                    if let Err(error) = result { log::warn!("operator tool task failed: {error}"); }
                }
                Some(message) = requests.next() => {
                    let Some(reply) = message.reply.clone() else { continue };
                    if tasks.len() >= MAX_PENDING {
                        send(&runtime.client, &reply, OperatorToolMessage::Finished(OperatorToolReply {
                            output: String::new(), error: Some("Worker is busy with operator tool commands".into()),
                            error_kind: None,
                        })).await;
                        continue;
                    }
                    let runtime = runtime.clone();
                    tasks.spawn(async move { handle(runtime, message).await });
                }
                else => break,
            }
        }
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    })))
}

async fn send(client: &async_nats::Client, reply: &str, message: OperatorToolMessage) {
    if let Ok(payload) = serde_json::to_vec(&message) {
        if let Err(error) = client.publish(reply.to_owned(), payload.into()).await {
            log::warn!("operator tool reply failed: {error}");
        }
    }
}

async fn handle(runtime: Arc<WorkerRuntime>, message: async_nats::Message) {
    let reply = message.reply.as_ref().expect("admitted reply").as_str();
    // Only a private reply inbox can carry the per-request cancellation signal.
    if !reply.starts_with("_INBOX.") || reply.contains(['*', '>']) {
        return;
    }
    let result = async {
        let request: OperatorToolRequest = serde_json::from_slice(&message.payload)?;
        ensure!(
            request.version == 1,
            "unsupported operator tool protocol version"
        );
        if let crate::operator_tools::OperatorToolCommand::Call { args_json, .. } = &request.command
        {
            crate::operator_tools::parse_arguments(args_json)?;
        }
        let mut cancellation = runtime.client.subscribe(format!("{reply}.cancel")).await?;
        runtime.client.flush().await?;
        let abort = crate::utils::create_abort_signal();
        let cancel_task = AbortOnDropHandle::new(tokio::spawn({
            let abort = abort.clone();
            let shutdown = runtime.shutdown.clone();
            async move {
                tokio::select! { _ = cancellation.next() => {}, _ = shutdown.cancelled() => {} }
                abort.set_ctrlc();
            }
        }));
        send(&runtime.client, reply, OperatorToolMessage::Started).await;
        let result =
            tokio::time::timeout(Duration::from_secs(600), execute(&runtime, request, &abort))
                .await
                .context("Operator tool command timed out; execution outcome may be unknown")?;
        drop(cancel_task);
        result
    }
    .await;
    let reply_value = result.unwrap_or_else(|error| OperatorToolReply {
        output: String::new(),
        error: Some(format!("{error:#}")),
        error_kind: None,
    });
    send(
        &runtime.client,
        reply,
        OperatorToolMessage::Finished(reply_value),
    )
    .await;
}

struct Claim {
    reconciler: Option<Arc<ServerReconciler>>,
    token: String,
}
impl Claim {
    async fn close(&mut self) {
        if let Some(reconciler) = self.reconciler.take() {
            reconciler.release_users(&self.token).await;
            reconciler.sweep().await;
        }
    }
}
impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(reconciler) = self.reconciler.take() {
            let token = self.token.clone();
            tokio::spawn(async move {
                reconciler.release_users(&token).await;
                reconciler.sweep().await;
            });
        }
    }
}

async fn execute(
    runtime: &WorkerRuntime,
    request: OperatorToolRequest,
    abort: &crate::utils::AbortSignal,
) -> Result<OperatorToolReply> {
    ensure!(!abort.aborted(), "Operator tool command cancelled");
    let record = runtime
        .session_metadata
        .get(&request.session_key)
        .await?
        .context("Active session metadata not found")?;
    record.metadata.validate_storage_key(&request.session_key)?;
    let config = Arc::new(crate::config::ConfigLock::new(
        runtime.config.read().clone(),
    ));
    super::daemon::install_session_metadata_agent(&config, &record.metadata)?;
    activate_operator_identity(&config, &request, &record.metadata.variables)?;
    install_operator_session(
        runtime,
        &config,
        &request,
        &record.metadata.session_id,
        abort,
    )?;
    admit_operator_call(runtime, &config, &request).await?;
    let mut claim = Claim {
        reconciler: runtime.server_reconciler.clone(),
        token: format!("operator-tool:{}", uuid::Uuid::new_v4()),
    };
    let result = execute_claimed(
        OperatorExecution {
            runtime,
            config: &config,
            request: &request,
            abort,
        },
        &claim,
    )
    .await;
    claim.close().await;
    result
}

/// Decision 11: an operator request carries the operator's own identity
/// (filled by the CLI/TUI from the cluster default), and every tool call
/// it dispatches must act as the operator, not the active session's
/// owner — including discovery, which filters user-scoped registrations
/// by this identity. Legacy requests without the field keep the session
/// owner. Re-stamping the principals over the just-installed session
/// agent is the same activation path, just with the operator's snapshot.
fn activate_operator_identity(
    config: &crate::config::GlobalConfig,
    request: &OperatorToolRequest,
    variables: &harnx_core::agent_config::AgentVariables,
) -> Result<()> {
    if let Some(operator) = request.user_id.as_ref() {
        apply_operator_principals(config, operator.as_deref(), variables)?;
    }
    Ok(())
}

/// Resolve the operator's principals and stamp them over the session agent.
fn apply_operator_principals(
    config: &crate::config::GlobalConfig,
    operator: Option<&str>,
    variables: &harnx_core::agent_config::AgentVariables,
) -> Result<()> {
    let principals = harnx_core::user_principals::from_resolved(operator, None, &[], &[]);
    config
        .write()
        .apply_session_agent_patches(&principals, variables)
        .context("activate operator identity")
}

/// Apply the request's tool selectors to the session, leaving the fresh
/// session's config-derived selection alone when the request has none.
fn apply_use_tools(session: &mut crate::config::session::Session, selectors: &Option<Vec<String>>) {
    if let Some(selectors) = selectors {
        session.set_use_tools(Some(selectors.clone()));
    }
}

/// Give the operator call its own isolated session: declaration caches are
/// not shared (`Config::clone` shares the Arc), and the session metadata
/// tools reach the session through its sink — a direct call holds no
/// lease, so it writes unfenced, as a frontend's dot commands do; nothing
/// on this path appends to the log.
fn install_operator_session(
    runtime: &WorkerRuntime,
    config: &crate::config::GlobalConfig,
    request: &OperatorToolRequest,
    session_id: &str,
    abort: &crate::utils::AbortSignal,
) -> Result<()> {
    let mut config = config.write();
    let mut session = crate::config::session::new(&config, session_id, None)?;
    apply_use_tools(&mut session, &request.use_tools);
    let sink: Arc<dyn crate::config::session::SessionAppendSink> = Arc::new(
        super::NatsSessionLogBackend::new(
            runtime.jetstream.clone(),
            request.session_key.clone(),
            runtime.lease.replicas,
        )
        .with_metadata_store(Some(runtime.session_metadata.clone())),
    );
    session.runtime = Some(Arc::new(sink));
    config.session = Some(session);
    config.nats_tool_declarations = Arc::new(parking_lot::RwLock::new(Vec::new()));
    config.maintenance_abort = Some(abort.clone());
    Ok(())
}

async fn admit_operator_call(
    runtime: &WorkerRuntime,
    config: &crate::config::GlobalConfig,
    request: &OperatorToolRequest,
) -> Result<()> {
    use crate::nats_session_metadata::{CallTimeoutOverride, RunLimitsRecord};
    let snapshot = config.read().clone();
    if !request.command.executes_tools() || snapshot.run_context.is_some() {
        return Ok(());
    }
    // Only an explicit operator CALL/BASH is a frontend boundary. Keep any
    // inherited run frozen, and don't turn inspection into execution admission.
    let record = RunLimitsRecord::admit_root(
        Default::default(),
        Default::default(),
        chrono::Utc::now(),
        snapshot.data.run_limits,
        snapshot.agent.as_deref(),
        CallTimeoutOverride::Omitted,
    )?;
    runtime
        .session_metadata
        .put_run_limits(&request.session_key, &record)
        .await?;
    runtime
        .session_metadata
        .put_invocation_limits(&request.session_key, &record)
        .await?;
    config.write().run_context = Some(record);
    Ok(())
}

struct OperatorExecution<'a> {
    runtime: &'a WorkerRuntime,
    config: &'a crate::config::GlobalConfig,
    request: &'a OperatorToolRequest,
    abort: &'a crate::utils::AbortSignal,
}

/// The selectors that start servers for one command, and the selectors that
/// admit what it may call.
fn command_selectors(
    config: &crate::config::GlobalConfig,
    request: &OperatorToolRequest,
) -> (Vec<String>, Vec<String>) {
    let tools_enabled = request.tool_use && config.read().tool_use;
    let agent_use_tools = if tools_enabled {
        request
            .use_tools
            .clone()
            .or_else(|| config.read().extract_agent().use_tools())
    } else {
        None
    };
    // #2630: Bash commands keep startup claims distinct from admission.
    // Claims only hint which servers to start; admission is authorization.
    let (mut claim_selectors, admission_selectors) = match &request.command {
        crate::operator_tools::OperatorToolCommand::Bash { selection, .. } if tools_enabled => {
            let bash_tools = config.read().extract_agent().bash_tools();
            crate::operator_tools::bash_selection_selectors(
                selection,
                agent_use_tools.clone(),
                bash_tools,
            )
        }
        // #2655: when tool use is disabled at the request or worker level,
        // no Bash admission source (effective use_tools, bash_tools, or
        // explicit selectors) reaches the inner admission/catalog, and no
        // claims start tool servers. Direct `.call tool` gets the same
        // semantics through the `agent_use_tools` gate above; only the
        // synthetic `bash` keeps running, as pure shell.
        crate::operator_tools::OperatorToolCommand::Bash { .. } => (Vec::new(), Vec::new()),
        _ => {
            let selectors = agent_use_tools.unwrap_or_default();
            (selectors.clone(), selectors)
        }
    };
    // A call runs the session's middleware chain, whose helper tools can live
    // on servers no selector above names. They join only the startup claims:
    // admission still decides what the operator may call. A script's own `bash`
    // call always reaches the chain, but a direct call is refused before it when
    // nothing is admitted.
    let runs_middleware = match &request.command {
        crate::operator_tools::OperatorToolCommand::Call { .. } => !admission_selectors.is_empty(),
        command => command.executes_tools(),
    };
    if tools_enabled && runs_middleware {
        claim_selectors.extend(config.read().middleware_tool_selectors());
    }
    (claim_selectors, admission_selectors)
}

async fn execute_claimed(
    execution: OperatorExecution<'_>,
    claim: &Claim,
) -> Result<OperatorToolReply> {
    let OperatorExecution {
        runtime,
        config,
        request,
        abort,
    } = execution;
    tokio::select! {
        _ = super::daemon_background::await_initial_background_services(&runtime.background_services_attempted) => {},
        _ = crate::utils::wait_abort_signal(abort) => anyhow::bail!("Operator tool command cancelled"),
    }
    let (claim_selectors, admission_selectors) = command_selectors(config, request);
    let package = config.read().active_package();
    let servers = super::daemon_background::tool_servers_for_view(
        &config.read(),
        package.as_deref(),
        &claim_selectors,
    );
    if let Some(reconciler) = &claim.reconciler {
        let claimed = reconciler.claim_users(&claim.token, servers).await;
        WorkerRuntime::wait_for_tool_server_start(reconciler.clone(), claimed, &claim.token).await;
    }
    execution
        .execute_discovered(&admission_selectors, package)
        .await
}

/// Record one discovered provider into the config caches: the declaration
/// list and the route-name set the script-tool collision view treats as
/// owned by the provider — the same captures
/// `refresh_nats_tool_declarations` performs for agent rounds, so the
/// collision view does not depend on which path discovered the tools.
fn record_provider_inventory(
    config: &crate::config::GlobalConfig,
    provider: &crate::nats_tool_provider::NatsToolProvider,
) {
    *config.read().nats_tool_declarations.write() = provider.declarations().to_vec();
    *config.read().nats_served_tool_names.write() = provider.route_names().collect();
}

impl OperatorExecution<'_> {
    async fn execute_discovered(
        &self,
        selectors: &[String],
        package: Option<String>,
    ) -> Result<OperatorToolReply> {
        let Self {
            runtime,
            config,
            request,
            abort,
        } = *self;
        let use_tools = selectors.join(",");
        let params =
            crate::tool_context::BuildToolEvalContextParams::new(config, &runtime.instance_id)
                .with_agent_use_tools(Some(&use_tools))
                .with_current_agent_package(package);
        // Fresh discovery prevents stale registrations from previous commands.
        let snapshot = config.read().clone();
        let provider = crate::nats_tool_provider::NatsToolProvider::discover_strict(
            &snapshot,
            runtime.instance_id.clone(),
            Default::default(),
            snapshot.active_package().as_deref(),
        )
        .await
        .context("Operator tool discovery failed")?;
        record_provider_inventory(config, &provider);
        let provider = Arc::new(provider);
        // #2630: Bash evaluates on a command-scoped context whose catalog,
        // executor allowlist and allowed names all derive from one admitted
        // set — Resolve(admission selectors) mapped onto the discovered
        // inventory plus the in-process built-ins ordinary agent Bash uses,
        // minus control tools. The synthetic `bash` stays allowed
        // after the late overwrite, and the strong slot owner lives for the
        // whole run.
        if let crate::operator_tools::OperatorToolCommand::Bash { .. } = &request.command {
            let resolved: std::collections::HashSet<String> = config
                .read()
                .select_tools_for_package(selectors, snapshot.active_package().as_deref())
                .into_iter()
                .map(|tool| tool.name)
                .collect();
            return self.execute_bash(params, provider, &resolved).await;
        }
        let mut ctx =
            crate::tool::build_tool_eval_context_with_provider(params, provider.clone()).await;
        // The declaration cache is an inventory, not an allowlist. In particular,
        // injecting a strict snapshot must not expose an agent's hidden tools.
        ctx.allowed_tool_names = config
            .read()
            .select_tools_for_package(selectors, snapshot.active_package().as_deref())
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        let command = self.filtered_command(&mut ctx, snapshot.active_package().as_deref());
        let names = match &command {
            crate::operator_tools::OperatorToolCommand::Info { name }
            | crate::operator_tools::OperatorToolCommand::Call { name, .. } => {
                std::collections::HashSet::from([name.clone()])
            }
            _ => ctx.allowed_tool_names.clone(),
        };
        provider.ensure_unambiguous(&names)?;
        crate::operator_tools::evaluate(
            ctx,
            &command,
            crate::tool_output::ToolOutputFormat::from_json_flag(request.json),
            abort,
        )
        .await
    }

    async fn execute_bash(
        &self,
        params: crate::tool_context::BuildToolEvalContextParams<'_>,
        provider: Arc<crate::nats_tool_provider::NatsToolProvider>,
        resolved: &std::collections::HashSet<String>,
    ) -> Result<OperatorToolReply> {
        let crate::operator_tools::OperatorToolCommand::Bash { script, .. } = &self.request.command
        else {
            unreachable!("execute_bash requires a Bash command");
        };
        // #2655 finding B: admission maps the resolved names onto the
        // discovered NATS inventory plus the in-process built-ins (session
        // history, session metadata), the same universe ordinary agent Bash
        // dispatches through. Selected built-ins no longer fall out of the
        // catalog just because no tool server advertises them.
        let admitted = crate::operator_tools::operator_bash_inner_declarations(
            resolved,
            provider.declarations(),
        );
        let admitted_names: std::collections::HashSet<String> =
            admitted.iter().map(|tool| tool.name.clone()).collect();
        provider.ensure_unambiguous(&admitted_names)?;
        let slot = crate::bash_provider::BashEvalContextSlot::new();
        let params = crate::tool_context::BuildToolEvalContextParams {
            bash_context_slot: Some(slot.clone()),
            command_bash: Some(crate::bash_provider::CommandBashInputs {
                inner_declarations: admitted,
            }),
            ..params
        };
        let mut ctx = crate::tool::build_tool_eval_context_with_provider(params, provider).await;
        ctx.allowed_tool_names = admitted_names;
        ctx.allowed_tool_names
            .insert(crate::config::BASH_TOOL_NAME.to_string());
        let root_call_id = uuid::Uuid::new_v4().to_string();
        let owner = slot.install(ctx);
        let reply = crate::operator_tools::evaluate_bash(
            &owner,
            &root_call_id,
            crate::operator_tools::BashInvocation {
                script,
                timeout_secs: self.request.bash_timeout_secs,
                format: crate::tool_output::ToolOutputFormat::from_json_flag(self.request.json),
                abort: self.abort,
            },
        )
        .await;
        drop(owner);
        reply
    }

    fn filtered_command(
        &self,
        ctx: &mut harnx_engine::tool::ToolEvalContext,
        package: Option<&str>,
    ) -> crate::operator_tools::OperatorToolCommand {
        match &self.request.command {
            crate::operator_tools::OperatorToolCommand::List {
                pattern: Some(pattern),
            } => {
                let selected: std::collections::HashSet<_> = self
                    .config
                    .read()
                    .select_tools_for_package(std::slice::from_ref(pattern), package)
                    .into_iter()
                    .map(|tool| tool.name)
                    .collect();
                ctx.allowed_tool_names
                    .retain(|name| selected.contains(name));
                crate::operator_tools::OperatorToolCommand::List { pattern: None }
            }
            command => command.clone(),
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "operator_tools/selector_tests.rs"]
mod selector_tests;

#[cfg(test)]
#[path = "operator_tools/admission_tests.rs"]
mod admission_tests;

#[cfg(test)]
#[path = "operator_tools/reserved_identity_tests.rs"]
mod reserved_identity_tests;
#[cfg(test)]
mod served_names_tests {
    use super::*;

    /// 4659980786 follow-up: the operator discovery path fills both config
    /// caches — the declaration list and the served-name set, raw aliases
    /// included — so the model-visible collision view matches the round's.
    #[tokio::test]
    async fn record_provider_inventory_populates_served_names_with_raw_aliases(
    ) -> anyhow::Result<()> {
        let server = crate::nats_test_common::spawn_nats_server()
            .await?
            .ok_or_else(|| anyhow::anyhow!("nats-server required"))?;
        let client = async_nats::connect(server.url()).await?;
        let provider = crate::nats_tool_provider::NatsToolProvider::snapshot_test_provider(
            &client,
            vec![("read", "fs", "read")],
            Vec::new(),
            Vec::new(),
        )
        .await?;

        let config = crate::config::GlobalConfig::default();
        record_provider_inventory(&config, &provider);
        assert!(
            config.read().nats_served_tool_names.read().contains("read"),
            "the operator path must record the raw alias in the served-name cache"
        );
        assert!(
            config.read().nats_tool_declarations.read().is_empty(),
            "the test provider declares nothing; only the route name matters"
        );
        Ok(())
    }
}
