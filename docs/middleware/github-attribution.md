# GitHub comment attribution footer

[Documentation](../README.md) · [Tool Middleware](../middleware-guide.md)

Mark the GitHub comments that agents post with your token, so readers can tell an agent wrote them.

GitHub shows a comment as written by whoever owns the token. Without a marker, an agent's
reply looks like yours. Harnx ships middleware that appends a footer to the body of
GitHub comments posted through specific tools. The agent never writes the footer, and its
prompt tells it not to.

## What the footer looks like

```markdown
Fixed in 1a2b3c4.

---

<sub>Posted by a coding agent · harnx · pantheon/atlas · claude:claude-opus-5-6</sub>

<!-- coding-agent:v1 {"harness":"harnx","agent":"pantheon/atlas","model":"claude:claude-opus-5-6","session_id":"axmH1A"} -->
```

The visible line is the `<sub>` text. The trailing HTML comment is a hidden, versioned
record that scripts can parse. It holds:

| Key | Value |
| --- | --- |
| `harness` | Always `harnx`. |
| `agent` | The agent's name, package-qualified when it has one (for example `pantheon/atlas`). |
| `model` | The configured model as `client:model`. After a fallback, this can still name the configured model rather than the one that answered. |
| `session_id` | The short local session ID. Never a storage key or credential. |

Unknown values are left out of both the visible line and the JSON. Values in the visible
line are HTML-escaped; the JSON keeps the original text, escaped so it can't end the
comment early.

The middleware adds the footer once. A body that is empty or whitespace only, or that
already ends with a `<!-- coding-agent:v1 … -->` marker (ignoring trailing whitespace),
passes through unchanged, so retries and edits don't stack footers.

GitHub rejects comment bodies longer than 65,536 characters. When adding the footer
would push a body past that, the middleware passes the call through unchanged and the
comment is posted without attribution, rather than failing.

## Covered tools

| Tool | Where it comes from | Middleware entry |
| --- | --- | --- |
| `bash_gh_issue_comment`, `bash_gh_pr_comment`, `bash_gh_pr_reply` | The Pantheon package's `bash_tools/` templates. Outside the package they appear as `pantheon__bash_gh_*`. | `github-attribution`, declared in `packages/{pantheon,coding}/tool_servers/bash.yaml` |
| `github_pr_comment_on_pull_request` | The native `harnx-github-pr-tools` server, registered as `github_pr` by the Pantheon package. Outside the package it appears as `pantheon__github_pr_comment_on_pull_request`. | `github-pr-attribution`, declared in `packages/pantheon/tool_servers/github_pr.yaml` |
| `github_add_issue_comment`, `github_update_issue_comment`, `github_add_reply_to_pull_request_comment`, `github_add_comment_to_pending_review`, `github_pull_request_review_write` | The GitHub MCP server in [`example_config/tool_servers/github-token.yaml`](../../example_config/tool_servers/github-token.yaml), which is disabled by default. | `github-mcp-attribution`, declared in the same YAML |

The `github_*` names come from the server's `--name github` argument
(`harnx-mcp-remote` registers its tools as `<name>_<tool>`), not from the
`github-token.yaml` file name. If you change `--name`, change the entry's `match` to
the same prefix.

Calls with no `body` (a reaction-only `github_add_issue_comment`, or a review method with
no body) are not changed. Other tools, including the read tool `bash_gh_pr_comments`,
are not matched. Of the native `github_pr` write tools only the comment tool is:
`github_pr_update_pull_request` (the description) and
`github_pr_publish_pull_request_artifact` post without a footer.

The Pantheon `bash_gh_*` tools run `gh` with the credentials already in the environment
(`GH_TOKEN`, `GITHUB_TOKEN` or `~/.config/gh`), like the other `bash_gh_*` read tools.
They don't use the `proxy_auth` credential proxy. Where no ambient `gh` credentials
exist, the tools fail with a nonzero `exit_code` and nothing is posted.

