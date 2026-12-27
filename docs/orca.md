# Use harnx in Orca

[Documentation](README.md)

[Orca](https://github.com/stablyai/orca) runs coding agents in Git worktrees,
but it can't run agents it doesn't know, and it doesn't know harnx. This guide
sets up a small script that takes the place of one agent Orca does know, OMP (Oh
My Pi). Afterwards you can:

- pick harnx when you create a worktree, or make it your default agent
- choose a harnx agent from Orca's model menu
- have the prompt you typed in Orca sent for you
- find and reopen your harnx sessions in Orca's Agent Session History panel
- return to the same session when Orca restarts a terminal

Everything else about harnx stays the same: your agents, models, tools and
sessions are the ones you use outside Orca. If you use the real OMP in Orca, this
setup isn't for you, because it replaces it.

The script was checked with Orca 1.4.323 on Linux. macOS should work but is
untested, and Windows isn't supported.

## Before you start

You need Python 3 and a harnx that has `harnx prompt --tui --session-file` and
`harnx list sessions --json`. Check both, and that harnx finds your agents:

```sh
harnx prompt --help | grep -e --session-file
harnx list sessions --help | grep -e --json
harnx --list-assistant-agents
```

The last command prints the names that will appear in Orca's menu. If it prints
nothing, [define an agent](agent-guide.md) or [install a package](packages.md)
first.

## Set it up

1. Install [the script](../example_config/orca/omp). Keep the name `omp`,
   because Orca recognizes the running agent by it.

   ```sh
   mkdir -p ~/.local/share/harnx/orca
   curl -fsSL -o ~/.local/share/harnx/orca/omp \
     https://raw.githubusercontent.com/dobesv/harnx/main/example_config/orca/omp
   chmod +x ~/.local/share/harnx/orca/omp
   ```

   From a checkout of this repository, copy `example_config/orca/omp` instead.

2. Check that it runs and finds harnx:

   ```sh
   ~/.local/share/harnx/orca/omp --version   # prints omp/19.3.0
   ~/.local/share/harnx/orca/omp             # opens the harnx TUI
   ```

3. In Orca's settings, open **Agents** and find **OMP**. Set:

   | Setting | Value |
   | --- | --- |
   | Command | the script's full path, such as `/home/you/.local/share/harnx/orca/omp` (not `~`) |
   | Mode | CLI |
   | Permissions | Use OMP's own settings |
   | Model | a harnx agent, or "Choose in harnx" to pick one each time in harnx |

4. To use harnx for every new worktree, set **Default agent** to OMP. Orca
   also uses the default agent to write commit messages and pull request text,
   which harnx can't do here. Choose another agent for those under **Source
   Control AI defaults**.

5. Create a worktree with OMP selected. A terminal opens with the harnx TUI on
   the agent you chose.

The script looks for harnx in `HARNX_BIN`, then `PATH`, then
`~/.cargo/bin/harnx`. Orca may not have the `PATH` your shell sets up, so if
harnx is somewhere else, link it into `~/.cargo/bin`.

When you update harnx, download the script again to get its fixes too.

## Prompts and drafts

A prompt you enter in Orca is sent as the first message. A draft, such as the
text of a linked issue, waits in the composer for you to edit and send. With
"Choose in harnx", the prompt also waits in the composer until you've picked an
agent.

The script does this with [`harnx prompt --tui`](cli/usage.md), which you can also
use to start harnx from other tools.

## Session history

Orca's Agent Session History panel lists your harnx sessions under the worktree
they last worked in, including sessions started outside Orca. Reopening one
opens it in the harnx TUI.

The script copies the list into OMP's sessions folder, usually
`~/.omp/agent/sessions/harnx`. It does this in the background when Orca runs it,
and every minute while a harnx started from Orca is open. Orca rereads the folder
when you open or refresh the panel, so a change can take a little while to show.

- Each entry has the session's title, agent, folder and last activity. The
  conversation isn't copied, so Orca can't search it or show a preview.
- A session appears after its first tool call, because that is when harnx learns
  which folder it works in.
- Sub-agent sessions and sessions without a named agent are left out. So are
  sessions whose folder isn't on this machine, and all but the 500 most recent.
- To update the list yourself, for example from a timer, run
  `omp sync-harnx-sessions` using the script's full path.

## Restarted terminals

Orca sometimes has to start a terminal again, for example after its terminal
host stops or when it has put an idle tab to sleep. It then runs the script with
the session that was open, and harnx opens that session. If you switch sessions
inside harnx, Orca learns about it within a few seconds.

A tab opens harnx's agent picker instead if no session was open yet, or if the
session has no named agent.

The script tells Orca about the session the way OMP does, through the local
server whose address Orca puts in each terminal's environment. It gets the
session from [`harnx prompt --tui --session-file`](cli/usage.md).

## Limits

- You can't use the real OMP in Orca at the same time.
- `orca worktree create` and `orca agent launch` deliver only a short prompt on
  one line, up to about 100 characters. Orca tries to paste a longer one once it
  sees OMP's composer, which it can't recognize in harnx. harnx then opens
  without the prompt, and the command reports `not-delivered`. Put longer
  instructions in a file and name it in the prompt.
- Orca's chat mode doesn't work, only its terminal mode.
- Orca can't use harnx to write commit messages or pull request text. The script
  refuses, and the error names the setting to change.
- The menu picks an agent. harnx still decides the model and thinking level.
- Orca calls the agent OMP, in its command-line tool too, and the tab shows OMP's
  icon.
- An Orca update can change what it expects from OMP and break the script.

## Troubleshooting

| Problem | What to try |
| --- | --- |
| The model menu says OMP's models haven't loaded, or shows only built-in ones | Run `omp acp < /dev/null` using the script's full path. It prints nothing when harnx can list its agents, and an error when it can't. Then reopen the menu. |
| A new agent is missing from the menu | Orca can reuse a model list for up to six hours. Until it updates, use "Choose in harnx". |
| The terminal says `can't find harnx` | Link harnx into `~/.cargo/bin`, as described above. |
| The terminal says `unexpected argument '--tui'` or `'--session-file'` | That harnx is too old. Check which one the script finds. |
| A restarted tab opens the agent picker | Tabs opened with an older version of the script can't be reopened this way. Pick the session once; Orca remembers it from then on. |
| The history panel is empty | Run `omp sync-harnx-sessions` using the script's full path. It prints an error if harnx can't list its sessions. Then refresh the panel. |

To undo the setup, clear OMP's command in Orca's settings and delete the script
and `~/.omp/agent/sessions/harnx`. Your harnx sessions aren't stored there.
