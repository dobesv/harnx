---
harnx: minor
---
`harnx-openapi-tools` no longer fails a successful call whose result is too large to return inline. When any reply shape (pretty JSON text, or compact text plus `structuredContent`) is over the cap, every caller gets a bounded text-only preview instead. Over NATS with a trusted session, the full result (pretty JSON of the sanitized envelope) is kept as a session attachment that `attachment_read` can outline and `select` from. Response bodies over their download limit (256 KiB for JSON) are still rejected with `limit_exceeded`, and results that fit are returned unchanged. New flags: `--max-result-bytes` (clamped to the reply limit), `--result-shape`, `--no-retain-result`, `--no-result-outline` and `--tool-result-policy` (globs match operation tool names).