The `bash_gh_*` tools return a normal result even when `gh` fails. The agent has to check
`exit_code` to know the post went through; Atlas's prompt says so.

## What isn't covered

The footer depends on agents using these tools. These paths post without one:

- `gh pr comment`, `gh api` (including `gh api graphql`) and other `gh` commands run
  through `bash_exec` or `bash_spawn`.
- `curl` or any other HTTP client.
- PR and issue descriptions (`gh pr create`, `gh issue create`,
  `github_pr_update_pull_request`), pull request artifacts and PR review submission
  (`gh pr review`). Review bodies posted through the GitHub MCP
  `github_pull_request_review_write` tool are covered.
- GitHub MCP servers other than the example config's, or that one while it's disabled or
  called outside the harnx runtime.

Harnx doesn't wrap `gh` or rewrite requests in `proxy_auth`. The shipped prompts steer
agents to the covered tools, and an occasional unattributed comment is accepted.

## Turn it off

There's no global switch or text setting. Remove the entry by name.

For the Pantheon tools, disable `github-attribution` in an agent's front matter:

```yaml
middleware:
  - name: github-attribution
    enabled: false
```

Agent entries resolve after tool-server entries, so this removes the entry for that
agent. It needs an earlier entry to remove: disabling a name that nothing declared
fails with `cannot disable an unknown earlier entry`. During normal agent loading,
this prevents the agent from loading or activating. On the CLI/TUI `use_local_agent`
path, the agent loads, but its tool calls fail instead. Both the Pantheon and Coding
packages declare `github-attribution` in `bash.yaml`, so this works for any agent,
in any package, while either package is installed with its `bash` tool server enabled.
Don't add it where neither is. A disable entry in the global `config.yaml`
resolves before the tool-server entries, so it fails the same way. See
[Configuring middleware](configuration.md) for resolution order.

Disabling `github-attribution` doesn't touch the native
`github_pr_comment_on_pull_request` tool. Its footer comes from a separate entry,
`github-pr-attribution`, declared in `packages/pantheon/tool_servers/github_pr.yaml`.
To send native PR comments without a footer too, disable both:

```yaml
middleware:
  - name: github-attribution
    enabled: false
  - name: github-pr-attribution
    enabled: false
```

`github-pr-attribution` exists only while the Pantheon package is installed with its
`github_pr` tool server enabled, and the same `cannot disable an unknown earlier entry`
rule applies: leave it out of front matter where nothing declares it. An agent that only
posts through the native tool can disable `github-pr-attribution` alone.

For the GitHub MCP server, delete the `github-mcp-attribution` entry from your copy of
`github-token.yaml`. Don't disable it in agent front matter: the example server ships
with `enabled: false`, and a disabled server contributes no middleware, so the disable
entry hits the same `cannot disable an unknown earlier entry` error. Front matter
works only where the server is enabled in every configuration the agent runs with.

If you copy `github-token.yaml` into your configuration, copy
`example_config/tool_servers/middleware/github-mcp-attribution.py` to
`tool_servers/middleware/` next to it too, or delete the entry. The script is read when
tool servers load, even while the server is disabled, and a missing script stops the
tool-server configuration from loading.

To change the footer text, copy the script (`packages/pantheon/middleware/github-attribution.py`
or `example_config/tool_servers/middleware/github-mcp-attribution.py`) and point a
replacement entry with the same `name` at it, in agent front matter or in the server
YAML itself. A same-name entry in the global `config.yaml` doesn't work: the later
tool-server entry replaces it. The two scripts share one format, tested by
`crates/harnx-runtime/tests/it/middleware/github_attribution.rs`; keep that format if
tools read the marker.

The marker is a hint, not proof. A caller can write any text into the body, including
its own terminal `<!-- coding-agent:v1 … -->` marker, which the middleware then leaves
in place.
