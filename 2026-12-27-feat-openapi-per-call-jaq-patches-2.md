# Per-call jaq patches for harnx-openapi-tools

## Summary
Add `--tool-result-patch` and then `--tool-call-patch` to `harnx-openapi-tools`.

Operators of `harnx-openapi-tools` need to reshape individual calls: turn friendly arguments into what an API expects, and drop private response fields before the server previews or stores them. This plan adds two repeatable flags, `--tool-result-patch` and `--tool-call-patch`, built on the jaq evaluator the MCP adapters already use.

## Issue
https://github.com/dobesv/harnx/issues/3794

## Context
### Goals and Non-Goals
- **R1** Result patches run on the decoded response before size calculation, preview or attachment retention.
- **R2** Call patches run on the selected operation's arguments before request encoding. Operation selection, validation, destination restrictions and operator-controlled headers still hold.
- **R3** Credential redaction still holds, including for a secret that a patch reassembles.
- **R4** A failed call can't leak the original response body.
- **R5** Invalid patches stop startup. Evaluation errors fail closed, and no diagnostic contains arguments, response data or patch text.
- **R6** With no patches configured, values, errors and limits are unchanged.
- **R7** Docs cover the input and output shapes and scoping to an operation.

Example: `listEvents` returns events with cookies. This patch keeps three fields per event and rejects a body that isn't an array. It doesn't check the types of the kept fields:

```jq
if .name != "listEvents" then .
elif (.body | type) == "array" then
  .headers = {} | .body |= map({timestamp, status, rule})
else error("unexpected body") end
```

