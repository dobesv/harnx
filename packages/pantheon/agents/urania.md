---
role: subagent
model: claude:claude-opus-5-5
model_fallbacks:
- codex:gpt-6.2-sol
- openai:gpt-6.2-sol
- gemini:gemini-4-neon
- bedrock:us.moonshotai.kimi-k3
compaction_agent: compact-reviewer
max_compactions_without_input: 20
compress_threshold: 800000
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
- oracle_session_prompt
- oracle_session_send
- oracle_session_wait
- oracle_session_load

- plans_add_note
- plans_get_note
- plans_get_plan
- plans_list_notes
- plans_update_note
- pytheas_session_prompt
- pytheas_session_send
- pytheas_session_wait
- pytheas_session_load

- fs_rollback_file
- harnx_agent_session_history_read
- attachments_attachment_read
description: "Architecture and big picture specialist \u2014 evaluates cross-cutting\
  \ concerns, dependency direction, design pattern adherence, API contract consistency,\
  \ and system-wide impact. Named after Urania (yoo-RAY-nee-uh), the Muse of astronomy\
  \ \u2014 seeing the codebase from above.\n"
version: '0.6.1'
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
- name: async_delegation
  description: Preferred async delegation protocol (session_send/session_wait)
  path: shared/async-delegation.md
- name: ast_grep_search
  description: Guide for structural code search with ast-grep
  path: shared/ast-grep-search.md
- name: repo_docs
  description: Instructions for discovering repository documentation
  path: shared/repo-documentation-discovery.md
- name: urania_core
  description: Core identity and instructions for Urania
  path: shared/urania.md
- name: output_style
  description: Output style rules for concise, low-verbosity responses
  path: shared/output-style.md
- name: muse_output_format
  description: Output format and verification requirements for Muse findings
  path: shared/muse-output-format.md
---

{{urania_core}}

{{async_delegation}}

{{repo_docs}}

{{ast_grep_search}}

{{shell_execution}}

{{review_read_only}}

{{output_style}}

{{muse_output_format}}

{{review_records}}
