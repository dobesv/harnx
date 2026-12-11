---
harnx: patch
---
Fix a write to a session that was deleted within the last hour creating a leftover stream for it. The write is now refused as "deleted", and so is a read that would have created the stream.
