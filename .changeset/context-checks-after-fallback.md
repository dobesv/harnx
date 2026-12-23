---
harnx: patch
---

After a model fallback, context checks use the context window of the model that answered. Before, `harnx_agent_session_compact` could tell an agent to keep working when the fallback model was nearly full, `harnx_agent_session_history_read` could return more than the fallback had room for, and compaction could keep a prompt too large for it.
