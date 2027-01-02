# Agent skills: implementation plan

**Summary:** Implementation plan for harnx agent skills, as 15 small pull requests. Implementation authorized on 2027-01-01.

**Status: the user authorized implementation on 2027-01-01.**

## Summary

Add skills to harnx: folders that package instructions with the tools they need. An agent lists skills in its front matter and has each one from the start (`always`, `template`) or loads it on demand (`lazy`). An agent with an unused lazy skill pays only for the skill's name and description.

The reviewed spec (`agent-skills-support`) is the source of truth for behavior, with one later change by the user: the exception in decision 3 no longer applies. Ignore criterion P3 and every mention of that exception, such as those in L2, L6, P6 and S1. This plan refers to its criteria by ID (C1, L3 and so on). Read the spec before starting any task.

## Issue

https://github.com/dobesv/harnx/issues/3864

## Context

### Goals and Non-Goals

**Goal:** every criterion in the spec, delivered as small pull requests that merge one at a time. "Success Criteria" maps each criterion to a task.

**Settled, don't reopen:** spec decisions 1 to 14 (without the exception in decision 3), and the four confirmed after review:

- Template skills are placed with `{{ skill("name") }}`, and harnx doesn't scan the template text.
- A loaded skill's instructions reach the model as a separate message immediately after the tool results.
- Skills have no hooks or middleware.
- Skill patches are package-wide only.

If the code makes one of these impractical, stop and ask the user.

**Not in scope:** `bash_tools` in skills, script tools defined inside a skill folder, discovery of skills in the workspace repository, a user command that loads skills, moving more Pantheon snippets than the two pilots, #3119, and uploading attachments by file path.

**Keep it simple.** The user repeatedly rejected complexity for rare cases. Don't add a skill registry, cache, watcher, unload tool, lifecycle events, "did you mean" logic, runtime discovery of provider capabilities, or special retention during compaction.

### Confirmed assumptions

The user confirmed all four in the plan review on 2027-01-01.

1. The load tool is called `skill` and takes `name`.
2. Script tools can be selected in a skill's `use_tools`, but a skill folder can't define its own.
3. Skill files contain no secrets. Any caller on the same message broker that knows a `cid:` URL can read it, and skill URLs are guessable.
4. A `cid:skill:` URL returns the file's current version, which may be newer than the loaded instructions. "Current" means the version that a worker last published. If two harnx installations share a broker and have different skills with the same qualified name, each overwrites the other's files. The user accepts this and doesn't want extra work to prevent it.

### Repository Knowledge

Verified at `b82768128` (branch `dobesv/skills-support`). `origin/main` was two commits ahead, in areas that don't affect this plan. Details are summarized under "Decisions and learnings". Where an earlier note recommends another design, this plan takes precedence.

- **Agent activation.** `Config::apply_session_agent_treatment` (`crates/harnx-runtime/src/config/agent_ops_split.rs`) applies session overrides and caller patches. Worker, resume, inline and sub-agent sessions all pass through it. `retrieve_agent` also loads *other* agents, so resolving skills there would let an unrelated broken skill cause a failure.
- **Prompt.** `render_template` (`crates/harnx-core/src/system_vars.rs`) runs in strict mode and has no custom functions. `template_error` drops the reason text of an error. The prompt renders at session start without tools, then on every request with `Input.resolved_tools`. Tool-server instructions come from `tool_prompt::instructions`.
- **Tools.** `Config::select_tools` (`config/tool_selection.rs`) chooses an agent's tools. `prepare_completion_data` (`config/input.rs`) calls it for each model attempt, including fallback, and stores the result in `Input.resolved_tools`. That one list currently serves as the prompt's tools, the declared tools and the tools the model may call (`model_tool_selection` in `crates/harnx-runtime/src/tool.rs`, enforced by `prepare_tool_call` in `crates/harnx-engine/src/tool.rs`).
- **Tool names across packages.** The model sees `<server>_<tool>` for its own package and top-level servers, and `<pkg>__<server>_<tool>` for another package's servers (`server_identity.rs`).
- **Tool results.** A round's calls and results are one in-memory message and are saved as `SessionLogEntry::ToolResults`. A result's `output` can be any JSON value. A new log variant would break older readers.
- **Confirmation pauses** keep the public fields of completed results, including `output`, and don't run those calls again.
- **Compaction** keeps or drops a round as a whole and never shortens a kept message. All compaction goes through `Config::compact_session_with`.
- **`cid:` readers.** Remote sandboxes can't see the worker's disk or NATS. The attachment, file and sandbox gateway tools read blobs through `harnx_blob_store::resolve*`.
- **Packages** already install every file in a package, so `skills/` needs no installer change.
- **Parallel work.** Open PR #3392 changes compaction and `session.rs`. Check its state before T6, T7 and T10.
- **Earlier proposal.** #3114 said that activation grants no new permissions. Spec decision 1 replaces that.

