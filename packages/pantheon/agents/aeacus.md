---
role: subagent
model: codex:gpt-6.2-sol
model_fallbacks:
- openai:gpt-6.2-sol
- gemini:gemini-4-hydrogen
- claude:claude-sonnet-5-5
- bedrock:us.zai.glm-5.3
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
- plans_get_task
- plans_list_notes
- plans_list_tasks
- plans_update_note
- fs_rollback_file
- harnx_agent_session_history_read
- attachments_attachment_read
description: "Pragmatic engineer \u2014 evaluates code review findings through the\
  \ lens of real-world production impact, blast radius, and failure modes. Named after\
  \ Aeacus (EE-uh-kus), keeper of the Underworld's records who ensured completeness.\n"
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
- name: aeacus_core
  description: Core identity and instructions for Aeacus
  path: shared/aeacus.md
- name: ast_grep_search
  description: Guide for structural code search with ast-grep
  path: shared/ast-grep-search.md
- name: repo_docs
  description: Instructions for discovering repository documentation
  path: shared/repo-documentation-discovery.md
- name: output_style
  description: Output style rules for concise, low-verbosity responses
  path: shared/output-style.md
---

{{aeacus_core}}

{{repo_docs}}

{{ast_grep_search}}

{{shell_execution}}

{{review_read_only}}

{{output_style}}

{{review_records}}
