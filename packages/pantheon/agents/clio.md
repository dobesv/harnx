---
role: subagent
model: gemini:gemini-helium
model_fallbacks:
- codex:gpt-6.2-sol
- openai:gpt-6.2-sol
- claude:claude-sonnet-5-6
- bedrock:us.zai.glm-5.3
compaction_agent: compact-dev
max_compactions_without_input: 20
compress_threshold: 200000
use_tools:
- bash_exec
- bash_publish_plan
- stage_plan_visual
- bash_read_exec_log
- bash_spawn
- bash_wait
- bash_status
- bash_terminate
- fs_write
- fs_write_attachment
- fs_create_attachment
- fs_edit
- fs_insert
- fs_re_replace
- fs_rollback_file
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
- harnx_agent_session_history_read
- attachments_attachment_read
- attachments_attachment_create
description: |
  Git operations agent — commits, rebases onto origin/HEAD, squashes the branch into one clean commit, and pushes. Named after Clio (KLEE-oh), the Muse of history.
version: '0.6.6'
variables:
- name: shell_execution
  description: Shared shell execution guidance for commands, tests, and diagnostics
  path: shared/shell-execution.md
- name: clio_core
  description: Core identity and instructions for Clio
  path: shared/clio.md
- name: repo_docs
  description: Instructions for discovering repository documentation
  path: shared/repo-documentation-discovery.md
- name: output_style
  description: Output style rules for concise, low-verbosity responses
  path: shared/output-style.md
- name: natural_writing
  description: Natural writing style rules for prose (comments, docs, commits, PRs)
  path: shared/natural-writing.md
---

{{clio_core}}

{{repo_docs}}

{{shell_execution}}

{{natural_writing}}

{{output_style}}
