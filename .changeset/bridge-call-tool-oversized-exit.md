---
harnx: minor
---
`harnx-mcp-bridge --call-tool` now exits `0` when a successful tool returns a result over the byte cap. The direct call still can't keep the original, so stdout gets a bounded preview marked "original not retained" instead of an `isError: true` size error. The exit status follows the tool's own `isError`: an upstream error still exits `1`.
