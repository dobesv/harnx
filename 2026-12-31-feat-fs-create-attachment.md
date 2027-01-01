# Add fs_create_attachment: store a file as an attachment

**Status:** T1 and T2 complete (PR 1). T3 open (PR 2).

## Summary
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
- `FsToolset::invoke_with_context` (`crates/harnx-fs-tools/src/toolset.rs:296`) doesn't currently forward `invocation.context.invoking_session`.
- `builtin_tool_specs()` (`toolset.rs:217`) feeds the Kubernetes gateway's public tool list (`crates/harnx-k8s-sandbox-tools/src/toolsets.rs:124`). Pods have no NATS access. `FsToolset::tools()` starts from the same list, so a spec added there reaches Kubernetes at once.
- An agent that lists a tool its server lacks doesn't fail: `collect_selected_tool_names` in `config/tool_selection.rs` keeps only tools that are declared.
- `crates/harnx-toolset-server/AGENTS.md` directs new storage operations to `harnx-blob-store`. `store_image_uploads` in `reply_limits.rs` is private and image-specific, so it's a pattern to follow, not a function to call.
- The bundled bash and fs servers can both use `~/.cache`: both configs pass `--allow-dev-tools`, whose shared home rules grant `.cache` read/write. Writing with bash and reading with fs was tested live on Linux, not on macOS. In Kubernetes pods the shared location is `/workspace`; this comes from code and docs and wasn't tested in a pod.
- `packages/pantheon/agents/pytheas.md:157` says "Don't modify any files.", which read literally forbids staging command output.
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

Delegated to the implementer: module layout and exact error wording.

Rollout for PR 2: update sandbox pod images before the gateway. In the reverse order, calls fail with a clear unsupported error and nothing is stored.

## Prerequisites
None. PR 2 starts after PR 1 merges.

## Tasks
### PR 1: fs_create_attachment for local/NATS fs servers, enabled for bundled agents. Kubernetes support is left for PR 2, and the tool stays hidden there.
- [x] **T1 (PR 1): Add the `create_attachment` tool** — completed (assignee: `pantheon/hephaestus`)
  - Depends on: none
  - Files: `crates/harnx-fs-tools/src/server/attachment.rs`, `server/params.rs`, `server/handler.rs`, `toolset.rs`, `main.rs`, `tool_templates.rs`, `Cargo.toml`; the shared store helper in `crates/harnx-blob-store/` or a thin wrapper over it; tests in `src/server/tests/` and `tests/it/nats_fs/attachment_host.rs`.
  - Changes: Implement R1 and R2 as designed above. Validate the path against the read allowlist and require a regular file before opening it. Build the store from the factory's NATS client, with replicas from `harnx_nats_common::connect::parse_replicas_env()?.unwrap_or(1)`. Forward `invoking_session`. Store the way `store_image_uploads` does: `create_or_open_attachments_bucket`, `put_media_with_chunk_limit` with the server's `max_payload`, then a best-effort `touch_activity`. Keep the new spec out of `builtin_tool_specs()` and append it only to the native fs server's list, so Kubernetes neither lists nor dispatches it yet (R5). Reuse `validate_path` and add one bounded regular-file reader that T3 can share. Document the NATS write permissions the fs server now needs in restricted deployments.
  - Interfaces: Produces the `fs_create_attachment(path, mime_type?)` contract and the shared store helper used by T3.
  - Acceptance criteria: HTML with non-ASCII text, an empty file, and a binary over 1 MiB each round-trip byte for byte through `write_attachment`. The resulting CID passes the worker's existing hydration path on a cold cache, not a copy of the digest formula. `attachment_read` returns a stored text file, and an HTML CID linked from a plan renders in the existing browser preview without security policy changes. `.html` gives `text/html`; a UTF-8 `.ts` gives a text type; non-UTF-8 `.html` gives `application/octet-stream`; a valid explicit `mime_type` wins, except that a textual type for non-UTF-8 bytes is an error. A returned text or HTML CID passed through sub-agent `attachments` reaches the child as a readable reference. A failed activity touch still returns success. A disallowed path (including a symlink that leaves the allowlist), directory, oversize file, invalid MIME type, missing session and missing NATS client each return a clear error and store nothing. Tests show the Kubernetes gateway neither lists nor dispatches the tool.
  - Verification: `cargo nextest run --workspace -E 'package(=harnx-fs-tools) + package(=harnx-k8s-sandbox-tools)'` passes, plus tests for whichever crate holds the helper. NATS tests need the pinned `nats-server` on `PATH` or `NATS_SERVER_BIN` set; `AttachmentHost::start` can skip without it, so confirm they actually ran.
