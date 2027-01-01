# harnx-review plugin

This plugin lets Claude Code and Codex open a pushed branch or a set of plan
files for review in your browser. You comment on the page and submit, and the
agent reads your comments, answers them and waits for the next round. It needs
neither harnx nor NATS.

It has two skills:

- `review` makes a review link, waits for your comments and answers them.
- `setup` installs what the plugin needs and checks that it works.

The plugin configures the `harnx-review` MCP server but doesn't contain the
program. Run `setup` after you install the plugin.

## Install

Claude Code:

```text
/plugin marketplace add dobesv/harnx
/plugin install harnx-review@harnx
```

Codex:

```sh
codex plugin marketplace add dobesv/harnx
codex plugin add harnx-review@harnx
```

Start a new session and ask the agent to set up harnx-review.

## What setup does

Setup asks before it changes anything outside your project.

1. It installs `harnx-review` and its review page with
   [`scripts/install.sh`](scripts/install.sh), and checks that both are there.
2. It checks that your GitHub token file exists. You create the token and save
   it yourself; the agent never reads it. If you already keep a token file for
   harnx-review somewhere else, link the default path to it or set
   `HARNX_REVIEW_GITHUB_TOKEN_FILE`, as under
   [Defaults and how to change them](#defaults-and-how-to-change-them).
3. In Claude Code, it offers to create `~/.claude/plans`, so that plan mode's
   plans can be reviewed.
4. It has you restart the server and checks that it answers.
5. It checks that sandboxed commands can read the review store, and proposes
   read access when they can't. In Claude Code, that is the store's path in
   `sandbox.filesystem.allowRead` in `~/.claude/settings.json`. The agent must
   not have write access: the server runs outside the sandbox and is the only
   writer.

## The install script

`scripts/install.sh [--upgrade] [--bin-dir DIR]` runs on Linux (x86-64 and
ARM64) and on macOS (Apple silicon). It needs `curl`, `tar`, and `sha256sum` or
`shasum`. `harnx-review` itself needs `git` on `PATH`.

It downloads the latest harnx release, puts `harnx-review` in `~/.local/bin` and
puts the review page in `review-web-assets` in harnx's data directory. That is
`$HARNX_DATA_DIR`, or `harnx` in `$XDG_DATA_HOME`, or `~/.local/share/harnx`
(`~/Library/Application Support/harnx` on macOS). If `harnx-review` is already
on `PATH`, it only prints the version, and says if the page is missing, unless
you pass `--upgrade`. An upgrade prints the installed version and the release's.
A source build can have the same version number as an older release.

Releases have no checksum file or signature. The script checks each download
against the SHA-256 digest that GitHub's API lists for it. That catches a damaged
download, but not a release that was replaced on GitHub.

The plugin needs a `harnx-review` with the `--mcp-stdio` option. The script
installs nothing when the latest release doesn't have it. Until a release does,
build the program and the page from source. This needs Rust, Node.js, and
[Corepack](https://github.com/nodejs/corepack) with its pnpm shim on `PATH`:

```sh
git clone https://github.com/dobesv/harnx
cd harnx
cargo xtask install harnx-review
```

It puts the program in Cargo's bin directory and the page in the
`review-web-assets` directory above. It also rebuilds and installs harnx's own
web page. `cargo install` builds only the program, and
without the page review links open no review. The page from an older release may
not match a program built from newer source.

## Windows

The script doesn't run on Windows. From the
[releases page](https://github.com/dobesv/harnx/releases):

1. Unpack `harnx-review-<version>-<target>.zip` into a directory on your `PATH`.
   The target is `x86_64-pc-windows-msvc` or `aarch64-pc-windows-msvc`.
2. Unpack `harnx-review-web-assets-<version>.zip` into
   `%APPDATA%\harnx\review-web-assets`, so that `index.html` is directly in it.
3. Save your GitHub token in `%APPDATA%\harnx-review\github-token`.

The review store is `%LOCALAPPDATA%\harnx-review\store`. The wait command that
the tools return is written for a POSIX shell, such as Git Bash. The Claude Code
entry passes `${HOME}/.claude/plans`, so `HOME` must be set.

## Defaults and how to change them

| What | Default on Linux | Option | Variable |
| --- | --- | --- | --- |
| GitHub token file | `~/.config/harnx-review/github-token` | `--github-token-file` | `HARNX_REVIEW_GITHUB_TOKEN_FILE` |
| Review store | `~/.local/share/harnx-review/store` | `--store-dir` | `HARNX_REVIEW_STORE_DIR` |
| Directories for plan files | The one the session was started in and, in Claude Code, `~/.claude/plans` | `--plan-dir`, repeatable | None |

On Linux, the first two follow `XDG_CONFIG_HOME` and `XDG_DATA_HOME`.

In Claude Code, the server gets the environment Claude Code was started with, so
you can set the variables there. To change the options, disable the plugin's
server in `/mcp`, where it is listed as `plugin:harnx-review:harnx-review`, and
add your own:

```sh
claude mcp add --scope user harnx-review -- \
  harnx-review --mcp-stdio --store files --plan-dir "$HOME/plans"
```

In Codex, an entry with the same name in `~/.codex/config.toml` replaces the
plugin's. Codex passes only a few variables to MCP servers, so name in
`env_vars` any others you rely on, including `XDG_CONFIG_HOME`, `XDG_DATA_HOME`
and `HARNX_DATA_DIR`:

```toml
[mcp_servers.harnx-review]
command = "harnx-review"
args = ["--mcp-stdio", "--store", "files", "--plan-dir", "/home/me/plans"]
env_vars = ["XDG_CONFIG_HOME", "XDG_DATA_HOME"]
```

If you move the store, let the agent's sandbox read the new directory, but not
write it. The
[harnx-review README](https://github.com/dobesv/harnx/blob/main/crates/harnx-review/README.md#use-from-an-mcp-client-no-harnx)
describes the tools, the store and the wait command in full.

## Files for plugin maintainers

Both harnesses share `skills/` and `scripts/`, but each has its own manifest and
server entry:

- Claude Code reads `.claude-plugin/plugin.json` and `.mcp.json`.
- Codex reads `.codex-plugin/plugin.json`, which names `./mcp.json`. Without that
  line Codex loads `.mcp.json`, and it doesn't expand the `${HOME}` in it.

Codex's documentation now prefers a `plugin.json` in the plugin's root and calls
`.codex-plugin/` a compatibility location. Codex 0.180.0 loads it.
