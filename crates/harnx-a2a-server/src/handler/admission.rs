//! Ordered checks; local gates reduce contention, shared state decides admission.
mod first_message;
mod reply;
use super::{
    errors::{map_error, not_found, permission_denied},
    off_stack,
    task_view::validate_history,
    Admission, HarnxHandler,
};
use crate::{
    identity::RequestIdentity,
    input_map::message_to_input,
    runner::{RunnerError, TurnRequest},
    store::{
        message_fingerprint, parse_task_id, ContextAccess, DedupeKey, DedupeMappingKind,
        DedupeMappingTarget, MessageIdentity, TaskRecord,
    },
};
use a2a_lf::{A2AError, Message, Role, SendMessageRequest, TaskState};
use harnx_runtime::nats_session::SteeringTargetEnded;
use harnx_runtime::NatsSession;

struct MessageAdmission {
    context: Option<String>,
    message: Message,
    fingerprint: String,
    lru_key: DedupeKey,
}

impl MessageAdmission {
    fn new(
        handler: &HarnxHandler,
        owner: &RequestIdentity,
        message: Message,
    ) -> Result<Self, A2AError> {
        let context = message_context(&message)?;
        let fingerprint = String::new();
        let lru_key = DedupeKey {
            cluster: handler
                .export
                .cluster
                .as_deref()
                .unwrap_or("__local__")
                .to_owned(),
            export: handler.export.public_name.clone(),
            owner: owner.principal.user_id().map(str::to_owned),
            message_id: message.message_id.clone(),
        };
        Ok(Self {
            context,
            message,
            fingerprint,
            lru_key,
        })
    }

    fn gate_key(&self, handler: &HarnxHandler, owner: &RequestIdentity) -> String {
        let first_message = self.context.is_none().then_some(&self.message.message_id);
        serde_json::to_string(&(
            &handler.export.public_name,
            owner.principal.user_id(),
            self.context.as_deref(),
            first_message,
        ))
        .expect("gate key serializes")
    }
}

/// What `reconcile_context` found for an existing conversation.
enum BusyContext {
    /// No non-terminal task holds the context.
    Idle,
    /// The coordinated authority's active task is still running; its snapshot
    /// is reconciled and its runtime invocation is a steering target.
    Active(Box<TaskRecord>),
    /// Non-terminal legacy entries without an authority document. No runtime
    /// invocation can be steered into; callers keep the busy rejection.
    Legacy,
}

impl HarnxHandler {
    async fn admit_existing(
        &self,
        owner: &RequestIdentity,
        request: &MessageAdmission,
    ) -> Result<Option<Admission>, A2AError> {
        if let Some(reply) = off_stack(|| self.admit_reply(owner, request)).await? {
            return Ok(Some(reply));
        }
        if let Some(record) = self.dedupe(owner, request).await? {
            return Ok(Some(Admission::retry(self.reconcile(owner, record).await?)));
        }
        Ok(None)
    }

    async fn admit_existing_context_message(
        &self,
        owner: &RequestIdentity,
        target: Option<TaskRecord>,
        request: MessageAdmission,
    ) -> Result<Admission, A2AError> {
        let busy = self
            .reconcile_context(owner, request.context.as_deref())
            .await?;
        self.reject_terminal_target(owner, target).await?;
        self.check_running()?;
        match busy {
            // A running coordinated task steers new input into its live turn
            // and answers on the same task (issue #2774). Parked
            // INPUT_REQUIRED work keeps the dedicated reply path and the
            // busy error; legacy entries have no steerable invocation.
            BusyContext::Active(record) if record.task.status.state != TaskState::InputRequired => {
                self.admit_steering_message(owner, request, *record).await
            }
            BusyContext::Active(_) | BusyContext::Legacy => {
                Err(map_error(RunnerError::Busy.into()))
            }
            BusyContext::Idle => self.admit_new_message(owner, request).await,
        }
    }

