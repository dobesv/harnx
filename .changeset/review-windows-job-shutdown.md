---
harnx: patch
---
Wait for Windows Git helper process handles during JobObject shutdown, including after the Git leader has exited, before returning from a timeout or output failure.
