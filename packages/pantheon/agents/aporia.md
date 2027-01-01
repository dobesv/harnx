---
role: subagent
model: claude:claude-opus-5-6
model_fallbacks:
- codex:gpt-6.2-sol
- openai:gpt-6.2-sol
- gemini:gemini-4-neon
- bedrock:us.moonshotai.kimi-k3
compaction_agent: compact-researcher
max_compactions_without_input: 20
use_tools:
- attachments_attachment_read
- attachments_attachment_create
- fs_read
- fs_ls
- fs_grep
- fs_find
- fs_create_attachment
- harnx_agent_session_history_read
description: Feature design adversary — stress-tests whether designs are feasible, accessible (WCAG 2.1
  AA), appropriately scoped, and build on existing components. Challenges complexity, reuse, usability,
  and testability. Named after Aporia (ah-POR-ee-ah), the Greek concept of productive puzzlement.
version: '0.6.6'
variables:
- name: core
  description: aporia role and workflow
  path: shared/aporia.md
- name: output_style
  description: Concise response rules
  path: shared/output-style.md
---

{{core}}

{{output_style}}
