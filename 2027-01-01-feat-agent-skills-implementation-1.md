# Agent skills: implementation plan

**Summary:** Implementation plan for harnx agent skills, delivered as 15 small pull requests. Implementation authorized on 2027-01-01.

**Issue:** https://github.com/dobesv/harnx/issues/3864

## Overview

Add skills to harnx: folders that package instructions with the tools they need. An agent lists skills in its front matter and has each one from the start (`always`, `template`) or loads it on demand (`lazy`). An agent with an unused lazy skill pays only for the skill's name and description.

The reviewed spec (`agent-skills-support`) is the source of truth for behavior, with one later change by the user: the exception in decision 3 no longer applies. Ignore criterion P3 and every mention of that exception (such as in L2, L6, P6, and S1). This plan refers to spec criteria by ID (C1, L3, etc.).

## Goals and Non-Goals

**Goal:** Every criterion in the spec, delivered as small pull requests that merge one at a time.

**Settled:** Spec decisions 1 to 14 (without the exception in decision 3), plus four confirmed after review:
- Template skills are placed with `{{ skill("name") }}`, and harnx doesn't scan template text.
- A loaded skill's instructions reach the model as a separate message immediately after the tool results.
- Skills have no hooks or middleware.
- Skill patches are package-wide only.

**Not in scope:** `bash_tools` in skills, script tools defined inside a skill folder, discovery of skills in the workspace repository, a user command that loads skills, moving more Pantheon snippets than the two pilots, #3119, and uploading attachments by file path.

**Keep it simple:** No skill registry, cache, watcher, unload tool, lifecycle events, "did you mean" logic, runtime discovery of provider capabilities, or special retention during compaction.

## Confirmed Assumptions

1. The load tool is called `skill` and takes `name`.
2. Script tools can be selected in a skill's `use_tools`, but a skill folder can't define its own.
3. Skill files contain no secrets. Any caller on the same message broker that knows a `cid:` URL can read it, and skill URLs are guessable.
4. A `cid:skill:` URL returns the file's current version (last published by a worker). If two harnx installations share a broker with different skills under the same qualified name, each overwrites the other's files.

## Visuals

- [How a lazy skill loads and unloads](visual-36d747fcc5454f459b767883caac93627208efafedb43a5453417202b28af8fe.html): flow diagram of request order and unload rules.
- [Skill loading in the web chat](visual-8bbf1442391c867bc1da7a8daa40038ec772c8e42d768f3e19c4ffd50c558b01.html): mockup of the tool card for success, already loaded, missing tool, unknown name, and compaction.

## Decisions and Design

