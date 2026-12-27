---
harnx: minor
---

`harnx prompt --tui` opens the TUI and sends the prompt as the first message. Add `--draft` to leave it in the composer instead, and `--session-file PATH` to keep the open session's agent and ID in a file for the program that started harnx. A new example script uses these to run harnx in the Orca IDE, with your harnx agents in Orca's model menu, your harnx sessions in its session history, and the same session after Orca restarts a terminal; `docs/orca.md` explains the setup.
