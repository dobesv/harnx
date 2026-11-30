---
harnx: minor
---
The script-mode `bash` tool takes `env`, a list of `{name, value}` pairs exported into the script before it runs, so a model can pass a long prompt or file content to a script as `"$NAME"` (or `os.getenv("NAME")` in Python) without shell escaping, and its call row shows the script with only each variable's name and size.
