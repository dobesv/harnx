# Tighten the Pantheon agent prompts: work summary

Written at delivery from the working session's conversation and the branch's commits and diff; no plan was written before the work.

## Goal

The developer asked for a review of the Pantheon prompts for bloat and waste: tighter language, less redundancy (within the prompts and between the prompts and the tool descriptions the model already receives), and no instructions that are general knowledge or easy to look up.

## What was done

- The widely included shared fragments were rewritten first: shell execution, async delegation, both ast-grep guides, repository documentation discovery, the research protocol, natural writing, the reviewers' read-only and review-economy rules, the muse output format and the issue tracker lookup. They now carry only policy the tool descriptions don't state.
- The GitHub lookup fragment was merged into the issue tracker fragment, an unused finding-categories fragment was deleted, and Sisyphus's five small fragments were folded into its core. Delivery (Mnemosyne, Clio, waiting for the pull request to settle) is written once in `quality-review.md`, which Sisyphus and Atlas both include.
- Each agent's core fragment was tightened: persona filler, generic checklists, repeated agent lists and repeats of included fragments were removed; stale tool names were corrected.
- Aristarchus no longer tries to post reviews to GitHub, its report layout is defined once with a plain caller summary, and its prior-bot-round delta and retirement logic is gone.
- The Pantheon README describes the current fragments and notes how to edit them.

Rendered prompts shrank by about 48% overall (Sisyphus 51.6 KB → 26.5 KB, Atlas 46.0 KB → 24.1 KB, workers about 30 KB → 13 KB).

## Verification

The repository pipeline: workspace build, `cargo fmt`, workspace Clippy with warnings denied, the tests of every affected package (6,820 passed before the rebase), the rustqual quality gate (nothing added or made worse) and the changeset check. The prompt-rendering tests were re-run after each later Aristarchus change. The independent Gemini review was skipped because Open Code Review excludes every changed file (Markdown, plus one test file on its skip list).

## Decisions

- **Keep the compaction prompts out of scope.** They are near-identical, tuned for a cheap model and pinned by tests. Decided by the agent. Reason: little saving for the risk to compaction quality.
- **Leave the `coding` package unchanged.** The agent kept to the package the developer named. Its coder prompt carries similar ast-grep text and could get the same treatment later.
- **Relax two async-delegation test pins.** The phrases about repeated waits and transcript paging only repeated the `session_wait` and `session_load` tool descriptions; the other seven pins stay. Decided by the agent, in line with the developer's request to remove duplication with tool descriptions.
- **Split the per-agent work across five parallel subagents** after the agent rewrote the shared fragments itself, so each subagent could avoid repeating them. Decided by the agent. Reason: about 350 KB of prompt source.
- **Remove Aristarchus's GitHub review posting rather than make it conditional on a review tool.** Alternatives considered: keep it, or post through a `github_create_pull_request_review` tool when present. Decided by the developer. Reason: the step was broken (it delegated to Hermes, which Aristarchus can't call), the package targets local work, and the cloud environment uses different prompts.
- **Remove the prior-bot-round delta logic.** Decided by the developer, after the agent pointed out it depended on reviews nothing posts any more.
- **Fix the regressions a CodeRabbit review found.** The tightened shell and async-delegation guidance had dropped the `stopped_by: caller_deadline` exception to the keep-re-waiting rule, the async guidance gave `session_send`'s nested `wait: {forever: true}` shape where `session_wait` needs top-level `forever: true`, the Mnemosyne handoff had widened from committing knowledge files to committing anything it changed, the reviewers' "Don't run" had made the existing run-only-when-needed exception look contradictory where the original said "Avoid running", and the ast-grep example had lost its generator boundaries and described a rewrite of every matching call as a single-call change. All were restored or corrected. Decided by the agent.
- **Also fix the pre-existing working-tree gaps the review raised.** Argus, Pytheas and the review handoff ignored untracked files, and dropped committed branch work once anything was uncommitted. They now use the union of the branch diff against the base and `git status --short`. Decided by the agent. Reason: real gaps that let a verification or review pass without seeing all the work, with a fix shorter than the text it replaced.
- **Cut the async-delegation fragment to Pantheon's waiting preferences after rebasing onto the injected session-tool guide.** A parallel change moved the session-tool contract into a guide the runtime renders once per request, and the developer had asked on that change whether the fragment was still too detailed and whether it needed to explain `timeout_secs`. The guide already covers handles, deadlines, new messages, caller deadlines, blocked children and both forever-wait forms, so the fragment keeps only "prefer send", the 240-second re-wait policy for prompt caching, and when to wait forever. Decided by the agent, following the developer's comments.
- **Keep the `timeout_secs` option on delegation tools.** The developer asked whether to remove it. It has a use: the quality gate passes Aristarchus the caller's remaining time minus 20 minutes so a review can't outlive its caller's deadline, and the runtime-owned deadlines it replaced were introduced because models guessed token budgets. The injected guide already says to omit it without a specific deadline, so the prompt says nothing more. Recommended by the agent; the developer's call.
- **Always hand Clio a clean working tree after knowledge reconciliation.** A second review round found that Mnemosyne can leave test changes uncommitted (or partial edits after a timeout), which makes Clio's rebase refuse to start or its soft-reset squash silently drop them. The coordinator now commits everything Mnemosyne changed, re-running the affected checks when that includes code or tests, and discards partial edits when Mnemosyne fails. Decided by the agent.
- **Name untracked files individually and report an unknown committed-file set.** Changed-file discovery uses `git status --short --untracked-files=all`, so files inside new directories are listed, and Argus reports a gap instead of passing when the branch diff can't run. Decided by the agent.
- **Keep the outline-reading guidance from a parallel change, shorter.** The rebase brought in guidance on reading large files through `fs_read` outlines. The tool's own description explains the parameters, so the fragment keeps when to outline and that an outline never replaces reading mandatory instructions. Decided by the agent.
- **Leave the remaining contradictions for later.** Clio's "no conventional commit prefixes", muses setting categories despite the output format saying the coordinator does, Aristarchus and the coverage policy disagreeing on where an opt-out may live, and Laocoön's two output formats were reported, not resolved. Decided by the agent, to avoid changing behavior in a tightening pass.

## Learnings

- The prompt tests pin phrases with raw substring matches, so hard-wrapping a pinned sentence fails them even though the rendered meaning is unchanged.
- The biggest remaining waste isn't in the prompts: every delegation target adds four `session_*` tools with near-identical descriptions, about 70 of them on Sisyphus.
- Several prompts named tools that no longer exist (`Grep`, `Glob`, `Read`, `start_agent_session`, older Oracle and Librarian tool names), and Pytheas's shared research fragment told it to delegate to itself; prompt fragments drift silently because nothing checks tool names in prose.
- Open Code Review can't review prompt changes: it skips Markdown entirely.
