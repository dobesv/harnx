---
harnx: minor
---
Structural outlines now show JSON/YAML container counts and sizes (`array[1000] 56.1 KiB`), list Markdown fenced code blocks with selectable JSON/YAML/NDJSON children (`Report > code[1]#/items/0`), and navigate NDJSON records (`/N`) and prose with line-start JSON values. `attachment_read`, `fs_read` and `read_exec_log` accept `language: ndjson` and `language: mixed`, and `attachment_read` detects these formats in `text/plain` attachments. Outline IDs from earlier versions are no longer accepted; take a fresh outline.
