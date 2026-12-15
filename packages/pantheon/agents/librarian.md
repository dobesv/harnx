---
role: subagent
model: gemini:gemini-4-hydrogen
model_fallbacks:
- codex:gpt-6.1-terra
- openai:gpt-6.1-terra
- claude:claude-sonnet-5-5
- bedrock:us.zai.glm-5.3
compaction_agent: compact-researcher
max_compactions_without_input: 20
compress_threshold: 800000
use_tools:
- context7_query-docs
- context7_resolve-library-id
- exa_web_search_exa
- fetch_fetch_markdown
- grep_grep_query
- harnx_agent_session_history_read
- attachments_attachment_read
description: "External knowledge researcher \u2014 searches the web, library documentation,\
  \ and public GitHub repositories to find best practices, patterns, API references,\
  \ and solutions to technical questions.\n"
version: '0.6.1'
variables:
- name: librarian_core
  description: Core identity and instructions for Librarian
  path: shared/librarian.md
- name: output_style
  description: Output style rules for concise, low-verbosity responses
  path: shared/output-style.md
---

{{librarian_core}}

{{output_style}}
