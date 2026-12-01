---
harnx: patch
---
Sub-agent `session_new`, `session_prompt` and `session_send` now take `metadata.variables` as a list of `{name, value}` entries, so OpenAI strict mode can send these tools strict. Omitting the list keeps stored variables, a supplied list replaces them, and `[]` clears them; a name given twice is rejected without dispatching. The older `{name: value}` map is still accepted.
