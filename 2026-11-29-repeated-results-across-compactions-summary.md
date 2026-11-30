# Stop agents re-fetching large results after every compaction: work summary

Written at delivery from the conversation, issue #3097, the branch's commits and diff, an independent model review, and dumps of three stored research sessions. No plan was written before the work.

## Goal

A research agent's session compacts, the summary keeps little of each large tool result, the agent asks for the results again, the context fills and the session compacts again. Issue #3097 reported one session with 711 fetches against 82 URLs and 19 compactions in 33 minutes. The cost is input tokens: every round re-reads a context that is refilled with content the agent already had.

## What was done

Four parts, switched together by `loop_detection.repeated_results` (default on, overridable per agent):

1. **The history tool is bounded.** `harnx_agent_session_history_read` reads through the reader `session_load` already used for a child session: the whole serialized page fits `max_output_bytes` (128 KiB by default), long entries are cut to head and tail previews, holes are listed in `omitted_ranges` and recovered with `entry_index` + `byte_offset`. A `call_id` parameter reduces matching entries to one call or result before the page is fitted.
2. **A list after the summary.** Each request after a compaction lists the large archived results (8 KiB and up, at most 40 and 6 KiB) with the arguments that read each back. It is built from the archived messages for every request; the session log holds no copy.
3. **A guard that outlives compaction.** `ResultRepeatGuard` in `harnx-core` keeps a per-turn record of large results by content hash. Content from before a compaction comes back in full once, with a note, and after that as a pointer to the earlier result. Three responses in a row that only ask again for results already pointed to end the turn as a repetition stop.
4. **Diagnostics.** `harnx dump session --check-loop-detection` replays a stored session through the same guard and reports repeated results, pointers, changed results and no-progress stops.

## Verification

- The documented pipeline: workspace build, format, clippy with warnings denied, the tests of every affected package (about 9,500, run in the light sandbox mode, so tmux and Unix-socket tests were skipped), a 20x stress run of the new end-to-end and history tests, the rustqual gate (0 added) and the changeset check.
- A deterministic regression test runs an agent loop with a tool that returns the same large text and a compaction after every round: the body is sent twice, then four pointers, then the turn stops.
- Replay of three stored sessions with the final build: one with 14 compactions had 10 repeated large results (2.7 MB), 7 of which become pointers; one with 6 compactions had 22 repeats, 9 pointers and one stop; one with 7 compactions had only 2, because its re-fetches were inside `bash` scripts.
- An independent review by a different model family covered the source files, not tests or docs. Its four findings were valid and fixed.

## Decisions

- **Build all four parts in one pull request.** Alternatives were bounding the history tool first and re-measuring, or building only the guard and list as the issue described. The developer decided. Reason given: the issue's acceptance criteria need the guard, and the history tool alone would not close it.
- **The guard is on by default for every agent, with a per-agent switch.** Alternatives were opt-in per research agent, or notes and a stop without ever replacing a result. The developer decided. Reason not recorded beyond accepting the recommendation that other agents would otherwise stay unprotected.
- **The history tool uses the existing `session_load` reader, not a new cap.** The agent first designed a separate preview-and-cap scheme; the developer asked whether the tool should truncate the way other tools do. The developer decided. Reason: one truncation contract for reading your own session and a child's.
- **Results are matched by content hash, not by call arguments.** The agent decided. Reason: the repeats in stored sessions used different arguments for the same content, such as another `max_length` on the same URL.
- **The first repeat after a compaction returns the body with a note; only later repeats become pointers.** The alternative was a pointer on the first repeat. The agent decided. Reason: one re-read after a summary is legitimate, and the agent must never be merely refused information that left its context.
- **A pointer is only sent to an agent that has the history tool.** The agent decided. Reason: a pointer an agent cannot follow is a refusal.
- **The stop counts only repeat pointers, not first pointers.** The first version ended the turn after any three responses of pointers. The agent decided after replaying a stored review session, which that rule would have ended after three first-time pointers to three different notes.
- **The list of earlier results is derived per request and not written to the log.** The alternative was to append it to the persisted compaction summary. The agent decided. Reason: the persisted summary's trailing note is parsed by exact text for display, and a derived list needs no log format change.
- **Only results of 8 KiB or more are tracked.** The agent decided. Reason: the summarizer sees about 2,000 characters of each result, so smaller results mostly survive, and status polls stay untouched.
- **The history tool's `type` parameter became `types` with no alias, and its output shape changed.** The agent decided, following the developer's standing preference for clean layouts over compatibility.
- **Moving oversized JSON into an attachment, with `outline` and `jaq` on `attachment_read`, was left out.** The developer proposed it during the work. Deferred to #3128 by the agent with the developer's agreement. Reason: separate storage and identity questions.
- **Tool calls inside `bash` scripts and the size of script results were left out.** Deferred to #3126 and #3127. The agent decided. Reason: the guard sees only the model's own calls, and the script result cap is a default to choose, not part of this mechanism.
- **Guard state stays in memory for one turn and is not rebuilt after a worker restart.** The agent decided. Reason: it matches the existing call guard, and failing open costs at most one more cycle.

## Learnings

- The session the issue's numbers describe was not found in the local store. In the sessions that were, the loop was driven mainly by the history tool itself: it capped rows but not bytes, one call returned 250 to 830 KB, that forced the next compaction, and the compaction note sent the agent back to the same tool. One session compacted 13 times in about five minutes this way.
- The summarizer is shown about 2,000 characters of each tool result, so findings deep in a large source never reach the summary. That is why the agent fetches again.
- Compaction logs the rounds it keeps a second time under the same call ids. A replay that does not skip them reads every kept round as a repeat after its own compaction, and a list built from archived messages shows them twice.
- A live message records the log's entry count before its own append, so its recorded entry can be one less than the log's sequence for it. Read arguments therefore start one entry early and select by call id.
- The replay had been resetting on every user-role row. Runtime-note rows and re-logged prompts are not messages the live guard sees, and a manual compaction's request and receipt rows sit around its `Compress`; treating any of them as a new turn makes the replay disagree with a live run.
- The rustqual gate attributes a new finding in a file to an arbitrary existing one of the same category: a third use of one format string in a new test was reported at an untouched test.
- Main reorganized the docs by topic during the work, so the documentation edits were re-placed into the new files after the rebase.
