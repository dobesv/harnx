---
name: setup
description: "Use when the user wants to set up, check or upgrade harnx-review, or when its tools are missing, its GitHub token is unavailable, or the wait command can't read the review store."
---

# Setting up harnx-review

The plugin starts a `harnx-review` program that it doesn't contain. Setup
installs the program and its review page, checks that it has a GitHub token, and
checks that sandboxed commands can read its review store. Do the steps in order
and skip what already works.

## Rules for every step

- Ask the user before you change anything outside the project, such as an
  install, a new directory or a settings file. Say what will change.
- Never open, print or copy the GitHub token file, and never ask the user to
  paste the token into the chat.
- Never give the agent write access to the review store, and never suggest it.
  The server runs outside the sandbox and is the only writer. An agent that
  could write the store could change what reviews say.
- "Outside the sandbox" means `dangerouslyDisableSandbox: true` in Claude Code,
  and an escalation request with a one-line reason in Codex. The user approves
  each one. If your commands don't run in a sandbox, run them as usual.

## 1. The program and its review page

Run this in the sandbox:

```sh
command -v harnx-review && harnx-review --help | grep -e --mcp-stdio
```

If it prints a path and a line with `--mcp-stdio`, the program is installed and
new enough. If it prints an error or nothing, the sandbox may be hiding the
program or stopping it: run the same command outside the sandbox before you
decide anything. If it prints only a path and no error, the program is too old
and needs `--upgrade` below.

However the program was installed, also check that the review page is there.
Without it the server starts and makes links, but they open no review. Look for
`index.html` with `ls` outside the sandbox, in the first of these that applies:

- the directory that `HARNX_REVIEW_WEB_ASSETS` or the server's `--web-assets`
  option names;
- `$HARNX_DATA_DIR/review-web-assets`;
- `$XDG_DATA_HOME/harnx/review-web-assets`;
- Linux: `~/.local/share/harnx/review-web-assets`; macOS:
  `~/Library/Application Support/harnx/review-web-assets`.

If the program is new enough and the page is there, go to step 2. If only the
page is missing, ask how the program was installed. If it was built from source,
have the user run `cargo xtask install harnx-review` in an up-to-date harnx
checkout, which builds the program and the page together. Otherwise use the
script with `--upgrade`.

To install, tell the user that the script downloads the latest harnx release
from GitHub, puts `harnx-review` in `~/.local/bin` and puts the review page in
harnx's data directory. When they agree, run it outside the sandbox:

- Claude Code: `"${CLAUDE_PLUGIN_ROOT}/scripts/install.sh"`
- Codex: `../../scripts/install.sh`, resolved from the directory of this
  `SKILL.md`

Add `--upgrade` to replace an installed version. It can replace a newer program
built from source with an older release, so ask first if the user built theirs.
Add `--bin-dir DIR` to install somewhere else. Then act on what it prints:

- The directory is not on `PATH`, or another `harnx-review` comes first: the
  harness can't start the new program until the user fixes the `PATH` it is
  started with. Tell them which directory to add or which copy to remove.
- The release is too old, or there is none for this platform: show the user the
  commands it printed, which build the program and the page from source. That
  takes several minutes and needs Rust, Node.js, Corepack and pnpm. `cargo install`
  alone isn't enough, because it doesn't build the page.
- Any other failure: tell the user which step failed.

Then repeat both checks. Don't go on until the program has `--mcp-stdio` and the
page's `index.html` exists.

## 2. The GitHub token

The server reads the token from the file that `HARNX_REVIEW_GITHUB_TOKEN_FILE`
names. Without that variable, the file is:

- Linux: `harnx-review/github-token` in `$XDG_CONFIG_HOME`, or in `~/.config`
  when that isn't set;
- macOS: `~/Library/Application Support/harnx-review/github-token`.

Codex passes these variables, `XDG_DATA_HOME` and `HARNX_DATA_DIR` to the server
only if the user's own server entry lists them in `env_vars`. If the user sets
any of them, show them the Codex entry in the plugin's `README.md`, two
directories above this `SKILL.md`.

Check it with `ls -lL FILE` outside the sandbox, since a sandbox may hide it.
That shows whether the file exists and its mode without reading it, and follows
a link to the file it points to. If the mode isn't `-rw-------`, offer to run
`chmod 600 FILE`.

If the file doesn't exist, ask whether the user already keeps a token file for
harnx-review somewhere else, as someone who runs it with harnx may. Don't look
for one yourself. To use that file, the user does one of these in their own
terminal, with its path as `TOKEN_FILE`:

- link the default path to it. On Linux:

  ```sh
  mkdir -p ~/.config/harnx-review
  ln -s TOKEN_FILE ~/.config/harnx-review/github-token
  ```

