# Add fs_create_attachment: store a file as an attachment

## Summary
New fs tool that stores a file's exact bytes as a session attachment, locally first and then in Kubernetes sandboxes.

Agents can copy an attachment to disk with `fs_write_attachment`, but can't turn a file on disk into an attachment. Iris needs this to share an edited file for review. Pytheas needs it to keep file contents or command output from repository research. This plan adds `fs_create_attachment(path, mime_type?)`, which stores the file's exact bytes and returns a `cid:` URL. PR 1 delivers it for local/NATS fs servers, and PR 2 for Kubernetes sandboxes.

## Issue
https://github.com/dobesv/harnx/issues/3865

## Context
### Goals and Non-Goals
Requirements:
- **R1**: `fs_create_attachment` stores the exact bytes of one readable regular file under the calling session and returns a `cid:` URL. `fs_write_attachment` and plan links accept it for any file type. Sub-agent `attachments` follow existing rules: non-images are passed as `cid:` references, while `image/*` types, including SVG, become model image input and depend on what the provider accepts. `attachment_read` keeps its existing limits: it shows supported text and images and returns an error for other binaries.
- **R2**: The stored MIME type suits the content. An edited `.html` file is `text/html`, so browser review can render it.
- **R3**: Agents can find the tool. Tool descriptions point to it and explain how to attach command output.
- **R4**: Bundled agents that have both `fs_read` and `attachment_create`, including Iris and Pytheas, have the tool.
- **R5**: The tool works in Kubernetes sandboxes. Until PR 2 it must not be advertised there.

Examples:
- Iris edits `mockup.html`, calls `fs_create_attachment(path="mockup.html")`, and shares the returned URL.
- Pytheas runs `cmd | tee <staging file>`, sees the output as usual, then attaches the staging file.
- A path outside the read allowlist, a directory, a file over 100 MiB, a missing session or a missing NATS connection each return a clear error, and nothing is stored.

Non-goals:
- Any behavior change in bash-tools (T2 edits description text only), including a save option on `bash_exec` or `read_exec_log`.
- A `/tmp` read grant for the fs server. The user rejected a general grant because operators may want `/tmp` blocked.
- A save option on `fs_read`, or a harness-wide "save this result" option.
- Changing how `attachment_create` hashes content.