- [x] **T2 (PR 1): Enable and document the tool** — completed (assignee: `pantheon/hephaestus`)
  - Depends on: T1
  - Files: agents in `packages/pantheon/agents/` and `packages/coding/agents/`; `example_config/config.yaml`; `crates/harnx-fs-tools/README.md`; `docs/agents/tools.md`; fs, bash and attachment tool descriptions; a new file in `.changeset/`.
  - Changes: Add `fs_create_attachment` to `use_tools` for every bundled agent that has both `fs_read` and `attachment_create` (R4). Research found coder, apollo, arachne, aristarchus, atlas, clio, hephaestus, hermes, iris, mnemosyne, peitho, plato, sisyphus, aporia, laocoon, pytheas and zosimus; re-check against the tree. In the example config, add it to the `fs_write_tools` group, not `fs_read_tools`. For R3: the new tool's description covers files and the command-output recipe; `attachment_create` says to use `fs_create_attachment` for a file on disk; the `max_output_bytes` text in fs and bash says it limits output size and isn't a way to create an attachment (description text only, no bash behavior change). In `pytheas.md`, replace "Don't modify any files." with "Don't modify repository files. Temporary files outside the repository are fine; delete them when done."
  - Acceptance criteria: Every agent meeting the R4 rule lists the tool. Descriptions and docs name a staging path the bundled bash server can write and fs server can read, and never tell agents to use `/tmp` for this. `fs.yaml` grants are unchanged.
  - Verification: Compare `use_tools` lists with a grep for the R4 rule. Run `python3 scripts/check_changesets.py` and the checks in `docs/development/verification.md`; all pass. Update any snapshot tests of tool descriptions. Smoke check in a session with the bundled config: stage known stdout with the recipe, attach the printed path, compare the retrieved content, then delete the staging directory.

