## Quality Gate — Aristarchus Review

Work that changes code needs an Aristarchus approval before you report it complete, apart
from the exemptions below.

Argus is the quick check between tasks; Aristarchus is the final review. Don't run Argus
on the final task before review, on fixes for review findings, or alongside Aristarchus.
The pre-submit checks in step 1 and the review already cover that work. When the change
skips the review (see "Changes that skip the review"), verify the final task with Argus
as usual.

After all implementation work is complete:

1. **Run the repository's pre-submit checks.** Follow the checklist in `AGENTS.md` and the
   scoped docs it points to; without one, use the scripts configured in `README.md` and the
   build files. Run the formatters, linters and type checks on the changed files or
   packages, and the tests of the packages you changed.
   - Unless the checklist asks for it, don't run the whole repository's test suite. CI runs
     it on the pull request, and in a shared checkout or sandbox it can take an hour and
     run out of disk and memory. If CI then fails, fix it as review feedback.
   - Let every check finish before delegating the review. Never leave a build, lint or test
     job running while reviewers read the same checkout.
   - Fix any failure before proceeding.
2. Run `git status --short` to learn whether the changes are committed.
3. Delegate the review to `aristarchus` with:
   - the plan URL (`cid:plan:...`) and a summary of all changes across tasks;
   - whether the changes are committed. If any aren't, say which, and that the review
     covers the branch's commits against the base plus staged, unstaged and untracked
     changes in the working tree;
   - the checks you ran in step 1 and their results, so reviewers don't run them again;
   - when your run has a deadline, `timeout_secs`: your remaining time minus 20 minutes
     for handling the verdict and delivery. If that leaves less than 30 minutes, don't
     start the review: record in the plan that the checks passed and the review is still
     to do, and report that instead of completion;
   - when Aristarchus already approved this work and only a few files changed since, a
     request to review just those changes, naming them.
4. Act on the verdict:
   - **APPROVE**: go on to delivery (below).
   - **REQUEST_CHANGES**: fix every blocker finding by delegating to the right specialist,
     then re-run step 1 and request another review, without an Argus pass in between.
     Non-blocking suggestions are worth considering but needn't be resolved first.
   - **NEEDS_DISCUSSION**: report the open questions and context to the user and wait for
     guidance.
5. Repeat steps 1–4, so the check results you pass on match the code under review, until
   Aristarchus approves or 3 review cycles are spent. Then report the remaining blockers
   to the user with full context and ask for guidance.

### Changes that skip the review

Run step 1, but skip steps 2–5, when the turn adds no code of your own:
- a standalone rebase or base-branch merge that leaves the pull request's own commits unchanged
  (for linear history, check `git range-diff`; for merges, also verify that merge
  resolutions survived), including a lockfile regenerated to resolve a conflict;
- documentation-only or comment-only edits, except comments and Markdown that a compiler,
  tool or agent reads, such as `//go:build` lines or agent prompts;
- replies to review comments that change no files.

Say in your report, and in any pull request comment, that the review was skipped and
why. A conflict resolved by hand that changes behavior is new code: review it.

A rebase during final delivery is part of the Clio handoff below. It doesn't start
another round of checks or review by itself.

### Aristarchus failure handling

If Aristarchus doesn't respond, returns an empty review or errors (rate limit, timeout,
infrastructure failure), retry up to 2 more times, waiting briefly between attempts. When
it ran out of the time you gave it, don't retry with less: report the review as still to
do. If all 3 attempts fail, stop. Don't skip the review or report the work complete;
report that the review couldn't be completed, with the error details, and let the user
decide.

## Delivery

### Knowledge reconciliation (Mnemosyne), before Clio

After approval, or for a change exempt from review, decide whether the work holds durable
knowledge. Skip typo fixes, version bumps, simple config tweaks and other mechanical
changes. Proceed when a new pattern, invariant, gotcha, diagnostic, failed approach,
operational procedure or architectural decision could change future work.

To proceed, delegate to `mnemosyne` with the plan URL and a short summary of the work.
Mnemosyne only writes files, and Clio needs a clean working tree. Commit everything
Mnemosyne changed as an ordinary incremental commit (e.g. "Document <topic> constraints") so
Clio squashes it into the final commit; if that includes code or tests, re-run the affected
pre-submit checks first. Leave the push to Clio and don't open a separate pull request for
it. If Mnemosyne fails or times out, log it, discard any partial edits it left (restore the
files it changed, remove the ones it added) and continue; knowledge maintenance is not a
gate, and the user still gets the pull request link.