### Repository Knowledge
- `max_output_bytes` is an output budget, not an attachment request. Depending on the overflow policy, a result over budget is truncated, outlined or rejected. Live `bash_exec` and `fs_read` calls on text with caps of 0 and 1 created no attachment. An image that `fs_read` does return can be stored by later image handling.
- `fs_write_attachment` (#2566, merged as `a1cbc5292`) is the direct precedent: `crates/harnx-fs-tools/src/server/attachment.rs`, `attachment_resolver.rs`, and `crates/harnx-k8s-sandbox-tools/src/toolsets/attachment_write.rs`. It caps files at 100 MiB (`WRITE_MAX_BYTES`).
- `attachment_create` accepts inline content only and has to fit in one NATS message (1 MiB by default).
- **Digest trap:** `attachment_create` hashes the decoded bytes, but the worker's `validate_attachment_digest` (`crates/harnx-runtime/src/nats_attachments.rs:388`) requires the hash of the data URL. `docs/development/identity-and-storage.md:311` documents this. Follow the worker's form.
- `FsToolset::invoke_with_context` (`crates/harnx-fs-tools/src/toolset.rs:296`) didn't forward `invocation.context.invoking_session`.
- `builtin_tool_specs()` (`toolset.rs:217`) feeds the Kubernetes gateway's public tool list (`crates/harnx-k8s-sandbox-tools/src/toolsets.rs:124`). Pods have no NATS access. `FsToolset::tools()` starts from the same list, so a spec added there reaches Kubernetes at once.
- An agent that lists a tool its server lacks doesn't fail: `collect_selected_tool_names` in `config/tool_selection.rs` keeps only tools that are declared.
- `crates/harnx-toolset-server/AGENTS.md` directs new storage operations to `harnx-blob-store`. `store_image_uploads` in `reply_limits.rs` is private and image-specific, so it's a pattern to follow, not a function to call.
- The bundled bash and fs servers can both use `~/.cache`: both configs pass `--allow-dev-tools`, whose shared home rules grant `.cache` read/write. Writing with bash and reading with fs was tested live on Linux, not on macOS. In Kubernetes pods the shared location is `/workspace`; this comes from code and docs and wasn't tested in a pod.
- `packages/pantheon/agents/pytheas.md:157` said "Don't modify any files.", which read literally forbids staging command output.
- No in-flight pull request for this issue was found. Line numbers are from research on 2026-12-31; prefer the symbols.

### Decisions and Design
User decisions:
- Add `fs_create_attachment`. For command output, the agent writes to a file itself and attaches that file.
- Don't grant the fs server general `/tmp` access.
- Include Kubernetes support, as a second pull request.

Agent choices:
- **Name**: `create_attachment` in the fs toolset, exposed as `fs_create_attachment`. It mirrors `attachment_create`; `read_attachment` would sound like the opposite operation.
- **Interface**: `path` (required) and `mime_type` (optional). It returns text containing the `cid:` URL and a resource link, following `create_success_result` in `crates/harnx-attachment-tools/src/handlers.rs`. Structured output for scripts includes `url`, `mime_type` and `size`. File bytes never appear in the result.
- **Limit**: 100 MiB, matching `fs_write_attachment`. Check the size before reading, and bound the read in case the file grows.
- **MIME selection**, in order: a valid explicit `mime_type`; the `mime_guess` result for the extension; content. If the guess is not a textual type but the bytes are valid UTF-8, use `text/plain`, so a TypeScript `.ts` file isn't labelled as video. Textual types include `text/*`, JSON, XML, JavaScript, YAML and SVG. With no guess, use `text/plain` for UTF-8 and `application/octet-stream` otherwise. If the guess is textual but the bytes aren't UTF-8, use `application/octet-stream`. An invalid `mime_type` is an error, and so is an explicit textual type for bytes that aren't UTF-8, as in `attachment_create`. Hash and store with the same MIME string.
- **Digest**: `harnx_core::attachments::cid_for_data_url_with_session` over `data:<mime>;base64,<standard base64>`.
- **Session**: always the trusted `invoking_session`, never a tool argument.
- **Annotations**: `read_only_hint: false`, matching `attachment_create`.
- **Staging guidance**: put this in the tool description and docs, not in every agent prompt. Recommended local recipe:

```bash
set -o pipefail
mkdir -p ~/.cache/harnx-attachment-staging
d=$(mktemp -d ~/.cache/harnx-attachment-staging/XXXXXXXX)
cmd | tee "$d/stdout.txt"; rc=$?
echo "$d/stdout.txt (exit $rc)"
```

  The agent attaches the printed path, then deletes that directory, because nothing else cleans it up and output may hold secrets. `pipefail` keeps `tee` from hiding a failure. Add `2>&1` before the pipe to include stderr.

Rejected alternatives:
- Description-only fix: no existing parameter forces an attachment.
- `/tmp` grant to read bash's own logs: rejected by the user.
- Script mode: text capture through `attachments_attachment_create` looks possible from the code but wasn't proven end to end. Bundled Iris and Pytheas don't have script mode, and it can't handle large or host binary files.

Shared store helper: put it in `harnx-blob-store`, or in a thin wrapper over it that both the fs server and the Kubernetes gateway can use. Both must share the code for MIME selection, digest and storage. The caller supplies the JetStream context, trusted session owner, replica count and broker `max_payload`. The session activity touch is best effort: if it fails after the bytes are stored, log it and still return success.

Kubernetes transport: RMCP response limits are set when a pooled connection is created in `StreamableHttpMcpCaller::connect`, not per call. Raise the JSON response limit to a fixed, finite value on connections to the sandbox fs server only: base64 of 100 MiB (139,810,136 bytes) plus 1 MiB for the envelope. Other sandbox servers keep 16 MiB. The cost is that ordinary fs replies from a pod may also reach the higher limit. As with `fs_write_attachment`, there is no concurrency gate; document the per-call memory instead.

Rollout for PR 2: update sandbox pod images before the gateway. In the reverse order, calls fail with a clear unsupported error and nothing is stored.

## Prerequisites
None. PR 2 starts after PR 1 merges.

## Tasks
### PR 1: fs_create_attachment for local/NATS fs servers, enabled for bundled agents. Kubernetes support is left for PR 2, and the tool stays hidden there.
- [x] T1 (completed): Add the `create_attachment` tool
  - Assignee: `pantheon/hephaestus`
  - Depends on: none
  - Files: `crates/harnx-fs-tools/src/server/attachment.rs`, `server/params.rs`, `server/handler.rs`, `toolset.rs`, `main.rs`, `tool_templates.rs`, `Cargo.toml`; the shared store helper in `crates/harnx-blob-store/` or a thin wrapper over it; tests in `src/server/tests/` and `tests/it/nats_fs/attachment_host.rs`.
  - Changes: Implement R1 and R2 as designed above. Validate the path against the read allowlist and require a regular file before opening it. Build the store from the factory's NATS client, with replicas from `harnx_nats_common::connect::parse_replicas_env()?.unwrap_or(1)`. Forward `invoking_session`. Store the way `store_image_uploads` does: `create_or_open_attachments_bucket`, `put_media_with_chunk_limit` with the server's `max_payload`, then a best-effort `touch_activity`. Keep the new spec out of `builtin_tool_specs()` and append it only to the native fs server's list, so Kubernetes neither lists nor dispatches it yet (R5). Reuse `validate_path` and add one bounded regular-file reader that T3 can share. Document the NATS write permissions the fs server now needs in restricted deployments.
  - Acceptance criteria: HTML with non-ASCII text, an empty file, and a binary over 1 MiB each round-trip byte for byte through `write_attachment`. The resulting CID passes the worker's existing hydration path on a cold cache. `attachment_read` returns a stored text file, and an HTML CID linked from a plan renders in the existing browser preview without security policy changes. `.html` gives `text/html`; a UTF-8 `.ts` gives a text type; non-UTF-8 `.html` gives `application/octet-stream`; a valid explicit `mime_type` wins, except that a textual type for non-UTF-8 bytes is an error. A returned text or HTML CID passed through sub-agent `attachments` reaches the child as a readable reference. A failed activity touch still returns success. A disallowed path, directory, oversize file, invalid MIME type, missing session and missing NATS client each return a clear error and store nothing. Tests show the Kubernetes gateway neither lists nor dispatches the tool.
- [x] T2 (completed): Enable and document the tool
  - Assignee: `pantheon/hephaestus`
  - Depends on: T1
  - Files: agents in `packages/pantheon/agents/` and `packages/coding/agents/`; `example_config/config.yaml`; `crates/harnx-fs-tools/README.md`; `docs/agents/tools.md`; fs, bash and attachment tool descriptions; a new file in `.changeset/`.
  - Changes: Add `fs_create_attachment` to `use_tools` for every bundled agent that has both `fs_read` and `attachment_create` (R4). In the example config, add it to the `fs_write_tools` group, not `fs_read_tools`. For R3: the new tool's description covers files and the command-output recipe; `attachment_create` says to use `fs_create_attachment` for a file on disk; the `max_output_bytes` text in fs and bash says it limits output size and isn't a way to create an attachment. In `pytheas.md`, replace "Don't modify any files." with "Don't modify repository files. Temporary files outside the repository are fine; delete them when done."
  - Acceptance criteria: Every agent meeting the R4 rule lists the tool. Descriptions and docs name a staging path the bundled bash server can write and fs server can read, and never tell agents to use `/tmp` for this. `fs.yaml` grants are unchanged.

### PR 2: fs_create_attachment in Kubernetes sandboxes. Completes the issue.
- [x] T3 (closed): Read file bytes from the pod and store them at the gateway
  - Assignee: `pantheon/hephaestus`
  - Depends on: T1, T2
  - Files: `crates/harnx-fs-tools/src/server/sandbox_transport.rs` and `toolset.rs`; `crates/harnx-k8s-sandbox-tools/src/toolsets.rs`, `toolsets/proxy.rs`, `mcp.rs`, and a new module beside `toolsets/attachment_write.rs`; `crates/harnx-fs-tools/src/main.rs` and `crates/harnx-telemetry/` for log suppression; `toolsets_tests/proxy/` and `toolsets_tests/contracts.rs`; `crates/harnx-k8s-sandbox-tools/README.md`; `docs/kubernetes-sandbox-tools.md`; a new file in `.changeset/`.
  - Changes: Add a private pod tool `read_bytes(path)` returning `data_base64`, available only with `--sandbox-transport`, with the same allowlist, regular-file and size checks as T1. Advertise `create_attachment` from the gateway. The gateway calls `read_bytes`, decodes the result and stores it under the invoking session with T1's shared helper. Raise the JSON response limit on fs connections; `SANDBOX_HTTP_MAX_REQUEST_BODY_BYTES` covers requests only. `read_bytes` replies with one field, `data_base64`, in standard padded base64, only in `structuredContent`; `content` is empty or a short constant. Don't build the reply with RMCP's `CallToolResult::structured`, which also copies the payload into a text block. Suppress RMCP's payload-bearing tracing events in both OTLP export and local pod logs when running in sandbox transport mode. Reject error replies, malformed or missing data, and encoded or decoded sizes over the limit before storing. Detect older pods by typed `INVALID_PARAMS` unknown-tool response. Pass the gateway's replica count through to the store helper. Document pods-first rollout, peak memory in the gateway and pod, and `/workspace/.harnx-attachment-staging/` as the staging location. Make the tool description correct for both environments.
  - Acceptance criteria: 100 MiB file passes through a real HTTP round trip using the production `StreamableHttpMcpCaller`, and the pod rejects one byte more. Separately, the gateway rejects a reply whose decoded size is over 100 MiB even though its encoded size fits the response limit. With verbose RMCP tracing on, the base64 form of a sentinel file read through `read_bytes` appears in neither exported events nor pod logs, both with OTLP enabled and disabled. Files are stored byte for byte under the calling session, with the same MIME result as the local tool. Malformed replies store nothing. Custom fs toolset names work. `read_bytes` never appears in an agent-visible tool list. A pod without `read_bytes` gives a clear unsupported error, and pod path errors reach the agent; both store nothing.

## Success Criteria
- R1, R2: T1 round-trip, digest and MIME tests.
- R3, R4: T2 agent-list and description checks. In a session with the bundled config, an agent can run the staging recipe and attach the result.
- R5: T1's unchanged gateway tool list, then T3's gateway transfer tests.

## Decisions and learnings

### User decisions (2026-12-31)
- Pytheas has the same need as Iris: attach a file or command output, possibly while also seeing the output.
- Kubernetes support is in scope, as a second pull request.
- No general `/tmp` read grant for the fs server: "people might want to block that."
- Add `fs_create_attachment`; for bash output, the agent pipes to a file and attaches it afterward.
- Rejected: relying on a low or zero `max_output_bytes` to force an attachment (live calls showed it only truncates).
- Agent choices: tool name, 100 MiB cap, MIME selection order, `~/.cache/harnx-attachment-staging` staging location, and updating Pytheas's read-only wording.

### T1 learnings and interfaces
- Gateway uses `harnx_blob_store::FileAttachmentStore::new(jetstream, replicas).store(&SessionRef, FileUpload { path, mime_type, bytes })` returning `StoredFile { url, mime_type, size }` or `StoreFileError`. It does no filesystem I/O, hashes the data-URL form, and treats a failed activity update as a warning.
- Pod reuses `FsServer::read_regular_file(&self, path, max_bytes)` in `harnx-fs-tools/src/server/regular_file.rs` for allowlist checks, race-free opening, and bounded reading.
- `create_attachment_spec()` in `harnx-fs-tools/src/toolset/attachments.rs` is deliberately kept out of `builtin_tool_specs()`.
- A native server without NATS lists the tool and returns a clear error; `--sandbox-transport` neither lists nor dispatches it.
- Unix walks the resolved path with `openat` and `O_NOFOLLOW` per component. On Windows only a link swapped in as the last component is refused.
- Explicit MIME types are parsed and normalized; wildcards, empty type or subtype, `;base64` parameters, and values over 255 bytes are rejected. The `mime` crate accepts `text/`, so the helper rejects empty subtypes explicitly.
- Calling `mime_guess::from_ext` avoids a `rustqual` name-resolution collision with `SpecDocument::from_path`.
- An ASCII-only file with a binary extension is stored as `text/plain` unless overridden by explicit `mime_type`. SVG is stored as `image/svg+xml`.

### T1 verification
- Verified workspace tests for `harnx-fs-tools`, `harnx-k8s-sandbox-tools`, and `harnx-blob-store` (487 passed, 1 ignored `fs_tools_http_write_bytes_full_limit`), plus cross-crate hydration, sub-agent reference delivery, and plan preview tests (3 passed with real `nats-server: v2.15.3`).
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo xtask quality` passed. No dependency cycles introduced.

### T2 learnings
- Re-derived R4 from every tracked agent file's front matter: 17 agents (coding `coder` and 16 pantheon), matching the plan. No bundled agent uses groups or wildcards. `example_config/config.yaml` uses `use_tools: '*'`.
- Undeclared tool names in `use_tools` are ignored by older harnx releases, so `harnx_min_version` did not need raising.
- `max_output_bytes` descriptions only state it limits the reply and creates no attachment, naming no specific tool since the text reaches Kubernetes and MCP servers too.
- `get_info` no longer mentions `create_attachment` under `--sandbox-transport`.
- `async-nats` purges old chunks only when object info exists (for example after deletion or a failed probe); denied purge or `STREAM.UPDATE` logs a warning and the store still succeeds.
- In a nested sandboxed agent session, `harnx-bash-tools` needed `--no-sandbox` for the smoke check due to lack of nested user namespaces; proxy-auth middleware wasn't exercised there.

### PR 1 review fixes and delivery
- **Session activity can't be granted alone**: `harnx_sessions` keys use slashes (`sessions/<key>/activity`, `sessions/<key>/meta`), so each is one NATS token and no wildcard separates them. `$KV.harnx_sessions.*` allows overwriting metadata. Grants are documented as optional with the tradeoff stated.
- **Refused NATS requests time out instead of failing fast**: measured delays per call on a restricted account were 20 s (no session read), 5 s (no activity write), 10 s (no `STREAM.CREATE`), 10 s (no `DIRECT.GET`), 15 s (no `MSG.GET`), 10 s (no `PURGE` after deletion), and 10 s (no `UPDATE` with higher replicas). The file was stored each time; no consumer API is needed. Covered by `crates/harnx-blob-store/tests/it/nats_restricted_account.rs`.
- `create_attachment` advertises a 600 s timeout (800 serial chunk acks at 100 MiB).
- `harnx_core::attachments::cid_for_bytes_with_session` streams base64 digest calculation.
- The file store, `attachment_read`, `attachment_create`, and `harnx-toolset-server` result limits (`result_limits/presentation.rs`) share `harnx_core::text_mime::is_text_mime_type` (requiring non-empty type and subtype). SVG now reads as XML source; oversized resource blobs retain their declared type even when non-UTF-8, with recovery hints pointing to `/attachments/`.
- Sandbox helpers skip grants for paths missing when a command starts, so the recipe ensures `~/.cache` exists.
- Cross-target Windows/macOS checks can be run from Linux via a throwaway rustup home and `zig cc` wrapper.
- PR 1 (`dobesv/harnx#3866`) merged to `main` as `7814ddbda`. CI passed on Linux, Windows, and macOS.
- Known follow-ups outside this plan: Windows junction race on parent directories (`read`, `grep`, `create_attachment`); `harnx-serve/src/cid.rs` handling of malformed stored MIME strings on HTTP download; macOS search-only parent directory handling; separate `is_text_mime` lists in `harnx dump attachment` and the TUI; `all_fs_tools_declare_correct_kind` exhaustiveness for `builtin_tool_specs()`.

### PR 1 knowledge maintenance
- Updated `docs/nats/storage.md` (`harnx_sessions` slash-separated keys), `docs/development/nats.md` (refused JetStream/KV requests time out; `async_nats::Event::ServerError` as test signal), and `docs/development/tool-servers.md` (wiring `Static ToolKind` declarations in `harnx-fs-tools`).

### T3 (PR 2) learnings and review fixes
- **Memory**: measured with release builds on Linux using real `harnx-fs-tools --mcp-http --sandbox-transport` and the gateway toolset. One 100 MiB call raises peak RSS (`VmHWM`) from ~16 to 283 MiB on the gateway and ~8 to 275 MiB on the pod (~270 MiB each), dropping back under 20 MiB afterward.
- **Base64 copies**: `call_tool_result_to_value` and `parse_call_tool_result` in `harnx-toolset-server/src/mcp.rs` move `structuredContent` instead of copying it during `CallToolResult` serialization. RMCP's own JSON parsing still runs on async workers.
- **Pod refusals keep the session**: a pod reply with code `INVALID_PARAMS` (-32602), such as `unknown tool: read_bytes`, no longer closes the gateway's shared MCP session across both ports (`request_was_refused` in `crates/harnx-k8s-sandbox-tools/src/mcp.rs`). Other protocol error codes still close it because RMCP's client reports an expired session as `INTERNAL_ERROR`.
- **Error texts**: `transport_failure` and `decode_payload` use fixed text so RMCP parse previews and base64/serde error inputs don't leak transferred bytes; errors from other proxied tools can still carry RMCP's preview. A pod's own `isError` text is capped at 2000 characters (`MAX_POD_ERROR_CHARS`).
- **Execution context**: parsed as `ExecutionContextObservation`, with `provenance` cleared, serialized size capped at 64 KiB (`MAX_EXECUTION_CONTEXT_BYTES`), and dropped without failing the call if invalid or oversized.
- **Ports**: the gateway refuses to start when `--bash-mcp-port` equals `--fs-mcp-port`.
- `payload_logs.rs` retries on a new free port if the child exits because `HARNX_LOG_FILTER` is a single prefix and setting it to `rmcp` hides the listen-address line.
- Full 100 MiB tests (`fs_tools_http_write_bytes_full_limit` and `nats_pod_file_at_the_size_limit_round_trips`) are `#[ignore]`d and passed when run explicitly (8.4 s). The normal suite round-trips 17 MiB.
- Cross-target checks strip cc-rs's own `--target`, `-arch`, and `-isysroot` flags in the `zig cc` wrapper.
- **Not tested**: a live Kubernetes cluster (pod lookup uses the fake Kubernetes API in tests; HTTP and NATS are real).

### PR 2 knowledge maintenance
- Updated `docs/kubernetes-sandbox-tools.md` to separate fixed-text sanitization (`transport_failure` / `decode_payload`) from `checked_execution_context` bounds (`MAX_POD_ERROR_CHARS`, `MAX_EXECUTION_CONTEXT_BYTES`), and to document why only `INVALID_PARAMS` keeps the shared pod session open on both ports.
- `rmcp` target exclusion from both logs and OTLP traces, `CallToolResult` positional JSON array handling, and pods-first rollout order were already documented or covered inline with tests.
