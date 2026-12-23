---
harnx: patch
---
A lifecycle hook that fails to run, for example because its script calls a command that doesn't exist, now shows a warning that names the event, the hook and the reason. Before, a hook with the default `on_error: allow` failed with only a line in the worker log. The Web UI now also shows the warnings and errors that a turn reports, such as a prompt rejected by a hook, which it used to drop.
