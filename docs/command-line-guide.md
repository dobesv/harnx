# Command-Line Guide

[Documentation](README.md)

Choose a task below for command syntax and examples. The session, tool, and storage references can be read independently.

| I want to… | Read |
| --- | --- |
| Run prompts, use files and shell integration, start servers, and inspect agents | [CLI usage and server startup](cli/usage.md) |
| Set one-shot execution limits and interpret streaming and stderr output | [Bounding a one-shot run](cli/run-limits.md) |
| Inspect, dump, delete, compact, or answer interactions in a session | [Inspecting and controlling sessions](cli/sessions.md) |
| List or call tools and scripts, including standalone MCP bridge commands | [Inspecting and calling tools](cli/tools.md) |
| Inspect storage usage and remove expired sessions | [Session storage and cleanup commands](cli/storage.md) |
| Report script calls, failures, tokens, and usage over time | [Script usage reports](cli/script-usage.md) |

## Section index

Existing section links are kept here; each link opens the topic page.

- <a id="usage"></a>[Usage](cli/usage.md#usage)
- <a id="examples"></a>[Examples](cli/usage.md#examples)
- <a id="bounding-a-one-shot-run"></a>[Bounding a One-Shot Run](cli/run-limits.md#bounding-a-one-shot-run)
  - <a id="thought-and-answer-streaming-output"></a>[Thought and Answer Streaming Output](cli/run-limits.md#thought-and-answer-streaming-output)
  - <a id="limit-exhaustion-behavior"></a>[Limit Exhaustion Behavior](cli/run-limits.md#limit-exhaustion-behavior)
  - <a id="stderr-json-interface"></a>[Stderr JSON Interface](cli/run-limits.md#stderr-json-interface)
  - <a id="execution--limitation-details"></a>[Execution & Limitation Details](cli/run-limits.md#execution--limitation-details)
- <a id="shell-integration"></a>[Shell Integration](cli/usage.md#shell-integration)
- <a id="shell-autocompletion"></a>[Shell Autocompletion](cli/usage.md#shell-autocompletion)
- <a id="use-files--urls"></a>[Use Files & URLs](cli/usage.md#use-files--urls)
- <a id="run-server"></a>[Run Server](cli/usage.md#run-server)
- <a id="inspect-agents"></a>[Inspect Agents](cli/usage.md#inspect-agents)
  - <a id="harnx-info-agent-name"></a>[`harnx info agent <name>`](cli/usage.md#harnx-info-agent-name)
- <a id="inspect-and-dump-sessions"></a>[Inspect and Dump Sessions](cli/sessions.md#inspect-and-dump-sessions)
  - <a id="harnx-info-session-agent-name-session-id---format-textyamljson"></a>[`harnx info session <agent-name> <session-id> [--format text|yaml|json]`](cli/sessions.md#harnx-info-session-agent-name-session-id---format-textyamljson)
  - <a id="harnx-dump-session-agent-name-session-id---format-textyamljson---follow----check-loop-detection----before-compaction-seqn-back"></a>[`harnx dump session <agent-name> <session-id> [--format text|yaml|json] [--follow | --check-loop-detection | --before-compaction <SEQ|N back>]`](cli/sessions.md#harnx-dump-session-agent-name-session-id---format-textyamljson---follow----check-loop-detection----before-compaction-seqn-back)
  - <a id="harnx-dump-attachment-url---output-path"></a>[`harnx dump attachment <url> [--output <path>]`](cli/sessions.md#harnx-dump-attachment-url---output-path)
  - <a id="harnx-open-attachment-url"></a>[`harnx open attachment <url>`](cli/sessions.md#harnx-open-attachment-url)
  - <a id="harnx-list-sessions"></a>[`harnx list sessions`](cli/sessions.md#harnx-list-sessions)
  - <a id="harnx-delete-session-session-id---agent-agent---cluster-cluster"></a>[`harnx delete session <session-id> --agent <agent> --cluster <cluster>`](cli/sessions.md#harnx-delete-session-session-id---agent-agent---cluster-cluster)
  - <a id="harnx-compact-session-agent-name-session-id---timeout-seconds"></a>[`harnx compact session <agent-name> <session-id> [--timeout <seconds>]`](cli/sessions.md#harnx-compact-session-agent-name-session-id---timeout-seconds)
  - <a id="harnx-interact-list-agent-name-session-id"></a>[`harnx interact list <agent-name> <session-id>`](cli/sessions.md#harnx-interact-list-agent-name-session-id)
  - <a id="harnx-interact-answer-agent-name-session-id---id-interaction-id---action-action---request-seq-seq---data-keyvalue-----data-json-json---note-text"></a>[`harnx interact answer <agent-name> <session-id> --id <interaction-id> --action <action> [--request-seq <seq>] [--data KEY=VALUE ... | --data-json <json>] [--note <text>]`](cli/sessions.md#harnx-interact-answer-agent-name-session-id---id-interaction-id---action-action---request-seq-seq---data-keyvalue-----data-json-json---note-text)
  - <a id="harnx-surface-list-agent-name-session-id"></a>[`harnx surface list <agent-name> <session-id>`](cli/sessions.md#harnx-surface-list-agent-name-session-id)
  - <a id="harnx-surface-act-agent-name-session-id---id-surface-id---publish-seq-seq---action-action---data-keyvalue-----data-json-json---note-text"></a>[`harnx surface act <agent-name> <session-id> --id <surface-id> [--publish-seq <seq>] --action <action> [--data KEY=VALUE ... | --data-json <json>] [--note <text>]`](cli/sessions.md#harnx-surface-act-agent-name-session-id---id-surface-id---publish-seq-seq---action-action---data-keyvalue-----data-json-json---note-text)
  - <a id="harnx-list-tools-pattern---json"></a>[`harnx list tools [<pattern>] [--json]`](cli/tools.md#harnx-list-tools-pattern---json)
  - <a id="harnx-info-tool-name---json"></a>[`harnx info tool <name> [--json]`](cli/tools.md#harnx-info-tool-name---json)
  - <a id="harnx-call-tool-name-args-json---json"></a>[`harnx call tool <name> <args-json> [--json]`](cli/tools.md#harnx-call-tool-name-args-json---json)
    - <a id="flag-placement-and-agent-selection"></a>[Flag Placement and Agent Selection](cli/tools.md#flag-placement-and-agent-selection)
    - <a id="argument-validation-and-shell-quoting"></a>[Argument Validation and Shell Quoting](cli/tools.md#argument-validation-and-shell-quoting)
    - <a id="timeouts-and-cancellation"></a>[Timeouts and Cancellation](cli/tools.md#timeouts-and-cancellation)
    - <a id="error-handling-and-output-contracts"></a>[Error Handling and Output Contracts](cli/tools.md#error-handling-and-output-contracts)
    - <a id="scoped-consent-and-approval-isolation"></a>[Scoped Consent and Approval Isolation](cli/tools.md#scoped-consent-and-approval-isolation)
  - <a id="harnx-call-bash-script---tools-selectors---json"></a>[`harnx call bash '<script>' [--tools <selectors>] [--json]`](cli/tools.md#harnx-call-bash-script---tools-selectors---json)
    - <a id="tool-selection-contract"></a>[Tool Selection Contract](cli/tools.md#tool-selection-contract)
    - <a id="static-inference-limitations-and-the---tools-remedy"></a>[Static Inference Limitations and the `--tools` Remedy](cli/tools.md#static-inference-limitations-and-the---tools-remedy)
    - <a id="scoped-operator-consent-and-inner-auto-approval"></a>[Scoped Operator Consent and Inner Auto-Approval](cli/tools.md#scoped-operator-consent-and-inner-auto-approval)
    - <a id="output-formatting-and-process-exit-codes"></a>[Output Formatting and Process Exit Codes](cli/tools.md#output-formatting-and-process-exit-codes)
    - <a id="timeouts-cancellation-and-budget-caveats"></a>[Timeouts, Cancellation, and Budget Caveats](cli/tools.md#timeouts-cancellation-and-budget-caveats)
- <a id="session-storage-statistics-and-manual-cleanup"></a>[Session Storage Statistics and Manual Cleanup](cli/storage.md#session-storage-statistics-and-manual-cleanup)
  - <a id="harnx-info-sessions---cluster-cluster---json"></a>[`harnx info sessions --cluster <cluster> [--json]`](cli/storage.md#harnx-info-sessions---cluster-cluster---json)
  - <a id="harnx-info-sessions---cluster-cluster---agent-agent---json"></a>[`harnx info sessions --cluster <cluster> --agent <agent> [--json]`](cli/storage.md#harnx-info-sessions---cluster-cluster---agent-agent---json)
  - <a id="harnx-info-sessions---cluster-cluster---agent-agent-session-id---json"></a>[`harnx info sessions --cluster <cluster> --agent <agent> <session-id> [--json]`](cli/storage.md#harnx-info-sessions---cluster-cluster---agent-agent-session-id---json)
  - <a id="harnx-info-script-usage---cluster-cluster---agent-pattern---since-when---until-when---json"></a>[`harnx info script-usage --cluster <cluster> [--agent <pattern>] [--since <when>] [--until <when>] [--json]`](cli/script-usage.md#harnx-info-script-usage---cluster-cluster---agent-pattern---since-when---until-when---json)
  - <a id="harnx-info-script-usage---cluster-cluster---agent-agent-session-id---json"></a>[`harnx info script-usage --cluster <cluster> --agent <agent> <session-id> [--json]`](cli/script-usage.md#harnx-info-script-usage---cluster-cluster---agent-agent-session-id---json)
  - <a id="harnx-delete-expired-sessions---cluster-cluster---days-n---agent-agent---max-n---dry-run"></a>[`harnx delete expired-sessions --cluster <cluster> [--days <n>] [--agent <agent>] [--max <n>] [--dry-run]`](cli/storage.md#harnx-delete-expired-sessions---cluster-cluster---days-n---agent-agent---max-n---dry-run)
- <a id="standalone-mcp-bridge-inspection-and-invocation-harnx-mcp-bridge"></a>[Standalone MCP Bridge Inspection and Invocation (`harnx-mcp-bridge`)](cli/tools.md#standalone-mcp-bridge-inspection-and-invocation-harnx-mcp-bridge)
  - <a id="syntax"></a>[Syntax](cli/tools.md#syntax)
  - <a id="options"></a>[Options](cli/tools.md#options)
  - <a id="argument-validation-and-quoting"></a>[Argument Validation and Quoting](cli/tools.md#argument-validation-and-quoting)
  - <a id="output-and-error-contracts"></a>[Output and Error Contracts](cli/tools.md#output-and-error-contracts)
  - <a id="standalone-mode-and-environment-isolation"></a>[Standalone Mode and Environment Isolation](cli/tools.md#standalone-mode-and-environment-isolation)
