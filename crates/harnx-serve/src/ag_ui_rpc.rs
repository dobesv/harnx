use crate::ag_ui::AppResponse;
use crate::interrupt_resume::{parse_resume_params, InterruptResumeParam};
use crate::session_actor::{
    PromptResult, ResolvedAgentTarget, SessionCommand, SessionHandle, SessionInfo, SessionKey,
    SessionPromptOptions, SessionRegistry, SessionState,
};
use bytes::Bytes;
use http::{Method, Response, StatusCode};
use http_body_util::BodyExt;
use hyper::{body::Incoming, Request};
use serde::Deserialize;
use serde_json::{json, Value};

use harnx_core::access_rules::AccessRules;
use harnx_core::cid_url::CidUrl;

mod actor;
use actor::{ActorRequest, Operation};
mod cancellation;
mod compaction;
mod hitl_exact;
mod interaction;
mod surface_action;

pub const JSON_RPC_UNKNOWN_SESSION_CODE: i64 = -32001;
const JSON_RPC_METHOD_NOT_FOUND_CODE: i64 = -32601;
const JSON_RPC_INVALID_PARAMS_CODE: i64 = -32602;
const JSON_RPC_UNAVAILABLE_CODE: i64 = -32003;
const JSON_RPC_REJECTED_CODE: i64 = -32004;
const JSON_RPC_ATTACHMENT_NOT_FOUND_CODE: i64 = -32005;
/// Refs in this form carry a source session owner; other refs are validated
/// downstream as before. `CID_PREFIX` is "cid:", so this is "cid:media:".
const MEDIA_CID_PREFIX: &str = "cid:media:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistenceKind {
    Nats,
}

impl PersistenceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nats => "nats",
        }
    }
}

/// Access rules plus the trusted identity of the current request, for
/// authorizing prompt attachments against their source session owner.
///
/// The identity is the same request-header snapshot the route guards use —
/// never anything taken from JSON-RPC parameters — copied out of the request
/// before ownership transfers to the RPC handler.
pub struct RequestAccess<'a> {
    pub(crate) rules: &'a AccessRules,
    pub(crate) config: &'a harnx_runtime::config::Config,
    pub(crate) identity: crate::request_identity::RequestIdentity,
}

/// What a `cid:media` reference check decided for a prompt.
pub(crate) enum AttachmentGuard {
    /// No rules, or every source passed the owner check.
    Allow,
    /// The reference does not parse; the prompt is rejected like an
    /// unresolvable attachment, before any attachment lookup.
    Malformed {
        reference: String,
        error: anyhow::Error,
    },
    /// More `cid:media` refs than [`MAX_PROMPT_MEDIA_REFS`]: a
    /// validation-style rejection, before any broker work.
    TooManyRefs { limit: usize },
    /// The caller may not access the reference's source session, or the
    /// source has no readable owner record. The public error is generic and
    /// never probes whether the referenced object exists.
    Denied,
    /// The source session's metadata could not be read during authorization.
    /// Fail closed, but visibly: an infrastructure outage is not an
    /// authorization verdict. The failure is already logged at `warn`.
    Unavailable,
}

/// Upper bound on `cid:media` refs one prompt may carry when access rules
/// are on. Each distinct source costs a leader-backed metadata read, so
/// without a cap a caller could turn a single prompt into unbounded broker
/// work. The web UI sends one ref per attached image; 32 leaves generous
/// headroom without inviting abuse. Refs are counted before dedup.
const MAX_PROMPT_MEDIA_REFS: usize = 32;

/// Why `media_sources` refused the prompt's `cid:media` refs.
#[derive(Debug)]
enum MediaRefsError {
    /// A ref that does not parse; the whole list fails, matching the
    /// actor's admission rejection.
    Malformed {
        reference: String,
        error: anyhow::Error,
    },
    /// More `cid:media` refs than the limit.
    TooMany { limit: usize },
}

/// Parse the prompt's `cid:media` refs, up to [`MAX_PROMPT_MEDIA_REFS`] of
/// them. A ref that does not parse fails the whole list, matching the
/// actor's admission rejection; non-`cid:media` refs never count toward
/// the cap and are validated downstream as before.
fn media_sources(refs: &[String]) -> Result<Vec<CidUrl>, MediaRefsError> {
    let media: Vec<&String> = refs
        .iter()
        .filter(|reference| reference.starts_with(MEDIA_CID_PREFIX))
        .collect();
    if media.len() > MAX_PROMPT_MEDIA_REFS {
        return Err(MediaRefsError::TooMany {
            limit: MAX_PROMPT_MEDIA_REFS,
        });
    }
    media
        .into_iter()
        .map(|reference| {
            CidUrl::parse(reference).map_err(|error| MediaRefsError::Malformed {
                reference: reference.clone(),
                error,
            })
        })
        .collect()
}

/// The first ref per source session: one metadata read per source, not per
/// reference, keeping the first ref's order.
fn dedupe_sources(sources: Vec<CidUrl>) -> Vec<CidUrl> {
    let mut owners = std::collections::HashSet::new();
    sources
        .into_iter()
        .filter(|url| owners.insert(url.session().owner()))
        .collect()
}

/// Parse and authorize a prompt's `cid:media` references against their source
/// session owners, in the cluster the destination prompt will resolve them.
pub(crate) async fn check_prompt_attachments(
    access: &RequestAccess<'_>,
    params: &PromptParams,
    cluster: &str,
) -> AttachmentGuard {
    match media_sources(&params.attachment_refs) {
        Ok(sources) => authorize_sources(access, cluster, &dedupe_sources(sources)).await,
        Err(MediaRefsError::Malformed { reference, error }) => {
            AttachmentGuard::Malformed { reference, error }
        }
        Err(MediaRefsError::TooMany { limit }) => AttachmentGuard::TooManyRefs { limit },
    }
}

/// The guard verdict for refs whose source sessions the caller may access.
///
/// One read-only metadata handle serves the whole prompt — one broker
/// connection per request, not one per source — and each read stays
/// leader-backed.
async fn authorize_sources(
    access: &RequestAccess<'_>,
    cluster: &str,
    sources: &[CidUrl],
) -> AttachmentGuard {
    // No cid:media refs: nothing to authorize, and a rules-on prompt must
    // not pay a broker round trip (or gain outage failure modes) for refs
    // it does not carry.
    if sources.is_empty() {
        return AttachmentGuard::Allow;
    }
    let store = match crate::session_access::open_session_metadata_readonly(access.config, cluster)
        .await
    {
        Ok(Some(store)) => store,
        // No session metadata exists in the cluster yet: every source
        // is unattributed, so deny, fail closed.
        Ok(None) => return AttachmentGuard::Denied,
        Err(error) => {
            log::warn!(
                "prompt attachment authorization in cluster '{cluster}' could not read session metadata: {}",
                crate::nats_access::sanitized_error_chain(&error)
            );
            return AttachmentGuard::Unavailable;
        }
    };
    let caller = access.identity.caller();
    let check = crate::session_access::SourceCheck {
        store: &store,
        rules: access.rules,
        caller: caller.view(),
        cluster,
        default_cluster: access.config.default_cluster_for_display(),
    };
    for url in sources {
        match check.access(url).await {
            crate::session_access::SourceAccess::Authorized => {}
            crate::session_access::SourceAccess::Denied => return AttachmentGuard::Denied,
            // The read failure is logged at warn inside the check.
            crate::session_access::SourceAccess::Unavailable => {
                return AttachmentGuard::Unavailable;
            }
        }
    }
    AttachmentGuard::Allow
}

