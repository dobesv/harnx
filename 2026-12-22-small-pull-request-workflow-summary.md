# Plan and deliver Pantheon work as small sequential pull requests: work summary

Written at delivery from the conversation, GitHub issue #1959 and the branch's diff; no plan was written before the work.

## Goal

Issue #1959 reports that telling an agent to work in small sequential pull requests, stopping after each and waiting for it to merge, speeds development up: doubling the size of a pull request can roughly quadruple the time it takes to get reviewed. The Pantheon coordinators (Daedalus, Atlas and Sisyphus) should plan work so it splits that way and should stop producing large pull requests that are hard to review.

## What was done

Two shared prompt sections carry the workflow, so the planners and the executors read the same rules:

- `shared/small-pull-requests.md`, included by Daedalus and Sisyphus, says when to split work, what each pull request in a sequence must satisfy (one purpose, reviewable in one sitting, merges by itself, carries its own tests and docs) and ways to cut work that way. Plans group tasks under `### PR <n>` headings in merge order.
- `shared/pull-request-sequence.md`, included by Atlas and Sisyphus, has them work on one pull request's tasks, deliver it, record the delivery in a plan note and end the turn. When the branch watch reports the merge they start the next one on a fresh branch from the updated default branch.

Smaller edits keep the other agents consistent with that:

- Daedalus's plan template and task rules use the `### PR <n>` grouping in place of "phases", and its handoff summary names the pull requests.
- Atlas picks the first unmerged pull request when it reads a plan, and reports after each one.
- The PR watch section no longer tells the agent to stop on a merge when the plan has another pull request to start.
- Momus checks that each planned pull request can merge by itself and flags oversized ones as an opportunity.
- Aristarchus reviews one piece of a plan without reporting later pieces as missing, and still reports a piece that can't merge by itself.
- Clio's commit body says what later pull requests add.

The package README describes the behavior for users, and a `pantheon: minor` changeset records it.

## Verification

`harnx validate --package packages/pantheon --tools skip` passes with 54 agent test cases, and fails as expected when a section is removed from an agent or its variable is misspelled. The repository pipeline passes: workspace build, format, Clippy, `cargo xtask test` (6,808 passed, 6 skipped across the five affected packages), the rustqual quality gate with no added findings, and the changeset check. One unrelated timeout test in `harnx-runtime` failed on the first test run and passed on the rerun.

No live session has exercised the new prompts, so how well agents follow them is unmeasured.

## Decisions

- **The next pull request starts automatically when the watch reports the merge.** The alternative was to wait for the user to say "continue". The agent decided; the issue asks for "waiting for it to merge before continuing", and the branch watch already delivers a message on merge. A pull request closed without merging makes the agent ask first.
- **The size guide is "a few hundred changed lines", worded as a rough guide.** A hard limit and no number at all were the alternatives. The agent decided; a number gives the model something to aim for, and generated files, lockfiles and mechanical renames are excluded so the guide doesn't force pointless splits.
- **Stacked branches are off by default.** A user who asks for stacking, or for a single pull request, gets that. The agent decided, following the issue's "one at a time" wording.
- **Work that fits one quick review stays one pull request.** The agent decided; splitting small changes adds review round trips without saving review time.
- **The grouping lives in plan headings, not in task tags.** Tagging each task record with its pull request was considered. The agent decided; the plan body is already what Atlas reads, and plan notes record which pull requests were delivered.
- **Momus reports an oversized pull request as an opportunity, not a rejection.** The agent decided; Momus rejects for gaps likely to cause incorrect behavior, and a large pull request is slow to review, not wrong. A planned pull request that can't merge by itself is a readiness gap.
- **Aristarchus and Clio were changed although the issue names only the three coordinators.** The agent decided; without it, reviewers given the plan would report the unfinished pull requests as missing work, and commit messages would describe the whole plan.
- **The independent Gemini review was skipped.** Open Code Review excludes Markdown, so it would have covered five changed YAML lines and none of the prompts. The agent decided.
- **Test assertions check section headings per agent.** The agent decided; they guard which agent gets which section, the contract the repository's testing guidance asks agent tests to cover, without pinning prompt prose.

## Learnings

- A misspelled prompt variable already fails rendering (`undefined value`), so the heading assertions only add protection against a section being dropped from an agent's template.
- The prompts mention plan stall reminders for a registered execution agent, but nothing in `harnx-plans-tools` implements them, so an Atlas session waiting for a merge is not nagged.
- Editing anything under `packages/pantheon` selects five Rust packages for testing through `.config/affected.toml`, so a prompt-only change still runs about 6,800 tests.
