---
harnx: patch
---
A script that calls a tool needing a person now says what is missing. The command exits 126 with `needs approval: <tool>` or `needs user input: <tool>`, and Python raises a `RuntimeError` with the same reason. The message tells the model to call the tool directly, unless only scripts may use that tool. Before, both cases read as `blocked` or as a plain tool error.
