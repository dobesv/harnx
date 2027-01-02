# Cover an existing token file and an older program in harnx-review plugin setup: work summary

Written at delivery from the conversation in which the developer first tried the merged plugin, and from the branch's diff; no plan was written before the work.

## Goal

The `harnx-review` plugin for Claude Code and Codex had just merged. The developer installed it from a checkout on a machine that already ran harnx-review with harnx, and asked the agent to make a plan review link. Getting the first link took three attempts, and the developer asked whether the setup instructions needed to say more. This change closes the gaps that try showed in the plugin's `setup` skill and README.

## What was done

- **Setup skill, token step.** When the default token file is missing, the skill now asks whether the user already keeps a token file for harnx-review elsewhere, and says how to use it: link the default path to it, or set `HARNX_REVIEW_GITHUB_TOKEN_FILE` in the environment the harness starts with. Before, it went straight to making a new token. The existence check is now `ls -lL`, so that a linked file shows the mode of the file it points to.
- **Setup skill, server check.** A `github_token_unavailable` answer that names no path is read as a program older than the plugin, to be replaced as in step 1. The reconnect step names the server as Claude Code's `/mcp` lists it, `plugin:harnx-review:harnx-review`.
- **Plugin README.** The same token note, the Claude Code setting that the store read grant uses (`sandbox.filesystem.allowRead` in `~/.claude/settings.json`), and the server's `/mcp` name.
- **Changeset.** One patch entry for the skill change.

## Verification

The repository's pipeline passed on the final tree: workspace build, binaries build, format check, Clippy with warnings denied, `cargo xtask test`, the quality gate and the changeset check. The change is Markdown only, so the independent model review was skipped: its reviewer does not read Markdown.

The skill text itself was not run again in a fresh session after the edit.

## Decisions

- **Ask about an existing token file; don't name a harnx location for it.** The first draft of the note said that harnx users keep the token in harnx's data directory. Checking the repository's documentation showed no such convention: that location was the developer's own setup. Decided by the agent. The skill also tells the agent not to search for the file, in line with its rule never to open the token file.
- **Detect an old program by the error message, not by a second `--help` check.** The setup check for a new enough program looks for `--mcp-stdio`, which a build from just before the plugin merged also has. The current program's `github_token_unavailable` message names the default token path and the older one names none, so the answer table uses that. Alternative considered: a stricter check in step 1, rejected because `--help` shows nothing else that tells the two builds apart. Decided by the agent.
- **Leave the restart advice as it is.** The read grant for the store took effect without a restart, and the skill already says to run the check again first and to restart only if it still fails. Decided by the agent.
- **Leave reply delivery out.** The try also showed that a reviewer's reply in a thread does not wake the waiting agent; only a submit does. The developer deferred that, because other work on the review workflow was in progress.
- **Not changed here, still open:** whether a review of local plan files should need a GitHub token at all, and whether the program should pick up a plan directory created after it starts.

## Learnings

- A user who installs the plugin after building `harnx-review` from an older checkout gets a program that starts, serves the tools and fails only on the token. Rebuilding with `cargo xtask install harnx-review` from an up-to-date checkout fixes it, and the server must be reconnected afterwards.
- In Claude Code, `/mcp reconnect harnx-review` finds nothing: a plugin's server is named `plugin:<plugin>:<server>`.
- Adding the store to `sandbox.filesystem.allowRead` took effect for the next sandboxed command, with no restart of Claude Code.
- `ls -l` on a linked token file shows the link's own mode, which would have made the skill offer a needless `chmod`.