- **D1. Skill file and names.** `skills/<name>/SKILL.md` has YAML front matter with required `name` equal to the folder name, plus `description` and `use_tools`. Names use lowercase letters, digits, and single hyphens, up to 64 characters. Other front matter keys (including `allowed-tools`) are accepted and have no effect. Instructions are capped at 256 KiB. Agent `skills:` entries are `{name, load}` with unknown keys rejected. Names resolve with `resolve_package_relative_name`, duplicates detected after resolution. `skill` and `skill()` accept listed or resolved spelling (listed wins). Skill folder itself may be a symlink; D10 skips symlinks inside it.
- **D2. When skills are read.** `Config::resolve_agent_skills(&mut Agent)` reads listed skills into a `#[serde(skip)]` field on `AgentConfig`. `apply_session_agent_treatment` calls it last, after caller patches. `harnx info agent`, `harnx validate`, compaction, and title agents call it explicitly. `retrieve_agent` does not. Rendering an agent with unresolved skills errors.
- **D3. Prompt text.** `always` skills follow the rendered prompt in list order, separated by a blank line. Tool-server instructions follow. `skill()` returns raw text without re-rendering template syntax.
- **D4. Tools a skill grants.** Selectors resolve in the skill's own package. Across packages, match `<pkg>__<selector>` first, then the selector as written. Top-level skills always match as written. One shared helper governs server startup, tool selection, and validation. Unmatched selectors are unavailable (reported on lazy load; warning for `always`/`template`). Skill tools merge during selection and are never copied into `use_tools`. Global `tool_use: false` disables all tools including `skill`.
- **D5. Two tool lists.** *Prompt tools* = agent's own + `always` + `template` skills (visible to templates and tool-server instructions). *Callable tools* = prompt tools + `skill` + currently loaded lazy tools, in that order.
- **D6. The `skill` tool.** Present only if the agent has a lazy skill. Static description listing every lazy skill's name and description. Not matched by wildcards in `use_tools`. Scripts can't call it. Name is reserved. Returns JSON `{status, skill, tools, unavailable_tools}` (plus `instructions` when loaded). Unknown name is a tool error listing valid names.
- **D7. Where instructions are stored.** Saved inside the ordinary JSON output of the `skill` tool (`status: "loaded"`, `instructions: "..."`). No new log field or message type; existing paths save, pause/resume, display, and count it. At the end of `config::input::build_messages`, `expand_skill_loads` strips `instructions` from every `skill` result and inserts a separate user message immediately after the round's results (before queued user messages) starting with `[Runtime note] Skill instructions: <name>`. Instructions are composed once at load (skill text, file URLs, delta tool-server instructions). Duplicate loads emit only the first message; later ones become `already_loaded`.
- **D8. Loaded state.** Derived from request messages: a skill is loaded if a `skill` result in them has `status: "loaded"` and non-empty `instructions` and the agent still lists it as `lazy`. `expand_skill_loads` returns this set; callable tools, "already loaded", resume admission, and compaction all use the same function.
- **D9. Late tools reach.** Optional `late_tools` model metadata (client config overrides). Unset = loaded tools join tool list (cache miss, P2/P6). `native` = lazy tools deferred and revealed on load without changing earlier content (P1). Route support checked in `harnx-client`: Anthropic Messages (`claude`, Claude on `vertexai`) and OpenAI Responses (Codex only if T1 confirms). Third-party compatible clients stay unset. Affected Claude models use Anthropic's `prefix_mismatch_behavior: drop_block`.
- **D10. Files.** `cid:skill:<url-encoded resolved name>/<path>` using a separate `SkillUrl` type. Worker stores one JSON bundle per skill in `harnx_attachments` under `skill/`, replacing on digest change and deleting when empty. Symlinks skipped. Readers only reach published files.
- **D11. Accepted limits.** If a step's combined results exceed broker payload limits (normally 1 MiB), a load can turn into an error after resume (works until resume, then reloads). If T1 shows a route (e.g. Bedrock Converse) rejects both changed tool lists and `drop_block`, loading a skill with tools fails there and docs recommend `always`.

## Prerequisites

- T1 and T15 make paid requests; T1 plus T12/T13 live checks share a 1,000,000 input-token limit (cached included). T15 has its own 1,000,000 limit. **110,975 input tokens used so far** by T1 direct Anthropic probes (889,025 remaining for remaining probes, T12, and T13).
- T12 needs T1 Anthropic results; T13 needs T1 OpenAI results; T15 needs T12 or T13.
- Every PR branches from `main` after the previous merges, adds a changeset if user-visible, and passes `docs/development/verification.md`: `cargo build --workspace --all-targets`, `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask test`, `cargo xtask quality`, `python3 scripts/check_changesets.py`. Web changes also run `tsc -b`, `oxlint`, `vitest run`, and `test:e2e`.

## Tasks

