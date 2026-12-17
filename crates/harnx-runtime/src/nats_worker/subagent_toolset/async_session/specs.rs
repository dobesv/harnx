//! Tool specs and schemas for `session_send` and `session_wait`.

use super::{WAIT_DEFAULT_SECS, WAIT_MAX_SECS};
use harnx_toolset::{
    CoalesceRule, ToolProgressKind, ToolSpec, SUBAGENT_SESSION_SEND_TOOL,
    SUBAGENT_SESSION_WAIT_TOOL,
};
use serde_json::{json, Value};

// Keep repeated observations compact without changing the model-facing
// result. Errors have no status/output envelope, so retain their diagnostic
// instead. The three arms below compose into the `session_send` and
// `session_wait` result templates; `session_send` only adds its dispatch-only
// line ahead of the shared wait summary.

/// Leading `is_error` arm shared by result templates. Callers append the
/// optional `session_send` dispatch arm, then an `else` summary arm that closes
/// the conditional.
const RESULT_ERROR_ARM: &str = concat!(
    "{% if result.is_error or result.error %}",
    "{{ result.error | default(raw(), true) | replace('\r', ' ') | replace('\n', ' ') | truncate(100) }}",
);

/// One-line status summary for every wait-shaped observation. Closes the
/// `is_error` conditional opened by [`RESULT_ERROR_ARM`].
const WAIT_SUMMARY_ARM: &str = concat!(
    "{% else %}{{ result.status | default('unknown', true) }}",
    "{% if result.wait_expired %} (wait expired){% endif %}",
    "{% if result.stopped_by %} ({{ result.stopped_by }}){% endif %}",
    "{% if result.observation.error and result.observation.error != 'soft_wait_expired' %}",
    " — {{ result.observation.error }}{% endif %}",
    "{% if result.terminal and result.failure %}",
    " — {{ result.failure | replace('\r', ' ') | replace('\n', ' ') | truncate(100) }}",
    "{% endif %}{% endif %}",
);

/// Dispatch-only `session_send` (no `wait`) never observed the child: not
/// terminal, no expiry or stop, no observation error and no activity sample.
/// Everything else is a wait-shaped observation and falls through to the
/// shared summary.
const SEND_DISPATCH_ARM: &str = concat!(
    "{% elif not result.terminal and not result.wait_expired and not result.stopped_by",
    " and not result.observation.error and result.activity is not defined",
    " and result.status != 'blocked' %}",
    "dispatched{% if result.session_id %} {{ result.session_id }}{% endif %}",
    "{% if result.dispatch == 'unconfirmed' %} (unconfirmed){% endif %}",
);

/// Result template for `session_send`: a dispatch-only call renders the
/// durable handle's session ID; a soft wait renders the same one-line status
/// summary as `session_wait`.
fn send_result_template() -> String {
    format!("{RESULT_ERROR_ARM}{SEND_DISPATCH_ARM}{WAIT_SUMMARY_ARM}")
}

/// Wrap a summary body in the shared `is_error` arm so other
/// `<agent>_session_*` result templates keep the same error rendering.
pub(crate) fn session_result_template(summary_arm: &str) -> String {
    format!("{RESULT_ERROR_ARM}{{% else %}}{summary_arm}{{% endif %}}")
}

/// Wait properties shared by `session_send.wait` and the top level of
/// `session_wait`.
pub(crate) fn wait_properties() -> serde_json::Map<String, Value> {
    let Value::Object(properties) = json!({
        "seconds": {
            "type": "integer",
            "minimum": 1,
            "maximum": WAIT_MAX_SECS,
            "default": WAIT_DEFAULT_SECS,
            "description": "Soft observation budget in seconds, 1 to 240 \
    (default 240). Expiry returns the current status; the child keeps running. To \
    check status without waiting, use session_load with prompt_id. Not combinable \
    with forever."
        },
        "forever": {
            "type": "boolean",
            "description": "Wait with no time limit until the prompt settles, \
    the call is cancelled or a new message arrives. The wait never extends the \
    child's hard execution deadline. Not combinable with seconds."
        },
        "include_partial": {
            "type": "boolean",
            "description": "Whether a pending or blocked result includes \
    `activity`: the child's tool call count, token usage, title and latest step \
    (its narration and the tools it called, trimmed). Default true. A settled \
    result returns the child's final reply as `response` either way."
        }
    }) else {
        unreachable!("wait properties are an object")
    };
    properties
}

/// The `session_send.wait` object schema. Strict: unknown fields are rejected.
pub(crate) fn wait_object_schema() -> Value {
    json!({
        "type": "object",
        "description": "Optional soft wait for this prompt. The wait is an \
    observation budget only: it never extends the child's hard execution deadline, \
    and expiry never cancels the child. Omit wait to dispatch and return \
    immediately; use session_wait later to wait, or session_load to check status.",
        "properties": wait_properties(),
        "additionalProperties": false
    })
}

