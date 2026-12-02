---
harnx: patch
---
The fetch tools now take `headers` as a list of `{name, value}` entries, so OpenAI strict mode can send all six fetch tools strict. A header name given twice (ignoring case) is rejected as a recoverable error. The older `{name: value}` map is still accepted.