Provider behavior, from documentation checked on 2026-12-31 (Anthropic later probed live; see Decisions and learnings):

| API | Finding | Effect |
| --- | --- | --- |
| Anthropic Messages | `tool_reference` blocks can't share a tool result with text. Consecutive user messages are merged. | T12 sends the confirmation text after the tool results |
| Anthropic Messages | Some newer Claude models return 400 when the tool list changes and old thinking is replayed. Several shipped harnx configurations avoid this with `drop_block`. | T1 finds the models that still need `drop_block` |
| Bedrock Converse | Rejects consecutive user turns. Has no late tool addition. | T8 merges them |
| OpenAI Responses | An `additional_tools` item adds tools after a function result. | T13 |
| Gemini `generateContent`, Chat Completions | No late tool addition. A changed tool list only misses the cache. | Default behavior |

### Decisions and Design

The user made the decisions in the spec. Everything in this section is an agent choice.

**Visuals**

- [How a lazy skill loads and unloads](visual-36d747fcc5454f459b767883caac93627208efafedb43a5453417202b28af8fe.html): a flow diagram. Check the order of the next request and the unload rule.
- [Skill loading in the web chat](visual-8bbf1442391c867bc1da7a8daa40038ec772c8e42d768f3e19c4ffd50c558b01.html): a mockup of the tool card for success, already loaded, missing tool, unknown name and compaction. Its styles come from `web/src/index.css`, `web/src/chat.css` and `ToolCallCard.tsx`. Spacing and wording are illustrative.

**D1. Skill file and names.** `skills/<name>/SKILL.md` has YAML front matter with a required `name` that equals the folder name, plus `description` and `use_tools`. Names use lowercase letters, digits and single hyphens, up to 64 characters. Other front matter keys, including `allowed-tools`, are accepted and have no effect. The instructions are limited to 256 KiB, so that a load fits in one broker message.

An agent's `skills:` entry is `{name, load}`, and unknown keys are errors. Names resolve with `resolve_package_relative_name`, and duplicates are detected after resolution. The `skill` tool and `skill()` accept the name as the agent lists it, or the resolved name. If one text matches both ways, the listed spelling wins. A skill folder may itself be a symbolic link, as config folders can be today, but D10 skips links inside it.

**D2. When skills are read.** `Config::resolve_agent_skills(&mut Agent)` reads the listed skills into a `#[serde(skip)]` field on `AgentConfig`. `apply_session_agent_treatment` calls it last, after caller patches, so a skill that a patch removes is never read. `harnx info agent`, `harnx validate` and the agents that compact sessions or write titles call it explicitly. `retrieve_agent` doesn't. Rendering an agent that lists skills but hasn't resolved them is an error, so a missed path fails visibly.

**D3. Prompt text.** `always` skills follow the rendered prompt, in list order and separated by a blank line. Tool-server instructions come after them. `skill()` returns the text as a value, so template syntax in it stays unchanged.

