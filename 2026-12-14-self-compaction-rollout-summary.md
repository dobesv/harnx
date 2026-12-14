# Extend agent self-compaction to Pytheas and Atlas, and lower Iris's backstop: work summary

Written at delivery from the working session, local session logs and local telemetry; no plan was written before the work.

## Goal

Agent self-compaction shipped for Iris and Hephaestus: a context-size note at 180,000 tokens and the `harnx_agent_session_compact` tool. The developer asked whether it was being used and whether it helped, and then whether to improve it, extend it or drop it.

## What was done

The first five days of local use were measured, across 116 Iris and Hephaestus sessions (65 before the feature, 51 after):

- 61 self-compactions in 33 of the 51 later sessions, none refused, all in `notes` mode. Automatic compactions fell from 242 to 3.
- Hephaestus compacts within a few thousand tokens of the note. Its mean request shrank from about 118K to 104K tokens.
- Iris compacts after the first note about two times in three and otherwise carries on to the second or third. With a 600,000-token backstop its mean request grew from 119K to 171K tokens.
- In the 25 tool calls after a compaction, agents that compacted themselves called the history tool far less and resumed editing sooner than after an automatic compaction. Iris still re-reads about a dozen files either way.

Three package changes followed:

- Iris's `compress_threshold` drops from 600,000 to 300,000.
- Pytheas gets the note, the tool and the shared rubric, with its 800,000 threshold unchanged, plus guidance on what a boundary is for research.
- Atlas gets the same, with its threshold raised from 200,000 to 300,000, plus guidance on what a boundary is for an orchestrator and what its notes must carry.

The rollout test now lists the four agents and their thresholds.

## Verification

The repository's verification pipeline: build, format, Clippy, affected tests, quality gate and changeset check. The prompt-rendering tests cover the rollout: each opted-in agent has the note threshold, both tools and the rubric rendered once, and no other agent has any of them.

## Decisions

- **Keep the feature and tune it.** The alternative was dropping it and returning to the 200,000 automatic threshold. The developer decided, on the agent's recommendation. It is roughly cost-neutral for Hephaestus, saves a summarizer request per compaction, and the one regression came from Iris's threshold, not the mechanism.
- **Lower Iris's backstop to 300,000 instead of rewording the note.** The agent proposed it and the developer agreed. It caps the cost of deferring at one extra note interval with a one-line change.
- **Enable Pytheas.** The developer chose it because it tends to build up a lot of context; telemetry agreed (largest mean request of any agent, second-highest cost).
- **Leave Pytheas's backstop at 800,000.** The agent decided. Research agents were given that threshold deliberately, and Pytheas's sessions are short. It runs on the same model as Iris, so it may also defer; lowering the threshold then is a one-line change.
- **Enable Atlas, with a 300,000 backstop.** The agent proposed Atlas and the developer agreed. Its sessions are the longest and it compacted automatically many times in each. At 200,000 the automatic compaction would fire almost straight after the note; 600,000 was rejected because a missed note is expensive on its model.
- **Don't enable the review Muses.** The agent decided. Their sessions are about 20 requests long, so little work follows a compaction, and compacting mid-review risks dropping evidence.
- **Deferred:** finding out why Iris re-reads files after compacting, and re-measuring Atlas and Pytheas once they have a few days of use.

## Learnings

- Nine sessions grew far past 180,000 tokens with no note at all, and seven more got their first note late. The likely cause is a worker still on the older binary while the package was already updated: the older binary honours the new `compress_threshold` but ignores `compact_notice_tokens`, so the agent gets the raised backstop without the note. This was not confirmed against worker start times.
- Continuation quality can be measured from existing session logs with no new instrumentation: count reads of files and plan notes the agent had already read, in the tool calls after each compaction. Reads made through the shell are invisible to it.
- Self-compactions happen at boundaries the agent chose, so comparing them with automatic compactions is not like for like: the calls before a self-compaction already contain fewer re-reads.
- The telemetry timeline alone cannot tell an agent-requested compaction from an automatic one, and carries no dates; the session log's `compress` entries can.
