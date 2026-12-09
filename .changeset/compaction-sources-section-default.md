---
harnx: patch
---
The built-in compaction prompt, and the example compaction agent, ask the summarizer for a "Sources worth reloading" section: at most 15 one-line entries, each with what the source is, what it established and its `call_id`, copied exactly from the transcript's `<tool_result call_id="…">` attribute or from the earlier summary's section. Entries carry forward across compactions, merged and pruned to the cap, and the section says how to reread one with `harnx_agent_session_history_read` and `view: "body"`, how to continue a scan that stopped (`status: "scanning"`, or a text reply saying the scan stopped), and how to target a listed entry with `index_min` when a `call_id` repeats.
