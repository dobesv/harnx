---
harnx: patch
---
The compaction transcript now gives the summarizer a `call_id` on each typed `<tool_call>` and `<tool_result>` (when the id is usable and the result was actually logged under it; a placeholder replay made up for a lost result gets none) and a `bytes` size on each typed `<tool_result>`, so a summary can point back at results worth rereading with `harnx_agent_session_history_read`.
