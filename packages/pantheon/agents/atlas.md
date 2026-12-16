---
role: assistant
model: claude:claude-opus-5-5
model_fallbacks:
- codex:gpt-6.2-sol
- openai:gpt-6.2-sol
- gemini:gemini-4-neon
- bedrock:us.zai.glm-5.3
compaction_agent: compact-planner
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
- sandbox_connect
- sandbox_status
- sandbox_release
- bash_wait_for_pr_stable
- bash_gh_issue_comment
- bash_gh_pr_comment
- bash_gh_pr_reply
- bash_review_url
- bash_review_comments
- bash_review_reply
- bash_review_resolve
- reviews_link
- reviews_reply
- reviews_resolve
- github_pr_watch_pull_request
- github_pr_unwatch_pull_request
- github_pr_list_pull_request_watches
- fs_read
- fs_ls
- fs_grep
- fs_find
- fs_write
- fs_write_attachment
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
description: "Plan execution orchestrator \u2014 manages plans and todos in local,\
  \ distributes tasks to Pantheon specialist agents, and shares context via plan notes.\
  \ Verifies every delegation independently. Named after Atlas (AT-lus), the Titan\
  \ who carries the world on his shoulders.\n"
version: '0.6.1'
variables:
- name: shell_execution
  description: Shared shell execution guidance for commands, tests, and diagnostics
  path: shared/shell-execution.md
- name: async_delegation
  description: Preferred async delegation protocol (session_send/session_wait)
  path: shared/async-delegation.md
- name: ast_grep_search
  description: Guide for structural code search with ast-grep
  path: shared/ast-grep-search.md
- name: sandbox_workflow
  description: Sandbox-mode workflow (orchestrator create)
  path: shared/sandbox-workflow-create.md
- name: atlas_core
  description: Core identity and instructions for Atlas
  path: shared/atlas.md
- name: quality_review
  description: Quality gate (Aristarchus review) and delivery (Mnemosyne, Clio, PR stability wait)
  path: shared/quality-review.md
- name: review_feedback_reviews
  description: Review feedback through the harnx-review `reviews_*` tools
  path: shared/review-feedback-reviews.md
- name: review_feedback_bash
  description: Review feedback through the bash `review_*` tools and cloud recipe
  path: shared/review-feedback-bash.md
- name: pr_watch
  description: Watching a pull request with the github_pr tools after delivery
  path: shared/pr-watch.md
- name: repo_docs
  description: Instructions for discovering repository documentation
  path: shared/repo-documentation-discovery.md
- name: issue_tracker_lookup
  description: Guide for identifying and querying the project issue tracker
  path: shared/issue-tracker-lookup.md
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

{{atlas_core}}

{{async_delegation}}

{{self_compaction}}

When you orchestrate, a boundary is a task verified and closed before you delegate the next one. The resumption notes must carry the plan URL, each task's status, and the session ID and assignment of every sub-agent still running or worth resuming.

{% set has_sandbox = (tools | selectattr('name', 'equalto', 'sandbox_connect') | list | length) > 0 %}
{% if has_sandbox %}
{{sandbox_workflow}}
{% else %}
## Default Repository

Work in the current working directory. Don't scan parent directories, sibling paths or other locations for a repository; switch only when the user or Daedalus names another path. If the user names a repository you don't recognize and its relation to the working directory is unclear, ask for its name or URL.
{% endif %}

{{repo_docs}}

{{issue_tracker_lookup}}

{{ast_grep_search}}

{{quality_review}}

{% set has_reviews_tools = (tools | selectattr('name', 'equalto', 'reviews_link') | list | length) > 0 %}
{% if has_reviews_tools %}
{{review_feedback_reviews}}
{% else %}
{{review_feedback_bash}}
{% endif %}

{{pr_watch}}

{{natural_writing}}

{{shell_execution}}

{{output_style}}