### PR 1: Provider probes (evidence only; no product code)
- [ ] **T1** (`status: blocked`): Test provider behavior with live requests (PR #3873).
  - Files: `scripts/probe_late_tools.py`, `scripts/test_probe_late_tools.py`.
  - Covers: (1) Anthropic deferred tool + `tool_reference` + text + trailing user message (single/parallel), (2) Anthropic/Bedrock changed tool list with replayed thinking (`drop_block` retry on rejection), (3) Bedrock Converse consecutive vs merged user turns, (4) OpenAI Responses (`store: false`) `additional_tools` (single/parallel + Codex), (5) Vertex Claude repeat of Q1.
  - Status note: Direct Anthropic API results collected on 2027-01-02 (see `Decisions and learnings`). Mythos 5.1/5.2 returned HTTP 404 (unavailable). Bedrock, OpenAI, Codex, and Vertex still need host-side runs with credentials. PR #3873 review fixes applied (51 + 36 offline tests passing; `--dry-run` exits 0).

### PR 2: Skill files
- [ ] **T2** (`status: PENDING`): Parse and locate skills (`harnx-core/src/skills.rs`, shared front matter splitter, `harnx-runtime/src/config/skills.rs`, `config_paths.rs`).

### PR 3: `always` skills end to end
- [ ] **T3** (`status: PENDING`): Give agents `always` skills (`agent_config`, `tool_prompt`, `agent_ops_split`, `tool_selection`, `skills`, compaction/title, `activation_agent`, `daemon_background`, docs). Reject `template`/`lazy` for now. Depends on T2.

### PR 4: Inspection and validation
- [ ] **T4** (`status: PENDING`): Extend `harnx info agent` and `harnx validate` (V1, V3 for C6 and unknown tools). Depends on T3.

### PR 5: `template` skills
- [ ] **T5** (`status: PENDING`): Add `{{ skill("name") }}`, accept `load: template`, fix `template_error` dropping `error.detail()`. Depends on T3.

### PR 6: Split the tool list
- [ ] **T6** (`status: PENDING`): Add `Input.prompt_tools`; keep `Input.resolved_tools` as callable list; unify ordering (`prompt_tools` -> build messages -> `callable_tools`). No behavior change. Depends on T3.

### PR 7: Expand skill loads during request building
- [ ] **T7** (`status: PENDING`): Add `loaded_skills` and `expand_skill_loads` (D7/D8), fix `context_tokens::record` estimates (P4), omit instructions from compaction/title transcripts. Depends on T2, T6.

### PR 8: Bedrock Converse turn merging
- [ ] **T8** (`status: PENDING`): Merge consecutive user turns in `crates/harnx-client/src/bedrock.rs` (tool results first). Close without change if T1 shows Converse accepts consecutive turns.

### PR 9: The `skill` tool
- [ ] **T9** (`status: PENDING`): Built-in `skill` tool (`skill_tool.rs`), display templates live and reopened (`accept_tool_result_replacements`, terminal declaration map), orphan-repair replay history, `result_repeat.rs` exemption. Depends on T5, T6, T7.

### PR 10: Enable `load: lazy`
- [ ] **T10** (`status: PENDING`): Accept `lazy`, require description (C7), reserve `skill` for script tools (C10), add confirmed `drop_block` entries (`models.yaml`, `scripts/model_variants.py`), add S1 unload note before `append_recovery_note` in `compact_session_with`. Depends on T1 (Claude Q2), T4, T8, T9.

### PR 11: Supporting files
- [ ] **T11** (`status: PENDING`): `SkillUrl` (`cid:skill:`), `harnx-blob-store/src/skills.rs`, resolver updates in `harnx-attachment-tools` and `harnx-fs-tools`, publish on activation/load, 5 MiB per file / 20 MiB per skill caps, explicit script MIME mapping, V3 missing-reader warning. Depends on T10.

### PR 12: Native late tools for Anthropic Messages
- [ ] **T12** (`status: PENDING`): `late_tools: native`, `deferred_tools`, per-result `late_tools`, `defer_loading: true`, `tool_reference`-only result blocks with confirmation text after all results, `HARNX_ONLY_FIELDS` and alias handling in refresh scripts. Depends on T10, T1 Anthropic results.

### PR 13: Native late tools for OpenAI Responses
- [ ] **T13** (`status: PENDING`): `additional_tools` developer item after function outputs for confirmed OpenAI/Codex routes; compatible third-party endpoints stay unset. Depends on T10, T1 OpenAI results, T12 shared types.

### PR 14: Package patches for skills (low priority)
- [ ] **T14** (`status: PENDING`): `skills:` filters in `packages/<pkg>.patch.yaml` running on load and validated per D1. Depends on T4, T10.

### PR 15: Pilots and measurements
- [ ] **T15** (`status: PENDING`): Convert `ast-grep-rewrite` and `pr-artifacts` Pantheon snippets to lazy skills for Sisyphus (`template` for other agents), add `scripts/compare_skill_usage.py`, measure M1–M3 against `HARNX_LLM_TRACE`. Depends on T10 and T12 or T13.

## Success Criteria Mapping

| Criteria | Task |
| --- | --- |
| C1, C2, C6, C8, C9, R1, R3, L9 | T2, T3 |
| C3, C4, C5 | T5 (C5: `always` T3, lazy T7/T9) |
| C7, C10 | T10 |
| R2 | T14 |
| L1–L8 | T9, enabled in T10 |
| L10 | T9 |
| P4 | T6, T7, T9 |
| P1 | T12, T13 (stable prompt: T6, T9) |
| P2, P5 | T9, enabled in T10; P5 native/unset fallback in T12 |
| P3 | Removed by the user |
| P6 | T10 unset; T12/T13 route checks |
| S1, S2 | T10 |
| S3, S4, S5 | T9 |
| F1–F4 | T11 |
| V1 | T4 |
| V2 | T9 |
| V3 | T4, T5, T10, T11 |
| M1–M3 | T15 |

Note on L3: on Claude with `native`, confirmation text follows all tool results in the turn rather than sitting inside the `tool_reference` result, because Anthropic rejects mixed blocks.

## Decisions and learnings

### Design evolution and user review
- Initial design stored skill instructions as a separate log row before `ToolResults`. Architecture review showed that breaks rewind, text transcripts, and failed rounds, and creates a crash split window.
- Second design used an optional field on tool results. Plan review flagged that every finalizer and display path would need updates. The adopted design stores instructions in the `skill` tool's ordinary JSON output and splits them out only in `expand_skill_loads` during request building.
- On 2027-01-01 the user confirmed all four assumptions (including current-version `cid:skill:` URLs), approved copying skill files into NATS at load, approved paid runs up to 1M input tokens each for T1 and T15, removed `late_tools: fixed` / criterion P3 in favor of `drop_block`, and authorized implementation starting with PR 1.

### Live Anthropic probe results (2027-01-02)
- Run from 03:43Z against the direct Anthropic API using an Anthropic Console key (script at `9c2d71a8d`). One conversation per case unless noted.
- **Input tokens used: 110,975 of the 1,000,000 shared with T12 and T13** (cached included). Pass `--already-used 110975` to subsequent runs.
- **Question 1 (`defer_loading` + `tool_reference`-only result):** Pass (single and parallel) on `claude-fable-5-1`, `claude-fable-5-2`, `claude-opus-5`, `claude-opus-5-5`, `claude-opus-5-6`, `claude-sonnet-5-5`, `claude-sonnet-5-6`, and `claude-haiku-5-5`. Each model called exactly the loaded tools and read back every cached token written by the first request. No thinking mismatch reported (Opus 5, Opus 5.5, and Sonnet 5.5 return no mismatch field).
  - Note: Haiku 5.5 single passed 3 of 4 times; once the tool loaded and cache held, but Haiku ended the turn because the skill's instruction to act "isn't something you asked for." Keep this wording risk in mind for T12, T13, and pilots.
- **Question 2 (tool list changed with signed thinking replayed):**
  - **Need `drop_block` added:** `claude-opus-5-5`, `claude-sonnet-5-5`. Shipped settings return HTTP 400 `Invalid signature in thinking block. The block is bound to a different conversation`. Adding `drop_block` with the beta header succeeds and lists dropped thinking.
  - **Shipped `drop_block` works (drop confirmed):** `claude-fable-5-1`, `claude-fable-5-2`, `claude-opus-5-6`, `claude-sonnet-5-6`, `claude-haiku-5-5`.
  - No tested model merely accepted the changed list without `drop_block`.
  - Follow-up read 0 cached tokens in every case (changing the tool list loses the cache, as expected).
- **Untested:** `claude-mythos-5-1` and `claude-mythos-5-2` (HTTP 404, unavailable on this account). Bedrock (Q2, Q3), OpenAI and Codex (Q4), and Vertex (Q5) still need credentials on the host.

### PR #3873 review fixes and earlier probe work
- `scripts/probe_late_tools.py` follow-ups now mark calls to a late tool not loaded by the first reply as inconclusive; parallel first replies require both skill loads and `lookup_ticket`; models without thinking settings are omitted from Q2; Anthropic key order is `CLAUDE_API_KEY`, `ANTHROPIC_API_KEY`, `claude.yaml`; dry-run estimate notes it excludes HTTP retries.
- Empty optional `session` and `organization` credentials are treated as unset (`None`), omitting `x-amz-security-token` and `openai-organization` headers.
- Verification on approved head: `python3 scripts/test_probe_late_tools.py` (51 pass), `python3 scripts/test_probe_reasoning_summaries.py` (36 pass), `python3 scripts/check_changesets.py` OK, `--dry-run` (exit 0; 58 cases, max 552,273 of 600,000).
- Earlier sandbox note: no OpenAI/Codex/Vertex/Bedrock credentials available in the sandbox. PR #3873 tracks PR 1; next branch is `feat/agent-skills-implementation-2` from `main` after merge.

### Provider documentation findings (remaining routes not tested live)
- **Anthropic Messages:** `defer_loading: true` + `tool_reference` (`tool_name`) works on Claude 4.5+, Bedrock InvokeModel, and Vertex (not Bedrock Converse) with no beta header. `tool_reference` cannot share a `tool_result` with text/images/documents (400). At least one non-deferred tool is required.
- **OpenAI Responses:** `additional_tools` (`role: "developer"`) in `input` works on `gpt-5.4`+ and must be replayed unchanged. Changing `tools` misses cache / may drop reasoning items without error. Some compatible endpoints reject `additional_tools`.
- **Bedrock Converse:** Requires alternating roles; `[toolResult, ..., text]` in one user turn is documented to work.
- **Gemini / Chat Completions:** No native late tool addition on `generateContent` or Chat Completions.

### Repository findings across Areas A, B, and C
- **Config, packages, and prompts:**
  - `Config::apply_session_agent_treatment` is the single activation funnel (worker, resume, inline, sub-agents). `retrieve_agent` also loads unrelated agents and must not resolve skills.
  - `resolve_package_relative_name` handles bare, `/root`, and `pkg/name` refs. `PackagePatch` handles `agents`, `clients`, and `tool_servers`; `harnx-pkg` already copies all package files.
  - `system_vars::template_error` currently drops `error.detail()` when a range matches text (must fix for C4).
  - `safe_join_path` is lexical only and does not block symlinks; skill file publishing must canonicalize or skip symlinks.
  - Cross-package tools use `<pkg>__<server>_<tool>` for foreign packages vs `<server>_<tool>` locally; `daemon_background::configured_worker_services` must include lazy skills' `use_tools` so servers start.
  - `harnx validate` checks unknown keys via `serde_ignored` and tool refs via `config_check/tool_refs.rs`; `harnx info agent` uses `render_agent_dump`.
  - `docs/agents/patches.md` role-tailoring example needs updating to cover `use_tools`, `bash_tools`, and `skills` (R3).
  - Existing GitHub context: #3114 superseded by decision 1/4; #3119 out of scope; #3116 motivates the `ast-grep-rewrite` pilot. Open PR #3392 touches compaction/`session.rs` and should be checked before T6/T7/T10.
- **Turn loop, persistence, compaction, and tokens:**
  - Real agent loop is `crates/harnx-runtime/src/agent_loop.rs`. `Input.resolved_tools` currently conflates prompt, declared, and admitted tools.
  - `SessionLogEntry` new variants are breaking; keeping skill instructions inside `skill`'s `ToolOutput.output` avoids schema changes and keeps live/replay ordering identical (`ordering.rs` buffers mid-tool user messages behind `ToolCalls`).
  - `ToolRepeatGuard` resets call repeats on compaction; `ResultRepeatGuard` tracks results >= 8 KiB and needs an exemption for `skill`.
  - Compaction keeps or drops whole rounds (`KeepPlan`); `compact_session_with` is the single path for auto and manual compaction. `context_tokens::record` must account for loaded instructions and newly callable tool definitions.
  - `InteractionCheckpoint` `ResultSnapshot` is `#[serde(deny_unknown_fields)]` and omits runtime-only sideband fields.
- **Providers, attachments, and UI:**
  - All 10 LLM clients emit consecutive user messages after tool results without merging.
  - `scripts/update_models.py` `HARNX_ONLY_FIELDS` must include `late_tools`.
  - `harnx-attachment-tools`, `harnx-fs-tools` (NATS mode), and `harnx-k8s-sandbox-tools` gateway all resolve through `harnx_blob_store::resolve*`. Sandbox pods lack NATS access, confirming why skill files are published to NATS (`harnx_attachments` under `skill/`).
  - Separate `SkillUrl` avoids modifying `CidUrl` consumers in plans, review, and `/v1/cid/` (which fails closed).
  - `attachment_read` trusts stored MIME type; `.sh` must be stored as `text/x-shellscript` (not `application/x-sh`). `fs_write_attachment` uses plain `std::fs::write` (no `+x`).
  - `web/src/markdownUrl.ts` strips unknown `cid:` schemes cleanly. Existing `ToolCallCard`, `RuntimeNoteBlock`, and `CompactionMarker` components provide UI tokens and a11y patterns.
  - Pilot sizes: `ast-grep-rewrite.md` (51 lines, 2,524 chars, 8 agents), `pr-artifacts.md` (11 lines, 857 chars, 3 agents). `HARNX_LLM_TRACE` supports T15 measurement.
- **Repo conventions:** Tokio async, `anyhow::Result`, preserve MIT/Apache-2.0 headers, `Value::sort_all_objects()` before hashing JSON, changesets for user-visible changes, Conventional Commits (plan delivery follows Clio plain style), `cargo xtask test` / `cargo nextest run --workspace -E '...'` (never `cargo test`).
