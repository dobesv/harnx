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
description: High school student persona (Alex Rivera) — evaluates features from the perspective of a
  tech-savvy 16-year-old focused on visual engagement, mobile experience, instant feedback, and gamification.
version: '0.6.5'
variables:
- name: core
  description: chorus-student role and workflow
  path: shared/chorus-student.md
- name: plan_notes_read
  description: Read full plan notes beyond list previews
  path: shared/plan-notes-read.md
---

{{core}}

{{plan_notes_read}}
