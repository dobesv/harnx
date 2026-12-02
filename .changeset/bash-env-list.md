---
harnx: patch
coding: patch
pantheon: patch
---
`bash_exec` and `bash_spawn` take `env` as a list of `{name, value}` entries.

This lets OpenAI strict mode send both tools strict. A variable named twice is rejected as a recoverable error, like an invalid name, and only `{name, value}` objects count as entries. The older `{name: value}` map and `null` are still accepted. The shipped proxy-auth middleware and the example credential middleware accept either form and forward the list form; the credential middleware rejects malformed or repeated entries before the provider's values replace them.

Custom middleware that edits `env` on `bash_exec` or `bash_spawn` now receives the list form from model calls and must stop treating it as a map. `docs/middleware/configuration.md` (section "Bash env is a name/value list") shows how to handle both forms.

In bash scripts, a tool parameter that is a list of `{name, value}` strings is now a repeated `--flag NAME=value` option, split at the first `=`: `bash_exec --env FOO=bar` or `fetch_fetch_markdown --headers Accept=text/html --headers X-Token=abc`. A value without `=` or an empty name is a usage error (exit 2) that doesn't quote the argument. `help <tool>` shows `[--env <name=value>]...`, and `--json` and Python `tools.NAME(...)` still take the list of objects.