**D4. Tools a skill grants.** Selectors resolve in the skill's own package. If that differs from the agent's package, each selector first matches the skill package's own servers (`<pkg>__<selector>`). If nothing matches, it is tried as written, with the names the agent sees. A top-level skill's selectors are always used as written. Before tool servers have started, both spellings count when choosing which servers to start. One function defines this rule for server startup, tool selection and validation. A selector that matches nothing is unavailable: a lazy load reports it, and `always` and `template` skills log a warning. Skill tools are merged during selection and never copied into `use_tools`. That gives R3 and decision 14. The global `tool_use: false` setting still disables all tools, including `skill`.

**D5. Two tool lists.** *Prompt tools* are the agent's own plus those of `always` and `template` skills, and only they are visible to templates and tool-server instructions. *Callable tools* are the prompt tools, `skill` and the lazy tools available now, in that order. Loaded skills add tools in the agent's list order, and each tool appears once. The declared list equals the callable list, except for the deferred definitions in D9.

**D6. The `skill` tool.** An agent has it only if it has a lazy skill. Its description lists every lazy skill's name and description and never changes when one loads, so nothing about the catalog goes into the prompt. A wildcard in `use_tools` doesn't select it. Scripts can't call it. The name is reserved.

The result is JSON with `status` (`loaded` or `already_loaded`), `skill`, `tools` and `unavailable_tools`. D7 describes how instructions are included. An unknown name is a tool error that lists the valid names.

**D7. Where instructions are stored.** The saved output of a successful load is ordinary JSON that includes the instructions:

```json
{"status": "loaded", "skill": "my-pkg/release", "tools": ["..."], "unavailable_tools": [], "instructions": "..."}
```

The existing code saves it, carries it through confirmation pauses, resumes it, displays it and counts its tokens. No log field or message type is added, and a crash can't separate the result from the instructions (S3).

The model never sees that form. At the end of `config::input::build_messages`, a function `expand_skill_loads` works on the request's copy of the messages:

- It removes `instructions` from every `skill` result, whether or not the skill is still configured. That leaves the confirmation and the tool names.
- For each loaded skill (D8), it inserts a separate user message immediately after the round's results. Queued user messages come later, both live and after a resume (L3). The message begins `[Runtime note] Skill instructions: <name>`, says that the user didn't write it, and then contains the saved `instructions` unchanged.

The tool composes `instructions` once, when the skill loads: the skill's text, then its file URLs, then the instructions of tool servers that no prompt tool uses. Later requests therefore repeat exactly the same text, which P1 needs.
- If the messages contain several loads of one skill, only the first gets a message. The others become `already_loaded`. This covers two calls in one step.

Three alternatives were rejected. A separate log row can be split from its result by a crash or a queued message, and it breaks rewind. An extra field on the result would have to be filled in by every path that finalizes a round, and shown by every interface. A separate record of loaded skills would have to be kept in step with compaction, edits and resume.

**D8. Loaded state** comes from the messages of the request: a skill is loaded if a `skill` result among them has status `loaded` and non-empty `instructions`, and the agent still lists the skill as `lazy`. If a size limit or middleware replaced the output, the skill isn't loaded and can be loaded again.

`expand_skill_loads` returns this set, and the callable tools are chosen from it afterwards. A load that was trimmed from a request therefore grants no tools. The "already loaded" check, admission after a resume and compaction apply the same function to the messages they use. Compaction, clear, rewind and configuration changes need no extra bookkeeping.

**D9. How late tools reach a model.** Model metadata gets an optional `late_tools` value, which client configuration can override:

| Value | Behavior | Criteria |
| --- | --- | --- |
| unset | Loaded skills' tools join the tool list, at the cost of a cache miss | P2, P6 |
| `native` | Lazy tools are deferred, and a load makes them visible without changing earlier content | P1 |