Non-goals: the download cap (#3795; responses over 256 KiB still fail before patching), per-operation flag syntax, jaq variables, environment-variable equivalents, a jaq timeout or sandbox, output schemas, and changes to the MCP adapters.

### Repository Knowledge
Checked against `origin/main` at `5e239084e`. Paths are under `crates/`.

- `harnx-jaq-patch/src/pipeline.rs`: `PatchPipeline::compile(flag, &exprs, PatchLimits::default())` and `.apply(value)`. Stages run in order and each must emit exactly one value. Limits are 32 patches, 4096 bytes per expression, and 8 MiB and depth 128 per stage. Errors carry the flag, stage, failure kind and numeric limits only, so they are safe to log. There is no CPU or time bound. `now`, `env`, `input` and similar builtins are disabled, so callers must supply timestamps.
- `harnx-mcp-bridge/src/message_patches.rs` is the wrapper pattern to follow. #3212 (merged, `ca3be1ba7`) introduced it.
- `harnx-openapi-tools` already depends on `harnx-jaq-patch` through `src/spec_patch.rs`.
- `src/cli.rs`: `ServerCli::assign` / `assign_catalog_flag`, `into_dispatch_config`, `build_dispatcher`. `post_patch_failure` attributes errors to `--spec-patch`.
- `src/dispatch/mod.rs`: `prepare` looks up the operation, runs `check_args`, then `validated_args`, then encodes. Arguments are grouped as `{path, query, headers, body}`, and the advertised input schema is also the dispatch validator. The transport future runs under `NoSubscriber`, so a `tracing` call inside `response::finish` is dropped.
- `src/dispatch/response.rs`: `finish` returns `{status, headers, body_encoding, body}`. Statuses other than 2xx/3xx go to `http_error`, which puts up to 1024 bytes of body in the message and bypasses the output policy. 3xx takes the success path.
- `src/dispatch/output.rs`: `bound` computes size, preview and retention from the value `finish` returns. #3338 (merged, `b249aaa99`) added this.
- `src/normalize/params.rs`: `content`-based parameters are unsupported, so a JSON-encoded query value must be declared as a string parameter.
- A prepared request is reused for the single internal OAuth 401 replay, so a call patch runs once per call.
- Open PR #3507 bumps `jsonschema`; low conflict risk. #2138 is closed.

### Decisions and Design
Flow diagram: [Per-call patch flow](visual-1b4f6ee1b8bdb3c25ee1a9e63ba0a0213d7dd773c612e88681da9271e389882a.html). Check where the new blue steps sit relative to validation and retention, and what each failure returns.

**User decisions**
1. When any result patch is configured, HTTP error responses withhold the upstream body for every operation on that server. The agent gets the status and a note that detail was omitted because `--tool-result-patch` is configured. Running patches on error bodies was rejected because privacy would depend on operators handling every error shape.
2. Result patch input includes `name`, which the MCP hooks don't have, so one server can scope patches by operation.

**Call contract**
- Input and output are `{name, arguments}`. `name` is the operation's raw tool name, without the `<server>_` prefix. `arguments` uses the existing grouped envelope.
- Order in `prepare`: operation lookup -> existing base URL check -> `check_args` on raw arguments -> patch -> shape and name check -> `check_args` on the result -> `validated_args` -> existing encoding. Raw arguments aren't checked against the schema, because a patch may be what makes them valid.
- Output must be an object with exactly those two keys and an unchanged `name`. Anything else fails.
- Failure returns a sanitized error and sends no HTTP request, including OAuth token requests.

**Result contract**
- Input is `{name, status, headers, body_encoding, body}`, after decoding and existing redaction.
- Output must be an object containing `status`, `headers`, `body_encoding` and `body`. `name` is optional but must be unchanged if present, and is stripped. Other keys fail.
- `status` must be unchanged. `headers` may only drop entries; adding or changing one fails. This keeps the header allowlist and `safe_location` checks in force without repeating them.
- If `body_encoding` and `body` are both unchanged, deliver that body as is, whatever its encoding (`json`, `text`, `base64` or `empty`). Don't redact it again: redaction isn't idempotent, so a second pass can change an already-redacted body.
- Otherwise the new pair must be `json` with any value, or `text` with a string, whatever the original encoding was. A changed pair with `base64` or `empty` fails. Binary bytes are redacted before encoding, so a new base64 body can't be checked. To drop a binary body, return `json` with `null`.
- Redact a changed body only, not the envelope, using the response-scoped redactor from `transport.rs::build_redactor`: `scrub_json` for JSON, the text redactor for text. Don't scrub the whole envelope; `scrub_json` can rename structural keys and turn the numeric `status` into a string.
- Failure returns an error saying the upstream call completed, with its original HTTP status, so an agent doesn't blindly retry a completed write. It contains no response data, and nothing is previewed or retained.
- Read, size and content-encoding failures happen in `finish` before the status branch. They keep their existing fixed-text errors. The omission rule applies where `http_error` adds body detail.
- Previews, attachments, journals, result templates and `raw()` receive only the delivered value or error, so they need no changes. Never pass them the pre-patch value. Call templates still show the arguments the agent issued.

**Agent choices**
- Compile both pipelines at startup in every mode that serves or lists tools, including `--list-tools`. `--help` still exits early. Report errors under the flag that caused them, even when `--spec-patch` is also set: `build_dispatcher` remaps most `Dispatcher::new` errors to `--spec-patch`, so compile outside that remapping or give these errors a distinct kind.
- Keep `NoSubscriber` around transport. Carry only the sanitized patch failure out of it, then warn through the `log` logger that `main.rs` initializes, with the server name. Omit the operation name, as the MCP adapters do.
- Limit result rewrites to the body and dropped headers, as described above, instead of re-running every response protection.
- Keep a small local wrapper instead of sharing the MCP adapters' typed one.
- One schema is both advertised and used to validate patched arguments, so friendly and wire fields must both be declared. In the worked example, `--spec-patch` declares optional query parameters `hostname`, `from`, `to` and an optional string `filter`, and sets the operation's `summary` to tell the model to send the first three and leave `filter` out. The summary becomes the tool description; parameter descriptions don't reach the published schema. The call patch fails if any of those three is missing, sets `filter` to their JSON encoding with `tojson`, and deletes them. The model can still see `filter`; hiding it would need separate advertised and validation schemas, which is out of scope.

**Left to the implementer:** module and type names, exact error wording within the rules above, and test placement within existing suites.

## Prerequisites
None. PR 2 starts after PR 1 merges.

## Tasks
### PR 1: Add `--tool-result-patch`, which solves the retention problem by itself; call patches come in PR 2
- [x] **T1** (`COMPLETED`): Result patches run before output policy, with safe failures
  - Depends on: none
  - Files: `crates/harnx-openapi-tools/src/dispatch/patches.rs` (new); `src/cli.rs`, `src/cli/flags.rs` (`OWN_VALUE_FLAGS`), `src/cli/help.rs`, `src/dispatch/{mod,response}.rs` and the dispatch config in the same crate; tests under `tests/it/`; crate `README.md`; `docs/configuration/tool-servers.md`; `docs/development/tool-servers.md` if its flag coverage needs it; a new changeset with `harnx: minor`.
  - Changes: Add the repeatable flag, startup compilation and the result contract (R1, R3-R7). Change `http_error` output only when result patches are configured. Document shapes, ordering, scoping, the error-body rule, the download limits (at most 256 KiB, lower for some text and binary responses), and that patches are trusted code with no time limit. Show an allowlist projection with `error(...)` for unexpected shapes, and warn that `else .` passes unknown bodies through. Mention that headers such as `location` can hold private data.
  - Interfaces: Produces the patch module and config wiring that T2 extends.
  - Acceptance criteria:
    - Use a sentinel that isn't a credential, so existing redaction can't hide a failure. It is absent from a small inline reply, an oversized preview, the complete attachment read back from NATS, a result-patch failure, and 4xx and 5xx errors. The retained safe fields are present.
    - An oversized decoded response that projects to a small value returns inline with no attachment.
    - Multiple patches run in order. A patch scoped to operation A leaves operation B's successful response unchanged, while B's HTTP error body is still withheld. A 3xx response is patched.
    - A configured secret reassembled in a JSON or text body is redacted, and `status` stays numeric.
    - An identity patch leaves JSON, text, base64 and empty (204 or HEAD) responses unchanged. With a configured secret of `redacted`, an identity patch and a header-only patch don't alter the already-redacted body.
    - A changed `status`, added or changed header, changed or new base64 body, text relabeled as base64, and mismatched encoding all fail. Dropping headers and replacing a binary body with JSON `null` succeed.
    - Runtime errors, zero or multiple outputs, wrong shapes and a changed `name` fail with the original HTTP status and no response data, and storage receives no write.
    - The real binary's stderr contains the patch-failure warning with the server name, and contains neither the response sentinel nor the patch text.
    - An invalid expression stops the real binary, including with `--list-tools` and alongside a valid `--spec-patch`. The error names `--tool-result-patch` and omits the expression.
    - Read, size and content-encoding failures keep their current messages.
    - Without result patches, HTTP error messages and success values are unchanged.
  - Verification: `cargo nextest run -p harnx-openapi-tools -p harnx-jaq-patch` passes with existing assertions unmodified. Extend `dispatch_output_policy.rs`, `dispatch_wire.rs`, `cli_startup.rs` and `hosting/nats_hosting.rs`. Hosting tests need a real `nats-server`, found through `NATS_SERVER_BIN` or `PATH`, and fail without it. `dispatch_output_policy.rs` has a paged read to copy for the full attachment check. To prove a failed patch stores nothing, compare the attachment stream's sequence before and after the call on an isolated broker. When capturing stderr, wait for the expected warning before asserting what is absent. One hosted retention case is enough; use dispatcher tests for the shape and error cases. Run `python3 scripts/check_changesets.py` and the full checks in `AGENTS.md`. Use nextest, not `cargo test`.

### PR 2: Add `--tool-call-patch`, completing the issue
- [x] **T2** (`COMPLETED`): Call patches run before validation and encoding
  - Depends on: T1
  - Files: the patch module, `src/cli.rs`, `src/cli/flags.rs`, `src/cli/help.rs`, dispatch config and `src/dispatch/mod.rs` in `crates/harnx-openapi-tools/`; tests under `tests/it/`; the same docs as T1; a new changeset with `harnx: minor`.
  - Changes: Add the repeatable flag, startup compilation and the call contract inside `Dispatcher::prepare`, so public `prepare_request` behaves the same (R2, R3, R5-R7). Document a worked `--spec-patch` and `--tool-call-patch` pair that turns a hostname and caller-supplied time window into a JSON-encoded string query parameter.
  - Interfaces: Consumes T1's patch module and config wiring.
  - Acceptance criteria:
    - With the documented flag pair, the listed tool description explains which fields to send, and the listed schema accepts a call containing only `hostname`, `from` and `to`. The recorded request has one query field, `filter`, whose decoded value equals the expected JSON. Omitting a friendly field fails with no request.
    - Multiple patches run in order, and a patch scoped to one operation leaves another's request unchanged.
    - A runtime error, wrong shape, changed `name`, oversized output, schema-invalid output and a forbidden or operator-controlled header each record zero HTTP requests, including token requests.
    - Patched path and query values still pass the existing path-escape and protected-credential checks.
    - The real binary's stderr contains the patch-failure warning with the server name. Neither it nor the returned error contains an argument sentinel or patch text.
    - An invalid expression stops startup, alone and alongside the documented `--spec-patch`, and names `--tool-call-patch`.
    - Without call patches, requests and validation errors are unchanged.
  - Verification: the same commands as T1. Use `MockRecorder` in `dispatch_recorder.rs` for request counts, and extend `dispatch_params.rs` and `cli_startup.rs`.

## Success Criteria
- R1, R4: T1's sentinel tests, including the attachment read back from NATS.
- R2: T2's encoded-query and zero-request tests.
- R3: T1's reassembled-secret test and T2's protected-credential tests.
- R5: startup and runtime failure tests in T1 and T2.
- R6: existing suites pass with their assertions unmodified.
- R7: a reader can copy the README examples for both flags, and tests exercise those same expressions.

## Decisions and learnings

### User decisions
1. With result patches configured, HTTP error responses withhold the upstream body and show only the status and an omission note.
2. Result patch input includes the operation `name`, unlike the MCP hooks.

Default choices accepted without objection: call patches run before full validation and can't change operation; friendly inputs are declared through `--spec-patch`; two pull requests with result patches first; #3795 stays out of scope. Issue: https://github.com/dobesv/harnx/issues/3794.

### Repository knowledge source
The synthesis in Repository Knowledge was checked against `origin/main` at `5e239084e` (clean worktree), covering the patch crate, MCP adapters, the OpenAPI dispatch pipeline, tests, docs, and issues #3794, #3212, #3338, #2138, #3795 and PR #3507.

### PR 1 delivery
- PR 1 (T1, `--tool-result-patch`) merged as https://github.com/dobesv/harnx/pull/3800 at `82d7b7121`, with no human review changes.
- PR 2 (T2, `--tool-call-patch`) branched from `82d7b7121` on `feat/openapi-per-call-jaq-patches-2`.
- Carry-over addressed in PR 2: reuse `describe_stage` in `patches.rs` so call-patch errors also omit measured sizes and depths; address doc and test follow-ups.

### T1 implementation notes
- `src/dispatch/patches.rs` holds the compiled result pipeline (`ResultPatches`) and its per-call form (`ResultPatch`, bound to the raw tool name).
- `DispatchConfigError::tool_patch` / `is_tool_patch_config` mark patch compile errors, so `build_dispatcher` doesn't remap them to `--spec-patch`.
- `ResultPatches::compile` runs first in `Dispatcher::new`, which `--list-tools` also calls.
- `DispatchError::patch` builds the `patch_error` kind and always says the upstream call completed.
- `DispatchError::warn_if_patch_failed` runs in `Dispatcher::execute`, outside `NoSubscriber`, and logs `API server '<name>': <message>`.
- With patches configured, a 4xx/5xx response with an empty body keeps the plain `upstream returned HTTP N`, because no detail was omitted.
- Patch failures use a new `kind`, `patch_error`, documented in the README.
- In tests, `nats_matrix_setup_with(extra)` starts the real binary with extra flags, and `dispatch_result_patch.rs` checks that the README contains its example patches word for word.
- Build note: workspace builds and Clippy needed `PROTOC=/usr/bin/protoc` on the build host. Without the full workspace build, `harnx-runtime` `config_check::shipped` tests fail in `cargo xtask test`.

### T2 implementation notes
- `crates/harnx-openapi-tools/src/dispatch/call_patches.rs`: `CallPatches::arguments` runs the pipeline, checks shape and name, then repeats `check_args`. `Dispatcher::prepare` calls it between the raw `check_args` and `validated_args`, so `prepare_request` and real calls share it, warning included.
- Compile and size/depth wording helpers are shared with result patches (`compile_pipeline`, `describe_stage` in `patches.rs`).
- Error: `patch_error`, no `status`, `no API request was sent: <reason>`. The warning is `API server '<name>': <same message>`.
- Only failures of the patch itself (evaluation, stage limits, shape, name) are `patch_error` and logged. Patched arguments that fail a later check keep that check's kind and message and aren't logged. The README says so.
- Validation-error leak check: `DispatchError::invalid`, `limit` and `transport` take `&'static str`, and `validated_args` uses `is_valid` with one fixed message, so the jsonschema error is never formatted. An upstream HTTP error body that echoes the request can still expose patched values; that is documented, not changed.
- jaq fails when assigning into a missing object (`{} | .a.b = 1`), unlike jq. Patches must write `.arguments.query = {...}` when a group may be absent (documented in the README).
- A query parameter declared with `content` stops startup, so the worked pair's `--spec-patch` is required for that spec, not cosmetic.
- Input-side failures: result depth is reachable (a JSON body of 127 nested arrays plus the envelope is over 128) and tested. Result input size isn't (256 KiB download against 8 MiB). For call patches neither is, because raw arguments are limited to depth 64 and 384 KiB first; a test covers those earlier limits.
- Module-size refactors (no behavior change): `set_body` moved to `dispatch/body.rs` and `apply_operator_controls` to `cli/flags.rs` to stay within rustqual's 300-line module limit.
- Review follow-up: shape and name are checked once, on the last patch's output; docs and `--help` say that instead of "each patch must return". Confirmed that `harnx-worker --diagnose` prints a server's full command, patch text included, only when it didn't register (`collect_outcomes`/`render_outcomes` in `crates/harnx-runtime/src/nats_worker/diagnostics.rs`); the README warns against secrets in patches.