### PR 2: fs_create_attachment in Kubernetes sandboxes. Starts only after PR 1 merges.
- [ ] **T3 (PR 2): Read file bytes from the pod and store them at the gateway** — open
  - Depends on: T1, T2
  - Files: `crates/harnx-fs-tools/src/server/sandbox_transport.rs` and `toolset.rs`; `crates/harnx-k8s-sandbox-tools/src/toolsets.rs`, `toolsets/proxy.rs`, `mcp.rs`, and a new module beside `toolsets/attachment_write.rs`; `crates/harnx-fs-tools/src/main.rs` and `crates/harnx-telemetry/` for log suppression; `toolsets_tests/proxy/` and `toolsets_tests/contracts.rs`; `crates/harnx-k8s-sandbox-tools/README.md`; `docs/kubernetes-sandbox-tools.md`; a new file in `.changeset/`.
  - Changes: Add a private pod tool `read_bytes(path)` returning `data_base64`, available only with `--sandbox-transport`, with the same allowlist, regular-file and size checks as T1. Advertise `create_attachment` from the gateway. The gateway calls `read_bytes`, decodes the result and stores it under the invoking session with T1's shared helper. Raise the JSON response limit on fs connections as described under Decisions and Design; `SANDBOX_HTTP_MAX_REQUEST_BODY_BYTES` covers requests only. `read_bytes` replies with one field, `data_base64`, in standard padded base64, only in `structuredContent`; `content` is empty or a short constant. Don't build the reply with RMCP's `CallToolResult::structured`, which also copies the payload into a text block and would exceed the limit. RMCP's `streamable_http_server/tower.rs` traces full response messages on the JSON path, so in sandbox transport mode suppress these payload-bearing events in both OTLP export and local pod logs, even with verbose tracing. `TelemetryOptions::exclude_targets` covers only the OTLP path: `init_telemetry_inner` returns before applying it when export is off, so the local logging path needs the exclusion too. Before storing anything, the gateway rejects error replies, malformed or missing data, and encoded or decoded sizes over the limit, each with a recoverable error. Detect older pods by the typed `INVALID_PARAMS` unknown-tool response, as `write_bytes` does. Take the replica count from the value `main.rs` already resolves and pass it through to the store helper; if the gateway calls `harnx-blob-store` directly, move that crate from dev-dependencies to dependencies. Document pods-first rollout, peak memory in the gateway and pod, and `/workspace/.harnx-attachment-staging/` as the staging location, outside repository checkouts. Make the tool description correct for both environments.
  - Interfaces: Consumes T1's public contract and store helper. `read_bytes` is private between gateway and pod.
  - Acceptance criteria: A 100 MiB file passes through a real HTTP round trip using the production `StreamableHttpMcpCaller`, and the pod rejects one byte more; a mock can't prove this. Separately, the gateway rejects a reply whose decoded size is over 100 MiB even though its encoded size fits the response limit. With verbose RMCP tracing on, the base64 form of a sentinel file read through `read_bytes` appears in neither exported events nor pod logs; test once with OTLP enabled and once with it disabled. That full-size test may be `#[ignore]`d if it's run explicitly and reported, as in #2566, with a file over 16 MiB in the normal suite. Files are stored byte for byte under the calling session, with the same MIME result as the local tool. Malformed replies store nothing. Custom fs toolset names work. `read_bytes` never appears in an agent-visible tool list. A pod without `read_bytes` gives a clear unsupported error, and pod path errors reach the agent; both store nothing.
  - Verification: `cargo nextest run --workspace -E 'package(=harnx-fs-tools) + package(=harnx-k8s-sandbox-tools)'` and the checks in `docs/development/verification.md` pass. If the full-size test is ignored by default, also run it with `cargo nextest run -p harnx-k8s-sandbox-tools --run-ignored only`, filtered to that test. State in the pull request whether a live cluster was tested.

## Success Criteria
- R1, R2: T1 round-trip, digest and MIME tests.
- R3, R4: T2 agent-list and description checks. In a session with the bundled config, an agent can run the staging recipe and attach the result.
- R5: T1's unchanged gateway tool list, then T3's gateway transfer tests.

## Decisions and learnings

### User and design decisions
- Pytheas has the same need as Iris: attach a file or command output, possibly while also seeing the output.
- Kubernetes support is in scope, as a second pull request.
- No general `/tmp` read grant for the fs server: operators may want to block that.
- Add `fs_create_attachment`; for bash command output, the agent pipes to a file itself and calls `fs_create_attachment` afterwards.
- Tested and rejected: the idea that a low or zero `max_output_bytes` forces an attachment. Live calls showed it only truncates.
- Agent choices: tool name, 100 MiB cap, MIME selection order, `~/.cache/harnx-attachment-staging` as the staging location, one-line change to Pytheas's read-only wording.

### T1 interfaces and gotchas
- Gateway: `harnx_blob_store::FileAttachmentStore::new(jetstream, replicas).store(&SessionRef, FileUpload { path, mime_type, bytes })` returns `StoredFile { url, mime_type, size }` or `StoreFileError` (`InvalidMimeType`, `NotUtf8`, `Storage`). It does no filesystem I/O and uses `path` only for its extension. It hashes the data-URL form and treats a failed activity update as a warning.
- Pod: `FsServer::read_regular_file(&self, path, max_bytes)` in `harnx-fs-tools/src/server/regular_file.rs` (`pub(crate)`) does the allowlist check, race-free open and bounded read.
- `create_attachment_spec()` is in `harnx-fs-tools/src/toolset/attachments.rs`. It is `pub(super)`, so T3 has to export it for the gateway. It's deliberately not in `builtin_tool_specs()`.
- `created_result` in `server/attachment.rs` builds the result and is private. Move or export it if the gateway should return the same shape.
- A native server without NATS (MCP stdio/HTTP) lists the tool and returns a clear error, as `write_attachment` does. `--sandbox-transport` neither lists nor dispatches it.
- The reader walks the resolved path with `openat` and `O_NOFOLLOW` per component. The existing grep opener falls back to checking only the last component when `openat2` is unavailable, so it wasn't reused.
- On Windows only a link swapped in as the last component is refused.
- Explicit MIME types are parsed and normalized. Wildcards, an empty type or subtype, `;base64` parameters and values over 255 bytes are rejected.
- The `mime` crate accepts `text/` with an empty subtype, so the helper checks for that.
- rustqual resolves calls by name: calling `mime_guess::from_path` made an unrelated `SpecDocument::from_path` marker look stale. `from_ext` avoids it.
- By the plan's MIME rule, an ASCII-only file with a binary extension (for example some PDFs) is stored as `text/plain`. An explicit `mime_type` overrides that.
- SVG is stored as `image/svg+xml`, which neither `attachment_read` nor the plan preview displays today.

