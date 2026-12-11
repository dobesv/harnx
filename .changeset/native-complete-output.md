---
harnx: minor
---
Add explicit `on_overflow: error` to native filesystem, attachment, command/log and built-in Bash tools.

Selected content now fits its byte budget or fails instead of returning a successful preview, including script and structural reads. Known capture loss fails explicitly. Command output-delivery errors retain execution status and available log recovery: execution may already have caused side effects. Existing overflow modes and fixed-policy templates are unchanged; MCP bridges and transport limits remain independent.
