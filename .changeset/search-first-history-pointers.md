---
harnx: patch
---
Point agents at searching an earlier tool result before reloading it. The repeat-guard pointer and the list of earlier results now give a `view: "body"` + `grep` search for each result with a call id, then the bounded history read of the call and result; rows without a call id keep the read arguments alone. The list stays within 6 KiB and 40 rows including its guidance. The post-compaction recovery note tells the agent to rely on the summary first and to search a result for a detail instead of reloading it; notes written by earlier versions are still hidden in display views.