There is no third mode. The user removed the exception in spec decision 3, and with it criterion P3, on 2027-01-01. Some newer Claude models reject a request whose tool list changed while earlier thinking is replayed. For those, the model catalog sets Anthropic's `prefix_mismatch_behavior: drop_block`, as several entries already do. The model then loses that earlier thinking instead of failing.

An explicit value in client configuration takes precedence over the model catalog. `native` also needs support from the route, which one function in `harnx-client` decides: Anthropic Messages (`claude`, and Claude models on `vertexai`) and OpenAI's own Responses endpoint. Codex counts only if T1 confirms it. OpenAI-compatible clients that inherit catalog entries never count. Without support, `native` behaves as unset. The value is read for each model attempt, so fallback works (P5).

**D10. Files.** `cid:skill:<url-encoded resolved name>/<path>`, for example `cid:skill:my-pkg%2Frelease/scripts/changelog.py`. This is a separate `SkillUrl` type, because every `CidUrl` belongs to a session. The worker stores one JSON bundle per skill in the existing `harnx_attachments` bucket under `skill/`, and replaces it when its digest changes. If a skill no longer has files, its bundle is deleted. Symbolic links are skipped. Readers can reach only what was published, so a URL can't escape the folder. The files are copied because the tool servers that read them may run on another host without the skill folder. The user confirmed this approach.

**D11. Known limits, accepted for simplicity.**

- If the results of one step are too large together for the broker (normally 1 MiB), the log can store an error in place of a load that the running session already has. The skill then works until the session resumes, and is unloaded afterwards. The agent can load it again.
- If T1 shows that a route, such as Bedrock Converse, rejects both a changed tool list and `drop_block`, loading a skill with tools fails on the affected models there. The documentation then says to use `always` for such skills on those models.

**Left to the implementer:** module layout, helper names, exact message wording beyond the prefixes above, and test placement, following nearby code.

## Prerequisites

- T1 and T15 make paid model requests and need credentials for Anthropic, OpenAI and Bedrock. T1, together with the short live checks in T12 and T13 that repeat its sequences, must stay below 1 million input tokens in total, counting cached ones. T15 has the same limit for itself.
- T12 needs the T1 results for Anthropic, and T13 needs those for OpenAI.

Every pull request starts from the default branch after the previous one merges. Each adds a changeset if users can see the change, and must pass the pipeline in `docs/development/verification.md`:

```sh
cargo build --workspace --all-targets
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo xtask test
cargo xtask quality
python3 scripts/check_changesets.py
```

## Tasks

### Task statuses

| Task | Title | Status |
| --- | --- | --- |
| T1 (PR 1) | Test provider behavior with live requests | `blocked` |
| T2 (PR 2) | Parse and locate skills | `IN_PROGRESS` |
| T3 (PR 3) | Give agents skills from the start | `PENDING` |
| T4 (PR 4) | Extend harnx info agent and harnx validate | `PENDING` |
| T5 (PR 5) | Add skill() template function | `PENDING` |
| T6 (PR 6) | Split the tool list | `PENDING` |
| T7 (PR 7) | Expand skill loads when a request is built | `PENDING` |
| T8 (PR 8) | Merge consecutive user turns in Bedrock Converse | `PENDING` |
| T9 (PR 9) | Load a skill during a session | `PENDING` |
| T10 (PR 10) | Accept load: lazy | `PENDING` |
| T11 (PR 11) | Publish and read cid:skill: files | `PENDING` |
| T12 (PR 12) | Native late tools for Anthropic Messages | `PENDING` |
| T13 (PR 13) | Native late tools for OpenAI Responses | `PENDING` |
| T14 (PR 14) | Patch a skill for the whole package | `PENDING` |
| T15 (PR 15) | Convert two Pantheon snippets and compare | `PENDING` |

