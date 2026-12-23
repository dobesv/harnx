---
harnx: patch
---
Tool call rows for `bash_exec`, `bash_read_exec_log` and `fs_read` no longer show empty labels such as `[head:]` for omitted options. Commands that start with a shebang, such as Python scripts, now show that line and no longer have a `$` shell prompt.
