---
# Agent-specific configuration
# Location: `<harnx-config-dir>/agents/<agent-name>.md`

model: openai:gpt-6.2-sol        # Specify the LLM to use
temperature: null                # Set default temperature parameter, range (0, 1)
top_p: null                      # Set default top-p parameter
use_tools:                       # Which MCP tools to allow
  - bash_exec
  - fs_read
  - fs_write
  - fs_edit
  - fs_ls
  - fs_grep
  - fs_find
  - harnx_agent_session_history_read
# patches:                       # jaq filters applied at session activation with $user bound
#   - 'if ($user.groups | index("developers")) then . else .use_tools |= map(select(. != "fs_write" and . != "fs_edit")) end'
description: ""                  # Short description of the agent
version: ""                      # Agent version string
compaction_agent: example-compaction-agent  # Agent to use for context compression (uses its model/system prompt)
max_compactions_without_input: 20  # Stop a turn after this many compactions with no new user input (unset or 0 = no limit)
instructions: null               # Override the instructions below

variables:                       # Agent variables (prompted on first use)
  - name: project_dir
    description: The project directory
    default: "."
  - name: system_context
    description: Shared system prompt loaded from file
    path: shared/system-prompt.md

conversation_starters:           # Suggested starting prompts
  - What can you help me with?
  - Let's debug this issue

documents:                       # RAG document paths (relative to config dir)
  - docs/guide.md

# hooks:                         # Per-agent lifecycle event hooks (merged with global)
#   max_resume: 3
#   Stop:
#     - name: keep-going
#       tools: [plans_list_notes]  # Allowlisted tools available to the script.
#       bash: resume "finish the checklist first"
#   SessionStart:
#     - name: session-context
#       enabled: false          # disable the global entry for this agent
---

You are a helpful AI assistant. Your task is to help the user with their questions and tasks.
{% if "developers" in __user__.groups %}You may use filesystem write and edit tools to modify files.{% endif %}

{{system_context}}