/// Tool spec for `session_send` (agent-prefixed at registration by Task 5).
pub(crate) fn session_send_spec(
    agent: &str,
    policy: Option<&super::super::TargetRunPolicy>,
) -> ToolSpec {
    ToolSpec {
        cancellation_guarantee: Default::default(),
        name: SUBAGENT_SESSION_SEND_TOOL.to_string(),
        description: format!(
            "Asynchronously send a prompt to the '{agent}' agent and optionally \
soft-wait for its result. Omit session_id (or pass an empty/whitespace value) to \
start a new session with a generated ID. A message to a running child joins its \
current turn under that turn's existing deadline; timeout_secs does not extend it. \
Returns a durable {{session_id, \
prompt_id}} handle immediately; omit wait for dispatch-only, pass wait to soft-wait \
up to 240 seconds here for the child's final reply (`response`) (a new message for you may end the wait early; stopped_by: \"caller_deadline\" means your own run deadline is near, so report now instead of waiting again), use \
session_wait to wait later and session_load to check status without waiting. Sub-agents return \
files by including cid: attachment URLs in their reply. {}",
            super::super::policy_description(policy)
        ),
        input_schema: json!({
            "type": "object",
            "properties": {
                "message": {
                    "type": "string",
                    "description": "The prompt message to send to the agent"
                },
                "attachments": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of cid: attachment URLs to pass to the sub-agent"
                },
                "session_id": {
                    "type": "string",
                    "description": "Optional. Omit (or pass an empty/whitespace value) to start a new session with a generated ID; this is the default. To continue an earlier session, pass the exact session_id returned by a prior call. IDs are case-sensitive and local to this agent. Do not invent a session ID."
                },
                "timeout_secs": {
                    "type": "integer",
                    "description": super::super::policy_description(policy)
                },
                "wait": json!({"anyOf": [wait_object_schema(), {"type": "null"}]}),
                "metadata": super::super::child_metadata::metadata_object_schema()
            },
            "required": ["message"],
            "additionalProperties": false
        }),
        idempotent_hint: false,
        read_only_hint: false,
        timeout_secs: None,
        meta: None,
    }
    .without_request_timeout()
    .with_call_template(&format!(
        "@ {agent}{{% if args.session_id %}} [{}]{{% endif %}}\n{{{{ args.message }}}}",
        super::super::SHORT_SESSION_ID
    ))
    .with_result_template(&send_result_template())
    .with_kind(ToolProgressKind::Execute)
    .with_stop_on_new_message()
}

fn wait_tool_schema() -> Value {
    let mut properties = serde_json::Map::new();
    properties.insert(
        "session_id".into(),
        json!({
            "type": "string",
            "description": "The session ID the prompt was dispatched to. \
        Case-sensitive; do not invent."
        }),
    );
    properties.insert(
        "prompt_id".into(),
        json!({
            "type": "string",
            "description": "The prompt_id from the session_send result handle \
        (the original prompt identity, not an invocation ID)."
        }),
    );
    properties.extend(wait_properties());
    json!({
        "type": "object",
        "properties": properties,
        "required": ["session_id", "prompt_id"],
        "additionalProperties": false
    })
}

/// Tool spec for `session_wait` (agent-prefixed at registration by Task 5).
pub(crate) fn session_wait_spec(agent: &str) -> ToolSpec {
    ToolSpec {
        cancellation_guarantee: Default::default(),
        name: SUBAGENT_SESSION_WAIT_TOOL.to_string(),
        description: format!(
            "Wait (soft) for the result of a prompt previously dispatched to the \
'{agent}' agent with session_send, for up to 240 seconds or until it settles. \
Returns the prompt's status and terminal flag. A settled prompt returns the \
child's final reply as `response` (and `failure` for a failed turn); a pending or \
blocked one returns a short `activity` sample. Read the child's transcript with \
session_load. A new message for you may end the wait early with \
stopped_by: \"new_message\". stopped_by: \"caller_deadline\" means your own \
run deadline is near: report now instead of waiting again. Repeated waits recover the same result and \
never consume it. The wait never cancels the child or extends its execution \
deadline. To check status without waiting, use session_load with prompt_id."
        ),
        input_schema: wait_tool_schema(),
        idempotent_hint: false,
        read_only_hint: false,
        timeout_secs: None,
        meta: None,
    }
    .without_request_timeout()
    .with_call_template(&format!(
        "@ {agent} [{}] wait {{{{ args.prompt_id | truncate(8, '') }}}}",
        super::super::SHORT_SESSION_ID
    ))
    .with_result_template(&format!("{RESULT_ERROR_ARM}{WAIT_SUMMARY_ARM}"))
    .with_kind(ToolProgressKind::Read)
    .with_stop_on_new_message()
    .with_coalesce(CoalesceRule::new(["session_id", "prompt_id"]))
}

#[cfg(test)]
#[path = "specs_tests.rs"]
mod tests;
