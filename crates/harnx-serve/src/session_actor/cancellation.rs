use super::*;
use harnx_runtime::nats_session::InterruptOutcome;

impl SessionActor {
    pub(super) async fn answer_interrupt(
        &mut self,
        reply: tokio::sync::oneshot::Sender<Result<InterruptOutcome, String>>,
    ) {
        let result = self
            .append_interrupt()
            .await
            .map_err(|error| format!("{error:#}"));
        let _ = reply.send(result);
    }

    pub(super) async fn admit_prompt(
        &mut self,
        text: &str,
        options: &SessionPromptOptions,
    ) -> anyhow::Result<crate::session_actor_types::PromptReceipt> {
        self.validate_attached_identity().await?;
        let config = self.prompt_config().await;
        let input = build_input(&config, text, &options.attachment_refs)?;
        let source_dir = Config::session_attachments_dir(SessionAttachmentPath {
            agent_name: self.key.agent(),
            session_id: &self.key.session,
        });
        let session = self
            .control_session_with_identity(
                options.user_id.as_deref(),
                options.user_principals.as_ref(),
            )
            .await?;
        // Before admission, so the turn this prompt starts can already read it.
        self.record_web_session_url(&session, options).await;
        let session = match options.runtime_parent.as_deref() {
            Some(parent) => session.with_inherited_admission(
                parent.clone(),
                uuid::Uuid::new_v4().to_string(),
                chrono::Utc::now(),
                harnx_runtime::nats_session_metadata::InvocationEdgeKind::Handoff,
                None,
            ),
            None => {
                let timeout_override = self.clamp_timeout_override(options.timeout_secs).await;
                session
                    .with_external_admission()
                    .with_steering_admission()
                    .with_shorten_only_admission_timeout(timeout_override)
            }
        };
        Box::pin(session.admit_observed_input_pinned(
            &input,
            source_dir.as_deref(),
            self.observer.as_ref().map(|read| read.replay.cut()),
        ))
        .await
        .map(Box::new)
    }

    /// Clamp client timeout request against configured agent policy.
    ///
    /// HTTP callers can only shorten, never extend, the target agent's
    /// run limits. Positive values less than the configured limit are
    /// passed through. Otherwise, `None` is returned to inherit policy.
    ///
    /// Without the agent's configuration (an agent served by a cluster) the
    /// limit is unknown here and this server's global default is not it, so the
    /// request is passed through and the worker applies the same rule.
    pub(super) async fn clamp_timeout_override(&self, requested: Option<u64>) -> Option<u64> {
        let requested = requested?;
        if requested == 0 {
            return None;
        }
        let prompt_config = self.prompt_config().await;
        let cfg = prompt_config.read();
        let Some(agent_config) = cfg.agent.as_deref() else {
            return Some(requested);
        };
        let resolved = cfg.resolve_run_limits(Some(agent_config));
        let configured_secs = resolved.timeout_secs.get();
        // Clamp: client cannot extend beyond configured policy
        if requested < configured_secs {
            Some(requested)
        } else {
            None
        }
    }

    /// The test/embed executor uses the same shortening-only policy as NATS admission.
    pub(super) async fn admit_injected_run(
        &self,
        prompt_config: &GlobalConfig,
        options: &SessionPromptOptions,
    ) {
        let (global, target) = {
            let cfg = prompt_config.read();
            (
                cfg.data.run_limits,
                cfg.agent.as_ref().map(|agent| agent.clone().into_config()),
            )
        };
        let now = Utc::now();
        let timeout_override = harnx_runtime::nats_session_metadata::CallTimeoutOverride::at_most(
            self.clamp_timeout_override(options.timeout_secs).await,
        );
        let resolved = match options.runtime_parent.as_deref() {
            Some(parent) => harnx_runtime::nats_session_metadata::RunLimitsRecord::admit_child(
                parent,
                Default::default(),
                harnx_runtime::nats_session_metadata::InvocationEdgeKind::Handoff,
                now,
                global,
                target.as_ref(),
                timeout_override,
            ),
            None => harnx_runtime::nats_session_metadata::RunLimitsRecord::admit_root(
                Default::default(),
                Default::default(),
                now,
                global,
                target.as_ref(),
                timeout_override,
            ),
        };
        prompt_config.write().run_context = resolved.ok();
    }

    pub(super) async fn control_session(&self) -> anyhow::Result<Option<NatsSession>> {
        if let Some(observer) = &self.observer {
            observer.replay.cut().validate().await?;
        }
        let config = self.prompt_config().await.read().clone();
        let jetstream = crate::serve_nats_jetstream(&config, self.key.cluster()).await?;
        let store =
            harnx_runtime::nats_session_metadata::SessionMetadataStore::ensure(&jetstream, 1)
                .await?;
        // Registry presence only means a frontend attached, not that a prompt created metadata.
        if store
            .get_for_agent(self.key.session(), self.key.agent())
            .await?
            .is_none()
        {
            return Ok(None);
        }
        self.control_session_with_identity(None, None)
            .await
            .map(Some)
    }