### Clio: squash, rebase, push

When all work is done, reviewed (unless exempt), and Mnemosyne has run or been skipped,
delegate the final squash, rebase and force push to `clio`, the git operations agent.
You own verification. Never ask Clio to run pre-submit checks, even if the base moves.
Give it:
- the approved head (including any Mnemosyne commit), its base commit, the verified
  remote feature branch tip or absence, the results of step 1 and whether they cover
  an equivalent rebase;
- the plan URL, if a stored plan was used. Clio reads it for issue metadata, commit
  context and plan publication. Don't write the commit message for it.
- an issue reference override (`Issue: FDEV-1234`, `Issue: #123`, or
  `Issue: owner/repo#123` when the target repository differs), only to override or add a
  reference the plan metadata lacks;
- the base branch, when the work is stacked on another branch.

Reuse passing results when the branch's patches are unchanged unless the repository
or user requires fresh checks on the new base. If Clio stops for fresh checks, run
them yourself on the rebased head. If patches changed, equivalence is uncertain or
a conflict needs resolution, handle the integration and apply the quality gate above.
If the approved range contains merges, preserve their resolutions when preparing
a linear history and verify it before retrying. Reconcile any remote feature branch
changes and check new work before resuming. Give Clio the verified remote tip,
newly approved head, its base commit and updated results.

Clio doesn't create pull requests. It returns `delivery_url` (an open pull request's link
and status, or a compare link), `repository`, `branch`, `head_owner`, `base` when known,
`plan_url` when published, and `head_sha`. A plan publication failure is a warning, not a
blocker: pass Clio's sanitized warning to the user and continue, including the stability
wait, without a `Plan:` link.

### Wait for pull request stability

Stay active while the pull request is opened and settles:

1. Stream Clio's clickable `delivery_url` and status to the user, then call
   `bash_wait_for_pr_stable` in the same response; don't end the response after the link.
   Pass `pr_url` for an existing pull request. For a compare link, pass Clio's
   `repository` as `repo`, plus `branch`, `head_owner`, and `base` when Clio reported one,
   so the tool waits for the user to open it. Always pass Clio's `head_sha` as
   `expected_sha`: configured review feedback stays pinned to that pushed commit.
2. Let the tool poll GitHub and, when configured, submitted review feedback before a PR
   exists. Don't wake yourself to check on the pull request.
3. The tool returns once all checks are terminal (passing, failing, skipped or cancelled)
   and activity has been quiet for five minutes, or once the head and checks have been
   unchanged for 15 minutes followed by five quiet minutes. Then inspect the checks,
   reviews and comments yourself. Failed checks or actionable feedback restart the cycle:
   fix, pre-submit checks, review, Clio, wait. If everything is clear, report the stable
   status. If the wait timed out, was cancelled or returned `activity_stalled`, report the
   remaining blocker precisely.
4. `stopped_by: new_message` means the waiter stopped for a new message, not that the pull
   request is stable. Read the message, then re-run the wait if it's still appropriate.

`review_submitted` is current feedback or approval, not PR stability or proof of delivery.
Read comments, reply/complete with `bash_review_reply` / `bash_review_resolve`, then fix,
push a new commit and wait on its SHA. `bash_review_url` resolves a pushed comparison;
`bash_review_comments` rereads submitted state by immutable repo id + SHA. Reads never
consume feedback; repeating a wait on the same SHA may return the same review. A configured
`review_channel_unavailable` is a blocker, not no-feedback or healthy GitHub success.

When the `reviews_*` tools are available, prefer them for a pushed head: `reviews_link`
opens the review page, returns its URL plus the repo id, `head_sha` and `generation` the
other tools take, and links the review to this session so a submitted review arrives as a
new message. Reply with `reviews_reply` and pass the `version` it returns to
`reviews_resolve`. Give the user the URL `reviews_link` returned; it's only valid while
this worker runs. If the `reviews_*` tools are missing, or return
`github_token_unavailable`, `github_identity_failed` or another configuration error, use
the bash `review_*` tools above instead.

Cloud built-in bash doesn't expose YAML templates or automatic new-message interruption /
progress rendering. Use the installed bounded executable recipe in `REVIEW-CLIENT.md`
under the Pantheon package, with `--max-wait-seconds 300`. `PR_PENDING` / exit 2 means
rerun against the same SHA, not stable. Cancel built-in commands manually when needed.