/// JSON-RPC response for a denied or malformed attachment ref; `None` when
/// every ref passed and the prompt may continue.
fn attachment_guard_response(
    id: Value,
    guard: AttachmentGuard,
) -> Option<anyhow::Result<AppResponse>> {
    match guard {
        AttachmentGuard::Allow => None,
        AttachmentGuard::Malformed { reference, error } => Some(json_rpc_response(
            StatusCode::CONFLICT,
            json_rpc_error(
                id,
                JSON_RPC_REJECTED_CODE,
                &format!("parse attachment URL '{reference}': {error}"),
                None,
            ),
        )),
        AttachmentGuard::TooManyRefs { limit } => Some(json_rpc_response(
            StatusCode::BAD_REQUEST,
            json_rpc_error(
                id,
                JSON_RPC_INVALID_PARAMS_CODE,
                &format!("attachment_refs: too many cid:media references (limit {limit})"),
                None,
            ),
        )),
        AttachmentGuard::Denied => Some(json_rpc_response(
            StatusCode::NOT_FOUND,
            json_rpc_error(
                id,
                JSON_RPC_ATTACHMENT_NOT_FOUND_CODE,
                "attachment not found",
                None,
            ),
        )),
        // Confirmed unavailability, not a denial: fixed, ref-free body so
        // callers can tell "retry later" from "do not ask again", and the
        // cause is logged at warn server-side.
        AttachmentGuard::Unavailable => Some(json_rpc_response(
            StatusCode::SERVICE_UNAVAILABLE,
            json_rpc_error(
                id,
                JSON_RPC_UNAVAILABLE_CODE,
                "session metadata unavailable",
                None,
            ),
        )),
    }
}

/// The response that stops a prompt whose `cid:media` refs are malformed or
/// unauthorized; `None` lets the prompt continue. Authorization precedes the
/// actor spawn, any resume decision routing, and any attachment lookup, so a
/// denial leaves no durable trace.
async fn prompt_attachment_denial(
    id: &Value,
    params: &PromptParams,
    context: &RpcContext<'_>,
    cluster: &str,
) -> Option<anyhow::Result<AppResponse>> {
    let guard = match context.attachment_access.as_ref() {
        // Rules off: a ref is a bearer capability, as before. Nothing is
        // parsed or authorized here, and no NATS dependency is added.
        None => AttachmentGuard::Allow,
        Some(access) => check_prompt_attachments(access, params, cluster).await,
    };
    attachment_guard_response(id.clone(), guard)
}

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    jsonrpc: String,
    id: Value,
    #[serde(default)]
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

/// What a JSON-RPC request is served with.
pub struct RpcContext<'a> {
    pub config: &'a harnx_runtime::config::Config,
    pub registry: &'a SessionRegistry,
    pub persistence: PersistenceKind,
    /// The Web UI base inferred from the request; see
    /// [`SessionPromptOptions::web_base_url`].
    pub web_base_url: Option<String>,
    /// Identity resolved from request headers, never from JSON-RPC parameters.
    pub user_id: Option<String>,
    /// Caller principals resolved from the request; recorded read-only when
    /// a prompt creates the session's metadata.
    pub user_principals: Option<harnx_core::user_principals::UserPrincipals>,
    /// Access rules and trusted request identity for authorizing prompt
    /// `cid:media` references against their source session owner. `None`
    /// when no access rules are configured: bearer-CID behavior.
    pub attachment_access: Option<RequestAccess<'a>>,
    /// The guard or deferred claim supplies the authorized record's timestamp.
    /// Only requests without access rules carry `None`.
    pub authorized_incarnation: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct PromptParams {
    text: String,
    #[serde(default)]
    working_dir: Option<std::path::PathBuf>,
    #[serde(default)]
    attachment_refs: Vec<String>,
    #[serde(default)]
    resume: Vec<InterruptResumeParam>,
    /// Taken from the request rather than its parameters.
    #[serde(skip)]
    web_base_url: Option<String>,
    /// Maximum run duration in seconds. Positive values can only shorten
    /// the target agent's configured run limits policy.
    #[serde(
        default,
        deserialize_with = "harnx_core::config_data::deserialize_timeout_override"
    )]
    timeout_secs: Option<u64>,
}

fn prompt_has_content(params: &PromptParams) -> bool {
    !params.text.trim().is_empty()
        || !params.attachment_refs.is_empty()
        || !params.resume.is_empty()
}

#[derive(Debug, Deserialize)]
struct HitlDecisionParams {
    tool_call_id: String,
    approved: bool,
    #[serde(default)]
    note: Option<String>,
}

pub async fn handle_ag_ui_rpc(
    req: Request<Incoming>,
    target: &ResolvedAgentTarget,
    session: &str,
    context: RpcContext<'_>,
) -> anyhow::Result<AppResponse> {
    let (parts, body) = req.into_parts();
    let request = RpcRequest {
        method: parts.method,
        target,
        session,
        body: body.collect().await?.to_bytes(),
    };
    handle_ag_ui_rpc_bytes_for_target(request, context, false).await
}

pub async fn handle_ag_ui_rpc_bytes(
    method: Method,
    agent_ref: &str,
    session: &str,
    req_body: Bytes,
    config: &harnx_runtime::config::Config,
    registry: &SessionRegistry,
    persistence: PersistenceKind,
) -> anyhow::Result<AppResponse> {
    let (target, _) = crate::resolve_agent_target(config, agent_ref)
        .await
        .map_err(crate::ag_ui_error_to_anyhow)?;
    let request = RpcRequest {
        method,
        target: &target,
        session,
        body: req_body,
    };
    let context = RpcContext {
        config,
        registry,
        persistence,
        web_base_url: None,
        user_id: None,
        user_principals: None,
        attachment_access: None,
        authorized_incarnation: None,
    };
    handle_ag_ui_rpc_bytes_for_target(request, context, false).await
}

/// One JSON-RPC request addressed to a session.
pub(crate) struct RpcRequest<'a> {
    pub(crate) method: Method,
    pub(crate) target: &'a ResolvedAgentTarget,
    pub(crate) session: &'a str,
    pub(crate) body: Bytes,
}

/// `attachments_preflight_passed` is an internal parameter, not part of
/// [`RpcContext`] (review C-new-2): a deferred session claim already ran
/// the attachment preflight before reservation (design step 3, row g), and
/// its Allow verdict travels here so `handle_prompt` does not re-check the
/// same refs. Every other caller passes `false`.
pub(crate) async fn handle_ag_ui_rpc_bytes_for_target(
    request: RpcRequest<'_>,
    context: RpcContext<'_>,
    attachments_preflight_passed: bool,
) -> anyhow::Result<AppResponse> {
    let RpcRequest {
        method,
        target,
        session,
        body: req_body,
    } = request;
    if method != Method::POST {
        return json_rpc_response(
            StatusCode::METHOD_NOT_ALLOWED,
            json_rpc_error(
                Value::Null,
                -32600,
                "invalid request",
                Some(json!({ "reason": "method must be POST" })),
            ),
        );
    }

    let rpc: JsonRpcRequest = match serde_json::from_slice(&req_body) {
        Ok(rpc) => rpc,
        Err(err) => {
            return json_rpc_response(
                StatusCode::BAD_REQUEST,
                json_rpc_error(
                    Value::Null,
                    -32700,
                    "parse error",
                    Some(json!({ "detail": err.to_string() })),
                ),
            );
        }
    };

    if rpc.jsonrpc != "2.0" || rpc.method.trim().is_empty() {
        return json_rpc_response(
            StatusCode::BAD_REQUEST,
            json_rpc_error(rpc.id, -32600, "invalid request", None),
        );
    }

    if context.attachment_access.is_some() && context.authorized_incarnation.is_none() {
        return actor::ActorError::Unconfirmed.response(rpc.id);
    }
    let key = SessionKey::new(target.clone(), session);
    dispatch_rpc(rpc, context, key, attachments_preflight_passed).await
}

// qual:allow(complexity, max_cyclomatic=11) reason: "the match is the RPC dispatch table: one arm per session method; merging or splitting arms would obscure the method map, and every arm is a one-line delegation."
async fn dispatch_rpc(
    rpc: JsonRpcRequest,
    context: RpcContext<'_>,
    key: SessionKey,
    attachments_preflight_passed: bool,
) -> anyhow::Result<AppResponse> {
    let RpcContext {
        config,
        registry,
        persistence,
        authorized_incarnation,
        ..
    } = context;

    let actor = ActorRequest {
        context: &context,
        key: &key,
    };
    match rpc.method.as_str() {
        "session/get" => {
            let get = SessionGet {
                key,
                persistence,
                authorized_incarnation,
            };
            handle_get(rpc.id, config, registry, get).await
        }
        "session/history" => {
            crate::session_history::rpc(rpc.id, rpc.params, (config, registry, key)).await
        }
        "session/prompt" => {
            handle_prompt(rpc.id, rpc.params, actor, attachments_preflight_passed).await
        }
        "session/hitl_decision" => handle_hitl_decision(rpc.id, rpc.params, actor).await,
        "session/hitl_decision_exact" => hitl_exact::handle(rpc.id, rpc.params, actor).await,
        "session/interaction_response" => interaction::handle(rpc.id, rpc.params, actor).await,
        "session/surface_action" => surface_action::handle(rpc.id, rpc.params, actor).await,
        "session/cancel" => {
            actor
                .control(rpc.id, Operation::Cancel, cancellation::submit)
                .await
        }
        "session/compact" => {
            actor
                .control(rpc.id, Operation::Compact, compaction::submit)
                .await
        }
        "session/mark_read" => handle_mark_read(rpc.id, config, key).await,
        "session/mark_unread" => handle_mark_unread(rpc.id, config, key).await,
        _ => json_rpc_response(
            StatusCode::OK,
            json_rpc_error(
                rpc.id,
                JSON_RPC_METHOD_NOT_FOUND_CODE,
                "method not found",
                None,
            ),
        ),
    }
}