    /// Build the session handle, stamping the request identity (owner id and
    /// caller principals) only when metadata is created; existing metadata is
    /// never changed by these values.
    async fn control_session_with_identity(
        &self,
        user_id: Option<&str>,
        user_principals: Option<&harnx_core::user_principals::UserPrincipals>,
    ) -> anyhow::Result<NatsSession> {
        let abort = create_abort_signal();
        let config = self.prompt_config().await;
        // The shared serve-side identity stamp (review C13): the claim path
        // reserves metadata with the same precedence admission stamps here.
        let initializer = {
            let config_snapshot = config.read();
            identity_stamped_initializer(
                self.key.agent(),
                &config_snapshot,
                user_id,
                user_principals,
            )
        };
        let cluster = self.key.cluster().to_string();
        open_frontend_session(
            NatsSessionConfig {
                cluster: cluster.clone(),
                initializer,
                session_id: Some(self.key.session.clone()),
                // The interrupt is one append to the session log and must not
                // wait for the local worker-supervisor lock. Active owners
                // watch their own session stream; the shared activation is only
                // a wake-up for a session whose worker is gone.
                activation_route: harnx_runtime::nats_worker::SessionActivationRoute::ClusterShared,
            },
            &config,
            abort,
        )
        .await
        .map_err(|error| crate::sanitize_nats_session_error(&cluster, error))
    }

    /// Local worker ids change across restarts, so a wind-up or resume
    /// activation addressed to a worker that is gone was dropped and nothing
    /// will retry it. A frontend attaching to the session republishes it, which
    /// is how an interrupted turn still winds up after this server restarted.
    /// `current` says this attach's refresh read the observer. Recovery
    /// decides from a cut it captures itself and reads only what follows the
    /// actor's plan; when this attach's refresh failed, it is left to the
    /// next attach.
    // qual:allow(iosp) — Pinned observer chooses bounded recovery; other callers retain the standalone compatibility reader.
    pub(super) async fn republish_pending_activation(&self, current: bool) {
        // A promptless subscription must not create metadata with defaults before
        // the first prompt supplies its request identity.
        if !current || self.actor_config.call_fn.is_some() || self.observer.is_none() {
            return;
        }
        match self.publish_pending_activation().await {
            Ok(republished) => log::debug!(
                "session attach: agent={} session_id={} republished_activation={republished}",
                self.key.agent(),
                self.key.session
            ),
            Err(error) => log::debug!(
                "session attach: agent={} session_id={} pending activation not republished: {error:#}",
                self.key.agent(),
                self.key.session
            ),
        }
    }

    // qual:allow(iosp) — Activation selection keeps cancellation wind-up ahead of resumable prompt work.
    async fn publish_pending_activation(&self) -> anyhow::Result<bool> {
        let Some(observer) = &self.observer else {
            return Ok(false);
        };
        // Most attaches find an idle session. Deciding that from the plan the
        // refresh just read spares them the control session recovery needs.
        if !harnx_runtime::nats_session::observed_activation_may_be_pending(&observer.replay)
            .await?
        {
            return Ok(false);
        }
        match self.control_session().await? {
            Some(session) => {
                session
                    .republish_observed_activation(&observer.replay)
                    .await
            }
            None => Ok(false),
        }
    }

    /// Interrupt this session: abort whatever this server is running for it,
    /// then append one `Cancel` to the durable log. Acceptance is the append,
    /// so this returns as soon as the log has it — never waiting for a worker,
    /// a tool or a sub-agent to notice.
    pub(super) async fn append_interrupt(&mut self) -> anyhow::Result<InterruptOutcome> {
        self.abort_active_run();
        // The injected test executor runs in-process: there is no session log
        // to append a `Cancel` to, so an active run is the only thing an
        // interrupt can stop there. Sequence 0 stands for "no log entry" — a
        // durable log never hands one out.
        if self.actor_config.call_fn.is_some() {
            return Ok(match self.active_run.is_some() {
                true => InterruptOutcome::Accepted { cancel_seq: 0 },
                false => InterruptOutcome::Idle,
            });
        }
        // A recreated session must retire this actor rather than leave it
        // registered and failing every control for the old incarnation.
        self.validate_attached_identity().await?;
        let resumed = std::mem::replace(&mut self.state, SessionState::Interrupting);
        let outcome = self.interrupt_session().await;
        // Only an accepted `Cancel` names a state of its own. A failed append
        // restores what was there: the log is the authority, and the next
        // history refresh reads the truth off it — including an append that
        // landed after its acknowledgement was lost.
        self.state = match outcome.as_ref().ok().and_then(InterruptOutcome::cancel_seq) {
            Some(cancel_seq) => SessionState::Interrupted { cancel_seq },
            None => resumed,
        };
        outcome
    }

    async fn interrupt_session(&self) -> anyhow::Result<InterruptOutcome> {
        match self.control_session().await? {
            Some(session) => {
                session
                    .interrupt_observed_session(
                        self.observer.as_ref().map(|observer| observer.replay.cut()),
                        "user interrupt from web",
                    )
                    .await
            }
            None => Ok(InterruptOutcome::Idle),
        }
    }

    fn abort_active_run(&mut self) {
        self.pending.clear();
        if let Some(run) = &self.active_run {
            run.abort_signal.set_ctrlc();
        }
    }
}
