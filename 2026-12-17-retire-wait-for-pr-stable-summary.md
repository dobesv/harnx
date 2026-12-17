# Retire wait_for_pr_stable in favour of branch watches: work summary

Written at delivery from the working session's conversation, the branch's commits and diff, and the plan and description of #3532; no plan was written before the work.

## Goal

Pantheon's Atlas and Sisyphus blocked after each delivery in `bash_wait_for_pr_stable`, a bash tool that polled GitHub until the user opened the pull request and its checks settled. The `github_pr` watch tools already report pull request activity as messages, and #3532 let a watch register on a branch before its pull request exists. The developer asked to use the watch for the whole flow: register it, give the user the review link, end the turn, and let watch messages (the pull request opening, reviews, failed checks) drive follow-ups.

## What was done

- Deleted the `wait_for_pr_stable` template, `wait-for-pr-stable.sh`, its `wait-deadline.py` deadline supervisor, and their tests (`held_waiter.rs`, `pr_waiter.rs`). The check that every shipped Pantheon template loads moved to `tests/it/tool_templates.rs` (now 11 templates), and the credentials test now asserts that no shipped template passes `GH_TOKEN` or `GITHUB_TOKEN` through.
- Atlas and Sisyphus no longer list the tool. `shared/quality-review.md` replaces "Wait for pull request stability" with a handoff: stream Clio's `delivery_url`, register the watch by Clio's branch, report the links and end the turn without polling.
- `shared/pr-watch.md` describes the watch as the only follow-up mechanism: register after each Clio push, check the registration's `current_summary` (acting only on conflicts or failures from the head just pushed), end the turn, and treat each watch message as one inspect-fix-redeliver cycle. It says passing checks send no message, and what to do without the watch tool.
- `shared/review-feedback-reviews.md` says to link each head right after Clio pushes it and give the review URL with the delivery link, then end the turn after fixes; `shared/clio.md` describes the handoff to a branch watch.
- Prompt-rendering tests pin the new handoff and watch rules and assert that the waiter and its stability-wait wording are gone.
- A new changeset; the waiter wording came out of #3530's and #3532's unreleased changesets so the next release notes don't describe a removed tool.

## Verification

- All inside Claude Code's sandbox: `cargo fmt --check`, `cargo clippy --workspace --all-targets -D warnings`, `cargo xtask test` (12,993 tests passed, 12 skipped), `cargo xtask quality` (no findings added, one resolved), `python3 scripts/check_changesets.py`.
- No independent model review: Open Code Review would only have covered a six-line test change, because it skips Markdown prompts and tests.

## Decisions

- **Retire the waiter entirely instead of keeping it as a fallback.** The developer decided; the branch watch now covers the case the waiter was kept for (a compare link with no pull request yet).
- **Land it as its own pull request after #3530 merged** rather than adding it to #3530. Offered by the agent to avoid stacking; the developer merged #3530 first.
- **Report and end the turn after delivery; don't report "stable".** The watch never reports passing checks, so agents no longer claim a pull request is green. The agent decided, following the developer's described flow (the user reviews and opens the pull request; failures and reviews arrive as messages).
- **Act only on conflicts or failures from the pushed head in the registration result.** Right after a push `current_summary` can still describe the previous head. The agent decided, from how `register/reply.rs` builds the summary.
- **Put the review-link timing in the reviews prompt, not the delivery handoff.** The handoff renders without the reviews server, where the prompt must not mention `reviews_*` tools. The agent decided.
- **Keep the bash JSONL progress protocol.** The waiter was its only shipped user, but the protocol has its own tests in `harnx-bash-tools`. The agent decided.
- **Leave plan review as it is.** Only Daedalus writes plans for the user to approve, and #3527 already wired it; Sisyphus's autonomous working plan stays without a review link. The developer agreed.

## Learnings

- `stopped_by` can't be used as a "waiter is gone" marker in prompt tests: the shell and session wait guidance use it too.
- `cargo xtask test` refuses to report success when the working tree changes during the run, even if every test passed; rerun it on the final tree.
- An older installed copy of the package in `~/.config/harnx/packages` still has the waiter until the next package install.
