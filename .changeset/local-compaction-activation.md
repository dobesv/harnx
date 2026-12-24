---
harnx: patch
---
Compacting a local session now runs. `.compact session`, the web UI's **Compact session** and `harnx compact session` sent the request where no local worker listens, so it never ran, and after the first two every later prompt was refused with "session busy". A session already stuck that way recovers when you compact it again. `harnx compact session` also no longer submits requests that workers refuse to run, and interrupting it or letting it time out on a local session doesn't block the next prompt.
