---
harnx: patch
---
A turn whose worker claimed the session and then stopped within the first couple of seconds now fails after about 15 seconds with "The worker handling this session stopped without answering". Before, the client waited the full claim timeout (60 seconds by default) and then reported that no worker had claimed the session.
