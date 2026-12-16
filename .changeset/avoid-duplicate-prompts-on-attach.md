---
harnx: patch
---
Fix a TUI bug where recovering a session after the agent replied could append the original prompt again, making it appear twice in the transcript and in later model context.
