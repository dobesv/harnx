---
harnx: patch
---
The TUI now starts with ordinary keyboard input when the terminal doesn't answer the keyboard-enhancement query, instead of exiting. If terminal setup fails partway, harnx restores the terminal before it reports the error.
