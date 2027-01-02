---
harnx: patch
---
A prompt sent from the web UI just as the session's turn ends joins the running turn or starts one instead of failing with `cannot append late steering`. A pull request watch whose update hit the same moment delivers it on the next try instead of failing every time.
