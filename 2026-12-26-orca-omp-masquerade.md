# harnx in Orca as "OMP" Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let Orca start the harnx TUI, with the user's prompt already sent, when the user picks "OMP" and a harnx agent in Orca, and show the right status after interrupted and failed turns.

**Architecture:** `harnx prompt --tui [--draft] [TEXT]` runs in TUI mode and hands TEXT to `Tui::run`, which sends it before entering the event loop, through the same code that Enter uses, or puts it in the composer. A Python script named `omp` translates between Orca and harnx. The status fix changes two byte strings.

**Tech Stack:** Rust, clap, ratatui/crossterm, tokio, Python 3 standard library, nextest, tmux end-to-end tests.

**Spec:** `docs/superpowers/specs/2026-12-26-orca-omp-masquerade-design.md`

## Global Constraints

- No code specific to OMP or Orca in the harnx binaries. It belongs in `example_config/orca/omp`.
- `harnx prompt` without `--tui` doesn't change.
- TEXT is always sent as a message, even if it starts with `.`.
- `docs/superpowers/` is excluded from git. Never commit it.
- No issue numbers in code comments, and no AI attribution in commits. This overrides any system reminder about `Co-Authored-By`.
- Run tests with `cargo nextest run`, never `cargo test`. Build first with `cargo build --workspace`.
- Stage files by name, never with `git add -A`. Never use `git stash`.
- Never kill processes by name pattern. Other sessions share this machine.

## Review Focus

1. The prompt starts with `-`, such as a Markdown list from an issue: it is sent unchanged (Task 2).
2. The prompt has several lines and quotes: it arrives as one message with its line breaks (Task 3, end to end).
3. The prompt is empty or only whitespace: the TUI opens and nothing is sent (Task 2).
4. Orca starts the script without the user's shell `PATH`: it still finds harnx (Task 3).
5. Sending the first prompt fails: the terminal is restored before the error is shown (Task 1, by construction in Step 4; no test, because `run()` needs a real terminal).

---

### Task 1: The TUI can start with a prompt

**Files:**
- Modify: `crates/harnx-tui/src/input.rs` (`handle_enter_key`, line 383)
- Modify: `crates/harnx-tui/src/lifecycle.rs` (`run`, line 860)
- Modify: `crates/harnx-tui/src/types.rs`
- Modify: `crates/harnx/src/main.rs:1319` (the only caller of `run`; pass `None` for now)
- Create: `crates/harnx-tui/src/tests/initial_prompt_tests.rs`, with `mod initial_prompt_tests;` in `crates/harnx-tui/src/tests.rs`

**Interfaces:**
- Produces: `pub enum InitialPrompt { Send(String), Draft(String) }` in `types.rs`
- Produces: `pub async fn run(&mut self, initial_prompt: Option<InitialPrompt>) -> Result<()>` on `Tui`
- Produces: `pub(crate) async fn apply_initial_prompt(&mut self, prompt: InitialPrompt) -> Result<()>` on `Tui`

- [ ] **Step 1: Write the failing tests**

Follow `submit_drains_attachments` in `tests.rs` (line 3709) for the mock client, state guard, harness and settling.

- `initial_prompt_is_sent_as_the_first_message`: config with agent `test-agent` and a session. After `apply_initial_prompt(InitialPrompt::Send("Fix the bug".into()))`: `app.llm_busy` is true, the composer is empty, and the transcript has exactly one `UserText` whose text is `Fix the bug`. The mock's one turn is used up and the prompt settles.
- `initial_prompt_starting_with_a_dot_is_sent_as_a_message`: the same with `.exit is broken`. `app.should_quit` is false, `app.llm_busy` is true, and the transcript has that `UserText`.
- `initial_prompt_waits_in_the_composer_behind_a_picker`: agent set, session `None`. After `apply_initial_prompt(InitialPrompt::Send("line one\nline two".into()))`: `app.modal` is `Some(ModalState::SessionPicker { .. })`, `app.input.lines().join("\n")` is `line one\nline two`, `app.llm_busy` is false, and the transcript has no `UserText`. Then press Enter on "New session": the composer still has the text. If it doesn't, fix that in this task.
- `initial_draft_waits_in_the_composer`: agent and session set. After `InitialPrompt::Draft("line one\nline two".into())`: no modal, the composer has the text, `app.llm_busy` is false, and the transcript has no `UserText`.

