---
harnx: patch
---
Fix the TUI holding back a follow-up that carries attachments, such as a large paste saved as `paste-1.txt`, while the agent is busy. The message is now added to the running session right away, like plain text, so a wait that stops on new messages ends and the agent sees the attachment content.
