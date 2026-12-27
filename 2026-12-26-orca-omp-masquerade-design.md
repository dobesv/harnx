# Run harnx in Orca as "OMP" (issue #3789)

## Intent

Orca doesn't support harnx. The developer wants to pick harnx from Orca's agent list
when creating a worktree, choose which harnx agent runs, and make it the
default.

## Goals

- Choosing "OMP" in Orca opens a terminal running the harnx TUI.
- Orca's model menu for OMP lists the harnx agents, and the choice is used.
- A prompt entered in Orca is sent. A draft, such as linked issue text, waits
  in the composer.
- The worktree's status is right after an interrupted or failed turn.
- Nice to have: harnx sessions appear in Orca's Agent Session
  History panel and can be reopened there. If this proves fiddly in Orca, drop it
  and ship the rest.

## Non-goals

- Orca's chat view.
- Reopening harnx tabs by itself after an Orca restart, or showing the prompt
  and last reply in Orca's sidebar.
- Setting harnx's model or thinking level from Orca. The menu picks an agent.
- Orca- or OMP-specific code in the harnx binaries.
- Windows. macOS should work but is untested.

## Approaches

1. **Pose as OMP with a script (chosen).** Orca lists OMP's models and passes
   the choice to a terminal launch, so agents can stand in for models.
2. **Pose as Devin with a symlink.** Simpler, but Orca passes Devin no model in
   a terminal, so the harnx agent would be fixed in settings.
3. **Pose as Goose.** Orca shows none of Goose's agents, gives it no model in a
   terminal, and types the prompt in after startup.

## What was tested

With Orca 1.4.323 on Linux and a throwaway script: the menu listed the harnx
agents, choosing `pantheon/sisyphus` opened the TUI on it, and Orca showed the
worktree as done after a turn. Not seen yet: the working status during a turn,
a sent prompt, and a draft.

## Behavior

### `harnx prompt --tui [--draft] [TEXT]...`

- Opens the TUI, sends TEXT as the first message, and stays open.
- With `--draft`, TEXT waits in the composer. `--draft` needs `--tui`.
- `-a`, `-s`, `-m` and the other session options work as they do for the TUI.
- With an agent and no `-s`, it starts a new session, as `harnx prompt` does.
  Plain `harnx -a <agent>` opens the session picker, which would hold TEXT back.
- With no TEXT it opens an empty composer and doesn't read stdin.
- TEXT is sent as a message even if it starts with `.`, because issue text from
  Orca must not run a harnx command.
- If the TUI opens on a dialog, such as the agent picker, TEXT waits in the
  composer and is still there after the choice.
- Without a terminal it fails with the existing "No TTY for TUI" error.
- `--file` with `--tui` is an error for now.
- `harnx prompt` without `--tui` doesn't change.

### The `omp` script

`example_config/orca/omp`, Python 3 with the standard library only. Users copy
it and set Orca's OMP command to its full path. The name must stay `omp`.

| Orca runs | The script |
|---|---|
| `omp --version` | prints `omp/19.3.0`. Orca needs 17.0.5 for the menu, and treats lists from before 19.3.0 as possibly incomplete |
| `omp acp [--model M] --session-dir D` | answers `initialize`, `session/new` and `session/set_config_option` with the agent menu, and refuses anything else |
| `omp [--model M] [--config F] [--extension F] [-- TEXT]` | becomes `harnx prompt --tui [-a M] [-- TEXT]` |
| the same with `ORCA_OMP_PREFILL` set and no TEXT | becomes `harnx prompt --tui --draft [-a M] -- "$ORCA_OMP_PREFILL"` |

- The menu starts with "Choose in harnx", the default, which passes no agent and
  so opens harnx's own picker. The rest come from `harnx --list-assistant-agents`.
- It replaces itself with harnx under the process name `omp`, which is how Orca
  recognizes the agent.
- It finds harnx from `HARNX_BIN`, then `PATH`, then `~/.cargo/bin/harnx`, because
  Orca may not have the user's shell `PATH`.
- It ignores options it doesn't know. If harnx is missing or fails, it says so on
  stderr and exits with an error.

### Session history

Orca builds the panel from the session files in OMP's sessions folder, places each
under the worktree that contains its `cwd`, and reopens one with
`omp --resume <file>`. The script keeps a copy of harnx's session list there
(the developer's suggestion, 2026-12-26; it replaces a file written at launch).

- `harnx list sessions --json` prints an array of `agent`, `session_id`, `title`,
  `updated_at`, `parent_session_id` and `directory`. `directory` is the Git worktree
  of the latest folder a tool worked in, or that folder outside Git.
- The script writes `harnx/<session id>.jsonl` under `$ORCA_OMP_SOURCE_AGENT_DIR/sessions`,
  or `~/.omp/agent/sessions`: ID, folder, last activity, agent as the model, title (or
  the agent's name), and one assistant message saying it is a harnx session. Orca only
  offers to reopen sessions with a message. No prompt text is copied.
- It leaves out sub-agent sessions, sessions with no folder yet, and folders that
  don't exist on this machine. It keeps the 500 most recent, and removes its files for
  the rest. It touches nothing outside `harnx/`.
- It syncs in the background, so Orca never waits: on every call, unless the last
  sync was under 30 seconds ago, and every minute while a harnx it launched is open,
  with a last sync when that harnx closes.
- `--resume <file>` reopens that agent and session in the harnx TUI.
- If a sync fails, harnx still starts.

### Terminal status

Orca accepts only `working`, `blocked`, `waiting` and `done` as OSC 9999 states.
harnx sends `{"state":"interrupted"}` for interrupted and failed turns, which
Orca discards. Send `{"state":"done","interrupted":true}` for both instead. The
OSC 9;4 progress codes don't change.

## Known limits

- The real OMP can't be used in Orca at the same time.
- Orca's command-line tool lists the agent as "unknown terminal", because harnx's
  status has no agent name. The tab still shows OMP's icon.
- An Orca update can change what it expects from OMP and break the script.
- Orca's Chat option for OMP doesn't work.

## Left to the builder

Where the initial text is stored and when in TUI startup it is sent. The change
also needs changesets, the CLI usage docs, a short Orca page, and updates to the
docs that describe the old status payload.
