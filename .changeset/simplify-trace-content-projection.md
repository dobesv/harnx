---
harnx: minor
---
Simplify opt-in trace content capture to bounded, faithful telemetry.

Follow-up to the GenAI content-export change: replace known binary/media fields and inline images with byte-count placeholders to save storage, while preserving ordinary prose, reasoning, names, map keys, schema literals and remote URLs. Remove arbitrary URI scanning, recursive JSON-in-string interpretation and key rewriting. Restrict UI omission to actual tool-result carriage, and restore pre-existing live compaction prompts independent of trace settings. Named credential-tool exclusions, model-issued rather than middleware-injected arguments, size caps and metadata, GenAI attribute shapes, exporter batch sizing and trusted-child forwarding remain. No general secret-redaction guarantee is provided.

The earlier breaking exported span rename remains: `llm_request`, `tool_call` and `agent_turn` export as `chat {model}`, `execute_tool {tool}` and `invoke_agent {agent}`. Update queries and dashboards accordingly; this follow-up doesn't introduce another rename.
