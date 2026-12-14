---
harnx: patch
---
With access rules enabled, the HTTP server returns a retryable 503 if a session actor cannot confirm the session that was authorized for a prompt, approval, interaction, surface action, cancellation, or compaction. This includes first prompts that reserve a client-chosen session ID.
