---
harnx: patch
pantheon: patch
---
Make long plans cheaper to work with. `plans_list_notes` now returns each note's summary, capped at 200 characters, with a null `body`; only notes without a summary get a body preview. The plan, task and note getters now say how to read one section or search with `attachment_read`, and Atlas reads the whole plan once, then looks up the parts it needs.
