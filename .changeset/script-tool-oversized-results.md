---
harnx: minor
---
Cap script tool results at 131072 serialized bytes. Stderr is trimmed first; stdout that still doesn't fit is stored as a session attachment and replaced by an outline or excerpt preview with its `cid:` URL, readable with `attachment_read`. Oversized `json`/`mcp` previews drop `structuredContent`. Failures stay failures with bounded diagnostics, and `json` stdout cut by the capture cap is retained and labelled partial. `mcp` stdout is previewed, shown in failure diagnostics and retained only as the model would see it, without user-only content; `mcp` stdout that doesn't parse is never retained. Without storage the preview says the original was not retained.
