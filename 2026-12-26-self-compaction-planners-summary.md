# Extend agent self-compaction to Daedalus, Sisyphus, Coeus and Techne: work summary

Written at delivery from the working session and the branch's diff; no plan was written before the work.

## Goal

The developer saw Daedalus fall into a loop when a task needed a lot of context: it compacted automatically, went back to re-read what had filled the context, and soon compacted again. They asked for Daedalus to get the elective compaction other agents have, with a higher automatic limit and a nudge plus a rubric for compacting earlier, and suggested other long-running agents such as Sisyphus. During the work they added Coeus and Techne, which gather a lot of research input.

## What was done

The mechanism already existed: a per-agent `compact_notice_tokens` note, the `harnx_agent_session_compact` tool and a shared rubric, used by Atlas, Hephaestus, Iris and Pytheas. This change is to the Pantheon package only.

Each of the four agents now has the note at 180,000 tokens, the compact tool, the shared rubric rendered once, and a few lines on what a natural break is for its role and what its resumption notes must carry.

| Agent | Automatic threshold before | After |
| --- | --- | --- |
| Daedalus | 200,000 | 600,000 |
| Coeus | global default | 600,000 |
| Techne | global default | 600,000 |
| Sisyphus | 200,000 | 300,000 |

Daedalus, Coeus and Techne are told to save findings to plan notes before compacting, to have their notes name those plan notes, and afterwards to fetch a plan note or a sub-agent's reply again only for a specific detail.

The rollout test lists all eight agents with their thresholds. The package README describes self-compaction in its compaction section instead of in an aside about the implementers.

## Verification

The repository's pipeline: build, format, Clippy, the affected tests (9,763 passed), the quality gate and the changeset check. The rollout test was changed first and failed for the new agents before their definitions were edited. After rebasing onto a main that had gained one web-only commit, the changeset check and affected tests were run again.

The independent Gemini review was not run: Open Code Review excludes Markdown and test paths, which is every file in this change.

## Decisions

- **Reuse the existing self-compaction setup.** No runtime change was considered once research showed the feature already shipped for four agents. The agent decided. The request described exactly that feature.
- **Daedalus, Coeus and Techne get a 600,000-token backstop.** The alternative was 300,000, as Atlas has. The agent decided. These agents synthesize research they must hold in view at once, and the loop starts when an automatic compaction lands in the middle of that; the same model compacts promptly after the note in Hephaestus, so the backstop should rarely be reached.
- **Sisyphus gets 300,000, matching Atlas.** The agent decided. Both are orchestrators that delegate, so they need room to reach a boundary after the note and little more.
- **Keep the note at 180,000 for all four.** The agent decided, for consistency with the other four agents. A higher note threshold for Daedalus was not tried.
- **Add Coeus and Techne.** The developer asked for it during the work.
- **Tell the three research agents not to reload research after compacting.** The agent decided. The shared rubric only speaks of re-reading files, and these agents read plan notes, issues and sub-agent replies instead.
- **Leave out Plato and `coder`.** The agent decided. They are the remaining long-running agents without the feature; Plato runs on a GPT model, where self-compaction has not been tried.
- **Deferred:** measuring whether Daedalus compacts at the first note and whether the re-reading stops, once the agents have a few days of use.

## Learnings

- The thresholds were not checked against Daedalus's session logs: the agent's sandbox hides the local session store, so they follow the reasoning of the earlier rollout.
- Coeus and Techne had no `compress_threshold`, so they compacted at the global default (150,000 unless configured otherwise), below the 180,000 note. The note alone would never have fired for them without raising the threshold.
- The shipped-package validation tests fail with `command-not-found` warnings when the workspace binaries have not been built; build them before reading those failures as a problem with the change.
