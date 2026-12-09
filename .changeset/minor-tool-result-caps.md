---
harnx: minor
---
Cap `plans` `get_plan`/`get_task`/`get_note`, `grep_query` and `harnx_read_session_meta`/`harnx_write_session_meta` results at 131072 serialized bytes. Oversized plan documents return a Markdown preview with the plan or item URL to read through `attachment_read`; oversized grep reports return their head and tail with a hint to narrow the query; oversized session metadata is stored as a session attachment and previewed with its `cid:` URL, or marked not retained without storage. Results within the limit are unchanged and successful calls stay successful.
