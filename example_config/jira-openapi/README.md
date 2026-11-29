# jira-openapi

A secret-free example package: Jira Cloud REST v3 as native NATS tools generated
by `harnx-openapi-tools` from the pinned official Swagger document (630
operations), plus two curated script-tool wrappers that consume the documented
four-field result envelope `{status, headers, body_encoding, body}`.

## Files

```
jira-openapi/
  package.yaml                        # This package's metadata
  tool_servers/jira.yaml              # harnx-openapi-tools server config (no secrets)
  script_tools/jira_me.yaml           # BashKit wrapper around jira_getCurrentUser
  script_tools/jira_issue_summary.yaml # Monty Python wrapper around jira_getIssue
  agents/jira-assistant.md            # Agent selecting only the wrappers
  README.md                           # This file
```

## Install

Copy this directory to `<config_dir>/packages/jira-openapi` and fill in the
operator-provisioned values in `tool_servers/jira.yaml`:

- `--spec`: place the pinned Jira Cloud platform REST v3 Swagger JSON (SHA-256
  `b15c20cebac907b92ac1e812dc93fa087cc267c379c8a23c685c40f3d99b26a7`) at the
  configured path. The document is pinned by hash: fetch it from
  https://dac-static.atlassian.com/cloud/jira/platform/swagger-v3.v3.json and
  verify the digest.
- `--base-url`: your cloud site, e.g. `https://api.atlassian.com/ex/jira/<cloud-id>`.
- `--oauth-client-id` and `--oauth-client-secret-file`: an Atlassian
  app's service-account client credentials. The secret file is read only at the
  first authenticated call; it never belongs in this repository.

For a private or loopback Jira-compatible API or IdP, add
`--allow-destination <host[:port]>` per
[configuration guide](../../docs/configuration-guide.md).

`harnx validate` checks this package fully offline: listing the catalog loads
only the spec file and contacts no API, IdP or secret file.

## Wrappers

The generated catalog registers all 630 operations as raw tools named
`jira_<operation>`. Models normally should not see that whole list: the bundled
agent selects only the wrappers, whose `tools:` allowlists may still call the
raw tools. Copy `script_tools/*.yaml` to write more.

Both wrappers follow the documented result contract (see the
[harnx-openapi-tools README](../../crates/harnx-openapi-tools/README.md)):

- Success: the native call returns the four-field envelope; the wrappers read
  fields out of `body`. `jira_me` uses Jira Cloud's `displayName` (falling back
  to `Jira user` when it is missing or empty) and appends `emailAddress` only
  when it is a nonempty string. Jira may omit or return null for email due to
  privacy settings.
- Failure: a 4xx/5xx response arrives as a recoverable error, never as a
  successful envelope. The BashKit wrapper exits nonzero (`set -e` aborts on the
  failed inner call); the Monty wrapper surfaces the inner `RuntimeError`.
- Journaling precedes wrapper filtering: in NATS mode the full raw result
  (after configured-secret scrubbing) is written to the invocation journal
  before a wrapper projects or filters it, so fields a wrapper drops still
  reach NATS journals and session transcripts. Curate what the API returns —
  and what credentials it exposes — when transcripts are sensitive.
