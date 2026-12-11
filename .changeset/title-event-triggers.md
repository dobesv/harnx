---
harnx: patch
---
Regenerate session titles on events instead of a timer: the first title waits until the conversation reaches about 1,000 tokens, then titles update at every final reply, after every compaction, and when a tool loop grows by `title_update_threshold` tokens. An agent waiting on a sub-agent no longer makes title requests. The `title_update_interval_secs` setting is removed; old configs still load, and `harnx validate` reports the key as unknown.
