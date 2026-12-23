---
harnx: patch
---
Fix signing out of the diff-review UI after another tab replaced the session's security token. Sign-out now fetches the current token and retries once, instead of failing repeatedly and leaving the session active.
