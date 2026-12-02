---
harnx: minor
---

The script-mode `bash` tool now honours a shebang on the script's first line. `#!/usr/bin/env python3` (or `python3`/`python`, directly or through `env`, including `env -S`) runs the whole script as Python in the embedded interpreter, with `tools`, the `env` parameter and traceback line numbers working as they do for `python3 <<'PY'`. A `bash` or `sh` shebang, or none, runs as Bash as before. Any other interpreter is refused with a recoverable error before the script runs.
