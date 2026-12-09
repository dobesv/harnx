---
harnx: minor
---
`harnx-fetch-tools` model results now follow an output policy when the call passes none of `max_length`, `start_index`, `head_lines`, `tail_lines` or `max_output_bytes`. A page that fits (131072 serialized bytes by default) comes back whole, with no line limits; a larger one becomes a bounded preview with a structural outline or head/tail excerpt. Over NATS with a trusted session, the full presented text (for `fetch_json`, the complete pretty JSON) is kept as a session attachment that `attachment_read` can outline and `select` from. Calls that pass a window argument, image results and `bash` script results are unchanged. New flags: `--max-result-bytes`, `--result-shape`, `--no-retain-result`, `--no-result-outline` and `--tool-result-policy`.
