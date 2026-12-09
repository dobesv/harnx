---
harnx: minor
pantheon: minor
---
Agents can now compact their own context at a point they choose, using a soft threshold and their own resumption notes.

A new per-agent setting, `compact_notice_tokens`, makes harnx add a `[Runtime note]` each time the request context crosses a new multiple of it (180K, 360K, 540K for `180000`). The note reports the context size, the thresholds, the share taken by tool results and the three largest results, and suggests compacting at the next natural boundary. Unset or `0` turns the notes off, and the setting is independent of `compress_threshold`. It exists only in agent config and front matter.

The new built-in tool `harnx_agent_session_compact`, enabled through `use_tools`, compacts the session with the agent's own notes. In `notes` mode no compaction-agent request is made and the notes stand in for the summary. In `summarize` mode the compaction agent summarizes the earlier history and the notes follow it verbatim. The tool rejects calls that wouldn't help: context well under the threshold, little to reclaim, empty or over-long notes, or other tool calls in the same round. It needs `harnx_agent_session_history_read` enabled. Threshold compaction is unchanged and remains the backstop.

Pantheon adds a shared self-compaction section on when to compact and how to write notes, used by Iris and Hephaestus. Both now set `compact_notice_tokens: 180000`, raise `compress_threshold` from 200000 to 600000, and list `harnx_agent_session_compact`. The raised hard threshold means longer sessions on these two agents send more context per request. The package now requires harnx 0.37.0: older harnx ignores the new key when it loads the agents, and `harnx validate` reports `unknown-key` for `compact_notice_tokens` and `unknown-tool` for `harnx_agent_session_compact`.
