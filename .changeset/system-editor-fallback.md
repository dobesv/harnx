---
harnx: patch
---

On Linux, editing a message or config file without an editor configured now opens the system's `sensible-editor` or `editor` command before trying `nano`. An editor that can't be found is now named in the error, and an empty `VISUAL` or `EDITOR` counts as unset.