    // qual:allow(iosp) reason: "Validate, join the live invocation and register dedupe in one ordered sequence; the typed end-of-turn race falls back to fresh admission, and splitting that ordering scatters the invariants."
    /// Deliver a message into a running task's turn as steering input
    /// (issue #2774) and answer on the same task. The message keeps its
    /// `messageId` dedupe mapping, so retries are idempotent and changed
    /// parts still fail the fingerprint check.
    async fn admit_steering_message(
        &self,
        owner: &RequestIdentity,
        request: MessageAdmission,
        active: TaskRecord,
    ) -> Result<Admission, A2AError> {
        // Steering appends into a live turn, so invalid parts must be
        // rejected before any transcript row exists, exactly like new
        // admissions that must not allocate a session.
        let input = message_to_input(&request.message, self.limits)
            .map_err(|error| map_error(error.into()))?;
        let invocation = active.execution_id.clone();
        if invocation.is_empty() {
            return Err(map_error(anyhow::anyhow!(
                "active task has no runtime invocation"
            )));
        }
        let session = self.session(owner, request.context.as_deref()).await?;
        let message_id = request.message.message_id.clone();
        // Fault seam (issue #2774 review): pausing here keeps the busy
        // decision stale, so tests can end the live turn before the join
        // and exercise the SteeringTargetEnded fallback.
        #[cfg(feature = "fault-injection")]
        self.backend
            .runner
            .fault_hooks()
            .checkpoint(crate::fault_injection::Boundary::SteeringJoin)
            .await;
        let steered = session
            .clone()
            .with_external_admission()
            .with_admission_id(message_id.clone())
            .admit_input_steered(&input, &invocation)
            .await;
        match steered {
            // The turn ended between the busy check and the join; the runtime
            // left no row or activation (a bind-then-append race may leave a
            // stale admission binding that resolves to nothing once the
            // invocation is terminal). Admit a fresh task normally, which
            // settles the finished one first.
            // qual:allow(coupling, deh) reason: "The runtime join reports the end-of-turn race as a typed error inside anyhow; matching it by downcast is the house pattern."
            Err(error) if error.downcast_ref::<SteeringTargetEnded>().is_some() => {
                self.admit_new_message(owner, request).await
            }
            Err(error) => Err(map_error(error)),
            Ok(_) => {
                self.backend
                    .store
                    .put_dedupe_mapping(
                        DedupeMappingKind::Message,
                        session.storage_key(),
                        DedupeMappingTarget::new(
                            MessageIdentity {
                                message_id: &message_id,
                                fingerprint: &request.fingerprint,
                            },
                            &active.task.id,
                        ),
                    )
                    .await
                    .map_err(map_error)?;
                Ok(Admission {
                    snapshot: active,
                    deduped: false,
                    response_after: None,
                    direct: false,
                    events: None,
                })
            }
        }
    }

    pub(super) async fn admit(
        &self,
        owner: RequestIdentity,
        message: Message,
    ) -> Result<Admission, A2AError> {
        let mut request = MessageAdmission::new(self, &owner, message)?;
        // Serialize dedupe and admission, not the whole turn. New-context retries
        // share this gate until their server-allocated context reaches the LRU.
        let gate = self.backend.gate(request.gate_key(self, &owner));
        let _guard = gate.lock().await;
        let target = self.authorize_target(&owner, &request).await?;
        request.fingerprint = message_fingerprint(&request.message.parts);
        if let Some(admission) = self.admit_existing(&owner, &request).await? {
            return Ok(admission);
        }
        #[cfg(feature = "fault-injection")]
        self.backend
            .runner
            .fault_hooks()
            .checkpoint(crate::fault_injection::Boundary::DedupeMiss)
            .await;
        self.check_running()?;
        self.check_input_budget(&request.message).await?;
        if request.context.is_none() {
            return off_stack(|| self.admit_first_message(&owner, request)).await;
        }
        off_stack(|| self.admit_existing_context_message(&owner, target, request)).await
    }

    async fn check_input_budget(&self, message: &Message) -> Result<(), A2AError> {
        let payload_limit = self
            .backend
            .store
            .metadata()
            .a2a_payload_limit()
            .await
            .map_err(map_error)?;
        if serde_json::to_vec(message)
            .map_err(|error| map_error(error.into()))?
            .len()
            > payload_limit / 2
        {
            return Err(A2AError::invalid_params(
                "serialized message exceeds A2A authority input budget",
            ));
        }
        Ok(())
    }

