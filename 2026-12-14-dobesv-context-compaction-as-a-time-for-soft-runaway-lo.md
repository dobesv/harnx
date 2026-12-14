# Context compaction as a gate for runaway/loop detection

> Add a "Progress check" section to compaction prompts (soft loop gate) and a configurable `max_compactions_without_input` limit that stops a turn until outside input arrives; set defaults in shipped configs.

## Summary
Long-running harnx agents can loop or stall for hours, compacting again and again without making progress. The existing loop guard only catches literal repeats, so it misses semantic loops (see #2202). Compaction happens at natural checkpoints, which makes it a good moment to look at progress. This plan does two things:

1. **Soft gate:** every shipped compaction prompt asks the summarizer to write a short, evidence-based "Progress check" section. The summarizer compares the transcript against `<earlier_summary>` and tells the running agent whether it is progressing, should switch to a named different approach, or should stop and report.
2. **Hard gate:** a new `max_compactions_without_input` setting caps how many compactions an agent may do since the last outside input (an operator prompt, a parent `session_send`/`session_prompt` or mid-turn steering). When the cap is reached, the turn stops with a typed termination. The parent or operator can then send another message on the same session to let it continue.

Shipped configs (Pantheon package, coding package, `example_config`) get sensible values. The code default stays off.

## Issue
https://github.com/dobesv/harnx/issues/319

## Context

### Goals and Non-Goals
Goals:
- **R1:** The default compaction prompt (`DEFAULT_COMPACT_SYSTEM_PROMPT`) and every shipped compaction agent tell the summarizer to add a "Progress check" section. The section gives a verdict and instructions the running agent will act on.
- **R2:** A new limit key `max_compactions_without_input` (integer). It can be set globally (`config.yaml` plus env var `HARNX_MAX_COMPACTIONS_WITHOUT_INPUT`) and per agent (front matter). The agent value overrides the global one. Unset or `0` means no limit.
- **R3:** Count every compaction applied to the session since the last outside input: threshold preflight, agent self-compaction (`harnx_agent_session_compact`), overflow recovery, plus post-turn maintenance and manual compactions, all through the same counter. Outside input resets the count to 0.
- **R4:** When the count reaches the limit (`count >= limit`), the turn stops before the next model call with a typed `CompactionLimit` termination. The one-shot CLI and synchronous `session_prompt` report it with a retry hint telling the caller to send another message to continue. A new message on the same session resets the count and the agent continues with its compacted context.
- **R5:** Crash or lease-loss re-runs and HITL-approval continuations must **not** get a fresh allowance. The count is rebuilt from the session log and never reset by recovery. The one bounded exception, at most one extra exempt round after a specific crash timing, is described below.
- **R6:** Shipped configs set the limit. Docs describe the progress check, the limit and how to resume. Add a changeset.

Non-goals (guardrails):
- No LLM judge, no new hook event, no configurable action (warn/compact/halt).
- No per-session `.set` override (avoids a new `SessionOverrides` field in NATS session metadata).
- No new `SessionLogEntry` variant and no typed `SessionMetadata` field.
- No fix to async `session_wait`, which only shows a raw failure string for every termination kind today. Document it and leave it.
- The summarizer never ends the turn itself. The prompt only advises; the counter is the hard stop.

### Decisions and Design
Flow diagram: [Compaction-limit counter, check points and resume flow](visual-ae4b7737760139554b03e2a548628d343331599f1932c970632358a2b162a25d.html).

1. **Counter definition and location:**
   - **Canonical rule (log order):** `compactions_since_prompt` is the number of `Compress` entries after the most recent *first-seen* executable user prompt in the durable log. A prompt counts as first-seen if it passes `is_executable_user_prompt` and has a `Some(id)` not seen earlier in the log (or since the last `Clear`) and is not a `turn-resume-v1-` row.
   - **ID-less user messages never reset the count** (they appear in legacy logs, re-logged copies, and test fixtures).
   - **Storage:** `compactions_since_prompt: u64` on `harnx_core::session::Session`, `#[serde(skip)]`, next to `compaction_count`.
   - **Replay (`ReplayState::apply_actions`) is the source of truth:** keeps a set of seen prompt IDs; first-seen executable non-resume prompt resets count to 0; `Compress` adds 1; `Clear` resets both.
   - **Live updates:** increment wherever `compaction_count` increments; reset on clear; NATS steering resets when the running loop first folds it at the start of `prepare_round_input`; local fresh prompt / injected text resets in `input_append` when the new prompt row is logged (matching replay order). Replay may count higher than live (e.g. prompt arrives during summarization), never lower.
   - **Pending-input peek:** before returning the limit error, checks peek at the durable log tail for an unfolded first-seen executable prompt. Residual window between peek and terminal `Error` append is the same pre-existing class as `BudgetExceeded`, `Repetition`, and timeout terminations.
2. **Limit semantics:** resolved as agent `max_compactions_without_input`, else global value; `None`/`0` disables it. Stop condition: `count >= limit`. Compaction that reaches the limit still completes so the session holds a fresh summary with a Progress check.
3. **Check points (`enforce_compaction_limit`):**
   - (i) Start of `prepare_round_input`, after injection reset and before `compaction::preflight`.
   - (ii) Inside `pre_model_call_boundary_passes`, next to `enforce_token_budget`.
   - (iii) In `overflow::recover`, right after `enforce_token_budget` and before retry.
   - **Delivery rounds are exempt** (newly admitted NATS turn input, first fold of steering, local fresh prompt/injected text). Not delivery: crash/lease-loss re-run of `last_user`, HITL continuation, Stop-hook resume, pending async context, surface notes. Accepted bounded edge: crash after compaction marker before response persistence can classify as `Idle` and grant at most one extra exempt round without resetting the count.
4. **Termination contract:** trailing prefix `"harnx:compaction_limit "` + JSON `{"limit": N, "compactions": M}` parsed via `rfind` (survives `overflow::call` wrapping); `TerminationKind::CompactionLimit` (`compaction_limit`); CLI exits with code 2; sync delegation maps progress status to `Done`.
5. **Progress check prompt:** `## Progress check` section immediately before `## Sources worth reloading` (or last if Sources is omitted); verdicts `progressing`, `stalled`, `looping` with evidence and `progressing` default on weak evidence; user messages after the earlier summary override stale stop advice.
6. **Prompt sharing:** Pantheon shares `packages/pantheon/agents/shared/compaction-progress-check.md` via front-matter `variables` across all 8 `compact-*.md` agents; `DEFAULT_COMPACT_SYSTEM_PROMPT`, `packages/coding/agents/compact-coder.md`, and `example_config/agents/example-compaction-agent.md` carry the same text inline.
7. **Shipped limits:** `10` for `iris`, `hephaestus`, `sisyphus`, `atlas`, `coder`; `5` for the remaining 32 agents that set `compaction_agent`; commented `# max_compactions_without_input: 8` in `example_config/config.yaml`; code default unset.

## Tasks
- [x] **T1: Progress-check section in all compaction prompts** (`completed`)
  Progress check added to all 10 shipped compaction prompts and `DEFAULT_COMPACT_SYSTEM_PROMPT`, with rendering/unit tests and `docs/agents/prompts.md` updates. Verified by Argus (PASS).
- [x] **T2: `max_compactions_without_input` config key, session counter and turn stop** (`completed`)
  Implemented global/agent/env config, `Session::compactions_since_prompt` with replay + `turn-resume-v1-` prefix handling, delivery-round exemption, 3 check points, pending-input peek, `harnx:compaction_limit` terminal + CLI/subagent projections, and tests (a)–(p). Verified by Argus (PASS) and Aristarchus review fixes applied.
- [x] **T3: Shipped defaults, docs and changeset** (`completed`)
  Set `max_compactions_without_input` across all 37 agents that set `compaction_agent`, added commented example in `example_config/config.yaml`, updated docs and `.changeset/compaction-runaway-limit.md`, bumped `harnx_min_version` in `pantheon` and `coding` packages, and added shipped validation test.

## Decisions and learnings
- **Implementation choices & review refinements:**
  - `Input::outside_input: Option<bool>` distinguishes delivery rounds (`Some(true)`), non-delivery continuations/resumes (`Some(false)`), and inferred local inputs (`None`).
  - Stop-hook and pending-context resumes use `turn-resume-v1-<uuid>` IDs (`Input::turn_resume`) rather than a new `SessionLogEntry` variant or `is_runtime_context_id` entry: they remain executable prompts for settlement/UI/transcripts, while `ReplayState` and `fold_new_user_messages_since` ignore them for counter resets and pending-input probing so `replay >= live` always holds.
  - Accepted deviation: `terminated_result::compaction_limit_error` uses an `anyhow::Error` with the trailing `harnx:compaction_limit {...}` marker parsed via `rfind` rather than a separate typed error struct (satisfies rustqual with identical parsing behavior).
  - `completed_progress_status` handles `CompactionLimit` alongside `BudgetExceeded` (`Done`), and `pantheon`/`coding` `package.yaml` bumped `harnx_min_version` to `0.38.0` because shipped agents use the new `max_compactions_without_input` key.
  - PR feedback round 1: moved local prompt/injected-text counter reset from round start to `input_append` (`restart_compaction_count_at_logged_prompt`) so live == replay even when preflight compaction runs on a local injected tool round; normalized CRLF in `compaction_prompts_contain_progress_check` for Windows; skipped broker compaction-limit tests when `nats-server` is absent; kept `TerminationInputs` exhaustive without `#[non_exhaustive]` and `read_env_value` parse semantics consistent with siblings; clarified BashKit `date +%N` behavior.
- **Prompt evaluation (`t1-prompt-eval`):**
  - Run via `pantheon/pytheas` sub-agent (summarizer credentials unavailable in sandbox; n=1 per case): real-progress transcript produced `progressing` with concrete test/file evidence; repeated failing fix produced `stalled` naming a different approach; operator override after stale `looping` advice produced `progressing` following the user's new direction. `looping` elicitation and weak-evidence / no-earlier-summary cases remain unexercised on the real summarizer model.
- **Documentation & verification:**
  - Reconciled `docs/development/runtime.md` (`parse_worker_terminal` marker order), `docs/packages.md`, and `docs/development/releases.md` (`harnx_min_version` guidance).
  - Pre-submit checks on the approved revision: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask quality` (0 added), and `python3 scripts/check_changesets.py` passed. Affected nextest passed 11,420/11,422 (`budget.rs:96` is pre-existing on `main`; `nats_worker::wind_up_tests::a_lease_lost_between_retry_rounds_stops_the_append` flaked once under full load and passed 20/20 alone).
