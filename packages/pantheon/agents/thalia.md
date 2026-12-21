---
role: subagent
model: gemini:gemini-4-hydrogen
model_fallbacks:
- codex:gpt-6.2-sol
- openai:gpt-6.2-sol
- claude:claude-sonnet-5-5
- bedrock:us.zai.glm-5.3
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
- plans_add_note
- plans_get_note
- plans_get_plan
- plans_list_notes
- plans_update_note
- fs_rollback_file
- harnx_agent_session_history_read
- attachments_attachment_read
description: "Testing adequacy specialist — evaluates test coverage, edge case handling, assertion quality, test isolation, and identifies untested code paths. Named after Thalia (thuh-LY-uh), the Muse of comedy — finding what's absurdly untested.\n"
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
- name: thalia_core
  description: Core identity and instructions for Thalia
  path: shared/thalia.md
- name: output_style
  description: Output style rules for concise, low-verbosity responses
  path: shared/output-style.md
- name: policy_test_coverage
  description: Test coverage policy — trigger, exemptions, opt-out rules
  path: shared/policy-test-coverage.md
- name: muse_output_format
  description: Output format and verification requirements for Muse findings
  path: shared/muse-output-format.md
---

{{thalia_core}}

{{policy_test_coverage}}

{{repo_docs}}

{{ast_grep_search}}

{{shell_execution}}

{{review_read_only}}

{{output_style}}

{{muse_output_format}}

{{review_records}}