### PR 1: Provider probes (evidence only; no product code)
- T1 (`blocked`): Test provider behavior with live requests (`scripts/probe_late_tools.py`, `scripts/test_probe_late_tools.py`). Anthropic complete; Bedrock, OpenAI, Codex and Vertex pending credentials.

### PR 2: Skill files (format and loader; nothing calls them yet)
- T2 (`IN_PROGRESS`): Parse and locate skills (`harnx-core/src/skills.rs`, `agent_config.rs`, `config_paths.rs`, `harnx-runtime/src/config/skills.rs`). Produces `Skill { name, package, description, use_tools, text }`, `SkillEntry { name, load }`, `load_skill(resolved_name) -> Result<Skill>`.

### PR 3: `always` skills end to end
- T3 (`PENDING`, depends on T2): Give agents skills from the start (`skills:` on `AgentFrontMatter`/`AgentConfig`, `resolve_agent_skills`, tool merging, server startup, docs).

### PR 4: Inspection and validation
- T4 (`PENDING`, depends on T3): Extend `harnx info agent` and `harnx validate` (V1, V3 for C6 and unknown tools).

### PR 5: `template` skills and clear template errors
- T5 (`PENDING`, depends on T3): Add `{{ skill("name") }}`, accept `load: template`, include `error.detail()` in `template_error`.

### PR 6: Split the tool list (no behavior change)
- T6 (`PENDING`, depends on T3): Separate `Input.prompt_tools` from callable `Input.resolved_tools`.

### PR 7: Expand skill loads on request building
- T7 (`PENDING`, depends on T2, T6): Add `loaded_skills` and `expand_skill_loads`, call at end of `build_messages`, fix `context_tokens::record`, keep instructions out of compaction/title transcripts.

### PR 8: Bedrock Converse consecutive user turns
- T8 (`PENDING`): Merge adjacent user turns in `crates/harnx-client/src/bedrock.rs`.

### PR 9: The `skill` tool
- T9 (`PENDING`, depends on T5, T6, T7): Built-in `skill` tool modeled on `session_compact_tool.rs`, wire templates/display, exempt from repeat pointer.

### PR 10: Turn on lazy loading
- T10 (`PENDING`, depends on T1 Claude results, T4, T8, T9): Accept `load: lazy`, reserve `skill`, add `drop_block` where T1 identified, add unload note in `compact_session_with` before `append_recovery_note`.

### PR 11: Supporting files
- T11 (`PENDING`, depends on T10): Publish and read `cid:skill:` files via `SkillUrl` and JSON bundle in `harnx_attachments`.

### PR 12: Native late tools for Anthropic Messages
- T12 (`PENDING`, depends on T10, T1 Anthropic results): `late_tools: native`, `deferred_tools`, `defer_loading: true`, `tool_reference`-only result, refresh preservation in `scripts/update_models.py` and `scripts/model_variants.py`.

### PR 13: Native late tools for OpenAI Responses
- T13 (`PENDING`, depends on T10, T1 OpenAI results, T12 shared types): `additional_tools` developer item in `openai_responses.rs`.

### PR 14: Package patches for skills
- T14 (`PENDING`, depends on T4, T10): `skills:` filters in `packages/<pkg>.patch.yaml`.

### PR 15: Pilots and measurements
- T15 (`PENDING`, depends on T10, T12 or T13): Convert `ast-grep-rewrite` and `pr-artifacts` Pantheon snippets and measure with `scripts/compare_skill_usage.py`.

## Success Criteria

