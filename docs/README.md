# Documentation

Choose the task you need. Each guide opens with links to focused topics;
you can read a topic independently and return through its navigation links.
For code changes, start with the [contributor guide](development/README.md).

## Use Harnx

| Task | Guide |
| --- | --- |
| Install Harnx and run a first prompt | [Project README](../README.md#install) |
| Run prompts, inspect sessions, call tools, or clean up storage | [Command line](command-line-guide.md) |
| Use interactive sessions and dot-commands | [TUI](tui-guide.md) |
| Run harnx agents in the Orca IDE | [Orca](orca.md) |
| Define agents, prompts, tools, or sub-agent workflows | [Agents](agent-guide.md) |
| Reuse agent configurations | [Packages](packages.md), [private registries](private-registries.md) |
| Automate dot-commands or add retrieval context | [Macros](macro-guide.md), [RAG](rag-guide.md) |
| Change colors or troubleshoot common questions | [Themes](custom-theme.md), [FAQ](faq.md) |

## Configure agents and tools

| Task | Guide |
| --- | --- |
| Find config files, tune settings, or validate configuration | [Configuration](configuration-guide.md) |
| Configure model providers | [Providers](providers.md), [client settings](configuration/clients.md) |
| Look up environment overrides | [Environment variables](environment-variables.md) |
| Configure identity and permissions | [User identity](configuration/identity.md), [access control](configuration/access-control.md) |
| Register native, OpenAPI, or MCP tool servers | [Tool server configuration](configuration/tool-servers.md) |
| Write tools as Bash or Python scripts | [Script tools](script-tools.md) |
| Wrap calls, confirm actions, or request structured input | [Middleware](middleware-guide.md), [frontend confirmation](tool-confirmation-guide.md) |
| React to session lifecycle events | [Hooks](hooks-guide.md), [Claude hook compatibility](middleware-claude-hooks.md) |
| Run shell commands or inspect file history | [Bash server](bash-mcp-server.md), [local history](local-history-guide.md) |
| Run commands inside a sandbox | [Sandbox runner](sandbox-run.md), [allowlist migration](migration-allowlist.md) |
| Manage credentials for tools | [Tool credentials](tool-credentials.md), [AWS](aws-creds.md), [Kubernetes](k8s-creds.md), [GCP auth proxy](gcp-auth-proxy.md) |

## Deploy and operate

| Task | Guide |
| --- | --- |
| Deploy NATS, workers, and remote agents | [NATS deployment](nats-ha.md) |
| Diagnose cancellation, activation, latency, or recovery | [Interruption](nats/interruption.md), [activation](nats/activation.md), [latency](nats/latency.md), [recovery](nats/recovery.md) |
| Understand durable storage and retention | [Session storage](nats/storage.md), [compaction and cleanup](nats/retention.md) |
| Deploy the stack on Kubernetes | [Kubernetes deployment](kubernetes-deployment.md) |
| Deploy the review tool server (GitHub diff and plan review) on shared NATS | [Deploying harnx-review](deployment/review.md) |
| Let agents watch GitHub pull requests for feedback | [GitHub PR tools](github-pr-tools.md), [deploying it](deployment/tools.md#github-pr-tools-harnx-github-pr-tools) |
| Route tools into Kubernetes Agent Sandboxes | [Sandbox gateway](kubernetes-sandbox-tools.md) |
| Expose the HTTP API and Web UI | [harnx-serve](../crates/harnx-serve/README.md) |
| Chat with agents in Slack | [Slack gateway](slack-gateway.md), [Slack gateway deployment](deployment/slack-gateway.md) |
| Expose agents over MCP or A2A | [MCP server](../crates/harnx-mcp-server/README.md), [A2A server](../crates/harnx-a2a-server/README.md), [A2A operations](a2a-operations.md) |
| Monitor readiness, metrics, and traces | [Health](healthz.md), [metrics](metrics.md), [tracing](tracing.md) |

## Develop Harnx

- [Contributor guide](development/README.md): architecture and implementation contracts by subsystem.
- [Required verification](development/verification.md), [test sandbox](development/test-sandbox.md), and [writing tests](development/testing.md).
- [Quality gate](development/quality.md) and [commits, changesets, and releases](development/releases.md).
- [Root agent instructions](../AGENTS.md) and scoped `AGENTS.md` files beside the code.

Detailed binary-specific APIs remain in each crate's README, linked from the
[installation table](../README.md#install). Preserve old guide anchors when moving
sections so existing bookmarks and external references keep working.
