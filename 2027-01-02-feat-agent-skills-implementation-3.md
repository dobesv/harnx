# Agent skills: implementation plan

**Summary:** Implementation plan for harnx agent skills, as 15 small pull requests. Implementation authorized on 2027-01-01.

**Issue:** https://github.com/dobesv/harnx/issues/3864

**Status:** T1 (PR 1, #3873) merged with Anthropic results; Bedrock, OpenAI, Codex, and Vertex probes remain open. T2 (PR 2, #3876) merged. T3 (PR 3) ready for delivery.

Add skills to harnx: folders that package instructions with the tools they need. An agent lists skills in its front matter and has each one from the start (`always`, `template`) or loads it on demand (`lazy`). An agent with an unused lazy skill pays only for the skill's name and description.

The reviewed agent-skills specification is the source of truth for behavior, with one later user change: the exception in decision 3 no longer applies. Criterion P3 and every mention of that exception (such as those in L2, L6, P6, and S1) are removed.

## Context

### Goals and Non-Goals

**Goal:** every criterion in the spec, delivered as small pull requests that merge one at a time.

**Settled, don't reopen:** spec decisions 1 to 14 (without the exception in decision 3), and the four confirmed after review:

- Template skills are placed with `{{ skill("name") }}`, and harnx doesn't scan the template text.
- A loaded skill's instructions reach the model as a separate message immediately after the tool results.
- Skills have no hooks or middleware.
- Skill patches are package-wide only.

**Not in scope:** `bash_tools` in skills, script tools defined inside a skill folder, discovery of skills in the workspace repository, a user command that loads skills, moving more Pantheon snippets than the two pilots, #3119, and uploading attachments by file path.

**Keep it simple:** no skill registry, cache, watcher, unload tool, lifecycle events, "did you mean" logic, runtime discovery of provider capabilities, or special retention during compaction.

### Confirmed assumptions

1. The load tool is called `skill` and takes `name`.
2. Script tools can be selected in a skill's `use_tools`, but a skill folder can't define its own.
3. Skill files contain no secrets. Any caller on the same message broker that knows a `cid:` URL can read it, and skill URLs are guessable.
4. A `cid:skill:` URL returns the file's current version, which may be newer than the loaded instructions ("current" means last published by a worker). Two installations sharing a broker with colliding qualified names overwrite each other's files.

### Visuals

- [How a lazy skill loads and unloads](visual-36d747fcc5454f459b767883caac93627208efafedb43a5453417202b28af8fe.html): flow diagram showing request order and the unload rule.
- [Skill loading in the web chat](visual-8bbf1442391c867bc1da7a8daa40038ec772c8e42d768f3e19c4ffd50c558b01.html): mockup of the tool card for success, already loaded, missing tool, unknown name, and compaction.

### Decisions and Design

**D1. Skill file and names.** `skills/<name>/SKILL.md` has YAML front matter with a required `name` matching the folder name, plus `description` and `use_tools`. Names use lowercase letters, digits, and single hyphens, up to 64 characters. Other front matter keys (including `allowed-tools`) are accepted and have no effect. Instructions are capped at 256 KiB so a load fits in one broker message.

An agent's `skills:` entry is `{name, load}`; unknown keys are errors. Names resolve with `resolve_package_relative_name`; duplicates are detected after resolution. The `skill` tool and `skill()` accept the listed or resolved name, with listed spelling winning on ambiguity. A skill folder may itself be a symlink, though D10 skips links inside it.

**D2. When skills are read.** `Config::resolve_agent_skills(&mut Agent)` reads listed skills into a `#[serde(skip)]` field on `AgentConfig`. `apply_session_agent_treatment` calls it last, after caller patches, so a removed skill is never read. `harnx info agent`, `harnx validate`, compaction/title agents, and `build_local_input` call it explicitly. `retrieve_agent` doesn't. Rendering an agent that lists skills without resolving them fails visibly.

**D3. Prompt text.** `always` skills follow the rendered prompt in list order, separated by a blank line. Tool-server instructions come after them. `skill()` returns text as a value, so template syntax in it stays unchanged.

**D4. Tools a skill grants.** Selectors resolve in the skill's own package. If that differs from the agent's package, each selector first matches the skill package's own servers (`<pkg>__<selector>`), then falls back to the written spelling against agent-visible names. Top-level skills always use written spelling. Before servers start, both spellings count for server startup. One function (`skill_tool_selectors`) owns this rule for server startup, tool selection, warnings, and validation. Unmatched selectors are unavailable: lazy loads report them; `always` and `template` log a warning. Skill tools are merged during selection and never copied into `use_tools` (R3, decision 14). Global `tool_use: false` disables all tools, including `skill`.

**D5. Two tool lists.** *Prompt tools* are the agent's own plus those of `always` and `template` skills (visible to templates and tool-server instructions). *Callable tools* are prompt tools, `skill`, and currently loaded lazy tools, in that order. Loaded skills add tools in agent list order, deduplicated. Declared list equals callable list except for deferred definitions in D9.

**D6. The `skill` tool.** Present only when an agent has a lazy skill. Description lists every lazy skill's name and description and never changes on load. Wildcards in `use_tools` don't select it. Scripts can't call it. Name is reserved. Result JSON has `status` (`loaded` or `already_loaded`), `skill`, `tools`, and `unavailable_tools`. Unknown name is a tool error listing valid names.

**D7. Where instructions are stored.** Successful load output is ordinary JSON including `instructions`:

```json
{"status": "loaded", "skill": "my-pkg/release", "tools": ["..."], "unavailable_tools": [], "instructions": "..."}
```

Existing code saves it, carries it across confirmation pauses, resumes it, displays it, and counts tokens without new log variants or message types. At the end of `config::input::build_messages`, `expand_skill_loads` works on the request copy:

- Strips `instructions` from every `skill` result (even if the skill is no longer configured).
- For each loaded skill (D8), inserts a separate user message immediately after the round's results (before queued user messages, both live and after resume). Prefix: `[Runtime note] Skill instructions: <name>`, stating the user didn't write it, followed by saved `instructions` unchanged.
- Composes `instructions` once on load: skill text, file URLs, and instructions of tool servers unused by prompt tools.
- Repeated loads in the same request become `already_loaded` after the first.

Rejected alternatives: separate log row (crash split and breaks rewind/ordering), extra result field (every finalizer and UI must copy/display it), separate loaded-skill record (must stay synced with compaction/edits/resume).

**D8. Loaded state.** Derived from request messages: loaded if a `skill` result has `status: "loaded"` and non-empty `instructions`, and the agent still lists the skill as `lazy`. Replaced outputs (size limit or middleware) leave the skill unloaded. `expand_skill_loads` returns this set; callable tools are chosen afterwards. Same function drives "already loaded", resume admission, and compaction.

**D9. How late tools reach a model.** Optional `late_tools` model field (overridable in client config): unset adds loaded tools to the tool list (cache miss, P2/P6); `native` defers lazy tools and exposes them on load without changing earlier content (P1). Route support in `harnx-client` restricts `native` to Anthropic Messages (`claude` and Claude on `vertexai`) and OpenAI's own Responses endpoint (Codex only if T1 confirms). Read per attempt for fallback (P5). Newer Claude models rejecting changed tool lists with replayed thinking use `prefix_mismatch_behavior: drop_block`.

**D10. Files.** Separate `SkillUrl` type: `cid:skill:<url-encoded resolved name>/<path>`. Worker stores one JSON bundle per skill in `harnx_attachments` under `skill/`, replacing on digest change and deleting when empty. Symlinks skipped. Readers reach only published files.

**D11. Known limits.** Broker message size (normally 1 MiB) can replace an oversized load result in the log (unloaded after resume, reloadable). Routes rejecting both changed tool lists and `drop_block` can't load tool-bearing skills lazily (docs recommend `always`).

## Prerequisites

- T1 and T15 make paid model requests, each capped at 1M input tokens (including cached). T1 shares its 1M cap with T12 and T13 live checks (`--already-used 110975` after T1's Anthropic run).
- T12 needs T1 Anthropic results (done); T13 needs T1 OpenAI results (pending).
- Every PR passes `docs/development/verification.md` (build, fmt, clippy `-D warnings`, `cargo xtask test`, `cargo xtask quality`, `python3 scripts/check_changesets.py`) plus web checks for `web/` changes.

## Tasks and Status

- [ ] **T1 (PR 1): Test provider behavior with live requests** — status: `blocked` (PR #3873 merged 2027-01-02; Anthropic direct API complete, 110,975 input tokens used; Bedrock, OpenAI, Codex, and Vertex still need credentials)
- [x] **T2 (PR 2): Parse and locate skills** — status: `completed` (merged as #3876)
- [x] **T3 (PR 3): Give agents skills from the start** — status: `closed` (`always` mode only; `template` and `lazy` rejected as unsupported; delivering as PR 3)
  - Scope: `skills:` on `AgentFrontMatter`/`AgentConfig`; D2 resolution via `Config::resolve_agent_skills`; D3 prompt placement; D4 merging via `skill_tool_selectors` in `select_tools` and `configured_worker_services`; strict resolution across activation, `render_agent_dump`, `config_check/agent_specs.rs`, compaction/title agents, and `build_local_input`; `Config::preview_agent_skills` in frontends; docs updates including `patches.md` R3 example and L9 confirmation guidance.
  - Criteria: C1, C2, C5 (`always`), C6, C8, C9, R1, R3, L9.
- [ ] **T4 (PR 4): Extend `harnx info agent` and `harnx validate`** — status: `PENDING` (depends on T3; V1, V3 for C6 and unknown tools)
- [ ] **T5 (PR 5): Add `{{ skill("name") }}`** — status: `PENDING` (depends on T3; C3, C4, C5; fix `template_error` dropping `error.detail()`)
- [ ] **T6 (PR 6): Split the tool list** — status: `PENDING` (depends on T3; `Input.prompt_tools` vs callable `Input.resolved_tools`; no behavior change)
- [ ] **T7 (PR 7): Expand skill loads when a request is built** — status: `PENDING` (depends on T2, T6; `loaded_skills` and `expand_skill_loads`; P4 token accounting; exclude instructions from compaction/title transcripts)
- [ ] **T8 (PR 8): Merge consecutive user turns in Bedrock Converse** — status: `PENDING` (uses T1 Bedrock result if available)
- [ ] **T9 (PR 9): Load a skill during a session** — status: `PENDING` (depends on T5, T6, T7; `skill_tool.rs`, `ResultRepeatGuard` exemption, reopened display, orphan repair history)
- [ ] **T10 (PR 10): Accept `load: lazy`** — status: `PENDING` (depends on T1, T4, T8, T9; C7, C10, `drop_block` catalog/variant updates, S1 unload note before `append_recovery_note`)
- [ ] **T11 (PR 11): Publish and read `cid:skill:` files** — status: `PENDING` (depends on T10; `SkillUrl`, NATS bundle publish/delete, 5 MiB per file / 20 MiB per skill, MIME mapping, V3 missing `attachment_read` warning)
- [ ] **T12 (PR 12): Native late tools for Anthropic Messages** — status: `PENDING` (depends on T10, T1 Anthropic; `late_tools: native`, `defer_loading: true`, `tool_reference`-only result, refresh persistence in `HARNX_ONLY_FIELDS`)
- [ ] **T13 (PR 13): Native late tools for OpenAI Responses** — status: `PENDING` (depends on T10, T1 OpenAI, T12 shared types; `additional_tools` item with role `developer`)
- [ ] **T14 (PR 14): Patch a skill for the whole package** — status: `PENDING` (depends on T4, T10; `skills:` filters on `PackagePatch`, R2)
- [ ] **T15 (PR 15): Convert two Pantheon snippets and compare** — status: `PENDING` (depends on T10, T12 or T13; `ast-grep-rewrite` and `pr-artifacts` pilots, M1–M3 report)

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

On Claude with `native`, confirmation text and tool names are sent directly after the tool results rather than inside the result because Anthropic rejects mixing `tool_reference` with text.

## Decisions and learnings

### Decision record and review history

- **2026-12-31:** User confirmed spec decisions 1–14 and four post-review decisions. Architecture and plan reviews drove switching from a separate log row to an extra field, and finally to storing `instructions` inside the `skill` tool's ordinary JSON output and splitting it out in `build_messages` (eliminating new log variants, replay ordering races, and HITL snapshot schema changes).
- **2027-01-01:** User confirmed all four assumptions (including current-version `cid:skill:` URLs), authorized paid T1/T15 probes under 1M input tokens each, dropped `late_tools: fixed` / P3 in favor of `drop_block`, confirmed copying skill files into NATS, and authorized implementation.

### Provider documentation and live probe findings

- **Live Anthropic run (2027-01-02, 110,975 / 1,000,000 input tokens used):**
  - `tool_reference`-only deferred loading passed single and parallel on `claude-fable-5-1`, `fable-5-2`, `opus-5`, `opus-5-5`, `opus-5-6`, `sonnet-5-5`, `sonnet-5-6`, and `haiku-5-5`, keeping full cache reads. `haiku-5-5` single once ended early expressing distrust of skill instructions not directly asked by the user — keep wording in mind for T12/T13/T15.
  - Changed tool lists with replayed thinking failed (HTTP 400 signature mismatch) on `claude-opus-5-5` and `claude-sonnet-5-5` until `drop_block` + beta header were added. Shipped `drop_block` already worked on `fable-5-1`, `fable-5-2`, `opus-5-6`, `sonnet-5-6`, and `haiku-5-5`.
  - `claude-mythos-5-1` and `claude-mythos-5-2` returned HTTP 404. Bedrock (questions 2 & 3), OpenAI/Codex (4), and Vertex (5) remain untested due to missing sandbox credentials.
- **Provider docs (untested live where noted):** OpenAI Responses supports `additional_tools` (`role: "developer"`) on `gpt-5.4+` with `store: false`; Bedrock Converse requires alternating roles (`[toolResult, ..., text]` in one user turn); Gemini `generateContent` and Chat Completions have no late tool addition.

### Repository and architecture notes

- **Config, prompts, and packages:** `Config::agent_file` / `resolve_package_relative_name` handle package namespaces; `harnx-pkg` already copies all files in a package (no installer change needed). `render_template` runs strict MiniJinja with no custom functions; `template_error` drops `error.detail()` when a source range matches (fix in T5). `safe_join_path` is lexical only and doesn't guard symlinks (canonicalize for F4). `PackagePatch` uses `jaq::eval_filters_strict`.
- **Tools and validation:** `BUILTIN_TOOLS` holds four built-ins; `prepare_tool_call` gates `ToolMiddlewareOrigin::Model` against `allowed_tool_names`. `ServerIdentity::agent_visible_name` formats cross-package tools as `<pkg>__<server>_<tool>` for agents in other packages. `tool_use: false` returns zero tools; `.set use_tools ''` clears only agent `use_tools` and leaves skill tools intact. `harnx validate` checks `unknown_keys`, `agents`, `agent_specs`, and `tool_refs`; `harnx info agent` runs package patches via `render_agent_dump` (not agent-level `$user` patches).
- **Runtime, replay, and compaction:** `Engine::run_turn` is a scaffold; the real loop is `harnx-runtime/src/agent_loop.rs`. `cohort/append.rs` publishes one entry per JetStream publish (no multi-entry transaction). Replay `Ordering::accept_row` buffers mid-tool user rows and drains them after `Results`. `ToolRepeatGuard` resets call counts on compaction (`compaction_marker` change), keeping `ResultRepeatGuard`. `ResultSnapshot` is `#[serde(deny_unknown_fields)]`, so runtime-only sideband fields would be dropped across HITL pauses. `context_tokens::record` must include skill instructions and newly callable tool defs once (P4). `SessionLogEntry::Unknown` hard-fails replay, so keeping instructions inside `ToolOutput.output` preserves reader compatibility.
- **Attachments, UI, and pilots:** `CidUrl` couples tightly to `SessionRef` and `/v1/cid/`; separate `SkillUrl` has a smaller blast radius and fails closed on `/v1/cid/`. `harnx_attachments` has no TTL/GC and `put_media` is put-if-absent, so skill bundles need explicit replacement/deletion. `attachment_read` trusts stored MIME metadata (`application/x-sh` isn't in `TEXT_MIME_TYPES`), so publish explicit text MIME types for scripts. `fs_write_attachment` uses plain `std::fs::write` (no `+x` bit). Web `markdownUrlTransform` ignores unknown `cid:` schemes. Pantheon pilot files: `ast-grep-rewrite.md` (51 lines, 8 agents) and `pr-artifacts.md` (11 lines, 3 agents, 3 `github_pr_*` tools).
- **PR 1 and PR 2 deliveries:** PR 1 merged as #3873 (`2a9c18a54`). PR 2 merged as #3876 (`a41b2559c`); the `---` front matter truncation quirk is filed as #3880 (not fixed in this plan). `PROTOC=/usr/bin/protoc` is needed in the sandbox because the cargo registry is `noexec`.

### T2 learnings

- API: `harnx_core::skills::{Skill, SkillEntry, SkillLoad, split_skill_name, Skill::from_markdown, MAX_SKILL_TEXT_BYTES}`; loader `harnx_runtime::config::skills::load_skill`. `Skill.name` is bare folder name; `package` is separate. `load_skill` errors need `{:#}` to show the cause.
- `SkillEntry` rejects unknown keys; `SKILL.md` shares `split_markdown` with agent files, so `---` inside front matter values ends front matter early (#3880).

### T3 learnings and delivery notes

- `AgentConfig::skills()` holds the list as written; `resolved_skills()` fails while unread; `patches` drops `resolved_skills` because the round trip can change the list.
- `Config::resolve_agent_skills(&mut AgentConfig)` reads skills, rejects duplicates, and (in `read_agent_skills`) rejects `load: template` and `load: lazy`. Unknown `load` values fail earlier in `SkillEntry`'s `TryFrom` so errors name the skill.
- Strict callers: `apply_session_agent_treatment` (last step), `render_agent_dump`, `config_check/agent_specs.rs`, compaction and title agents, and `build_local_input` in `harnx-serve`.
- Frontends (`use_agent_by_name`, `use_local_agent`) call `Config::preview_agent_skills`, logging a warning on failure instead of blocking sessions whose caller patches remove a broken skill. Worker activation still fails strictly.
- `skill_tool_selectors` in `config/tool_selection.rs` implements D4 (pass `None` for `matches` before servers start so both spellings count). `Config::agent_tool_selectors` returns `use_tools` plus skill selectors.
- Operator `.call tool`, Bash admission, and `active_tool_names` completion still read only `use_tools`/`bash_tools` (unchanged). `harnx info agent` keeps `skills:` in front matter and appends skill text, while its expanded `use_tools` doesn't yet include skill tools (T4).
- Unmatched-selector warning logs once per turn in `call_agent_model` after tool discovery (`input.resolved_tools` can't mark the first request because preflight compaction sets it earlier).
- Removed T2's temporary `#[allow(dead_code)]` annotations on `SkillEntry`/`SkillLoad` and `// qual:api` on `load_skill`.
- Docs updated for `---` in front matter values, R1/R3 (`patches.md` group restriction example covers `use_tools`, `bash_tools`, and `skills`), L9 confirmations, and contributor runtime docs (`docs/development/runtime.md`, `crates/harnx-runtime/AGENTS.md`).
- Review follow-up added four tests (`agent_loop/tests/skill_warning_tests.rs`, `tool/tests/skills.rs`, `nats_worker/agent_loop/tool_recovery_tests.rs`, `nats_worker/agent_skill_tests.rs`). Integration tests spawning `nats-server` require `nats` in the module name (`nats_agent_skills.rs`); tests capturing logs via `log::set_logger` call `require_nextest()`.

### Open items

- T1 still needs live runs for Bedrock, OpenAI, Codex, and Vertex (or user sign-off to drop).
- Check PR #3392 (compaction/session changes) before T6, T7, and T10.
- T10 remains blocked on Claude changed-tool-list verification / `drop_block` entries (Anthropic direct verified; Bedrock pending).
