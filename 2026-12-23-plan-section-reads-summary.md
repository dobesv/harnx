# Point plan reads at section lookups and slim note listings: work summary

Written at delivery from the conversation, the branch diff and test logs; no plan was written before the work.

## Goal

An orchestrator agent was seen working out how to get one section of a large plan, since `plans_get_plan` can't search. The developer asked whether the plan tools have a gap, then asked for `plans_list_notes` to be made more efficient too.

## What was done

- The `get_plan`, `get_task` and `get_note` descriptions and their overflow recovery text now point to `attachment_read` with `view=outline`, `select` or `grep`.
- The Atlas prompt says to read the whole plan once, then look up only the parts it needs.
- `list_notes` returns a note's summary, first line only and capped at 200 characters, with a null `body`. Notes without a summary keep a first-line body preview.
- Shared prompts and the README describe the new listing.

## Verification

- Workspace build, format, Clippy, quality gate and changeset check passed. The changed tests passed 20 stress iterations.
- A complete run of the affected packages passed 6,972 of 6,973 tests. That failure, and a different one in an earlier run that stopped early, are in code this change doesn't touch. Both passed when repeated alone and are filed as #3606 and #3607.
- On one long plan, a full read was 84 KB, an outline 7.8 KB and one section 2.3 KB. A simulation on a real 100-note page went from 59 KB to 37–39 KB.

## Decisions

- **Point agents to `attachment_read` instead of adding search to the plan getters.** Adding `grep` and `select` to the getters was considered. The agent recommended the pointer and the developer approved it. Search parameters would duplicate an existing tool and enlarge the schemas every agent carries.
- **Drop the body preview when a note has a summary.** Pagination and copying the task listing's truncation were suggested by the developer. The agent found both already in place, and that the previews were over a third of a long page.
- **Keep the preview for notes without a summary.** Decided by the agent, because legacy notes such as `Issue: none` carry their meaning only in the body.
- **Return `body: null` rather than omit the field.** Decided by the agent, to keep the item shape stable for scripts.
- **Leave the default page size alone.** Decided by the agent. Notes sort by ID, not date, so an agent looking for recent notes would fetch every page anyway.

## Learnings

- `attachment_read` already accepted `cid:plan:` URLs. The gap was that nothing in the plan tools or prompts said so.
- `get_plan` only falls back to an outline above 128 KiB, so an 84 KB plan always came back whole.
- Capping summaries removed the bytes the list-budget tests relied on to overflow a page. They now use the uncapped `author` field.
