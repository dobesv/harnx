---
harnx: minor
---
The filesystem server's new `create_attachment` tool (`fs_create_attachment` to agents) stores a file of up to 100 MiB as a session attachment and returns its `cid:` URL.

The file's bytes never pass through the conversation, so it works for binary files and for output too large for `attachment_create`. The tool description and `docs/agents/tools.md` show how to save command output and attach it. The Kubernetes sandbox gateway doesn't offer the tool yet. On a broker with restricted accounts the filesystem server needs write access to the attachment store; `docs/deployment/tools.md` lists the permissions.

`attachment_read` now displays JavaScript and any `+json` or `+xml` type as text, including the source of SVG images. `attachment_create` accepts those types without `encoding: "base64"`, and like other text types they must be UTF-8. Oversized tool results of those types now keep their type when they're stored as attachments, instead of becoming `text/plain`.
