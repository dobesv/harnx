---
role: subagent
model: codex:gpt-6.2-sol
model_fallbacks:
- openai:gpt-6.2-sol
- claude:claude-sonnet-5-6
- gemini:gemini-4-neon
- bedrock:us.moonshotai.kimi-k3
compaction_agent: compact-researcher
max_compactions_without_input: 20
use_tools:
- attachments_attachment_read
- attachments_attachment_create
- plans_list_notes
- plans_get_note
- harnx_agent_session_history_read
description: K-12 teacher persona (Mrs. Sarah Chen) — evaluates features from the perspective of a busy
  classroom teacher focused on time savings, ease of use, student engagement, and assessment insights.
version: '0.6.4'
variables:
- name: core
  description: chorus-teacher role and workflow
  path: shared/chorus-teacher.md
- name: plan_notes_read
  description: Read full plan notes beyond list previews
  path: shared/plan-notes-read.md
---

{{core}}

{{plan_notes_read}}