| Criteria | Task |
| --- | --- |
| C1, C2, C6, C8, C9, R1, R3, L9 | T2, T3 |
| C3, C4, C5 | T5 (C5 for `always`: T3; for lazy: T7, T9) |
| C7, C10 | T10 |
| R2 | T14 |
| L1 to L8 | T9, enabled in T10 |
| L10 | T9 |
| P4 | T6, T7, T9 |
| P1 | T12, T13 (stable prompt: T6, T9) |
| P2, P5 | T9, enabled in T10; P5 between `native` and unset in T12 |
| P3 | Removed by the user |
| P6 | T10 for unset models; T12 and T13 for route checks |
| S1, S2 | T10 |
| S3, S4, S5 | T9 |
| F1 to F4 | T11 |
| V1 | T4 |
| V2 | T9 |
| V3 | T4, T5, T10, T11 |
| M1 to M3 | T15 |

**One wire detail differs from the wording of L3.** On Claude with `native`, the confirmation and tool names are sent as text directly after the tool results, not inside the result, because Anthropic rejects a mix. The saved result and the interface are the same for every provider.

## Decisions and learnings

### Decision record and architecture review
- User confirmed all four assumptions on 2027-01-01, approved paid requests up to 1M input tokens each for T1 and T15, dropped `late_tools: fixed` / criterion P3 in favor of `drop_block`, and approved copying skill files into NATS at load.
- Earlier design stored instructions as a separate log row, then as an optional field on the tool result. Final design stores instructions in the ordinary JSON output of `skill` and extracts them during `build_messages`, avoiding log schema changes, split-row crashes, and per-interface field plumbing.

