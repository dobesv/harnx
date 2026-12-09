# GitHub comment attribution footer

Append a harnx attribution footer to GitHub comments posted by example agents via `gh` and GitHub MCP.

## Summary
When a harnx agent posts a GitHub comment with the user's token, the comment looks like the user wrote it. This change makes the comments that harnx's shipped agents post end with a short attribution footer. The footer has a visible line plus a hidden, versioned HTML-comment marker that records harnx, the agent, the model and the session. The tooling adds the footer, not the agent.

Agents won't be stopped from running raw `gh` (wrapping `gh` or rewriting HTTP bodies in `proxy_auth` was ruled out). Instead, Pantheon ships dedicated comment-writing bash tools whose calls go through an attribution middleware, and the prompts tell agents to use those tools rather than `gh`. The example GitHub MCP tool server gets the same middleware for its comment and review tools.

## Issue
https://github.com/dobesv/harnx/issues/3336

## Context

### Goals and Non-Goals
Goals:
- G1: Pantheon ships dedicated write tools for the comment operations agents actually perform: an issue comment, a PR conversation comment, and a reply to an inline PR review comment.
- G2: Calls to those tools get the attribution footer appended by runtime middleware, once.
- G3: Calls to the example GitHub MCP server's comment, reply and review-body tools get the same footer, via middleware in `example_config/tool_servers/github-token.yaml`.
- G4: The marker records `harness: "harnx"`, the agent, the model and the local session ID, each only when known. Middleware `tool_input()` gains a `model` field to make this possible.
- G5: Prompts tell agents to use the dedicated tools for these posts instead of `gh`, and never to write the footer themselves. Atlas gets the tools in its tool grants.
- G6: Tests cover footer formatting, idempotence (body already footed, including trailing whitespace), empty bodies, length limits, each new tool's middleware wiring, and the MCP middleware.

Non-goals (decided):
- No `gh` PATH wrapper, no rewriting of `bash_exec` command strings, and no body rewriting in `harnx-proxy-auth`. Raw `gh`, `curl` and `gh api graphql` posts stay unattributed.
- No PR review submission tool (`gh pr review`). No shipped agent submits reviews; review bodies posted through the GitHub MCP `pull_request_review_write` tool are still covered by G3.
- PR and issue descriptions (`gh pr create`, `gh issue create`) are out of scope; the issue covers comments only.
- No new config setting for turning the footer off or changing its text. Opt-out uses existing mechanisms:
  - For package tools, add `- name: github-attribution` with `enabled: false` to an agent's front matter `middleware:`.
  - For the MCP server, delete or edit `github-mcp-attribution` in the deployment's copy of `github-token.yaml`, or disable it in agent front matter when the server is enabled.
- Attribution for proxy-only deployments. The new tools need ambient `gh` credentials, as the existing read tools do.
- No `HARNX_SESSION_ID` / `HARNX_AGENT` env vars for bash tools; middleware already has the identity.

### Footer format
Given a body string `B` and identity fields (`agent`, `model`, `session_id`, each possibly unknown):
- Identity comes from `tool_input()`. `session_id` and `model` are always-present keys whose value is a string or null.
- `agent` is a string; empty string or `%%` counts as unknown. Package-qualified agent names are used as given.

