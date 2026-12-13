---
harnx: patch
---

Keep sandboxed command environment values out of the sandbox helper's startup environment and arguments. Pin helper selection before command invocation and transfer child-only values through private stdin, preserving scoped authentication and template precedence even with dynamically linked helpers.
