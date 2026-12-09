---
coding: patch
---
The coding compaction prompt asks the summarizer for a "Sources worth reloading" section: at most 15 one-line entries, each with what the source is, what it established and its `call_id`, copied exactly from the transcript's `<tool_result call_id="…">` attribute or from the earlier summary's section. Entries carry forward across compactions, merged and pruned to the cap. The section says how to reread a source, how to continue a scan that stopped (`status: "scanning"`, or a text reply saying the scan stopped), and how to target a listed entry with `index_min` when a `call_id` repeats.
