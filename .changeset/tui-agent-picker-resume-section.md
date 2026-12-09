---
harnx: minor
---
The TUI agent picker now lists up to five recent sessions recorded in the current folder, or in the same repository and branch, under a "Resume session:" header above the agents. Enter on one of them switches to its agent and session in one step. Suggestions load in the background, cluster by cluster, so the agent list still appears and accepts input immediately. Only sessions that recorded tool context (a bash or file tool ran in them) can match; other sessions still show up in the regular session picker.