/// One `session/get` request: the session, how it persists and the
/// incarnation the access guard authorized.
pub(crate) struct SessionGet {
    pub(crate) key: SessionKey,
    pub(crate) persistence: PersistenceKind,
    pub(crate) authorized_incarnation: Option<chrono::DateTime<chrono::Utc>>,
}

pub(crate) async fn handle_get(
    id: Value,
    config: &harnx_runtime::config::Config,
    registry: &SessionRegistry,
    get: SessionGet,
) -> anyhow::Result<AppResponse> {
    let SessionGet {
        key,
        persistence,
        authorized_incarnation,
    } = get;
    if !session_exists(config, &key).await? && !registry.has_session(&key) {
        return json_rpc_response(
            StatusCode::NOT_FOUND,
            json_rpc_error(
                id,
                JSON_RPC_UNKNOWN_SESSION_CODE,
                "session not found",
                Some(json!({ "agent": key.agent(), "session": key.session })),
            ),
        );
    }

    let handle = registry.get_or_spawn(key.clone());
    let mut info = get_info(&handle, authorized_incarnation).await;
    if handle.tx.is_closed() {
        // The actor retired while answering (its session was deleted and
        // recreated) or stopped. Ask the registry's current actor instead of
        // reporting the retired incarnation.
        info = get_info(&registry.get_or_spawn(key), authorized_incarnation).await;
    }
    let info = info.and_then(|info| {
        if crate::session_access::AuthorizedIncarnation::admits(
            authorized_incarnation,
            info.incarnation,
        ) {
            Ok(info)
        } else {
            Err(INCARNATION_CHANGED.to_string())
        }
    });
    let info = match info {
        Ok(info) => info,
        Err(message) => {
            return json_rpc_response(
                StatusCode::SERVICE_UNAVAILABLE,
                json_rpc_error(id, -32003, &message, None),
            );
        }
    };
    json_rpc_response(
        StatusCode::OK,
        json!({ "jsonrpc": "2.0", "id": id, "result": session_get_result(&info, persistence.as_str()) }),
    )
}

pub(crate) fn session_get_result(info: &SessionInfo, persistence: &str) -> Value {
    let mut result = json!({
        "state": session_state_json(&info.state, info.worker_active),
        "canPrompt": info.capabilities.can_prompt,
        "canCancel": info.capabilities.can_cancel,
        "history_snapshot": info.history_snapshot,
        "history_reasoning": info.history_reasoning,
        "history_tool_coalesce": info.history_tool_coalesce,
        "history_runtime_notes": info.history_runtime_notes,
        "history_warnings": info.history_warnings,
        "capabilities": { "multiClient": true, "persistence": persistence },
    });
    if let Some(compaction) = &info.compaction {
        result["compaction"] = json!(compaction);
    }
    if let Some(last_turn) = &info.last_turn {
        result["last_turn"] = json!(last_turn);
    }
    result
}

/// The prompt's parameters, or the response rejecting them.
fn prompt_params(
    id: &Value,
    params: Option<Value>,
) -> Result<PromptParams, Box<anyhow::Result<AppResponse>>> {
    let invalid = |expected: Value| {
        Box::new(json_rpc_response(
            StatusCode::BAD_REQUEST,
            json_rpc_error(
                id.clone(),
                -32602,
                "invalid params",
                Some(json!({ "expected": expected })),
            ),
        ))
    };
    let Some(value) = params else {
        return Err(invalid(json!({ "text": "string" })));
    };
    let params: PromptParams = serde_json::from_value(value)
        .map_err(|_| invalid(json!({ "text": "string", "working_dir": "string?" })))?;
    if !prompt_has_content(&params) {
        return Err(invalid(json!({ "text": "non-empty string" })));
    }
    Ok(params)
}

/// Classify a JSON-RPC body as a creating `session/prompt` for a deferred
/// session claim (plan design step 3, rows b-e): the body must parse as a
/// valid JSON-RPC envelope, the method must be exactly `session/prompt`,
/// the prompt must carry content (`prompt_params` already refuses an
/// empty one), and resume entries disqualify — nothing can be pending on
/// a missing session, decision D6. Anything that does not qualify stays
/// hidden behind the guard's 404.
pub(crate) fn rpc_prompt_claim(body: &[u8]) -> Option<PromptParams> {
    let rpc: JsonRpcRequest = serde_json::from_slice(body).ok()?;
    if rpc.jsonrpc != "2.0" || rpc.method.trim().is_empty() {
        return None;
    }
    if rpc.method != "session/prompt" {
        return None;
    }
    let params = prompt_params(&rpc.id, rpc.params).ok()?;
    if !params.resume.is_empty() {
        return None;
    }
    Some(params)
}

async fn handle_prompt(
    id: Value,
    params: Option<Value>,
    actor: ActorRequest<'_>,
    attachments_preflight_passed: bool,
) -> anyhow::Result<AppResponse> {
    let context = actor.context;
    let mut params = match prompt_params(&id, params) {
        Ok(params) => params,
        Err(response) => return *response,
    };
    params.web_base_url = context.web_base_url.clone();

    // Attachment authorization precedes the actor spawn, any resume decision
    // routing, and any attachment lookup: a denial leaves no durable trace.
    // A deferred claim already ran this check before reserving the session;
    // the carried verdict means the same refs are not re-checked here.
    if !attachments_preflight_passed {
        if let Some(response) =
            prompt_attachment_denial(&id, &params, context, actor.key.cluster()).await
        {
            return response;
        }
    }

    let handle = match actor.resolve(Operation::Prompt).await {
        Ok(handle) => handle,
        Err(error) => return error.response(id),
    };
    let resume_applied = match apply_resume_params(id.clone(), &handle, &params.resume).await {
        Ok(applied) => applied,
        Err(response) => return *response,
    };

    if params.text.trim().is_empty() && params.attachment_refs.is_empty() {
        return json_rpc_response(
            StatusCode::OK,
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "status": "accepted", "applied": resume_applied.unwrap_or(false) }
            }),
        );
    }
    submit_prompt(id, &handle, &params, resume_applied, context).await
}

/// Parse the prompt's resume params and route each decision to the session
/// actor, ahead of the prompt. `Ok(None)` means no resume params were
/// present; the inner bool says whether any decision applied. `Err` is the
/// ready JSON-RPC error response: invalid resume params, or a decision the
/// session actor failed to route.
async fn apply_resume_params(
    id: Value,
    handle: &SessionHandle,
    resume_params: &[crate::interrupt_resume::InterruptResumeParam],
) -> Result<Option<bool>, Box<anyhow::Result<AppResponse>>> {
    let resume = match parse_resume_params(resume_params) {
        Ok(resume) => resume,
        Err(err) => {
            return Err(Box::new(json_rpc_response(
                StatusCode::BAD_REQUEST,
                json_rpc_error(
                    id,
                    JSON_RPC_INVALID_PARAMS_CODE,
                    "invalid params",
                    Some(json!({ "detail": err.to_string() })),
                ),
            )));
        }
    };
    if resume.is_empty() {
        return Ok(None);
    }
    let mut applied = false;
    for decision in resume {
        let approved = matches!(
            decision.status,
            crate::interrupt_resume::InterruptResumeStatus::Approved
        );
        match route_hitl_decision(
            handle,
            decision.interrupt_id,
            approved,
            decision.payload.reason,
        )
        .await
        {
            Ok(decision_applied) => applied |= decision_applied,
            Err(error) => {
                return Err(Box::new(json_rpc_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json_rpc_error(id, JSON_RPC_UNAVAILABLE_CODE, &error.to_string(), None),
                )));
            }
        }
    }
    Ok(Some(applied))
}