### PR 1 delivery and live provider probes
- PR 1 (#3873) merged 2027-01-02 as `2a9c18a54`. `scripts/probe_late_tools.py` is on `main`.
- Direct Anthropic API probes (2027-01-02) used **110,975 of the 1,000,000** shared input tokens (pass `--already-used 110975` to later T1/T12/T13 runs).
  - Deferred `defer_loading` + `tool_reference`-only result passed single and parallel on 8 models: `claude-fable-5-1`, `fable-5-2`, `opus-5`, `opus-5-5`, `opus-5-6`, `sonnet-5-5`, `sonnet-5-6`, `haiku-5-5`. Full cache reads confirmed. Haiku 5.5 ended early once (distrusted skill instruction wording).
  - Changed tool list with signed thinking replayed: `claude-opus-5-5` and `claude-sonnet-5-5` returned HTTP 400 with shipped settings and **need `drop_block` added**. Shipped `drop_block` works on `fable-5-1`, `fable-5-2`, `opus-5-6`, `sonnet-5-6`, `haiku-5-5`.
  - `claude-mythos-5-1` and `claude-mythos-5-2` returned HTTP 404 (not available on the test account).
  - Bedrock, OpenAI, Codex and Vertex remain untested (no credentials in the agent sandbox).

### Provider docs checked 2026-12-31
- Anthropic Messages: `defer_loading: true` and `tool_reference` require >= 1 non-deferred tool, forbid `cache_control` on deferred tools, and forbid mixing `tool_reference` with text in a tool result.
- OpenAI Responses: `additional_tools` (`role: developer`) supports `gpt-5.4+`, must be replayed unchanged.
- Bedrock Converse: requires alternating roles (`[toolResult, ..., text]` in one user turn).
- Gemini `generateContent` and Chat Completions have no late tool addition.

### Area A: config, prompts, tools, validation, docs
- `resolve_package_relative_name` handles skill references; `safe_join_path` is lexical only (symlink checks needed for F4).
- `system_vars::template_error` drops `error.detail()` when `error.range()` matches text — must fix for C4.
- `tool_prompt::instructions` must run on prompt tools only so lazy server instructions don't enter the system prompt.
- Cross-package tool names use `ServerIdentity::agent_visible_name`; `configured_worker_services` must include lazy skills' selectors so servers start.
- `tool_use: false` disables all tools including `skill`. `.set use_tools ''` clears only the agent's own selectors and keeps skill tools intact.
- `docs/agents/patches.md` role-based tailoring example and caveats need updating to include `skills` alongside `use_tools` and `bash_tools` (R3).
- `split_markdown` in `crates/harnx-core/src/agent_config.rs` is shared between agents and skills; missing/empty front matter is an error for skills.
- `packages/pantheon/agent_tests/sisyphus.yaml` asserts the 3 PR artifact tools and text eagerly and will need updating in T15.

### Area B: turn path, replay, compaction, tokens
- `Input.resolved_tools` currently conflates prompt, declared, and admitted tools (split in T6).
- `Ordering` in `config/session/replay/ordering.rs` buffers mid-round user messages and flushes them after `ToolResults`; storing instructions inside `skill`'s result JSON avoids interleaving and crash windows.
- `ResultSnapshot` uses `#[serde(deny_unknown_fields)]` and omits non-public `ToolResult` fields.
- `SessionCompactProvider` is the model for `skill`. `ToolRepeatGuard` resets call-repeat counts on compaction.
- `context_tokens::record` must count newly loaded instructions once plus definitions of tools that became callable (P4).
- Compaction transcript regex `ELEMENT_TAG` escapes known tags; reserved runtime-note IDs are excluded from executable prompts (`is_turn_prompt`). TUI caps unknown runtime-note display lines at 80 chars; web caps labels at 120 chars.
- Resume/handoff/fallback derive state from `session.messages`, handling S3, S4, S5, and P5 without extra tracking.

### Area C: storage, providers, UI, pilots
- Separate `SkillUrl` has a smaller blast radius than adding `CidUrl::Skill` and fails closed with 400 on `/v1/cid/` without touching `harnx-serve`, `harnx-review`, or `harnx-plans-tools`.
- `harnx_attachments` has no archive crates in workspace deps; JSON bundle per skill avoids new dependencies. Publish time must map script extensions (e.g. `.sh` -> `text/x-shellscript`) because `attachment_read` rejects `application/x-sh`. `fs_write_attachment` does not set `+x`.
- `HARNX_ONLY_FIELDS` in `scripts/update_models.py` must include `late_tools` so weekly refreshes preserve it.
- All 10 LLM client adapters were verified; none merge adjacent user turns or emit `defer_loading` today.
- Web chat `ToolCallCard` / `RuntimeNoteBlock` / `CompactionMarker` tokens and a11y patterns were documented for the mockup. `markdownUrlTransform` strips unknown `cid:` schemes safely.
- Pilot sizes: `ast-grep-rewrite.md` is 51 lines (~631 tokens, 8 agents); `pr-artifacts.md` is 11 lines (~214 tokens, 3 agents).

### Repository conventions
- Rust workspace, Tokio async I/O, NATS, `anyhow::Result`, preserve MIT OR Apache-2.0 headers.
- Call `Value::sort_all_objects()` before hashing JSON for semantic comparison.
- Add changesets for user-visible changes; Conventional Commits. Use `cargo xtask test` and `cargo nextest run` (never `cargo test`).

### T2 learnings and T3 follow-ups
- API: `harnx_core::skills::{Skill, SkillEntry, SkillLoad, split_skill_name, Skill::from_markdown, MAX_SKILL_TEXT_BYTES}`; loader `harnx_runtime::config::skills::load_skill`. `Skill.name` is the bare folder name; `package` is separate. Format `load_skill` errors with `{:#}` to show the cause.
- `SkillEntry` rejects unknown keys. T3 still must reject `template` and `lazy` as not yet supported.
- `SKILL.md` uses the shared `split_markdown` helper, so `---` inside a front matter value ends the front matter early and the remainder silently becomes instructions. T3 docs must warn against this.
- T3 must remove T2's dead-code annotations once callers exist: `#[allow(dead_code)]` on `SkillEntry` and `SkillLoad` in `crates/harnx-core/src/skills.rs`, and `// qual:api` on `load_skill` in `crates/harnx-runtime/src/config/skills.rs`.
- Agent sandbox note: `PROTOC=/usr/bin/protoc` is needed when running cargo because the cargo registry is mounted `noexec`.
