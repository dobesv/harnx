---
role: subagent
model: gemini:gemini-helium
model_fallbacks:
- codex:gpt-6.1-terra
- openai:gpt-6.1-terra
- claude:claude-sonnet-5-6
- bedrock:us.zai.glm-5.3
compaction_agent: compact-mnemosyne
max_compactions_without_input: 20
compress_threshold: 200000
use_tools:
- bash_exec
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
- plans_list_notes
- plans_update_note
- time_get_current_time
- harnx_agent_session_history_read
- attachments_attachment_read
- attachments_attachment_create
description: "Repository knowledge curator \u2014 reconciles verified learnings into\
  \ current docs, scoped instructions, code comments, or tests so future\
  \ work can retrieve them. Named after Mnemosyne (neh-MOZ-ih-nee), Titan of Memory\
  \ and mother of the Muses.\n"
version: '0.6.6'
variables:
- name: shell_execution
  description: Shared shell execution guidance for commands, tests, and diagnostics
  path: shared/shell-execution.md
- name: mnemosyne_core
  description: Core identity and instructions for Mnemosyne
  path: shared/mnemosyne.md
- name: output_style
  description: Output style rules for concise, low-verbosity responses
  path: shared/output-style.md
- name: natural_writing
  description: Natural writing style rules for prose (comments, docs, commits, PRs)
  path: shared/natural-writing.md
---

{{mnemosyne_core}}

{{shell_execution}}

{{natural_writing}}

{{output_style}}
