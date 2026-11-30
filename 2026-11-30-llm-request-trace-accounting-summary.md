# Account for every model request in trace spans: work summary

Written at delivery from the working session's conversation, issue #3107, the branch's checkpoint commits and diff, and an independent review by Gemini through Open Code Review; no plan was written before the work.

## Goal

Issue #3107 asks for per-task telemetry precise enough to compare local agent configurations: request counts, retries, fallbacks, token and cache usage, spend, and timing, attributable to tasks and exportable directly to a local OTLP backend such as OpenObserve. The developer also wanted a local OpenObserve install to see it working and to profile harnx usage. This change is the first slice: request-level accounting.

## What was done

- `llm_call` span (`harnx-engine/src/llm_call.rs`): one per logical model call, opened by the runtime retry wrapper around the whole retry and fallback sequence. A Tokio task-local carries the call id, purpose (`turn`, `title`, `compaction`, set with `with_purpose` at the title and compaction call sites), session and agent. It records attempts, the model that answered, and `ok`/`error`/`cancelled`, including when the call is aborted or dropped.
- `llm_request` span (`harnx-engine/src/request_span.rs`): one per provider request, carrying the call identity, 1-based attempt number, stream flag, outcome, time to first output, usage as the provider reported it (unreported fields stay unset), and cost status `priced`/`unpriced`/`no_usage`. Streaming requests now record usage and cost; before, only non-streaming requests did.
- `SseHandler` exposes reported usage and first-output timing; the mock client and `harnx-mock-llm` can script usage.
- The frontend's local worker gets up to 3 s to flush after SIGTERM when OTLP export is configured (`local_orchestrator.rs`).
- `docs/tracing.md` documents the attributes, where to set the `OTEL_*` variables, and a direct-to-OpenObserve profile with tested SQL.

## Verification

- `cargo build --workspace`, `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, the quality gate (0 findings added) and the changeset check passed before the review fixes.
- Two runs of the affected-package nextest selection (8,532 tests): one failure each, in two different broker tests. The new tests and one of those (`cancel_immediately_after_activation_ack_is_not_lost`) passed 20/20 under `--stress-count`; the other (`drained_subscription_completes_in_flight_requests`) failed 1/30 on `origin/main` too. Filed as #3131 and #3132.
- End to end: the built binaries, run against `harnx-mock-llm` with scripted usage, exported spans to a local OpenObserve whose rows showed the expected attributes and a cost matching a hand calculation; the documented queries ran against it.
- After rebasing onto the newer `main`, the full pipeline is re-run before push.

## Decisions

- **Ship #3107 in slices, request accounting first.** Alternatives were accounting plus task ancestry, or accounting plus OTLP metrics push. The developer decided, choosing the recommended option. Reason: most profiling value soonest, and the developer doesn't stack pull requests. Task ancestry, context composition, OTLP metrics push and reasoning tokens are deferred to later slices.
- **Run OpenObserve as a native binary under a systemd user unit, not Docker.** The developer decided. Reason: Docker's socket wasn't reachable from the agent's sandbox, and the binary needs no daemon.
- **Carry call identity in a task-local instead of new parameters.** The agent decided. Reason: the purpose and call id would otherwise thread through every call signature, including test call sites; the trade-off is that a request spawned onto another task loses its identity.
- **`llm_request` is the accounting unit; `llm_call` carries no usage.** The agent decided. Reason: summing per-attempt records counts each provider request exactly once, as #3107 requires, while a call-level total would invite double counting.
- **Leave Prometheus metrics unchanged.** The agent decided. Reason: #3107 asks to keep them compatible; failed attempts' usage is visible in spans only.
- **Don't report reasoning tokens.** The agent decided. Reason: no provider client parses them separately, and #3107 says not to invent them.
- **Wait for the worker only on frontend shutdown, only with OTLP on, for at most 3 s.** The agent decided. Reason: a one-shot `harnx prompt` lost every span because the worker was SIGKILLed right after SIGTERM; the respawn path still kills an unhealthy worker at once, and runs without telemetry exit as before.
- **Fix all five distinct findings from the independent review.** The agent decided, after checking each against the code: dropped and aborted calls now record `cancelled`, a cancelled request no longer also carries an error status, the mock LLM omits usage unless scripted, and the flush wait runs under `block_in_place` on a multi-thread runtime.
- **File flaky tests and the stdin hang as issues.** The developer asked: #3121 (stdin), #3131 and #3132 (flaky tests).

## Learnings

- The frontend-managed local worker was killed with SIGKILL immediately after SIGTERM, so its batch span exporter never flushed: every span from a one-shot run, and the last batch of any session, was lost.
- `tracing-opentelemetry` exports `u32`/`u64` span fields as string attributes, so counters must be recorded as `i64` for backends to sum them; `otel.status_code` becomes the span status, not an attribute.
- Compaction already went through the retry wrapper, so its tokens were already in the Prometheus metrics; it only lacked a purpose tag.
- OpenObserve replaces dots in attribute names with underscores, stores the `harnx_*` attributes as strings (SQL must cast), and computes its own `gen_ai_usage_cost` from its own price table, which is wrong for harnx's catalog models.
- `harnx` reads stdin to EOF whenever stdin isn't a terminal, even with the prompt given as arguments, so running it from a tool hangs without `< /dev/null` (#3121).
- Workspace builds filled the shared projects disk during the session and truncated a file mid-write; deleting `target/debug/incremental` recovered 25 GB.