- set `HARNX_REVIEW_GITHUB_TOKEN_FILE` to its path in the environment the
  harness is started with.

Otherwise, ask the user to create the file in their own terminal:

1. Make a GitHub personal access token at
   https://github.com/settings/personal-access-tokens. It needs read access to
   Contents and Pull requests on the repositories to review. The
   [harnx-review README](https://github.com/dobesv/harnx/blob/main/crates/harnx-review/README.md#run-the-foundation)
   says what each is used for.
2. Save it. These are the commands for Linux; on macOS, use the path above. The
   last one waits for the token: paste it, press Enter, then Ctrl-D.

   ```sh
   mkdir -p ~/.config/harnx-review
   touch ~/.config/harnx-review/github-token
   chmod 600 ~/.config/harnx-review/github-token
   cat > ~/.config/harnx-review/github-token
   ```

Wait until the user says it is done, then check the file again.

## 3. Plans (Claude Code only)

Claude Code's plan mode writes plans to `~/.claude/plans`. The server can show
them only if that directory exists when it starts. If it doesn't exist and the
user wants to review such plans, create it with `mkdir -p ~/.claude/plans`
outside the sandbox. In Codex, only files in the directory the session was
started in can be reviewed.

## 4. Restart and check the server

Skip the restart if you changed nothing in steps 1 to 3 and the tools are
there. Otherwise ask the user to reconnect the server, since it looks for
the review page, the token and the plan directory only when it starts:

- Claude Code: run `/mcp`, choose the plugin's server, listed as
  `plugin:harnx-review:harnx-review`, and reconnect it. If it isn't listed, or
  `PATH` changed, restart Claude Code.
- Codex: restart Codex.

Then call `reviews_feedback` for a review that doesn't exist:

```json
{"repo_id": 1, "head_sha": "0000000000000000000000000000000000000000", "generation": "setup-check"}
```

| Answer | Meaning |
| --- | --- |
| `session_not_linked` | The server runs and GitHub accepted the token. This is the answer you want. |
| `initializing` | The server is still starting. Call it again after a few seconds. |
| `github_token_unavailable` | The server can't read the token file. Go back to step 2. The message names the default path. If it names no path, the program is older than this plugin and has no default: replace it as in step 1, then reconnect the server. |
| `github_identity_failed` | GitHub rejected the token or didn't answer. The user should check the token and the network, then reconnect the server. |
| The tool is missing | The server didn't start. Go back to step 1, then ask the user what the harness shows for it. |

## 5. Read access to the review store

`harnx-review wait` runs in the agent's sandbox and must be able to read the
store. The server creates the store when it first starts, so do this after
step 4. The store is the directory that `HARNX_REVIEW_STORE_DIR` or the server's
`--store-dir` names. Without them it is:

- Linux: `harnx-review/store` in `$XDG_DATA_HOME`, or in `~/.local/share` when
  that isn't set;
- macOS: `~/Library/Application Support/harnx-review/store`.

Run this in the sandbox, with the store's absolute path as `STORE`. It waits one
second for a review that doesn't exist:

```sh
harnx-review wait --store-dir STORE --url-base http://127.0.0.1/ --repo-id 1 \
  --head-sha 0000000000000000000000000000000000000000 --timeout-seconds 1
```

- Exit code 3: the store can be read.
- Exit code 1, "can't read the review store": run `ls -ld STORE` outside the
  sandbox. If that finds no directory either, the path is wrong or the server
  hasn't started. If it finds one, the sandbox hides it.
- The command isn't found or can't be run, but step 1 found it outside the
  sandbox: the sandbox hides the program. Its directory needs read access too.

When the sandbox hides a directory, propose read access to that directory alone:

- Claude Code: add its absolute path to `sandbox.filesystem.allowRead` in
  `~/.claude/settings.json`. Show the user the line and edit the file only when
  they agree. Keep everything else in the file as it is.
- Codex: ask the user to add read access to the directory in the sandbox or
  permission settings in `~/.codex/config.toml`. Don't edit that file yourself.

Then run the command again. If it still fails, ask the user to restart the
session and try once more.

For a plan review, `wait` also reads the plan files, to say whether a commented
file has changed since. If plan-mode plans are reviewed in Claude Code, run
`ls ~/.claude/plans` in the sandbox. If that fails but the directory exists,
propose read access to it in the same way. Do the same for any other directory
the server was given with `--plan-dir`.

Last, if your commands run in a sandbox, run `test -w STORE` there. If it
succeeds, sandboxed commands can write the store. Tell the user, and suggest that
they remove the setting that allows it. Skip this check when your commands don't
run in a sandbox: it always succeeds then.
