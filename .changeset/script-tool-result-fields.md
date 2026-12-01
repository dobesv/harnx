---
harnx: minor
---
A script tool can now describe its result for `bash` scripts. With `output: json`, `output_schema` lists the result's fields under `FIELDS (-o json)` in `help <tool>`, and `script_output` gives the tool's command a shell form (the field it prints, its stderr and its exit status), as native tools have. The new `output: mcp` lets a body print an MCP tool result: the model reads its `content`, and scripts read its `structuredContent`.

Two changes to existing `output: json` tools called from the `bash` tool: Python now gets an array or a number as that value instead of its JSON text, and an object with a `content` or `structuredContent` key is treated as data, not as an MCP result.