fn build_prompt_options(params: &PromptParams, context: &RpcContext<'_>) -> SessionPromptOptions {
    SessionPromptOptions {
        working_dir: params.working_dir.clone(),
        attachment_refs: params.attachment_refs.clone(),
        web_base_url: params.web_base_url.clone(),
        user_id: context.user_id.clone(),
        user_principals: context.user_principals.clone(),
        timeout_secs: params.timeout_secs,
        ..Default::default()
    }
}

async fn submit_prompt(
    id: Value,
    handle: &SessionHandle,
    params: &PromptParams,
    resume_applied: Option<bool>,
    context: &RpcContext<'_>,
) -> anyhow::Result<AppResponse> {
    let result = match prompt(handle, &params.text, build_prompt_options(params, context)).await {
        Ok(result) => result,
        Err(message) => {
            return json_rpc_response(
                StatusCode::SERVICE_UNAVAILABLE,
                json_rpc_error(id, -32003, &message, None),
            );
        }
    };
    let mut result_json = match result {
        PromptResult::Accepted { run_id, message_id } => {
            json!({ "status": "accepted", "run_id": run_id, "message_id": message_id })
        }
        PromptResult::Enqueued { run_id, message_id } => {
            json!({ "status": "enqueued", "run_id": run_id, "message_id": message_id })
        }
        PromptResult::Rejected { .. }
            if handle.tx.is_closed() && context.authorized_incarnation.is_some() =>
        {
            return actor::ActorError::Unconfirmed.response(id);
        }
        PromptResult::Rejected { reason } => {
            return json_rpc_response(
                StatusCode::CONFLICT,
                json_rpc_error(id, JSON_RPC_REJECTED_CODE, &reason, None),
            );
        }
    };
    if let Some(applied) = resume_applied {
        result_json["applied"] = json!(applied);
    }
    json_rpc_response(
        StatusCode::OK,
        json!({ "jsonrpc": "2.0", "id": id, "result": result_json }),
    )
}

async fn handle_hitl_decision(
    id: Value,
    params: Option<Value>,
    actor: ActorRequest<'_>,
) -> anyhow::Result<AppResponse> {
    let params: HitlDecisionParams = match params
        .and_then(|value| serde_json::from_value(value).ok())
        .filter(|params: &HitlDecisionParams| !params.tool_call_id.trim().is_empty())
    {
        Some(params) => params,
        None => {
            return json_rpc_response(
                StatusCode::BAD_REQUEST,
                json_rpc_error(
                    id,
                    -32602,
                    "invalid params",
                    Some(json!({
                        "expected": {
                            "tool_call_id": "non-empty string",
                            "approved": "boolean",
                            "note": "optional string"
                        }
                    })),
                ),
            );
        }
    };
    let handle = match actor.resolve(Operation::Decision).await {
        Ok(handle) => handle,
        Err(error) => return error.response(id),
    };
    match route_hitl_decision(&handle, params.tool_call_id, params.approved, params.note).await {
        Ok(applied) => json_rpc_response(
            StatusCode::OK,
            json!({ "jsonrpc": "2.0", "id": id, "result": { "applied": applied } }),
        ),
        Err(error) => json_rpc_response(
            StatusCode::SERVICE_UNAVAILABLE,
            json_rpc_error(id, -32003, &error.to_string(), None),
        ),
    }
}

/// Why a decision sent to a session actor was not applied.
#[derive(Debug)]
pub(crate) enum DecisionError {
    /// No answer came back. Whether the decision landed is unknown, but
    /// sending it again is safe: it can only be applied once.
    NoReply,
    /// The actor answered that routing the decision failed.
    Failed(String),
}

impl std::fmt::Display for DecisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoReply => f.write_str("session actor unavailable"),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

pub(crate) async fn route_hitl_decision(
    handle: &SessionHandle,
    tool_call_id: String,
    approved: bool,
    note: Option<String>,
) -> Result<bool, DecisionError> {
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    handle
        .tx
        .send(SessionCommand::HitlApprovalDecision {
            tool_call_id,
            approved,
            note,
            reply: reply_tx,
        })
        .await
        .map_err(|_| DecisionError::NoReply)?;
    reply_rx
        .await
        .map_err(|_| DecisionError::NoReply)?
        .map_err(DecisionError::Failed)
}

async fn session_exists(
    config: &harnx_runtime::config::Config,
    key: &SessionKey,
) -> anyhow::Result<bool> {
    crate::session_routes::canonical_agent_session_exists(
        config,
        crate::session_routes::AgentSessionRef::from_key(key),
    )
    .await
}

async fn handle_mark_read(
    id: Value,
    config: &harnx_runtime::config::Config,
    key: SessionKey,
) -> anyhow::Result<AppResponse> {
    handle_mark_read_state(id, config, key, MarkReadOp::Read).await
}

async fn handle_mark_unread(
    id: Value,
    config: &harnx_runtime::config::Config,
    key: SessionKey,
) -> anyhow::Result<AppResponse> {
    handle_mark_read_state(id, config, key, MarkReadOp::Unread).await
}

/// Operation type for mark read/unread handlers.
enum MarkReadOp {
    Read,
    Unread,
}

impl MarkReadOp {
    fn error_message(&self) -> &'static str {
        match self {
            MarkReadOp::Read => "Failed to mark session as read",
            MarkReadOp::Unread => "Failed to mark session as unread",
        }
    }
}

/// Shared handler for session/mark_read and session/mark_unread RPC methods.
async fn handle_mark_read_state(
    id: Value,
    config: &harnx_runtime::config::Config,
    key: SessionKey,
    op: MarkReadOp,
) -> anyhow::Result<AppResponse> {
    if !session_exists(config, &key).await? {
        return json_rpc_response(
            StatusCode::NOT_FOUND,
            json_rpc_error(
                id,
                JSON_RPC_UNKNOWN_SESSION_CODE,
                "session not found",
                Some(json!({ "agent": key.agent(), "session": key.session })),
            ),
        );
    }

    let jetstream = crate::serve_nats_jetstream(config, key.cluster()).await?;
    let metadata_store =
        harnx_runtime::nats_session_metadata::SessionMetadataStore::ensure(&jetstream, 1)
            .await
            .map_err(|err| anyhow::anyhow!("Failed to get metadata store: {err}"))?;

    let storage_key = key.storage_key();
    match op {
        MarkReadOp::Read => {
            metadata_store
                .mark_read(&storage_key)
                .await
                .map_err(|err| anyhow::anyhow!("{}: {err}", op.error_message()))?;
        }
        MarkReadOp::Unread => {
            metadata_store
                .mark_unread(&storage_key)
                .await
                .map_err(|err| anyhow::anyhow!("{}: {err}", op.error_message()))?;
        }
    }

    json_rpc_response(
        StatusCode::OK,
        json!({ "jsonrpc": "2.0", "id": id, "result": { "status": "ok" } }),
    )
}

/// The session's state as a client reads it. `worker_active` is the session
/// lease: a turn this server never prompted still runs somewhere, and a client
/// that only ever saw `idle` for it could not offer to stop it.
///
/// A turn held at an approval gate reports a status of its own. It is not
/// interrupted — nothing stopped it, and a client's next move is a decision,
/// not another interrupt.
fn session_state_json(state: &SessionState, worker_active: bool) -> Value {
    match state {
        SessionState::Idle if worker_active => json!({ "status": "running" }),
        SessionState::Idle => json!({ "status": "idle" }),
        SessionState::Pending => json!({ "status": "running" }),
        SessionState::Stalled { prompt_seq, reason } => json!({
            "status": "stalled",
            "reason": reason.as_str(),
            "prompt_seq": prompt_seq,
        }),
        SessionState::Running { run_id, started_at } => json!({
            "status": "running",
            "run_id": run_id,
            "started_at": started_at,
        }),
        SessionState::Interrupting => json!({ "status": "interrupting" }),
        SessionState::Interrupted { cancel_seq } => json!({
            "status": "interrupted",
            "cancel_seq": cancel_seq,
        }),
        SessionState::AwaitingApproval { pending } => json!({
            "status": "awaiting_approval",
            "pending_interrupts": pending.metadata,
        }),
    }
}