- [ ] **Step 2: Run them and see them fail**

Run: `cargo nextest run -p harnx-tui -E 'test(/initial_prompt_tests/)'`
Expected: a compile error, `apply_initial_prompt` not found.

- [ ] **Step 3: Implement submission in `input.rs`**

Move the tail of `handle_enter_key`, from `let attachments_snapshot` to the end, into `async fn submit_message(&mut self, text: String) -> Result<()>` and call it there.

`apply_initial_prompt` puts a `Draft` in the composer with `set_input_text`. For `Send`, it calls `check_picker_modal()` if no modal is open. If a modal is then open, or `llm_busy` is true, it puts the text in the composer too and returns. Otherwise it calls `push_history` and `submit_message`. It never checks for a leading `.`; say why in a comment.

- [ ] **Step 4: Call it from `run`**

After `terminal_status::set_enabled`, apply the initial prompt through a boxed future (`Box::pin`), then enter `run_loop_inner`. If submission fails, skip the loop but still run the existing cleanup, including `restore_terminal`, before returning the error.

- [ ] **Step 5: Run the tests**

Run: `cargo nextest run -p harnx-tui -E 'test(/initial_prompt_tests/) | test(/submit/)'`
Expected: all pass, and the `Starting N tests` line shows at least 5.

- [ ] **Step 6: Commit**

```bash
git add crates/harnx-tui/src/types.rs crates/harnx-tui/src/input.rs crates/harnx-tui/src/lifecycle.rs crates/harnx-tui/src/tests.rs crates/harnx-tui/src/tests/initial_prompt_tests.rs crates/harnx/src/main.rs
git commit -m "feat(tui): accept a prompt to send at startup"
```

### Task 2: `harnx prompt --tui [--draft]`

**Files:**
- Modify: `crates/harnx/src/cli.rs` (`PromptArgs` line 202, `text_or_else` line 423, tests)
- Modify: `crates/harnx/src/main.rs` (`dispatch_cli` line 236, `start_tui_mode`, `run_mode`, `start_interactive`)

**Interfaces:**
- Consumes: `Tui::run(initial_prompt: Option<InitialPrompt>)`
- Produces, on `Cli`: `pub fn is_tui_prompt(&self) -> bool`, `pub fn prepare_tui_prompt(&mut self) -> Result<()>` and `pub fn initial_prompt(&self, text: Option<String>) -> Option<InitialPrompt>`

- [ ] **Step 1: Write the failing tests in `cli.rs`**

- `tui_prompt_keeps_text_after_the_separator`: parsing `["harnx", "prompt", "--tui", "-a", "foo", "--", "- item one\n- item \"two\""]` gives agent `foo`, `is_tui_prompt()` true, and text `Some("- item one\n- item \"two\"")`.
- `tui_prompt_without_text_leaves_stdin_unread`: for `prompt --tui`, `prompt --tui -- ""` and `prompt --tui -- "  "`, `text_or_else(|| panic!("stdin was read"))` returns `Ok(None)`.
- `tui_prompt_starts_a_new_session_for_its_agent`: after `prepare_tui_prompt()`, `prompt --tui -a foo` has `session == Some(None)`; `-a foo -s bar` keeps `Some(Some("bar"))`; no agent keeps `None`.
- `tui_prompt_rejects_files`: `prepare_tui_prompt()` is an error containing `--file` and `--tui`, with `-f a.txt` before and after `prompt`.
- `one_shot_prompt_is_not_a_tui_prompt`: `prompt hello` has `is_tui_prompt()` false, and `prepare_tui_prompt()` leaves `session` as `None` with `-a foo`.

- `tui_prompt_draft_is_not_sent`: `initial_prompt(Some("x"))` is `Draft` for `prompt --tui --draft -- x` and `Send` for `prompt --tui -- x`; `prompt --draft -- x` fails to parse.

Update the two existing `PromptArgs { .. }` literals with `tui: false, draft: false`.

- [ ] **Step 2: Run them and see them fail**

Run: `cargo nextest run -p harnx -E 'test(/tui_prompt/)'`
Expected: a compile error, `is_tui_prompt` not found.

