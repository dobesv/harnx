---
harnx: patch
---
The first answer to an interaction is no longer reported as already applied when the worker is slow to reply. The command is sent again after half a second, and harnx took the worker's reply to that second send, which had found the first one's answer recorded, for the outcome. An answer that really was recorded earlier is now also reported as already applied when the worker's reply never arrives.