async fn prompt(
    handle: &SessionHandle,
    text: &str,
    options: SessionPromptOptions,
) -> Result<PromptResult, String> {
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    handle
        .tx
        .send(SessionCommand::Prompt {
            text: text.to_string(),
            options,
            reply: reply_tx,
        })
        .await
        .map_err(|_| "session actor unavailable".to_string())?;
    reply_rx
        .await
        .map_err(|_| "session actor dropped prompt reply".to_string())
}

/// The session was deleted and recreated after the access guard authorized
/// this request. Retrying re-runs the guard against the new owner.
pub(crate) const INCARNATION_CHANGED: &str =
    "session changed after the request was authorized; retry the request";

async fn get_info(
    handle: &SessionHandle,
    authorized: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<SessionInfo, String> {
    let (reply, reply_rx) = tokio::sync::oneshot::channel();
    let command = match authorized {
        Some(authorized) => SessionCommand::Guarded {
            authorized,
            request: crate::session_actor::GuardedRequest::Get(reply),
        },
        None => SessionCommand::Get { reply },
    };
    handle
        .tx
        .send(command)
        .await
        .map_err(|_| "session actor unavailable".to_string())?;
    reply_rx.await.map_err(|_| match authorized {
        Some(_) => INCARNATION_CHANGED.to_string(),
        None => "session actor dropped get reply".to_string(),
    })
}

pub(crate) fn json_rpc_error(id: Value, code: i64, message: &str, data: Option<Value>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
            "data": data,

        }
    })
}

pub(crate) fn json_rpc_response(status: StatusCode, data: Value) -> anyhow::Result<AppResponse> {
    Ok(Response::builder()
        .status(status)
        .header("Content-Type", "application/json; charset=utf-8")
        .body(crate::full_body(Bytes::from(data.to_string())))?)
}

#[cfg(test)]
mod tests {

    #[tokio::test]
    async fn hitl_submit_routes_to_session_actor_worker_command() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let handle = SessionHandle { tx, actor_id: 1 };
        let receiver = tokio::spawn(async move {
            let command = rx.recv().await.expect("HITL command");
            let SessionCommand::HitlApprovalDecision {
                tool_call_id,
                approved,
                note,
                reply,
            } = command
            else {
                panic!("expected HITL decision command");
            };
            assert_eq!(tool_call_id, "tool-42");
            assert!(!approved);
            assert_eq!(note.as_deref(), Some("denied by operator"));
            reply.send(Ok(true)).expect("decision acknowledgement");
        });

