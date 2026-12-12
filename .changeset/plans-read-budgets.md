---
harnx: minor
---
Add configurable plans read budgets, complete-or-error reads and concise list body previews.

All six plans getters/lists accept positive `max_output_bytes` and `on_overflow`
controls. Getters select literal body lines with `head_lines`/`tail_lines`; lists
reject line controls and fit whole-record prefixes with truthful continuation in
non-error modes. `error` requires the selected document or ordinary page intact,
including script callers. Budgets count complete serialized response envelopes.

Note/task getters now default to 16 KiB; plan getters and all lists default to
128 KiB. Both note and task lists return only the literal first body line, capped
at 200 Unicode scalar values, without trimming or ellipses. Use getters for full
bodies and explicit sufficient budgets plus `error` for complete machine reads.

Structured reads no longer duplicate their full JSON in text; read
`structuredContent`. Overflow previews have distinct `{status:"preview", preview,
recovery}` objects instead of partial documents. Text callers retain their
rendering path. Native transport limits still apply; independent MCP bridge
preview policies remain outside this complete-or-error guarantee.

Ship with the Pantheon full-data consumer migration: older consumers can hit smaller
defaults, while complete-read consumers need these flags. Mutation schemas and compact write
confirmations are unchanged.