    async fn authorize_target(
        &self,
        owner: &RequestIdentity,
        request: &MessageAdmission,
    ) -> Result<Option<TaskRecord>, A2AError> {
        if let Some(context) = &request.context {
            self.backend
                .store
                .resolve_context(&self.export, owner, context)
                .await
                .map_err(map_error)?
                .ok_or_else(not_found)?;
        } else if self.backend.store.access_rules().is_some_and(|rules| {
            let caller = owner.caller();
            !rules.can_create_session(&self.export.agent_ref(), caller.view())
        }) {
            return Err(permission_denied());
        }
        match &request.message.task_id {
            Some(id) => self.task(owner, id).await.map(Some),
            None => Ok(None),
        }
    }

    async fn dedupe(
        &self,
        owner: &RequestIdentity,
        request: &MessageAdmission,
    ) -> Result<Option<TaskRecord>, A2AError> {
        if let Some(local_id) = &request.context {
            return self
                .backend
                .store
                .dedupe_task(
                    ContextAccess {
                        export: &self.export,
                        owner,
                        local_id,
                    },
                    MessageIdentity {
                        message_id: &request.message.message_id,
                        fingerprint: &request.fingerprint,
                    },
                )
                .await
                .map_err(map_error);
        }
        let Some(reservation) = self
            .backend
            .store
            .first_message_reservation(&request.lru_key, &request.fingerprint)
            .await
            .map_err(map_error)?
        else {
            return Ok(None);
        };
        self.follow_first_reservation(owner, &reservation)
            .await
            .map(Some)
    }

    fn check_running(&self) -> Result<(), A2AError> {
        if self.backend.abort.aborted() {
            return Err(A2AError::internal("server is shutting down"));
        }
        Ok(())
    }

    async fn reconcile_context(
        &self,
        owner: &RequestIdentity,
        context: Option<&str>,
    ) -> Result<BusyContext, A2AError> {
        let Some(context) = context else {
            return Ok(BusyContext::Idle);
        };

        // Fast path: check index for non-terminal tasks
        let key = self
            .backend
            .store
            .resolve_context(&self.export, owner, context)
            .await
            .map_err(map_error)?
            .ok_or_else(not_found)?;

        if let Some(context) = self
            .backend
            .store
            .read_context(&key)
            .await
            .map_err(map_error)?
        {
            return match context.document.state.active {
                Some(active) => {
                    let record = self.reconcile(owner, active.snapshot).await?;
                    if record.task.status.state.is_terminal() {
                        Ok(BusyContext::Idle)
                    } else {
                        Ok(BusyContext::Active(Box::new(record)))
                    }
                }
                None => Ok(BusyContext::Idle),
            };
        }
        self.reconcile_index(owner, &key).await
    }

    async fn reconcile_index(
        &self,
        owner: &RequestIdentity,
        key: &str,
    ) -> Result<BusyContext, A2AError> {
        let non_terminal_entries = self
            .backend
            .store
            .list_non_terminal_entries(key)
            .await
            .map_err(map_error)?;

        if non_terminal_entries.is_empty() {
            // No active tasks
            return Ok(BusyContext::Idle);
        }

        // Load and reconcile only non-terminal tasks
        let mut busy = false;
        for entry in &non_terminal_entries {
            let record_opt = self
                .backend
                .store
                .get_task(key, &entry.task_id)
                .await
                .map_err(map_error)?;

            let Some(record) = record_opt else {
                self.handle_missing_entry(key, entry).await;
                continue;
            };

            if record.task.status.state.is_terminal() {
                self.backend
                    .store
                    .repair_index_best_effort(key, &record)
                    .await;
            }
            busy |= !self
                .reconcile(owner, record)
                .await?
                .task
                .status
                .state
                .is_terminal();
        }
        Ok(if busy {
            BusyContext::Legacy
        } else {
            BusyContext::Idle
        })
    }