### T1 verification
- `cargo nextest run --workspace -E 'package(=harnx-fs-tools) + package(=harnx-k8s-sandbox-tools) + package(=harnx-blob-store)'`: 487 passed, 0 failed, 1 skipped (`fs_tools_http_write_bytes_full_limit`, ignored).
- Cross-crate T1 tests (`nats_file_attachments::created_file_attachments_hydrate_cold_and_read_back`, `html_file_attachment_reaches_the_child_as_a_readable_reference`, `html_stored_from_a_file_opens_in_the_preview`): 3 passed, 0 failed.
- Confirmed real `harnx-fs-tools` binary and `nats-server: v2.15.3` started with zero skip lines for the 3 broker tests re-run with `--no-capture`.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask quality` all passed.
- Dependency graph checked with `cargo tree`: no cycle from new `harnx-runtime` dev-deps (`harnx-fs-tools`, `harnx-tool-allow`).

### T2 learnings
- R4: re-derived from every tracked agent file's front matter, expanding groups, globs and braces. 17 agents (coding `coder`, 16 pantheon), identical to the plan's list. No bundled agent uses groups or wildcards. The example config's `use_tools: '*'` picks the tool up by itself.
- Older harnx: undeclared tool names in `use_tools` are ignored, so `harnx_min_version` wasn't raised (same as `fs_write_attachment` in `a1cbc5292`).
- Shared descriptions: `max_output_bytes` only says it limits the reply and creates no attachment. It names no tool, because the text also reaches the Kubernetes gateway and MCP servers.
- `get_info` no longer mentions `create_attachment` under `--sandbox-transport`.
- Purge permission: `async-nats` purges old chunks only when object info for the key already exists, so for us after a deletion or failed probe. A denied purge or `STREAM.UPDATE` logs a warning and the store still succeeds.
- Smoke check: harnx's sandbox can't nest (no user namespaces), so inside an agent session the tree's `harnx-bash-tools` fails with `sandbox-exec: failed to spawn process ... Permission denied` under the bundled arguments. It passed with `--no-sandbox` added to the bash server only. Run it once from an ordinary host shell to cover bash's own sandbox. The proxy-auth middleware runs in the worker and wasn't exercised.
- PR 2 follow-ups: the gateway needs its own recipe text, and the docs' "doesn't offer it yet" sentences (`docs/agents/tools.md`, `harnx-fs-tools` README, changeset) need updating.

### PR 1 review fixes
- **Session activity can't be granted alone.** `harnx_sessions` keys use slashes (`sessions/<key>/activity`, `sessions/<key>/meta`), so each is one NATS token and no wildcard separates them. `$KV.harnx_sessions.*` let the restricted user overwrite metadata. Only one session's exact key works. The docs make the grant optional and state the tradeoff.
- **Refused requests time out; they don't fail fast.** Measured per call on a restricted account: no session read grants 20 s, no activity write 5 s, no `STREAM.CREATE` 10 s, no `DIRECT.GET` 10 s, no `MSG.GET` 15 s, no `PURGE` after a deletion 10 s, no `UPDATE` with higher replicas 10 s. The file was stored each time. No consumer API is needed to store. A possible follow-up is to touch activity in the background or remember a refusal.
- **Permanent test**: `crates/harnx-blob-store/tests/it/nats_restricted_account.rs` runs the documented subjects.
- **Timeout**: `create_attachment` advertises 600 s (800 serial chunk acks at 100 MiB, 0.75 s each).
- **Digest**: `harnx_core::attachments::cid_for_bytes_with_session` streams the base64. PR 2's gateway path can use it through `FileAttachmentStore`.
- **Validation**: the command is `harnx validate`; there is no `harnx config check`. The installed 0.37.6 reports 17 `unknown-tool` errors for the bundled packages.
- `cargo xtask test` exits 1 with every test passing when a file changes during the run.

### PR 1 delivery and follow-up review fixes
- Initial PR 1 delivery pushed `f62b506630339c935eb0f8075f0e091bffe6d4b9` on `feat/fs-create-attachment`, referencing #3865 without closing it. T3 starts on `feat/fs-create-attachment-2` from updated `main` after PR 1 merges and closes #3865.
- The file store, `attachment_read` and `attachment_create` share `harnx_core::text_mime::is_text_mime_type`. SVG now reads as XML source. `harnx dump attachment` (`crates/harnx/src/main.rs`) and the TUI (`subagent_sessions.rs`) still have their own `is_text_mime` lists, without `+json`/`+xml` or TypeScript; not changed here.
- `nats_restricted_account` moved to `crates/harnx-blob-store/tests/it/`.
- The sandbox helpers skip grants for paths missing when a command starts (read from code, not run), so the recipe needs `~/.cache` to exist. Creating it takes effect on the next command.
- Windows/macOS lint check from Linux: asdf's `cargo` shadows rustup's, and the local mingw headers are incomplete. Using a throwaway `RUSTUP_HOME` in `/tmp` with `x86_64-pc-windows-gnu` and `aarch64-apple-darwin`, that toolchain's `bin` first in `PATH`, and a `zig cc` wrapper as `CC_<target>`/`CXX_<target>` (writing an empty object when macOS SDK headers are missing), `RUSTFLAGS='--deny warnings' cargo check --all-targets --target ...` reproduced CI's `unused-mut` error.
- Follow-up: the Windows junction race shared by `read`, `grep` and `create_attachment`.
- `harnx-toolset-server`'s result limits (`result_limits/presentation.rs`) now use the shared check too, so oversized JavaScript, `+json` and `+xml` results keep their type. An oversized resource `blob` is stored under its declared type even when its bytes aren't UTF-8; `readable_as` in `parts.rs` makes the recovery hint point to `/attachments/` in that case, because a text read would fail.
- `is_text_mime_type` needs a non-empty type and subtype: `+json`, `foo+json`, `application/+json` and `text/` aren't text.

### Knowledge maintenance (PR 1)
- Updated `docs/nats/storage.md`: noted that `/`-separated keys prevent publish/subscribe permission rules as well as consumers from selecting `meta` or `activity` alone.
- Updated `docs/development/nats.md`: recorded that refused JetStream/KV requests go unanswered (showing up as timeouts, even when best-effort operations succeed), linked to measured `create_attachment` delays in `docs/deployment/tools.md`, and noted `async_nats::Event::ServerError` via `ConnectOptions::event_callback` as the test signal.
- Updated `docs/development/tool-servers.md`: documented that adding a tool in `harnx-fs-tools` requires wiring `spec()`, `progress_patch()`, `FsServer::progress_location_for_args()` (which also drives `observation_for_args()`), and `location_args()` if the target arg isn't `path`/`repo_path` — all fall through silently — and that `all_fs_tools_declare_correct_kind` checks only `builtin_tool_specs()`, not tools appended in `FsToolset::tools()`.
- Out-of-scope follow-up: `all_fs_tools_declare_correct_kind` (`crates/harnx-fs-tools/src/toolset.rs`) currently omits `write_attachment` even though it is in `builtin_tool_specs()`. Consider asserting `builtin_tool_specs()` exhaustively so new tools fail if `spec()` returns `None`.