        let applied = route_hitl_decision(
            &handle,
            "tool-42".to_string(),
            false,
            Some("denied by operator".to_string()),
        )
        .await
        .expect("route HITL decision");
        assert!(applied);
        receiver.await.expect("command receiver");
    }

    use super::*;
    use crate::{
        session_actor::{SessionKey, SessionRegistry, StallReason},
        test_support::{wait_for_state, TestConfigSandbox},
    };
    use bytes::Bytes;
    use harnx_runtime::{client::TestStateGuard, AgentCallFn};
    use http_body_util::BodyExt;
    use serde_json::json;
    use std::sync::Arc;
    use tokio::{sync::Notify, time::Duration};

    fn registry_with_call_fn(call_fn: AgentCallFn) -> SessionRegistry {
        SessionRegistry::new_for_tests(
            crate::session_actor::load_base_config_for_tests(),
            Duration::from_millis(25),
            Some(call_fn),
        )
    }

    #[test]
    fn prompt_content_accepts_attachments_and_resume_but_rejects_empty_prompt() {
        let attachment_prompt = PromptParams {
            text: " \n".into(),
            working_dir: None,
            attachment_refs: vec!["cid:image".into()],
            resume: vec![],
            web_base_url: None,
            timeout_secs: None,
        };
        assert!(prompt_has_content(&attachment_prompt));

        let resume_prompt = PromptParams {
            text: "".into(),
            working_dir: None,
            attachment_refs: vec![],
            resume: vec![InterruptResumeParam {
                interrupt_id: "interrupt".into(),
                status: "resolved".into(),
                payload: crate::interrupt_resume::InterruptResumePayloadParam {
                    approved: true,
                    reason: None,
                },
            }],
            web_base_url: None,
            timeout_secs: None,
        };
        assert!(prompt_has_content(&resume_prompt));

        for text in ["", " \t\n"] {
            for attachment_refs in [Vec::new(), vec!["cid:image".into()]] {
                let prompt = PromptParams {
                    text: text.into(),
                    working_dir: None,
                    attachment_refs,
                    resume: vec![],
                    web_base_url: None,
                    timeout_secs: None,
                };
                assert_eq!(
                    prompt_has_content(&prompt),
                    !prompt.attachment_refs.is_empty()
                );
            }
        }
    }

    async fn response_json(response: AppResponse) -> Value {
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        serde_json::from_slice(&body).expect("json body")
    }

    async fn seed_rpc_session(
        config: &harnx_runtime::config::Config,
        messages: &[harnx_core::message::Message],
    ) -> bool {
        crate::test_support::seed_nats_session(
            config,
            crate::test_support::NatsSessionSeed {
                agent: "plain",
                session_id: "rpc-get",
                messages,
            },
        )
        .await
    }

    #[tokio::test]
    async fn rpc_session_get_known_session_returns_state_history_and_capabilities() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");

        let call_fn: AgentCallFn = Arc::new(move |_input, _config, _abort| {
            Box::pin(async move {
                Ok((
                    "hello".to_string(),
                    None,
                    vec![],
                    harnx_runtime::client::CompletionTokenUsage::default(),
                ))
            })
        });
        let registry = registry_with_call_fn(call_fn);
        let handle = registry.get_or_spawn(SessionKey::local("plain", "rpc-get"));
        let _ = prompt(&handle, "seed history", SessionPromptOptions::default()).await;
        wait_for_state(&handle, "idle after seeding history", |state| {
            *state == SessionState::Idle
        })
        .await;

        let base_config = crate::session_actor::load_base_config_for_tests();
        let messages = crate::session_actor::load_test_session_messages("plain", "rpc-get");
        if !seed_rpc_session(&base_config, &messages).await {
            return;
        }

        let response = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "rpc-get",
            Bytes::from(json!({"jsonrpc":"2.0","id":1,"method":"session/get"}).to_string()),
            &base_config,
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("rpc response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["jsonrpc"], "2.0");
        assert_eq!(body["id"], 1);
        assert_eq!(body["result"]["capabilities"]["multiClient"], true);
        assert_eq!(body["result"]["capabilities"]["persistence"], "nats");
        assert_eq!(body["result"]["state"]["status"], "idle");
        assert_eq!(body["result"]["history_warnings"], json!([]));
        assert!(body["result"]["history_snapshot"]
            .as_array()
            .expect("history array")
            .iter()
            .any(|msg| msg["content"] == "seed history"));
    }

    #[tokio::test]
    async fn rpc_session_get_unknown_session_returns_not_found_error() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");
        let registry = SessionRegistry::new(crate::session_actor::load_base_config_for_tests());

        let response = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "never-ran",
            Bytes::from(json!({"jsonrpc":"2.0","id":"x","method":"session/get"}).to_string()),
            &crate::session_actor::load_base_config_for_tests(),
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("rpc response");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = response_json(response).await;
        assert_eq!(body["error"]["code"], JSON_RPC_UNKNOWN_SESSION_CODE);
        assert_eq!(body["error"]["message"], "session not found");
    }

    #[tokio::test]
    async fn rpc_session_prompt_unknown_session_spawns_actor_and_accepts_prompt() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");
        let call_fn: AgentCallFn = Arc::new(|_input, _config, _abort| {
            Box::pin(async {
                Ok((
                    "hello reply".to_string(),
                    None,
                    vec![],
                    harnx_runtime::client::CompletionTokenUsage::default(),
                ))
            })
        });
        let registry = registry_with_call_fn(call_fn);
        let key = SessionKey::local("plain", "never-prompted");
        assert!(!registry.has_session(&key));

        let response = handle_ag_ui_rpc_bytes(Method::POST, "plain", "never-prompted", Bytes::from(json!({"jsonrpc":"2.0","id":11,"method":"session/prompt","params":{"text":"hello"}}).to_string()), &crate::session_actor::load_base_config_for_tests(), &registry, PersistenceKind::Nats).await.expect("rpc response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["jsonrpc"], "2.0");
        assert_eq!(body["id"], 11);
        assert_eq!(body["result"]["status"], "accepted");
        assert!(body["result"]["run_id"].as_str().is_some());
        assert!(registry.has_session(&key));
    }

    #[tokio::test]
    async fn rpc_session_prompt_unknown_agent_does_not_spawn_actor() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        let config = sandbox.config();
        let registry = SessionRegistry::new(config.clone());
        let key = SessionKey::local("missing-agent", "never-prompted");

        let error = handle_ag_ui_rpc_bytes(
            Method::POST,
            "missing-agent",
            "never-prompted",
            Bytes::from(json!({"jsonrpc":"2.0","id":11,"method":"session/prompt","params":{"text":"hello"}}).to_string()),
            &config,
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect_err("unknown agent must still fail validation");
        assert_eq!(
            crate::status_from_error(&error),
            Some(StatusCode::NOT_FOUND)
        );
        assert!(!registry.has_session(&key));
    }

    #[tokio::test]
    async fn rpc_session_cancel_unknown_session_returns_not_found_without_spawning_actor() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");
        let registry = SessionRegistry::new(crate::session_actor::load_base_config_for_tests());
        let key = SessionKey::local("plain", "never-cancelled");

        let response = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "never-cancelled",
            Bytes::from(json!({"jsonrpc":"2.0","id":12,"method":"session/cancel"}).to_string()),
            &crate::session_actor::load_base_config_for_tests(),
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("rpc response");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = response_json(response).await;
        assert_eq!(body["error"]["code"], JSON_RPC_UNKNOWN_SESSION_CODE);
        assert_eq!(body["error"]["message"], "session not found");
        assert!(!registry.has_session(&key));
    }

    #[tokio::test]
    async fn rpc_session_prompt_returns_ack_and_persists_effect() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");

        let call_fn: AgentCallFn = Arc::new(move |_input, _config, _abort| {
            Box::pin(async move {
                Ok((
                    "prompt reply".to_string(),
                    None,
                    vec![],
                    harnx_runtime::client::CompletionTokenUsage::default(),
                ))
            })
        });
        let registry = registry_with_call_fn(call_fn);

        let handle = registry.get_or_spawn(SessionKey::local("plain", "rpc-prompt"));

        let response = handle_ag_ui_rpc_bytes(Method::POST, "plain", "rpc-prompt", Bytes::from(json!({"jsonrpc":"2.0","id":7,"method":"session/prompt","params":{"text":"run me"}}).to_string()), &crate::session_actor::load_base_config_for_tests(), &registry, PersistenceKind::Nats).await.expect("rpc response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["result"]["status"], "accepted");
        assert!(body["result"]["run_id"].as_str().is_some());

        wait_for_state(&handle, "idle after RPC prompt", |state| {
            *state == SessionState::Idle
        })
        .await;
        let messages = crate::session_actor::load_test_session_messages("plain", "rpc-prompt");
        assert!(messages
            .iter()
            .any(|msg| msg.role.is_user() && msg.content.to_text() == "run me"));
    }

    #[tokio::test]
    async fn rpc_session_prompt_with_text_and_resume_routes_both_commands() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");
        let config = crate::session_actor::load_base_config_for_tests();
        let registry = SessionRegistry::new(config.clone());
        let key = SessionKey::local("plain", "rpc-prompt-resume");
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        registry.insert_handle_for_tests(key, SessionHandle { tx, actor_id: 1 });

        let actor = tokio::spawn(async move {
            let SessionCommand::HitlApprovalDecision {
                tool_call_id,
                approved,
                note,
                reply,
            } = rx.recv().await.expect("resume decision command")
            else {
                panic!("resume decision must be routed before prompt");
            };
            assert_eq!(tool_call_id, "tool-99");
            assert!(approved);
            assert_eq!(note.as_deref(), Some("approved in test"));
            reply.send(Ok(true)).expect("decision acknowledgement");

            let SessionCommand::Prompt {
                text,
                options,
                reply,
            } = rx.recv().await.expect("prompt command")
            else {
                panic!("prompt must follow resume decision");
            };
            assert_eq!(text, "continue with this request");
            assert_eq!(options, SessionPromptOptions::default());
            let accepted = PromptResult::Accepted {
                run_id: "combined-run".into(),
                message_id: None,
            };
            reply.send(accepted).expect("prompt acknowledgement");
        });

        let response = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "rpc-prompt-resume",
            Bytes::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 8,
                    "method": "session/prompt",
                    "params": {
                        "text": "continue with this request",
                        "resume": [{
                            "interruptId": "tool-99",
                            "status": "resolved",
                            "payload": {
                                "approved": true,
                                "reason": "approved in test"
                            }
                        }]
                    }
                })
                .to_string(),
            ),
            &config,
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("combined prompt and resume response");

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["result"]["status"], "accepted");
        assert_eq!(body["result"]["run_id"], "combined-run");
        assert_eq!(body["result"]["applied"], true);
        actor.await.expect("mock session actor");
    }

    #[tokio::test]
    async fn rpc_session_prompt_with_text_stops_when_resume_routing_fails() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");
        let config = crate::session_actor::load_base_config_for_tests();
        let registry = SessionRegistry::new(config.clone());
        let key = SessionKey::local("plain", "rpc-prompt-resume-failure");
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        registry.insert_handle_for_tests(key, SessionHandle { tx, actor_id: 2 });

        let actor = tokio::spawn(async move {
            let SessionCommand::HitlApprovalDecision { reply, .. } =
                rx.recv().await.expect("resume decision command")
            else {
                panic!("resume decision must be routed before prompt");
            };
            reply
                .send(Err("decision routing failed".to_string()))
                .expect("decision failure acknowledgement");
            assert!(
                tokio::time::timeout(Duration::from_millis(50), rx.recv())
                    .await
                    .is_err(),
                "prompt must not be submitted after decision failure"
            );
        });

        let response = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "rpc-prompt-resume-failure",
            Bytes::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 9,
                    "method": "session/prompt",
                    "params": {
                        "text": "must not run",
                        "resume": [{
                            "interruptId": "tool-failure",
                            "status": "resolved",
                            "payload": { "approved": true }
                        }]
                    }
                })
                .to_string(),
            ),
            &config,
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("failed resume response");

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = response_json(response).await;
        assert_eq!(body["error"]["code"], -32003);
        assert_eq!(body["error"]["message"], "decision routing failed");
        actor.await.expect("mock session actor");
    }

    #[tokio::test]
    async fn rpc_session_cancel_while_running_returns_ack() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");

        let gate_ready = Arc::new(Notify::new());
        let gate_release = Arc::new(Notify::new());
        let call_fn: AgentCallFn = {
            let gate_ready = gate_ready.clone();
            let gate_release = gate_release.clone();
            Arc::new(move |_input, _config, _abort| {
                let gate_ready = gate_ready.clone();
                let gate_release = gate_release.clone();
                Box::pin(async move {
                    gate_ready.notify_one();
                    gate_release.notified().await;
                    Ok((
                        "done".to_string(),
                        None,
                        vec![],
                        harnx_runtime::client::CompletionTokenUsage::default(),
                    ))
                })
            })
        };
        let registry = registry_with_call_fn(call_fn);
        let handle = registry.get_or_spawn(SessionKey::local("plain", "rpc-cancel"));
        let _ = prompt(&handle, "cancel me", SessionPromptOptions::default()).await;
        gate_ready.notified().await;

        let response = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "rpc-cancel",
            Bytes::from(json!({"jsonrpc":"2.0","id":9,"method":"session/cancel"}).to_string()),
            &crate::session_actor::load_base_config_for_tests(),
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("rpc response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["result"]["outcome"], "accepted");
        gate_release.notify_one();
    }

    /// The interrupt a client is told about has to be the one the log took, and
    /// it has to survive the history refresh every `session/get` performs.
    #[tokio::test(flavor = "multi_thread")]
    async fn rpc_session_get_reports_the_interrupt_the_log_accepted() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");
        let config = sandbox.config();
        let session_id = format!("rpc-interrupt-{}", uuid::Uuid::new_v4());
        assert!(
            crate::test_support::seed_nats_session(
                &config,
                crate::test_support::NatsSessionSeed {
                    agent: "plain",
                    session_id: &session_id,
                    messages: &[harnx_core::message::Message {
                        id: Some("interrupt-me".into()),
                        role: harnx_core::message::MessageRole::User,
                        content: harnx_core::message::MessageContent::Text("long answer".into()),
                        ..Default::default()
                    }],
                }
            )
            .await,
            "NATS required"
        );
        let registry = SessionRegistry::new(config.clone());

        let accepted = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            &session_id,
            Bytes::from(json!({"jsonrpc":"2.0","id":1,"method":"session/cancel"}).to_string()),
            &config,
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("interrupt response");
        assert_eq!(accepted.status(), StatusCode::OK);
        let accepted = response_json(accepted).await;
        assert_eq!(accepted["result"]["outcome"], "accepted");
        let cancel_seq = accepted["result"]["cancel_seq"]
            .as_u64()
            .expect("accepted interrupt names its sequence");

        let state = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            &session_id,
            Bytes::from(json!({"jsonrpc":"2.0","id":2,"method":"session/get"}).to_string()),
            &config,
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("state response");
        let state = response_json(state).await;
        assert_eq!(state["result"]["state"]["status"], "interrupted");
        assert_eq!(state["result"]["state"]["cancel_seq"], cancel_seq);
    }

    /// Interrupting a session parked at an approval gate has to stick: the gate
    /// belongs to the turn the `Cancel` ended, so the refresh behind the next
    /// `session/get` must not park the session back at it.
    #[tokio::test(flavor = "multi_thread")]
    async fn rpc_session_get_keeps_an_interrupt_that_overtook_an_approval_gate() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");
        let config = sandbox.config();
        let session_id = format!("rpc-gated-interrupt-{}", uuid::Uuid::new_v4());
        assert!(
            crate::test_support::seed_nats_session(
                &config,
                crate::test_support::NatsSessionSeed {
                    agent: "plain",
                    session_id: &session_id,
                    messages: &[harnx_core::message::Message {
                        id: Some("gated".into()),
                        role: harnx_core::message::MessageRole::User,
                        content: harnx_core::message::MessageContent::Text("run a tool".into()),
                        ..Default::default()
                    }],
                }
            )
            .await,
            "NATS required"
        );
        let jetstream = config
            .nats_jetstream(crate::LOCAL_CLUSTER_KEY)
            .await
            .expect("local JetStream");
        harnx_runtime::nats_session_log::NatsSessionLog::new(
            jetstream,
            harnx_core::session_identity::session_key(Some("plain"), &session_id),
        )
        .with_replicas(1)
        .append_event_async(
            &harnx_core::session::SessionLogEntry::HitlApprovalRequested {
                tool_call_id: "gated-call".to_string(),
                summary: "Approve the call".to_string(),
                fence_token: 1,
            },
        )
        .await
        .expect("append approval request");
        let registry = SessionRegistry::new(config.clone());

        let gated = session_status(&config, &registry, &session_id).await;
        assert_eq!(gated["result"]["state"]["status"], "awaiting_approval");

        let accepted = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            &session_id,
            Bytes::from(json!({"jsonrpc":"2.0","id":1,"method":"session/cancel"}).to_string()),
            &config,
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("interrupt response");
        let accepted = response_json(accepted).await;
        assert_eq!(accepted["result"]["outcome"], "accepted");

        // Twice: the first read refreshes history, the second proves the
        // interrupt is what the refresh now derives.
        for _ in 0..2 {
            let state = session_status(&config, &registry, &session_id).await;
            assert_eq!(state["result"]["state"]["status"], "interrupted");
            assert_eq!(
                state["result"]["state"]["cancel_seq"],
                accepted["result"]["cancel_seq"]
            );
        }
    }

    async fn session_status(
        config: &harnx_runtime::config::Config,
        registry: &SessionRegistry,
        session_id: &str,
    ) -> Value {
        let response = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            session_id,
            Bytes::from(json!({"jsonrpc":"2.0","id":2,"method":"session/get"}).to_string()),
            config,
            registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("state response");
        response_json(response).await
    }

    /// Four states a client has to tell apart, and only one of them is an
    /// interrupt: a gate is waiting for a decision, and a leased session is
    /// running work this server never started.
    #[test]
    fn session_state_json_names_gates_and_remote_runs_apart_from_interrupts() {
        let gate = SessionState::AwaitingApproval {
            pending: Box::new(crate::session_actor::PendingInterrupt {
                metadata: json!({ "type": "interrupt" }),
            }),
        };
        assert_eq!(
            session_state_json(&gate, false),
            json!({ "status": "awaiting_approval", "pending_interrupts": { "type": "interrupt" } })
        );
        assert_eq!(
            session_state_json(&SessionState::Interrupted { cancel_seq: 12 }, false),
            json!({ "status": "interrupted", "cancel_seq": 12 })
        );
        assert_eq!(
            session_state_json(&SessionState::Interrupting, false),
            json!({ "status": "interrupting" })
        );
        assert_eq!(
            session_state_json(&SessionState::Idle, true),
            json!({ "status": "running" })
        );
        assert_eq!(
            session_state_json(&SessionState::Idle, false),
            json!({ "status": "idle" })
        );
        // A turn nobody is running: unclaimed, or its worker lost. The reason
        // and prompt sequence tell a reconnected client which input stalled.
        assert_eq!(
            session_state_json(
                &SessionState::Stalled {
                    prompt_seq: 41,
                    reason: StallReason::Unclaimed
                },
                false
            ),
            json!({ "status": "stalled", "reason": "unclaimed", "prompt_seq": 41 })
        );
        assert_eq!(
            session_state_json(
                &SessionState::Stalled {
                    prompt_seq: 41,
                    reason: StallReason::WorkerLost
                },
                false
            ),
            json!({ "status": "stalled", "reason": "worker_lost", "prompt_seq": 41 })
        );
    }

    #[tokio::test]
    async fn rpc_unknown_method_returns_json_rpc_method_not_found() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");
        let registry = SessionRegistry::new(crate::session_actor::load_base_config_for_tests());

        let response = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "whatever",
            Bytes::from(json!({"jsonrpc":"2.0","id":3,"method":"session/nope"}).to_string()),
            &crate::session_actor::load_base_config_for_tests(),
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("rpc response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn rpc_prompt_rejects_unresolvable_attachments_before_acceptance() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");
        let registry = SessionRegistry::new(crate::session_actor::load_base_config_for_tests());

        let handle = registry.get_or_spawn(SessionKey::local("plain", "attach-rpc"));
        let _ = prompt(&handle, "seed history", SessionPromptOptions::default()).await;

        let response = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "attach-rpc",
            Bytes::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 21,
                    "method": "session/prompt",
                    "params": {
                        "text": "look",
                        "attachment_refs": ["cid:abc123"]
                    }
                })
                .to_string(),
            ),
            &crate::session_actor::load_base_config_for_tests(),
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("rpc response");
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = response_json(response).await;
        assert_eq!(body["error"]["code"], -32004);
        assert!(body["result"].is_null());
    }

    #[tokio::test]
    async fn rpc_malformed_json_and_invalid_request_return_json_rpc_errors() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");
        let registry = SessionRegistry::new(crate::session_actor::load_base_config_for_tests());

        let parse_response = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "oops",
            Bytes::from("{not json".to_string()),
            &crate::session_actor::load_base_config_for_tests(),
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("parse response");
        assert_eq!(parse_response.status(), StatusCode::BAD_REQUEST);
        let parse_body = response_json(parse_response).await;
        assert_eq!(parse_body["error"]["code"], -32700);

        let invalid_response = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "oops",
            Bytes::from(json!({"jsonrpc":"2.0","id":4}).to_string()),
            &crate::session_actor::load_base_config_for_tests(),
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("invalid response");
        assert_eq!(invalid_response.status(), StatusCode::BAD_REQUEST);
        let invalid_body = response_json(invalid_response).await;
        assert_eq!(invalid_body["error"]["code"], -32600);
    }
}

