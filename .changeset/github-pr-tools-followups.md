---
harnx: patch
---
`list_pull_request_comments` no longer returns a `next_since` when one comment source is stuck at its page cap behind older comments edited since `since`, even if the list was also cut to fit: any later cursor could skip that source's unread comments. A write that GitHub answers with a redirect now names the `Location` it pointed to and says the repository may have been renamed or transferred.
