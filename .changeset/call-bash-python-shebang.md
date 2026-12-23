---
harnx: patch
---
`harnx call bash` runs a script that starts with a Python shebang without needing `--tools`. It finds the tools the script calls as `tools.NAME` instead of failing with a Bash syntax error.
