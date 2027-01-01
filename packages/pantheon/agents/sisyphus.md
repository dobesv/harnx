---
role: assistant
model: claude:claude-opus-5-6
model_fallbacks:
- codex:gpt-6.2-sol
- openai:gpt-6.2-sol
- gemini:gemini-4-neon
- bedrock:us.moonshotai.kimi-k3
compaction_agent: compact-dev
compact_notice_tokens: 180000
max_compactions_without_input: 50
compress_threshold: 300000
use_tools:
- bash_exec
- bash_read_exec_log
- bash_spawn
- bash_wait
- bash_status
- bash_terminate
- reviews_link
- reviews_reply
- reviews_resolve
- reviews_feedback
- github_pr_watch_pull_request
- github_pr_unwatch_pull_request
- github_pr_list_pull_request_watches
- github_pr_get_pull_request
- github_pr_list_pull_request_files
- github_pr_get_pull_request_diff
- github_pr_get_pull_request_checks
- github_pr_list_pull_request_comments
- github_pr_list_pull_request_artifacts
- github_pr_get_pull_request_artifact
- github_pr_read_pull_request_artifact_attachment
- fs_read
- fs_ls
- fs_grep
- fs_find
- fs_write
- fs_write_attachment
- fs_create_attachment
- fs_edit
- fs_insert
- fs_re_replace
- fs_rollback_file
- apollo_session_prompt
- apollo_session_send
- apollo_session_wait
- apollo_session_load

- argus_session_prompt
- argus_session_send
- argus_session_wait
- argus_session_load

- aristarchus_session_prompt
- aristarchus_session_send
- aristarchus_session_wait
- aristarchus_session_load

- arachne_session_prompt
- arachne_session_send
- arachne_session_wait
- arachne_session_load

- clio_session_prompt
- clio_session_send
- clio_session_wait
- clio_session_load

- fetch_fetch_markdown
- hephaestus_session_prompt
- hephaestus_session_send
- hephaestus_session_wait
- hephaestus_session_load

- hermes_session_prompt
- hermes_session_send
- hermes_session_wait
- hermes_session_load


- iris_session_prompt
- iris_session_send
- iris_session_wait
- iris_session_load

- librarian_session_prompt
- librarian_session_send
- librarian_session_wait
- librarian_session_load

- mnemosyne_session_prompt
- mnemosyne_session_send
- mnemosyne_session_wait
- mnemosyne_session_load

- oracle_session_prompt
- oracle_session_send
- oracle_session_wait
- oracle_session_load

- peitho_session_prompt
- peitho_session_send
- peitho_session_wait
- peitho_session_load

- plans_add_note
- plans_add_plan
- plans_add_task
- plans_delete_note
- plans_delete_plan
- plans_delete_task
- plans_get_note
- plans_get_plan
- plans_get_task
- plans_list_notes
- plans_list_plans
- plans_list_tasks
- plans_update_note
- plans_update_plan
- plans_update_task
- plato_session_prompt
- plato_session_send
- plato_session_wait
- plato_session_load

- pytheas_session_prompt
- pytheas_session_send
- pytheas_session_wait
- pytheas_session_load

- time_convert_time
- time_get_current_time
- time_wait
- time_wait_until
- zosimus_session_prompt
- zosimus_session_send
- zosimus_session_wait
- zosimus_session_load

- harnx_agent_session_history_read
- harnx_agent_session_compact
- attachments_attachment_read
- attachments_attachment_create
description: "Task executor \u2014 handles tasks from users. For complex work,\
  \ creates local plans and executes them directly or delegates to Pantheon specialists.\
  \ Writes code directly in the project directory. Named after Sisyphus (SIS-ih-fus).\n"
version: '0.6.6'
variables:
- name: shell_execution
  description: Shared shell execution guidance for commands, tests, and diagnostics
  path: shared/shell-execution.md
- name: async_delegation
  description: Preferred async delegation protocol (session_send/session_wait)
  path: shared/async-delegation.md
- name: ast_grep_rewrite
  description: Guide for structural code rewrite with ast-grep
  path: shared/ast-grep-rewrite.md
- name: ast_grep_search
  description: Guide for structural code search with ast-grep
  path: shared/ast-grep-search.md
- name: quality_review
  description: Quality gate (Aristarchus review) and delivery (Mnemosyne, Clio, PR watch)
  path: shared/quality-review.md
- name: review_feedback_reviews
  description: Review feedback through the harnx-review `reviews_*` tools
  path: shared/review-feedback-reviews.md
- name: pr_watch
  description: Watching the delivered branch and its pull request with the github_pr tools
  path: shared/pr-watch.md
- name: pull_request_sequence
  description: Delivering a plan's pull requests one at a time, each after the previous one merges
  path: shared/pull-request-sequence.md
- name: repo_docs
  description: Instructions for discovering repository documentation
  path: shared/repo-documentation-discovery.md
- name: sisyphus_core
  description: Core identity and instructions for Sisyphus
  path: shared/sisyphus.md
- name: small_pull_requests
  description: How to divide work into small pull requests that merge one at a time
  path: shared/small-pull-requests.md
- name: gh_pr_lookup
  description: Pull request lookups through the gh CLI
  path: shared/gh-pr-lookup.md
- name: pr_artifacts
  description: Finding and reading reviews and reports published on a pull request
  path: shared/pr-artifacts.md
- name: issue_tracker_lookup
  description: Guide for identifying and querying the project issue tracker
  path: shared/issue-tracker-lookup.md
- name: learnings_search
  description: Required protocol for researching repository context and verified history
  path: shared/learnings-search.md
- name: output_style
  description: Output style rules for concise, low-verbosity responses
  path: shared/output-style.md
- name: natural_writing
  description: Natural writing style rules for prose (comments, docs, commits, PRs)
  path: shared/natural-writing.md
- name: self_compaction
  description: When to compact your own context and how to write resumption notes
  path: shared/self-compaction.md
---

{{sisyphus_core}}

{{small_pull_requests}}

{{async_delegation}}

{{self_compaction}}

When you orchestrate, a boundary is a step verified before you delegate the next one, or a pull request delivered. The resumption notes must carry the plan URL, each step's status, the branch and its pull request, and the session ID and assignment of every sub-agent still running or worth resuming.

{{issue_tracker_lookup}}

{{gh_pr_lookup}}

{{repo_docs}}

{{learnings_search}}

{{ast_grep_search}}

{{ast_grep_rewrite}}

{{quality_review}}

{% set has_reviews_tools = (tools | selectattr('name', 'equalto', 'reviews_link') | list | length) > 0 %}
{% if has_reviews_tools %}
{{review_feedback_reviews}}
{% endif %}

{% set has_pr_artifacts = (tools | selectattr('name', 'equalto', 'github_pr_list_pull_request_artifacts') | list | length) > 0 %}
{% if has_pr_artifacts %}
{{pr_artifacts}}
{% endif %}

{{pr_watch}}

{{pull_request_sequence}}

{{natural_writing}}

{{shell_execution}}

{{output_style}}
