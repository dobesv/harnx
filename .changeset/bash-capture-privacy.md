---
harnx: patch
---
Create Unix bash-tool capture directories with owner-only permissions before opening stdout or stderr logs. Private review output stays captured and available through normal results and log reads without exposing it to unrelated local users through shared temporary directories. Non-Unix deployments require equivalent inheritable filesystem ACLs; existing capture logs are not migrated.