1. If `B` is not a string, or `B.strip()` is empty, leave the arguments unchanged, byte for byte.
2. If `B` (after removing trailing whitespace) already ends with `<!-- coding-agent:v1 ` … `-->` with no earlier `-->` between the marker prefix and the trailing `-->`, leave the arguments unchanged, byte for byte.
3. Otherwise build `footed = B.rstrip() + "\n\n---\n\n<sub>Posted by a coding agent · " + VISIBLE + "</sub>\n\n<!-- coding-agent:v1 " + JSON + " -->"`:
   - `VISIBLE` joins known values of `harnx`, agent, model with `" · "`, HTML-escaping `&`, `<`, `>` in each value.
   - `JSON` is compact JSON with key order `harness` (`"harnx"`), `agent`, `model`, `session_id`, omitting unknown/empty/null keys, with `<`, `>` encoded as `\u003c`, `\u003e` and `--` as `-\u002d`.
   - If `len(footed) > 65536` characters (GitHub's comment body limit), leave the arguments unchanged so the post goes out unattributed rather than failing.

## Tasks
- [x] T1: Expose `model` in middleware `tool_input()` (`crates/harnx-runtime/src/middleware/{mod,wiring}.rs`, `docs/middleware/scripts.md`)
- [x] T2: Dedicated GitHub comment tools (`gh_issue_comment.yaml`, `gh_pr_comment.yaml`, `gh_pr_reply.yaml`) plus `github-attribution` middleware in Pantheon and Coding packages
- [x] T3: GitHub MCP attribution middleware (`github-mcp-attribution`) in `example_config/tool_servers/github-token.yaml` and `example_config/tool_servers/middleware/github-mcp-attribution.py`
- [x] T4: Prompts, Atlas grants, documentation (`docs/middleware/github-attribution.md` and related guides), and changeset

## Success Criteria
- G1, G2: T2 tests show `bash_gh_issue_comment`, `bash_gh_pr_comment` and `bash_gh_pr_reply` reach the tool with exactly one footer.
- G3: T3 tests show the same for the five GitHub MCP tools when `body` is non-empty.
- G4: T1 shows `model` in `tool_input()`; T2/T3 tests assert the JSON marker carries `harness`, `agent`, `model` and `session_id` when known and omits them when unknown.
- G5: Atlas's prompt and grants use the new tools, and prompt rendering tests pass.
- G6: Contract tests cover footed bodies, trailing whitespace, lookalike markers, HTML/JSON escaping, the 65,536-character limit, and empty bodies.

## Decisions and learnings
- **Middleware identity and model format**: `Chain.model` is populated from `config.current_model_id()` in `wiring::resolve` and exposed as `model` (in `client:model` format, or `null` when unset) in `tool_input()`. After fallback, `model` still names the configured model rather than the fallback model.
- **Script language**: Both `packages/{pantheon,coding}/middleware/github-attribution.py` and `example_config/tool_servers/middleware/github-mcp-attribution.py` use Monty Python (`json.dumps(..., separators=(",", ":"))`), avoiding a hand-rolled JSON encoder. Unchanged calls invoke `call_next()` with no arguments to preserve original arguments byte for byte.
- **Already-footed detection**: A body counts as already footed when the last `<!-- coding-agent:v1 ` in `body.rstrip()` is followed by text ending in `-->` with no earlier `-->` in between (HTML comment semantics).
- **Length limit passthrough**: Both scripts check `len(footed) > 65536` (Monty `len()` counts characters, matching GitHub's character limit) and pass the call through unchanged so long comments post unattributed instead of failing.
- **Package parity and distinct middleware names**: `packages/pantheon/tool_servers/bash.yaml` and `packages/coding/tool_servers/bash.yaml` (as well as their `github-attribution.py` scripts) are kept byte-identical, pinned by `tool_servers_split` and `github_attribution` tests. The package middleware is named `github-attribution` (matching `^(?:pantheon__)?bash_gh_(issue_comment|pr_comment|pr_reply)$`), while the example MCP middleware is named `github-mcp-attribution` so enabling both does not collide.
- **MCP tool registration name**: `harnx-mcp-remote` registers tools under its `--name` argument (`github`), not the YAML filename (`github-token`), so runtime tool names are `github_<tool>` and match `^github_(...)$`. Tests derive names through `config_check::configured_names` and `ServerIdentity::agent_visible_name`.
- **Reply tool thread resolution and stdin handling**: `gh_pr_reply.yaml` resolves the target review comment's ID to its thread root via `gh api "repos/$REPO/pulls/comments/$COMMENT_ID" --jq '.in_reply_to_id // .id'`, rejects non-numeric results before posting, and then POSTs with `-F body=@-` via `printf '%s' "$BODY"` on stdin so `gh` sends the body as an exact JSON string without typed-value coercion. Verified against real `gh` 2.86.0 using a local TLS capture server (no GitHub writes).
- **Atlas retry safety and read-only checks**: Atlas retains `bash_exec` for read-only `gh` thread checks (`gh api repos/<owner>/<repo>/pulls/<n>/comments`, `gh pr view --comments`) and is instructed to check the thread before reposting after a nonzero exit code (unless `gh_pr_reply` reports `could not resolve review comment ... to its thread`, which fails before POST).
- **Opt-out and loading constraints**: `config/middleware.rs` resolves `global config.yaml -> enabled tool_servers/*.yaml -> agent front matter`. A disable entry fails with `cannot disable an unknown earlier entry` only when no earlier entry (global entries and earlier enabled tool-server files) has that name; disabled tool servers contribute no entries, and later tool-server files or agent front matter aren't visible to earlier files.
- **Verification**: `cargo build --workspace`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run $(cargo xtask affected)` (`8776 passed, 8 skipped`), `cargo xtask quality` (`0 added or made worse, 0 resolved`), and `python3 scripts/check_changesets.py` all pass after rebasing onto `origin/main`.
