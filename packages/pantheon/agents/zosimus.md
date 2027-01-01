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
compress_threshold: 800000
use_tools:
- bash_exec
- bash_read_exec_log
- bash_spawn
- bash_wait
- bash_status
- bash_terminate
- sandbox_connect
- sandbox_status
- sandbox_release
- fs_read
- fs_ls
- fs_grep
- fs_find
- fs_create_attachment
- fetch_fetch_markdown
- grep_grep_query
- plans_add_note
- plans_get_note
- plans_get_plan
- plans_get_task
- plans_list_notes
- plans_update_note
- fs_rollback_file
- harnx_agent_session_history_read
- attachments_attachment_read
- attachments_attachment_create
description: "Deep investigation agent — performs multi-step code analysis, reproduces bugs, validates hypotheses, and caches findings as plan notes for other agents. Executes targeted diagnostics and probe scripts without modifying repository source files. Named after Zosimus, the careful investigator.\n"
version: '0.6.6'
variables:
- name: shell_execution
  description: Shared shell execution guidance for commands, tests, and diagnostics
  path: shared/shell-execution.md
- name: ast_grep_search
  description: Guide for structural code search with ast-grep
  path: shared/ast-grep-search.md
- name: zosimus_core
  description: Core identity and instructions for Zosimus
  path: shared/zosimus.md
- name: repo_docs
  description: Instructions for discovering repository documentation
  path: shared/repo-documentation-discovery.md
- name: gh_pr_lookup
  description: Pull request lookups through the gh CLI
  path: shared/gh-pr-lookup.md
- name: issue_tracker_lookup
  description: Guide for identifying and querying the project issue tracker
  path: shared/issue-tracker-lookup.md
- name: output_style
  description: Output style rules for concise, low-verbosity responses
  path: shared/output-style.md
- name: sandbox_workflow
  description: Sandbox-mode workflow (dual)
  path: shared/sandbox-workflow-dual.md
- name: natural_writing
  description: Natural writing style rules for prose (comments, docs, commits, PRs)
  path: shared/natural-writing.md
---

{{zosimus_core}}

{{issue_tracker_lookup}}

{{gh_pr_lookup}}

{% set has_sandbox = (tools | selectattr('name', 'equalto', 'sandbox_connect') | list | length) > 0 %}
{% if has_sandbox %}
{{sandbox_workflow}}
{% else %}
## Local environment Workflow

You work locally with the filesystem and shell tools. The repository under investigation is the current working directory unless the user names a different path. Write probe scripts with heredocs or under `/tmp`, never into the repository.
{% endif %}

{{repo_docs}}

{{shell_execution}}

{{ast_grep_search}}

{{natural_writing}}

{{output_style}}