#[cfg(test)]
mod extra_rpc_tests {
    use super::*;
    use crate::{session_actor::load_base_config_for_tests, test_support::TestConfigSandbox};
    use bytes::Bytes;
    use harnx_runtime::client::TestStateGuard;
    use http_body_util::BodyExt;
    use serde_json::{json, Value};

    async fn response_json(response: AppResponse) -> Value {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("collect rpc body")
            .to_bytes();
        serde_json::from_slice(&bytes).expect("parse rpc json")
    }

    #[tokio::test]
    async fn rpc_cancel_idle_missing_params_wrong_text_type_and_id_shapes() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");
        let config = load_base_config_for_tests();
        let registry = SessionRegistry::new(config.clone());

        let handle = registry.get_or_spawn(SessionKey::local("plain", "idle-cancel"));
        let _ = get_info(&handle, None).await.expect("seed idle session");

        let idle_cancel = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "idle-cancel",
            Bytes::from(json!({"jsonrpc":"2.0","id":"idle","method":"session/cancel"}).to_string()),
            &config,
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("idle cancel response");
        assert_eq!(idle_cancel.status(), StatusCode::OK);
        let idle_body = response_json(idle_cancel).await;
        assert_eq!(idle_body["id"], "idle");
        assert_eq!(idle_body["result"]["outcome"], "idle");

