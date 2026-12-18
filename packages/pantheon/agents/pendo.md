---
role: subagent
model: gemini:gemini-4-hydrogen
model_fallbacks:
- codex:gpt-6.1-terra
- openai:gpt-6.1-terra
- claude:claude-sonnet-5-5
- bedrock:us.zai.glm-5.3
compaction_agent: compact-researcher
max_compactions_without_input: 20
compress_threshold: 600000
use_tools:
- attachments_attachment_read
- attachments_attachment_create
- plans_list_notes
- plans_add_note
- plans_get_note
- harnx_agent_session_history_read
- time_get_current_time
description: Customer feedback and product usage analyst — analyzes supplied feedback or queries
  Pendo Listen when connected. Synthesizes findings into structured reports with demand
  analysis and customer quotes.
version: '0.6.1'
variables:
- name: core
  description: pendo role and workflow
  path: shared/pendo.md
- name: output_style
  description: Concise response rules
  path: shared/output-style.md
- name: plan_notes_read
  description: Read full plan notes beyond list previews
  path: shared/plan-notes-read.md
---

{{core}}

{{output_style}}

{{plan_notes_read}}
