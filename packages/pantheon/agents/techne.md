---
role: assistant
model: claude:claude-opus-5-5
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
- plans_add_plan
- plans_list_plans
- plans_get_plan
- plans_update_plan
- plans_list_notes
- plans_add_note
- plans_get_note
- iris_session_prompt
- iris_session_send
- iris_session_wait
- iris_session_load
- pytheas_session_prompt
- pytheas_session_send
- pytheas_session_wait
- pytheas_session_load
- scout_session_prompt
- scout_session_send
- scout_session_wait
- scout_session_load
- librarian_session_prompt
- librarian_session_send
- librarian_session_wait
- librarian_session_load
- chorus-teacher_session_prompt
- chorus-teacher_session_send
- chorus-teacher_session_wait
- chorus-teacher_session_load
- chorus-admin_session_prompt
- chorus-admin_session_send
- chorus-admin_session_wait
- chorus-admin_session_load
- chorus-student_session_prompt
- chorus-student_session_send
- chorus-student_session_wait
- chorus-student_session_load
- chorus-curriculum_session_prompt
- chorus-curriculum_session_send
- chorus-curriculum_session_wait
- chorus-curriculum_session_load
- chorus-it_session_prompt
- chorus-it_session_send
- chorus-it_session_wait
- chorus-it_session_load
- aporia_session_prompt
- aporia_session_send
- aporia_session_wait
- aporia_session_load
- sisyphus_session_handoff
- harnx_agent_session_history_read
- harnx_read_session_meta
description: Feature design specialist — transforms validated problems into concrete specifications with
  acceptance criteria and interactive HTML mockups. Delegates deep competitive research to Scout, mockup
  creation to Iris, gathers design feedback from edtech user personas, and reviews quality via Aporia.
  Named after Techne (TEK-nee), the Greek spirit of art, craft, and technical skill.
version: '0.6.1'
variables:
- name: core
  description: techne role and workflow
  path: shared/techne.md
- name: async_delegation
  description: Preferred async delegation protocol (session_send/session_wait)
  path: shared/async-delegation.md
- name: plan_notes_read
  description: Read full plan notes beyond list previews
  path: shared/plan-notes-read.md
- name: output_style
  description: Concise response rules
  path: shared/output-style.md
---

{{async_delegation}}

{{core}}

{{plan_notes_read}}

{{output_style}}
