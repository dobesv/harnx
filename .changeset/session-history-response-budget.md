---
harnx: minor
---
`harnx_agent_session_history_read` now fits its whole response as returned, including JSON escaping and the `structuredContent` copy a script gets, to `max_output_bytes` on every path: pages, `jaq` output, `entry_index` + `byte_offset` continuations and navigation. The default drops from 128 KiB to 32 KiB. Near the session's compaction threshold (measured the way compaction measures it, including a count a fallback model made) a read is also held to the larger of 4 KiB and a quarter of the room left, and the response says so in a `budget: {requested, applied, reason: "context_headroom"}` field; continuations keep the caller's own `max_output_bytes`. `<agent>_session_load` keeps its 128 KiB default.
