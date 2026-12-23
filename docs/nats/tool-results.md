# Oversized terminal tool replies

[Documentation](../README.md) · [High-Availability Deployment (NATS Mode)](../nats-ha.md)

Understand bounded terminal replies and attachment offloading.

### Oversized terminal tool replies

This page covers the shared NATS tool-server and worker **broker/journal payload
backstop** (typically the 1 MiB default `max_payload`). It is separate from the
per-tool opt-in output policies (default 128 KiB, or 120 KiB for
`harnx-openapi-tools`) that `harnx-mcp-bridge`, `harnx-mcp-remote`,
`harnx-openapi-tools`, `harnx-fetch-tools`, `harnx-exa-tools`, script tools, and capped native
tools (`plans` `get_*`/`list_*`, `fs` model `ls`/`find`, `grep_query`, unblocked completed `session_new`/`session_prompt` and `session_send`/`session_wait` replies, session metadata) apply before a reply
reaches the journal; see
[Bounding Large Results](../configuration/tool-servers.md#bounding-large-results-output-policy-flags).

The shared NATS tool server checks native and bridged terminal replies against
both the connected broker's `max_payload` and the journal stream's independent
message-size limit. The budget includes the complete invocation row, CAS headers,
and final reply metadata. This is a per-record/message limit, not a whole-session
limit. Uncapped native results that fit aren't subject to the MCP wrappers'
128 KiB presentation cap.

When a successful reply exceeds that budget because of inline `image/*` blocks
and has a trusted invoking session owner, the server stores those decoded
images in `harnx_attachments` and replaces them in place with `resource_link`
blocks (`cid:media:...`, `mimeType`, byte `size`, and original `annotations` and
`_meta`) if the projected reply fits the budget. This lets `fs_read`, `fetch_*`,
`attachment_read`, and the Kubernetes sandbox gateway deliver large images
without hitting the 1 MiB default `max_payload` ceiling. Image uploads are
checked against the budget before writing and must succeed before the link is
committed; a failed upload stays fatal rather than falling back to an oversized
reply or a dangling link.

Replies that fit stay inline with no bucket access. Otherwise (when there is no
trusted owner, the reply is an error, no eligible image blocks are present, or
the projected reply still exceeds the budget), an oversized terminal reply is
stored as an `application/json` attachment under the trusted invoking session,
then replaced by an explicit recoverable size error with its `cid:media:`
reference. Without trusted ownership, the error says the original wasn't retained.
Read retained output with `attachment_read` (`byte_offset`/`byte_limit`, `grep`, or `view=outline`/`select` up to 4 MiB); don't blindly retry side-effecting tools. The first bounded completion committed
by journal CAS is delivered unchanged and reused on replay, without rerunning the
tool or hydrating the large original into the reply. Fatal and interrupted
outcomes keep their categories. Attachment outages and other non-size storage or
transport failures aren't converted into recoverable size errors.

This guard bounds outputs only. It doesn't add input or checkpoint admission
limits. If those fields already fill a journal row so even a small terminal error
can't be persisted, completion still fails fatally. A broker limit lowered below
an already committed reply also remains a delivery failure; the server doesn't
replace an authoritative stored completion with an unjournaled response.

The worker applies the same budget a second time at its own boundary. The whole
`ToolResults` round is one YAML session-log entry, and block-scalar indentation plus the
sum of many parallel results can exceed the broker's `max_payload` even when every reply
passed the tool server's JSON check (#2555). Before appending,
`NatsSessionLogBackend::bounded_entry` measures the serialized entry against the broker
ceiling and degrades the biggest outputs first into the same recoverable size error, with
the original retained as a `cid:media:` attachment
(`crates/harnx-runtime/src/nats_worker/tool_result_budget.rs`). The model can read that
attachment, so it leaves out `user_surfaces`, display `markdown`, and top-level user-only
`content` blocks with the images extracted from them; the log entry keeps the surfaces for frontends. The bound covers every
worker append path, including orphan repair, so a session already stuck with a journaled
oversized reply recovers on its next message. If attachment retention fails, the worker
degrades without retention and warns rather than fail the append — failing there would
re-wedge the session exactly as before the fix. A round of many small results that
overflows only by count keeps its outputs: a size error is bigger than the result it
replaces, so nothing is degraded and the typed rejection terminates the activation
instead.

The 128 KiB agent-facing default (`harnx-core` `DEFAULT_MAX_BYTES`) applies per
truncation application, not per tool result: bash tools truncate stdout and
stderr independently (`harnx-bash-tools/src/server/render.rs`), so one result
can carry about 256 KiB, and with the default 1 MiB broker payload ceiling a
round of roughly seven parallel full-size results reaches the budget. Hitting
that budget degrades results through the path above — it is the designed
backstop for aggressive parallel fan-out, not a bug.