    async fn reject_terminal_target(
        &self,
        owner: &RequestIdentity,
        target: Option<TaskRecord>,
    ) -> Result<(), A2AError> {
        let Some(target) = target else {
            return Ok(());
        };
        if self
            .task(owner, &target.task.id)
            .await?
            .task
            .status
            .state
            .is_terminal()
        {
            return Err(A2AError::invalid_params(
                "terminal tasks cannot be continued; send a new message with contextId",
            ));
        }
        Ok(())
    }

    async fn start_turn_session(
        &self,
        owner: &RequestIdentity,
        context: Option<&str>,
        message: &Message,
    ) -> Result<(NatsSession, harnx_core::input::Input), A2AError> {
        let input =
            message_to_input(message, self.limits).map_err(|error| map_error(error.into()))?;
        let session = self.session(owner, context).await?;
        Ok((session, input))
    }

    async fn recover_busy_turn(
        &self,
        owner: &RequestIdentity,
        session: &NatsSession,
        identity: MessageIdentity<'_>,
    ) -> Result<Option<Admission>, A2AError> {
        let access = ContextAccess {
            export: &self.export,
            owner,
            local_id: session.session_id(),
        };
        let Some(record) = self
            .backend
            .store
            .dedupe_task(access, identity)
            .await
            .map_err(map_error)?
        else {
            return Ok(None);
        };
        let reconciled = self.reconcile(owner, record).await?;
        Ok(Some(Admission::retry(reconciled)))
    }

    async fn admit_new_message(
        &self,
        owner: &RequestIdentity,
        request: MessageAdmission,
    ) -> Result<Admission, A2AError> {
        let MessageAdmission {
            context, message, ..
        } = request;
        // Only new admissions validate parts. Invalid input must not allocate a session.
        let (session, input) = self
            .start_turn_session(owner, context.as_deref(), &message)
            .await?;
        let identity = message.message_id.clone();
        let fingerprint = message_fingerprint(&message.parts);
        let started = self
            .backend
            .runner
            .start_turn_with_input(
                TurnRequest {
                    export: &self.export,
                    owner,
                    session: session.clone(),
                    message,
                },
                input,
            )
            .await;
        let started = match started {
            Ok(started) => started,
            Err(error) if error.downcast_ref::<RunnerError>() == Some(&RunnerError::Busy) => {
                let msg_id = MessageIdentity {
                    message_id: &identity,
                    fingerprint: &fingerprint,
                };
                if let Some(admission) = self.recover_busy_turn(owner, &session, msg_id).await? {
                    return Ok(admission);
                }
                return Err(map_error(error));
            }
            Err(error) => return Err(map_error(error)),
        };
        Ok(Admission {
            snapshot: started.snapshot,
            deduped: started.deduped,
            response_after: None,
            direct: false,
            events: None,
        })
    }

    pub(super) async fn admit_request(
        &self,
        owner: RequestIdentity,
        req: SendMessageRequest,
    ) -> Result<(Admission, Option<i32>), A2AError> {
        let length = req
            .configuration
            .as_ref()
            .and_then(|config| config.history_length);
        validate_history(length)?;
        if req
            .configuration
            .as_ref()
            .is_some_and(|config| config.task_push_notification_config.is_some())
        {
            return Err(A2AError::push_notification_not_supported());
        }
        if !valid_user_message(&req.message) {
            return Err(A2AError::invalid_params(
                "message requires messageId, ROLE_USER and parts",
            ));
        }
        let handler = self.clone();
        // Admission and dedupe persistence must finish even when HTTP is dropped.
        let admission = tokio::spawn(async move { handler.admit(owner, req.message).await })
            .await
            .map_err(|_| A2AError::internal("request failed"))??;
        Ok((admission, length))
    }
}

fn valid_user_message(message: &Message) -> bool {
    !message.message_id.is_empty() && message.role == Role::User && !message.parts.is_empty()
}

fn message_context(message: &Message) -> Result<Option<String>, A2AError> {
    let Some(id) = &message.task_id else {
        return Ok(message.context_id.clone());
    };
    let (derived, _) = parse_task_id(id).map_err(|_| not_found())?;
    if message
        .context_id
        .as_ref()
        .is_some_and(|context| context != derived)
    {
        return Err(A2AError::invalid_params("contextId and taskId must match"));
    }
    Ok(Some(derived.to_owned()))
}
