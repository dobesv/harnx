# harnx-review plugin for Claude Code and Codex Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Someone adds this repository as a plugin marketplace in Claude Code or Codex, installs the `harnx-review` plugin, runs its setup skill once, and the agent can link reviews, wait for feedback and answer it.

**Architecture:** The repository becomes a plugin marketplace named `harnx` with one plugin, `plugins/harnx-review`, that both harnesses read: an MCP server entry that starts `harnx-review --mcp-stdio --store files`, a `review` skill with the workflow, and a `setup` skill with an install script. Per-user paths are defaults inside the binary, not variables in the plugin's configuration, because Codex documents no variable expansion for MCP entries: the token file gets a default under the user's config directory, and a `--plan-dir` that doesn't exist is skipped instead of stopping the server.

**Tech Stack:** Rust (`dirs`, `serde_json`), JSON manifests, Markdown skills, POSIX shell.

**Spec:** `docs/superpowers/specs/2026-12-24-review-other-harnesses-design.md`, section 6. This is pull request 4 of 4. It departs from section 6 in shipping a plugin instead of files to copy (the developer's decision, 2026-12-27).

## Global Constraints

- Marketplace name `harnx`; plugin name `harnx-review`; plugin version `0.1.0`; skills `review` and `setup`.
- Layout follows `newsela/coding-harness-plugins`: `.claude-plugin/marketplace.json` and `.agents/plugins/marketplace.json` at the repository root, the plugin in `plugins/harnx-review/` with one `skills/` folder shared by both harnesses.
- The server command is `harnx-review --mcp-stdio --store files`. The plugin's MCP entries set no `env`.
- Default token file: `harnx-review/github-token` under `dirs::config_dir()` (`$XDG_CONFIG_HOME` or `~/.config` on Linux). It is a directory of its own, not `harnx/`, because sandboxes commonly grant agents read access to harnx's config directory. `--github-token-file` and `HARNX_REVIEW_GITHUB_TOKEN_FILE` still win. No `gh auth token` fallback.
- Default store directory is unchanged: `harnx-review/store` under `dirs::data_local_dir()`.
- The agent must be able to read the store directory and must not be able to write it. The server runs outside the agent's sandbox and is the only writer.
- Tool names: `reviews_link`, `reviews_link_plan`, `reviews_feedback`, `reviews_reply`, `reviews_resolve`. `wait` exit codes: 0 feedback, 1 error, 2 usage, 3 timed out (run the same command again).
- No tests that pin prose. No issue numbers in comments. Changeset required.

## Review Focus

- A token file that isn't there: the server still starts and the tools answer with an error that names the default path and the variable.
- App credentials given without a token file: the default token path must not be applied (it would conflict with them).
- A `--plan-dir` that doesn't exist: the server starts, plans there are refused, and plans under the working directory still open. A `--plan-dir` that exists but is a file is still an error.
- A sandbox that hides the store directory makes `wait` exit 1: the `review` skill must send the agent to the `setup` skill.
- The install script run twice, or with the binary already on `PATH`: it reports the installed version and changes nothing unless asked to upgrade.

---

### Task 1: Defaults in the binary

**Files:**
- Modify: `crates/harnx-review/src/config.rs` (`GithubArgs::into_backend`, new `default_github_token_file`, flag help)
- Modify: `crates/harnx-review/src/local/access.rs` (`token_unavailable` message)
- Modify: `crates/harnx-review/src/plan_source/files/roots.rs` (`PlanRoots::open`)
- Modify: `crates/harnx-review/README.md`, `docs/deployment/review.md` (the two defaults)

**Interfaces:**
- Produces: `pub fn default_github_token_file() -> Option<PathBuf>`; `into_backend` returns `Backend::PatFile(default)` when no token file and no App option was given, and its existing error when there is no config directory either.
- Produces: `PlanRoots::open(cwd, plan_dirs)` skips a `plan_dirs` entry whose path doesn't exist, logging a warning that names it; every other failure is still an error.

- [ ] **Step 1: Write failing tests.**
  - `config.rs`: `the_token_file_defaults_to_the_config_directory` (with `XDG_CONFIG_HOME` set to a temp dir under `ENV_LOCK`, `GithubArgs::default().into_backend()` is `PatFile(<temp>/harnx-review/github-token)`; Linux only), `app_credentials_do_not_take_the_default_token_file`, and `a_given_token_file_wins_over_the_default`.
  - `roots.rs`: `a_plan_dir_that_does_not_exist_is_skipped` (open succeeds; a path under the missing directory is refused; a file under `cwd` is still allowed). Keep `a_plan_dir_that_is_not_a_directory_is_named` passing.
- [ ] **Step 2: Run them**: `cargo nextest run -p harnx-review -E 'test(default) | test(plan_dir)'`. Expected: the new ones fail.
- [ ] **Step 3: Implement.** The unavailable-token message names both the default path and `HARNX_REVIEW_GITHUB_TOKEN_FILE`.
- [ ] **Step 4: Run the crate's tests.** Expected: pass. Fix any test that relied on "no token file configured" being an error.
- [ ] **Step 5: Update the two documents** where they describe the token file and `--plan-dir`.
- [ ] **Step 6: Commit** (checkpoint).

### Task 2: Marketplace, plugin manifests and MCP entries

**Files:**
- Create: `.claude-plugin/marketplace.json`, `.agents/plugins/marketplace.json`
- Create: `plugins/harnx-review/.claude-plugin/plugin.json`, `plugins/harnx-review/.codex-plugin/plugin.json`
- Create: `plugins/harnx-review/.mcp.json` (Claude Code), `plugins/harnx-review/mcp.json` (Codex)
- Modify: `crates/harnx-review/src/runtime/cli.rs` (tests module)

**Interfaces:**
- Produces: `.mcp.json` as `{"mcpServers": {"harnx-review": {"command": "harnx-review", "args": ["--mcp-stdio", "--store", "files", "--plan-dir", "${HOME}/.claude/plans"]}}}`; `mcp.json` the same with `"type": "stdio"` and without `--plan-dir`.

- [ ] **Step 1: Read the current manifest documentation** before writing: https://code.claude.com/docs/en/plugins-reference and https://developers.openai.com/codex/plugins/build, and the sibling manifests in `/mnt/projects/newsela/coding-harness-plugins` (`.claude-plugin/marketplace.json`, `.agents/plugins/marketplace.json`, `plugins/agent-safe-access/`). Where the Codex page and the siblings disagree on where the manifest or the MCP file goes, follow the page and note it in the plugin README.
- [ ] **Step 2: Write the failing test** `the_plugin_mcp_entries_start_the_server` in `runtime/cli.rs`. It `include_str!`s both MCP files and, for the `harnx-review` entry of each, asserts `command == "harnx-review"`, that there is no `env`, and that `settings(&args)` succeeds with `${HOME}` replaced by a temp directory, giving `StoreSettings::Files` and `mcp_stdio`.
- [ ] **Step 3: Run it.** Expected: fails to compile, the files are missing.
- [ ] **Step 4: Write the six files.** Marketplace owner name `harnx`, no email. Plugin description: review pushed branches and plan files in a browser and bring the comments back to the agent.
- [ ] **Step 5: Run the test.** Expected: passes.
- [ ] **Step 6: Commit** (checkpoint).

### Task 3: The `review` and `setup` skills, and the install script

**Files:**
- Create: `plugins/harnx-review/skills/review/SKILL.md`
- Create: `plugins/harnx-review/skills/setup/SKILL.md`
- Create: `plugins/harnx-review/scripts/install.sh`
- Create: `plugins/harnx-review/README.md`

- [ ] **Step 1: Write `review/SKILL.md`.** Description triggers on a request to review a pushed branch or plan files in the browser, or to act on review feedback. Steps:
  1. Push the branch, then call `reviews_link`; for plan files call `reviews_link_plan` with `paths`.
  2. Give the user the returned `url`.
  3. Run the returned `wait_command` in the background and end the turn. Where the harness can't run a background command, run it once the user says they have submitted.
  4. Exit 0: act on the printed feedback, answer every comment with `reviews_reply`, close what is done with `reviews_resolve`, then run the command printed after the feedback. Exit 3: run the same command again. Exit 1: report the error; when it says the store can't be read, use the `setup` skill.
  5. When a tool says the session isn't linked, or the tools are missing, use the `setup` skill or link again.
- [ ] **Step 2: Write `scripts/install.sh`** (POSIX sh, Linux and macOS). `install.sh [--upgrade] [--bin-dir DIR]`:
  - prints the version and exits 0 when `harnx-review` is on `PATH` and `--upgrade` wasn't given;
  - otherwise finds the latest `harnx/v*` release of `dobesv/harnx`, downloads the archive for this platform (asset names as `.github/workflows/release.yaml` builds them) and the `harnx-review-web-assets-<version>.tar.gz` archive over HTTPS, puts `harnx-review` in `--bin-dir` (default `~/.local/bin`) and unpacks the assets to `review-web-assets` under `$HARNX_DATA_DIR`, else `$XDG_DATA_HOME/harnx`, else the platform's data directory (the lookup in `default_web_assets_dir`);
  - downloads to a temporary directory and moves into place only after both archives unpack; exits non-zero naming the step that failed; says so when `--bin-dir` isn't on `PATH`;
  - on an unsupported platform prints the `cargo install --git https://github.com/dobesv/harnx harnx-review` fallback and exits 1.
- [ ] **Step 3: Check the script** with `sh -n` and `shellcheck` if installed, and run it with `--bin-dir` and `HARNX_DATA_DIR` pointed into the scratchpad. Record the result; a network refusal in the sandbox is reported, not worked around.
- [ ] **Step 4: Write `setup/SKILL.md`.** Steps, each asking before it changes anything outside the project:
  1. **Binary:** run `install.sh` outside the sandbox (it downloads and writes to the home directory, so the harness asks the user).
  2. **Token:** check that the default token file exists, without reading or printing it. When it doesn't, tell the user to save a GitHub personal access token there with mode `0600`, and what access it needs (link to the crate README).
  3. **Sandbox:** the agent needs to *read* the store directory for `harnx-review wait`, and must not be given write access. In Claude Code, when a sandboxed `ls` of the store directory fails, propose adding it to `sandbox.filesystem.allowRead` in the user's settings and make the edit only when the user agrees. In Codex, check the same way and point the user at their sandbox settings.
  4. **Plans (Claude Code):** `~/.claude/plans` is served when it exists at startup; create it when the user wants plan-mode plans reviewed.
  5. **Check:** have the user restart the session or reconnect the server, then call `reviews_feedback` and confirm it answers.
- [ ] **Step 5: Write the plugin `README.md`**: adding the marketplace and installing the plugin in each harness, what `setup` does, the defaults and how to override them in the user's own MCP configuration (`--store-dir`, `--plan-dir`, the token variable), that the plugin configures a binary it doesn't contain, and the manual steps for Windows. Link to the crate README instead of repeating it.
- [ ] **Step 6: Commit** (checkpoint).

### Task 4: Documentation, changeset, verification

**Files:**
- Modify: `crates/harnx-review/README.md` ("Use from an MCP client": replace the sentence that says there is no example yet with the plugin install steps and a link to `plugins/harnx-review/README.md`)
- Modify: `docs/deployment/review.md` (pointer to the plugin where `--mcp-stdio` is described), `README.md` (one line under installation)
- Create: `.changeset/review-harness-plugin.md` (`harnx: patch`): the plugin, the default token file, and the skipped missing `--plan-dir`

- [ ] **Step 1: Make the edits.**
- [ ] **Step 2: Run the verification pipeline** from `docs/development/verification.md`, including `python3 scripts/check_changesets.py`.
- [ ] **Step 3: Commit** (checkpoint).

### Task 5: Try it in both harnesses

- [ ] **Step 1 (developer):** add the local checkout as a marketplace in Claude Code, install the plugin, run `setup`, and ask for a review of a plan file. Expected: a URL, a background wait, feedback delivered after submit. This also settles whether `${HOME}` expands in a plugin's `.mcp.json`; if it doesn't, drop `--plan-dir` from the entry and document it as an override.
- [ ] **Step 2 (developer):** the same in Codex. If Codex doesn't start the bundled stdio server, keep the skills in the plugin and document a `[mcp_servers.harnx-review]` entry for `~/.codex/config.toml` in the plugin README.
- [ ] **Step 3:** record what differed in the plan's learnings and fix the plugin.

## Decisions and learnings

Written from the session's conversation, the task and whole-branch review reports, and the branch's commits.

### Decisions

- **Ship a plugin marketplace instead of example files to copy.** The design's section 6 called for an example skill and config. The developer chose a `harnx` marketplace in this repository with a `plugins/harnx-review` plugin, so both harnesses install and update it the same way. Reason given: it keeps the skills and scripts together and installable.
- **Per-user settings come from defaults in the binary, not from `env` in the MCP entries.** The developer asked for a default under the user's config directory. The token file defaults to `harnx-review/github-token` there, and neither MCP entry file has an `env` block.
- **The default token file applies in local mode only.** The first implementation also applied it in hosted mode, where a server with no credentials would have started and then failed every GitHub request. The agent restored hosted mode's startup failure and added a process test for it.
- **A missing `--plan-dir` is skipped with a warning.** The plugin's Claude Code entry names the plan-mode folder, which a new user may not have yet. A file at that path is still an error, and a folder created later is not served until the server restarts. The agent decided; a watcher was more than the case needed.
- **A setup skill installs the binary and proposes the sandbox grant.** The developer asked for it. The grant is read-only access to the review store: the server, outside the sandbox, stays the only writer. Setup never reads or prints the token file and asks before changing anything outside the project.
- **The install script verifies downloads against the SHA-256 digests in GitHub's release API.** The releases publish no checksum file. The agent decided.
- **The install script refuses a release whose binary lacks `--mcp-stdio`.** No published release has it yet, so setup sends users to `cargo xtask install harnx-review` from a checkout until the next release.
- **Setup always checks that the review page's files are installed.** The whole-branch review found setup could report success with the page missing, when the binary was already on `PATH` or came from `cargo install`.
- **Left as they are:** edits to the root marketplace files select the whole workspace's tests; a source build can be shadowed by an older copy earlier on `PATH`; setup has no branch for a binary that still fails outside the sandbox; a failed final move during an upgrade can leave the new page with the old binary, which running `--upgrade` again repairs.
- **Task 5, the manual try in both harnesses, is deferred to the developer.** Not yet proven: `${HOME}` expansion in the Claude Code entry, `${CLAUDE_PLUGIN_ROOT}` in skill text, whether Codex filters `XDG_*` and `HARNX_*` variables, the script on macOS, and an install from a real release.

### Learnings

- Codex reads `.codex-plugin/plugin.json` as a compatibility location and documents no variable expansion in MCP entries, so the Codex entry has no `--plan-dir`.
- Codex 0.180.0 added the marketplace, installed the plugin and listed the stdio entry under a throwaway `CODEX_HOME`. That run did not start the server.
- `cargo install` of the crate alone does not install the review page's files; `cargo xtask install harnx-review` does.
- An interrupted upgrade must restore the old review page, so the script stages both parts and moves the binary last.
- Claude Code's sandbox protects every file named `.mcp.json`, so git inside it cannot remove or rewrite `plugins/harnx-review/.mcp.json`. A rebase that has to check out a commit without the file fails; building the rebased tree with `git merge-tree` avoids the checkout.
