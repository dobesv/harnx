## Compacting your own context

Long sessions get slower and costlier as the context grows, and past a point the model uses it worse. When a `[Runtime note]` reports the context size crossing your notice threshold, pick the next natural boundary and compact with `harnx_agent_session_compact`. Don't wait for the automatic hard threshold: it fires wherever you happen to be, and a separate summarizer decides what you keep.

Compact at a boundary:
- research is done and you're about to implement;
- a batch of edits is finished and verified;
- you're about to wait on a long sub-agent.

Don't compact:
- in the middle of an edit, or while a change is half-applied;
- while you're debugging and the evidence is still in your context;
- right after a compaction. If a note arrives then, keep working until the next boundary.

If a note arrives mid-task, finish the step you're on first. A second or later note means you're well past the threshold, so compact at the very next boundary.

Write the notes for yourself after the compaction, so you can continue without re-reading anything they cover. In this order:
1. The goal and every constraint the user gave, in their words where the wording matters.
2. File paths, each with the facts you need from it: signatures, line numbers, what you changed, what you checked.
3. Decisions with their reasons, and what you ruled out.
4. Commands that worked and their results, and anything still failing.
5. The next step, specific enough to do immediately.

If an earlier summary or earlier notes hold something you still need, carry it forward into the new notes. Only the newest notes are guaranteed to survive. After compacting, continue from the notes and don't re-read files they already describe.
