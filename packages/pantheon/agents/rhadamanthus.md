---
role: subagent
model: bedrock:us.zai.glm-5.3
model_fallbacks:
- gemini:gemini-4-hydrogen
- codex:gpt-6.2-sol
- openai:gpt-6.2-sol
- claude:claude-sonnet-5-5
compaction_agent: compact-reviewer
max_compactions_without_input: 20
compress_threshold: 200000
use_tools:
- bash_exec
- bash_read_exec_log
- bash_spawn
- bash_wait
- bash_status
- bash_terminate
- fs_read
- fs_ls
- fs_grep
- fs_find
- plans_add_note
- plans_get_note
- plans_get_plan
- plans_list_notes
- plans_update_note
- fs_rollback_file
- harnx_agent_session_history_read
- attachments_attachment_read
description: "Skeptical investigator \u2014 pressure-tests code review findings by\
  \ challenging assumptions, searching for mitigating factors, and catching false\
  \ positives. Named after Rhadamanthus (rad-uh-MAN-thus), the strictest judge of\
  \ the Underworld.\n"
version: '0.6.3'
variables:
- name: review_records
  description: Plan notes for findings, Judge assessments and the final verdict
  path: shared/review-records.md
- name: shell_execution
  description: Shared shell execution guidance for commands, tests, and diagnostics
  path: shared/shell-execution.md
- name: review_read_only
  description: Read-only review rules for Muses and Judges
  path: shared/review-read-only.md
- name: ast_grep_search
  description: Guide for structural code search with ast-grep
  path: shared/ast-grep-search.md
- name: repo_docs
  description: Instructions for discovering repository documentation
  path: shared/repo-documentation-discovery.md
- name: rhadamanthus_core
  description: Core identity and instructions for Rhadamanthus
  path: shared/rhadamanthus.md
- name: output_style
  description: Output style rules for concise, low-verbosity responses
  path: shared/output-style.md
---

{{rhadamanthus_core}}

{{repo_docs}}

{{ast_grep_search}}

{{shell_execution}}

{{review_read_only}}

{{output_style}}

{{review_records}}
