## Progress check

Add a section headed `## Progress check` to the summary, placed immediately before the "Sources worth reloading" section (or last, if you leave that section out). The agent that continues from this summary reads it as an instruction, so address it to that agent in the second person ("You should…") and keep it short.

Compare the transcript with `<earlier_summary>` when there is one: were the earlier next steps done, do the same errors, commands, files or failed fixes keep recurring, and did the approach change since then? Judge only from what the transcript shows.

Choose exactly one verdict and open the section with it:

- `progressing`: the work is moving toward the goal. Give brief evidence, such as the steps finished or the new ground covered since the earlier summary. You should continue with the next actions.
- `stalled`: the same problem has recurred without a fix. Name the repeated pattern (the error, command, file or failed fix and how often it came back) and one concrete different approach to try next. Say "You should try X instead of Y".
- `looping`: the agent keeps repeating the same attempts and a different approach is unlikely to help, or it can't proceed without something it doesn't have. Say "You should stop working and reply with what you tried, the evidence that it didn't help, and what you need, and ask the user or parent agent for direction".

Every verdict needs evidence from the transcript: cite the repeated error, command or result, or the finished steps. When the evidence is weak (no earlier summary, new ground covered, a single failure, or work that is only slow or long), choose `progressing`. Never invent failures or repetition. If a `<user>` message after the earlier summary gives new direction, such as telling the agent to continue or to skip something, or overriding earlier advice to stop, judge progress against that direction and don't repeat the earlier `stalled` or `looping` advice. This section only advises; it doesn't end the task.