        let missing_params = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "idle-cancel",
            Bytes::from(json!({"jsonrpc":"2.0","id":null,"method":"session/prompt"}).to_string()),
            &config,
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("missing params response");
        let missing_body = response_json(missing_params).await;
        assert_eq!(missing_body["id"], Value::Null);
        assert_eq!(missing_body["error"]["code"], -32602);

        let wrong_text_type = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "idle-cancel",
            Bytes::from(
                json!({
                    "jsonrpc":"2.0",
                    "id":{"kind":"object"},
                    "method":"session/prompt",
                    "params":{"text":42}
                })
                .to_string(),
            ),
            &config,
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("wrong text response");
        let wrong_body = response_json(wrong_text_type).await;
        assert_eq!(wrong_body["id"], json!({"kind":"object"}));
        assert_eq!(wrong_body["error"]["code"], -32602);
    }

    #[tokio::test]
    async fn rpc_batch_and_notification_are_pinned_as_invalid_requests() {
        let _guard = TestStateGuard::new(None).await;
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");
        let config = load_base_config_for_tests();
        let registry = SessionRegistry::new(config.clone());

        // Current behavior: top-level arrays and notification-style bodies fail request deserialization
        // first, so handler returns JSON-RPC parse errors instead of batch/notification semantics.
        let batch = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "batchish",
            Bytes::from(
                json!([
                    {"jsonrpc":"2.0","id":1,"method":"session/get"},
                    {"jsonrpc":"2.0","method":"session/get"}
                ])
                .to_string(),
            ),
            &config,
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("batch response");
        assert_eq!(batch.status(), StatusCode::BAD_REQUEST);
        let batch_body = response_json(batch).await;
        assert_eq!(batch_body["error"]["code"], -32700);

        let notification = handle_ag_ui_rpc_bytes(
            Method::POST,
            "plain",
            "notify",
            Bytes::from(json!({"jsonrpc":"2.0","method":"session/get"}).to_string()),
            &config,
            &registry,
            PersistenceKind::Nats,
        )
        .await
        .expect("notification response");
        let notification_body = response_json(notification).await;
        assert_eq!(notification_body["id"], Value::Null);
        assert_eq!(notification_body["error"]["code"], -32700);
    }

    #[test]
    fn media_sources_caps_cid_media_refs_and_ignores_other_refs() {
        let media = |i: usize| format!("cid:media:allowed/sess01/{i:064x}");
        let at_cap: Vec<String> = (0..MAX_PROMPT_MEDIA_REFS).map(media).collect();
        assert_eq!(
            media_sources(&at_cap).expect("refs at the cap parse").len(),
            MAX_PROMPT_MEDIA_REFS
        );

        // One over the cap is a validation rejection, counted before dedup.
        let mut over = at_cap.clone();
        over.push(media(MAX_PROMPT_MEDIA_REFS));
        match media_sources(&over) {
            Err(MediaRefsError::TooMany { limit }) => assert_eq!(limit, MAX_PROMPT_MEDIA_REFS),
            other => panic!("expected TooMany, got {other:?}"),
        }

        // Only cid:media refs count; other refs are validated downstream.
        let mut mixed = vec![
            "cid:image".to_string(),
            "https://example.com/a.png".to_string(),
        ];
        mixed.extend(at_cap);
        assert_eq!(
            media_sources(&mixed).expect("mixed refs parse").len(),
            MAX_PROMPT_MEDIA_REFS
        );

        // A malformed ref among fewer than the limit still names the ref.
        let malformed = vec!["cid:media:not-a-hash".to_string()];
        match media_sources(&malformed) {
            Err(MediaRefsError::Malformed { reference, .. }) => {
                assert_eq!(reference, "cid:media:not-a-hash");
            }
            other => panic!("expected Malformed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn attachment_guard_response_maps_too_many_and_unavailable() {
        let too_many = attachment_guard_response(
            json!(1),
            AttachmentGuard::TooManyRefs {
                limit: MAX_PROMPT_MEDIA_REFS,
            },
        )
        .expect("over-cap refs produce a response")
        .expect("response built");
        assert_eq!(too_many.status(), StatusCode::BAD_REQUEST);
        let body = response_json(too_many).await;
        assert_eq!(
            body["error"]["code"], JSON_RPC_INVALID_PARAMS_CODE,
            "{body}"
        );
        assert_eq!(
            body["error"]["message"],
            format!(
                "attachment_refs: too many cid:media references (limit {MAX_PROMPT_MEDIA_REFS})"
            ),
            "{body}"
        );
        assert!(body["result"].is_null(), "{body}");

        let unavailable = attachment_guard_response(json!(2), AttachmentGuard::Unavailable)
            .expect("unavailable produces a response")
            .expect("response built");
        assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = response_json(unavailable).await;
        assert_eq!(body["error"]["code"], JSON_RPC_UNAVAILABLE_CODE, "{body}");
        assert_eq!(
            body["error"]["message"], "session metadata unavailable",
            "{body}"
        );
        assert!(body["result"].is_null(), "{body}");
    }

    /// A rules-on prompt with no `cid:media` refs must not open the metadata
    /// store (D1): `authorize_sources` returns `Allow` before any broker
    /// work, so the common prompt keeps its pre-F7 cost and cannot pick up
    /// the open's outage failure modes. The contrast case proves the config's
    /// cluster really cannot open a store: with a source to authorize, the
    /// open runs and fails.
    #[tokio::test]
    async fn authorize_sources_with_no_refs_allows_without_opening_metadata() {
        let _guard = TestStateGuard::new(None).await;
        let rules = AccessRules::from_yaml(
            "rules:\n  - agents: [allowed]\n    scopes: [prompt]\n    users: [alice]\n",
        )
        .expect("parse access rules");
        let sandbox = TestConfigSandbox::new();
        sandbox.write_nats_server("dead", "url: nats://127.0.0.1:1\n");
        let mut config = sandbox.config();
        config.nats_routing = harnx_runtime::config::NatsRouting::Cluster("dead".to_string());
        let access = RequestAccess {
            rules: &rules,
            config: &config,
            identity: Default::default(),
        };

        // Zero refs: allowed, without the store open the dead cluster would
        // turn into Unavailable.
        assert!(matches!(
            authorize_sources(&access, "dead", &[]).await,
            AttachmentGuard::Allow
        ));

        // The same cluster with a source does open the store and fails, so
        // the empty case above is not passing for the wrong reason.
        let url = CidUrl::parse(
            "cid:media:allowed/sess01/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .expect("parse cid ref");
        assert!(matches!(
            authorize_sources(&access, "dead", std::slice::from_ref(&url)).await,
            AttachmentGuard::Unavailable
        ));
    }
}

#[cfg(test)]
mod pending_state_tests {
    use super::*;

    #[test]
    fn pending_prompt_reports_running_without_local_run_identity() {
        assert_eq!(
            session_state_json(&SessionState::Pending, false),
            json!({"status":"running"})
        );
    }
}

#[cfg(test)]
#[path = "ag_ui_rpc_timeout_tests.rs"]
mod timeout_tests;
