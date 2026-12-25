---
role: subagent
model: gemini:gemini-4-neon
model_fallbacks:
- codex:gpt-6.2-sol
- openai:gpt-6.2-sol
- claude:claude-sonnet-5-6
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
- plans_list_notes
- plans_update_note
- fs_rollback_file
- harnx_agent_session_history_read
- attachments_attachment_read
description: "Methodical auditor \u2014 systematically verifies code review findings\
  \ by tracing evidence chains, checking cited code, and rendering verdicts. Named\
  \ after Minos (MY-nos), judge of the Underworld who weighed the deeds of the deceased.\n"
version: '0.6.4'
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
- name: minos_core
  description: Core identity and instructions for Minos
  path: shared/minos.md
- name: repo_docs
  description: Instructions for discovering repository documentation
  path: shared/repo-documentation-discovery.md
- name: output_style
  description: Output style rules for concise, low-verbosity responses
  path: shared/output-style.md
---

{{minos_core}}

{{repo_docs}}

{{ast_grep_search}}

{{shell_execution}}

{{review_read_only}}

{{output_style}}

{{review_records}}