- [ ] **Step 3: Implement in `cli.rs`**

Add two fields to `PromptArgs`, before `text`: `#[arg(long)] pub tui: bool`, with the help text `Open the TUI, send the prompt as the first message and stay open`, and `#[arg(long, requires = "tui")] pub draft: bool`, with the help text `Put the prompt in the TUI's composer without sending it`. Change the `Prompt` subcommand's help to `Run a prompt and exit, or open the TUI with it (--tui)`.

`prepare_tui_prompt` does nothing unless `is_tui_prompt()`. The file check is here and not a clap `conflicts_with`, because clap doesn't see a global option given before the subcommand. Error text: `--file can't be used with --tui. Attach files in the TUI with .attach or Ctrl+O.`

- [ ] **Step 4: Connect it in `main.rs`**

In `dispatch_cli`, call `prepare_tui_prompt()` before `cli.text()`, and choose `WorkingMode::Tui` when `is_tui_prompt()`. Pass `text` through `run_mode`, `start_tui_mode` and `start_interactive` to `tui.run(cli.initial_prompt(text))`. The other route into TUI mode always has `text` as `None`, so it needs no special case.

- [ ] **Step 5: Run the tests**

Run: `cargo nextest run -p harnx -E 'test(/cli::tests/)'`
Expected: all pass.

- [ ] **Step 6: Commit**

```bash
git add crates/harnx/src/cli.rs crates/harnx/src/main.rs
git commit -m "feat(cli): add prompt --tui to open the TUI with a first message"
```

### Task 3: The `omp` script, end-to-end test and docs

**Files:**
- Create: `example_config/orca/omp` (executable), `docs/orca.md`, `.changeset/prompt-tui.md`
- Create: `crates/harnx/tests/it/orca_omp_script.rs`, with its `mod` line in `crates/harnx/tests/it/main.rs`
- Modify: `crates/harnx/tests/it/tmux_e2e.rs`
- Modify: `.config/affected.toml` (a rule that `example_config/orca/**` affects `harnx`; copy the form of the `example_config/credential-tools/**` rule)
- Modify: `docs/README.md` ("Use Harnx" table), `docs/cli/usage.md` (examples and the paragraphs after them), `docs/tui-guide.md` (the TUI mode bullet, which says the TUI needs no prompt)

**Interfaces:**
- Consumes: the `prompt --tui [--draft]` command line from Task 2

- [ ] **Step 1: Write the script tests**

`orca_omp_script.rs`, `#[cfg(unix)]`. A stand-in harnx, a small shell script in a temp directory, prints `coding/coder` and `pantheon/atlas` for `--list-assistant-agents`, and otherwise prints each argument NUL-terminated. Point `HARNX_BIN` at it. Every child gets a time limit.

- `reports_a_version_orca_accepts`: `--version` prints `omp/19.3.0`.
- `lists_agents_as_models_over_acp`: write `initialize`, `session/new` and `session/set_config_option` (value `pantheon/atlas`) as JSON lines to `acp --session-dir X`. The replies have ids 1 to 3. `protocolVersion` is 1. The option with `category` `model` lists the values `harnx/choose`, `coding/coder`, `pantheon/atlas`. Its `currentValue` is `harnx/choose`, then `pantheon/atlas`. The process exits when stdin closes.
- `refuses_chat_prompts`: `session/prompt` gets an error with code -32601 that mentions Orca's terminal mode.
- `launch_translates_orca_arguments`, one case per row:

| Arguments | `ORCA_OMP_PREFILL` | harnx receives |
|---|---|---|
| `--model coding/coder --config F -- "- a\n- b"` | unset | `prompt --tui -a coding/coder -- "- a\n- b"` |
| `--extension F --config F` | unset | `prompt --tui` |
| `--model harnx/choose -- hi` | unset | `prompt --tui -- hi` |
| `--model=coding/coder --thinking high` | `issue text` | `prompt --tui --draft -a coding/coder -- "issue text"` |

- `finds_harnx_without_the_shell_path`: with `HARNX_BIN` unset, `PATH` holding only python, and the stand-in at `$HOME/.cargo/bin/harnx`, the launch reaches it. With no harnx anywhere, it exits nonzero and stderr mentions `HARNX_BIN`.

- [ ] **Step 2: Run them and see them fail**

Run: `cargo nextest run -p harnx -E 'test(/orca_omp_script/)'`
Expected: every test fails because the script doesn't exist.

- [ ] **Step 3: Write `example_config/orca/omp`**

Follow the spec's table. Start harnx with `os.execv(harnx, ["omp", ...])`. When listing agents, give harnx no stdin: it waits for an open stdin to close before listing. Parse only the arguments before `--`, and accept both `--flag value` and `--flag=value`. Start from the working test script at `docs/superpowers/plans/2026-12-26-orca-omp-test-script.py`, without its logging and its `models` and `config` commands, which Orca didn't use.

Run Step 2 again. Expected: all pass.

- [ ] **Step 4: Write the end-to-end test**

`orca_omp_launch_sends_the_first_message` in `tmux_e2e.rs`, `#[cfg(unix)]`, using `setup_retry_tmux_session` with one mock turn that replies `ORCA_LAUNCH_REPLY`. Run in tmux, with `HARNX_BIN` set to `harnx_bin`:

`<repo>/example_config/orca/omp --model <RETRY_AGENT_NAME> --config /dev/null -- <shell_escape("- first \"item\"\n- second item")>; echo TUI_EXITED`

Assertions:
- The screen shows `ORCA_LAUNCH_REPLY`, and no line that is exactly `TUI_EXITED`.
- The user message in the mock's request log contains `- first "item"\n- second item`.

If tmux's `send_text` can't carry the newline, write the command to a script file in the temp directory and run that.

Run: `cargo build --workspace`, then `cargo nextest run -p harnx -E 'test(/orca_omp_launch/)' --stress-count=20`
Expected: 20 of 20 pass and the output has no `skipping` line. tmux needs Unix sockets, so if the sandbox blocks them, say so and rerun outside it.

- [ ] **Step 5: Write the docs and changeset**

`docs/orca.md`, titled `Use harnx in Orca`: copy the script somewhere permanent, set the OMP command to its full path, set the mode to CLI and permissions to "Use OMP's own settings", choose an agent in the model menu, and make OMP the default. Include the spec's known limits, and say the script was checked with Orca 1.4.323.

In `docs/cli/usage.md`, add the example `harnx prompt --tui -a agent1 -- Fix the bug  # Open the TUI and send this first` and one paragraph with the behavior from the spec, including `--draft`.

`.changeset/prompt-tui.md`, front matter `harnx: minor`: `harnx prompt --tui` opens the TUI and sends the prompt, `--draft` leaves it in the composer, and `docs/orca.md` explains how to use both to run harnx in Orca.

- [ ] **Step 6: Check and commit**

Run: `python3 scripts/check_changesets.py`
Expected: exits 0.

```bash
git add example_config/orca/omp crates/harnx/tests/it/main.rs crates/harnx/tests/it/orca_omp_script.rs crates/harnx/tests/it/tmux_e2e.rs .config/affected.toml docs/orca.md docs/README.md docs/cli/usage.md docs/tui-guide.md .changeset/prompt-tui.md
git commit -m "feat: run harnx in Orca through an omp script"
```

### Task 4: Orca's session history

Nice to have. If it doesn't work in Orca at Task 6, revert the script commit and ship the rest.

**Files:**
- Modify: `crates/harnx/src/cli.rs` (`ListSubcommands::Sessions` takes `ListSessionsArgs { json: bool }`), `crates/harnx/src/main.rs` (`run_list_sessions`, `remote_list_outcome`)
- Modify: `crates/harnx-runtime/src/config/session_meta.rs` (`parent_session_id: Option<String>`; `pub fn directory(&self) -> Option<&str>`) and `session_ops_split.rs` (`listed_session_to_meta`)
- Modify: `example_config/orca/omp`, `crates/harnx/tests/it/orca_omp_script.rs`, `docs/orca.md`, `docs/cli/usage.md`
- Create: `.changeset/list-sessions-json.md`

- [ ] **Step 1: `list sessions --json`, test first**

`directory()` picks the context with the latest `observed_at` that has a repository and returns its `worktree_root`; with no repository, the latest `working_directory`; with no contexts, `None`. Test those three cases, that `listed_session_to_meta` copies the parent, and that the JSON has every field in the spec, with `null` for missing ones and `[]` for no sessions. Plain output doesn't change. Commit: `feat(cli): add --json to list sessions`.

- [ ] **Step 2: The sync, test first**

The stand-in harnx answers `list sessions --json` from a file. Tests run `omp sync-harnx-sessions` directly:

- `sync_writes_a_file_orca_can_read`: exact records, mode 0600.
- `sync_leaves_out_sessions_orca_cannot_open`: a sub-agent, no folder, a missing folder, and an ID that isn't a plain file name.
- `sync_removes_only_its_own_stale_files`: a stale `harnx/old.jsonl` goes, `other/keep.jsonl` stays, and a failing harnx removes nothing.
- `orca_calls_sync_in_the_background`: `--version` returns while the stand-in's listing is blocked, and the file appears once it is released.
- `launch_keeps_syncing_until_harnx_closes`: a change made just before the stand-in exits reaches the file.
- `resume_reopens_the_session`: `--resume <file> --config F` gives `prompt --tui -a coding/coder -s <id>`; a file that isn't ours exits nonzero and names the file.

- [ ] **Step 3: Docs and changeset, then commit**

Commit: `feat: show harnx sessions in Orca's session history`.

### Task 5: Status that Orca accepts

**Files:**
- Modify: `crates/harnx-tui/src/terminal_status.rs` (`osc_bytes` line 45, and its tests)
- Modify: `docs/development/tui.md` (invariant 2), `docs/configuration/behavior.md` (the "Error state renders" paragraph)
- Create: `.changeset/orca-interrupted-status.md`

- [ ] **Step 1: Change the tests**

Both `Interrupted` and `Error` now send `{"state":"done","interrupted":true}`. The exact bytes are:

```rust
b"\x1b]9;4;0\x1b\\\x1b]9999;{\"state\":\"done\",\"interrupted\":true}\x1b\\" // Interrupted
b"\x1b]9;4;2\x1b\\\x1b]9999;{\"state\":\"done\",\"interrupted\":true}\x1b\\" // Error
```

Update every assertion on `{"state":"interrupted"}` in the file (lines 375, 389, 683, 701, 772, 802 and 1041), and the comments beside them. Any test that detects a plain `Done` by searching for `"state":"done"` must search for the full `{"state":"done"}`.

- [ ] **Step 2: Run them and see them fail**

Run: `cargo nextest run -p harnx-tui -E 'test(/terminal_status/)'`
Expected: the interrupted and error tests fail on the old payload.

- [ ] **Step 3: Change `osc_bytes` and run again**

The comment says why: Orca discards a payload whose state isn't `working`, `blocked`, `waiting` or `done`, and reads `interrupted` only next to `done`.

Expected: all pass.

- [ ] **Step 4: Update both docs and add the changeset**

The changeset is `harnx: patch`: Orca now shows interrupted and failed turns as interrupted instead of leaving the previous status in place.

- [ ] **Step 5: Commit**

```bash
git add crates/harnx-tui/src/terminal_status.rs docs/development/tui.md docs/configuration/behavior.md .changeset/orca-interrupted-status.md
git commit -m "fix(tui): report interrupted turns in a form Orca accepts"
```

### Task 6: Verify and deliver

- [ ] **Step 1:** Run every command in `docs/development/verification.md`, with `--stress-count=20` for the tests added in Tasks 1 and 3. Run independent commands at the same time.
- [ ] **Step 2:** Try it in Orca with the developer, using the built binary: a worktree with a prompt, one from a linked issue, one with "Choose in harnx", and an interrupted turn. Check that the session history lists the new sessions and reopens one. Check that Orca shows the worktree as working during a turn and interrupted after the last one. Correct `docs/orca.md` if anything differs.
- [ ] **Step 3:** Run the `independent-review` skill, then `dobesv-dev-workflow:ship`. It squashes, pushes and returns a compare link. It doesn't open a pull request.

## Decisions and learnings

Written from the working session and its notes, the branch's commits and diff, Orca 1.4.323's source, and three code reviews.

### Decisions

- **Pose as OMP.** Devin and Goose were considered; Orca gives neither one a model in a terminal launch. The developer chose OMP after a quick test in Orca. Only OMP's model menu can carry the choice of harnx agent.
- **Use a script, and keep Orca-specific code out of harnx.** The developer proposed a wrapper and a TUI option on `harnx prompt`. The general parts, `prompt --tui` and `list sessions --json`, are useful to other tools too.
- **Copy harnx's session list into OMP's sessions folder.** This replaced writing one file at launch. The developer suggested syncing when Orca runs the script. It also covers sessions started outside Orca.
- **Copy no conversation text.** The agent decided this. Entries hold only the title, agent, folder and last activity, so Orca can't search or preview them.
- **Mark the session read when the first prompt is sent.** The agent decided this, to match what Enter does.
- **Keep the script's name `omp`.** A name such as `harnx-omp` would let Orca's command line deliver prompts of about 430 characters instead of about 100. The agent kept `omp` because Orca also recognizes the agent from the command line. The limit is documented.
- **Refuse `--print`.** Orca uses the default agent to write commit messages. Supporting that with a one-shot prompt was left out as a separate feature. A reviewer found the problem.
- **Name session files by agent and session ID, and date them by last activity.** A reviewer found that IDs repeat across agents, and that Orca picks files by modification time.
- **Run one sync at a time, using a file lock.** An independent review found that overlapping syncs could fail while removing old files.
- **Deferred:** Windows line endings in a draft become double line breaks; waiting syncs repeat the listing; a dead network mount can block later syncs; an entry deleted in Orca's history returns at the next sync; the guide doesn't mention Orca's "Available to install" list.
- **Reopen a tab's session when Orca restarts its terminal.** The design left this out. The developer asked for it after tabs came back to harnx's agent picker. The script now reports the open session to Orca's local server, as OMP's own Orca extension does.
- **Learn the open session from a general option, `harnx prompt --tui --session-file`.** The agent decided this. Matching a tab to a session by folder is ambiguous, and an ID chosen at launch goes stale when the user switches sessions.
- **Use `agent:session_id` as the session's ID in Orca.** The agent decided this. harnx needs both parts to reopen a session, and the ID works before the history sync has written a file. The files' separate `harnxAgent` field is gone.
- **Send `session_start` before harnx opens and `model_select` afterwards.** The agent decided this after trying both events on Orca's server code. `session_start` marks the tab as OMP but also as idle, so it must not arrive during a turn. `model_select` keeps the tab's status, but Orca ignores it until it knows the tab runs OMP.
- **Open harnx even if Orca's settings file is damaged, and leave no temporary folder when harnx is missing.** An independent review found both problems.

### Learnings

- Orca's command line puts an OMP prompt on the launch command only if the whole line has no line breaks and is at most 512 bytes. A wrapper that Orca adds for commands named `omp` uses most of that. It pastes other prompts once the agent looks ready.
- Orca never treats OMP as ready while the terminal shows the alternate screen, where harnx always runs. Pasted launch prompts therefore can't reach harnx.
- Orca accepts only `working`, `blocked`, `waiting` and `done` as OSC 9999 states, and drops the whole message otherwise. harnx's `interrupted` state had never been shown.
- Orca lists sessions by the folder recorded in the file, reopens only those with a message, and can reuse a model list for up to six hours.
- harnx learns a session's folder from its first tool call, so a session can't be placed in a worktree before then.
- `harnx --list-assistant-agents` waits for an open stdin to close, so the script must give it none.
- Orca reopens a session after losing a terminal only if the agent reported one to its local server. OSC 9999 can't carry a session, but later OSC 9999 states keep the one already reported.
- Tabs that seemed to be put to sleep had lost their terminals: Orca's log showed its terminal host stopping, which ends every tab. Why it stops is unknown.
- Orca rewrites its server's address in a file when it restarts, while a running terminal's environment keeps the old one.
- The tmux tests skip without failing when Unix sockets are blocked, so a pass counts only if the output has no `skipping` line.

### Not verified at delivery

In the real Orca app, a launch from its command line sent a short prompt, showed the turn as done, and wrote the session file. A multi-line prompt from the create dialog, a linked-issue draft, reopening from the history panel, and an interrupted turn had not been tried.

For reopening after a lost terminal, Orca saved the right session for a live tab, and its resume command opened that session in a separate terminal. No tab had yet lost its terminal and come back with this version.
