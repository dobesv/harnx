# Re-run CI jobs that no hosted runner picked up: work summary

Written at delivery from the session's conversation, the branch diff, and the GitHub Actions run and job records for 23–24 December 2026; no plan was written before the work.

## Goal

macOS jobs in CI often ended without ever starting, which failed the required `All (macos-latest)` check on pull requests and on `main`. The developer asked three things: how to mitigate it, whether the macOS timeout could be raised so a long wait for a runner still succeeds, and whether CI could detect a change that is probably not platform-sensitive and skip the macOS and Windows jobs for it.

## What was done

A new workflow, `.github/workflows/ci-rerun.yaml`, runs when a CI run completes with a failure. It lists the jobs of that attempt and sorts the ones that failed, timed out or were cancelled into two kinds: jobs no runner picked up (cancelled, runner 0, no steps) and jobs that failed after starting. The `<OS> / Result` and `All (<os>)` jobs are left out, because they only report on the jobs before them. When there is at least one job of the first kind and none of the second, it re-runs the run's failed jobs, which queues them again.

It does nothing when the run was cancelled, when the run has reached six attempts, or when the run's branch no longer points at the run's commit.

The workflow's path was added to both lists of paths that skip Rust CI (`ci.yaml` and `.config/affected.toml`), and `docs/development/verification.md` now describes it.

## Verification

- The job classification was run through `gh api --jq` against real runs: a macOS build with no runner, a macOS test job with no runner, two macOS test jobs with no runner on a second attempt, a macOS build that failed after starting, and a run cancelled by hand. Each was classified correctly.
- The step's shell script was run with a stand-in `gh` for seven cases: re-run, real failure alongside, nothing failed, attempt limit, branch moved, branch deleted, and the last attempt that still retries.
- actionlint, with ShellCheck, reported nothing on `ci-rerun.yaml` and `ci.yaml`.
- `cargo xtask affected` selects nothing for a change to `ci-rerun.yaml` alone.
- The repository's full verification pipeline passed on the delivered tree.
- Not verified: the workflow itself. A `workflow_run` workflow runs only from the default branch, so it cannot run before it merges.

## Decisions

- **Queue the job again instead of raising a timeout.** Decided by the agent. GitHub documents no queue-wait setting for hosted runners, and `timeout-minutes` limits execution, which never starts.
- **Re-run only when every failed job is one no runner picked up.** The alternative was to re-run whenever any job had no runner. Decided by the agent: a job that failed after starting would fail again, and re-running it adds retries on top of the three nextest already makes, which hides flaky tests.
- **Recognise the job by its shape (cancelled, runner 0, no steps), not by its annotation text.** Decided by the agent: the shape separated every sampled case, and the message text is GitHub's to change.
- **Six attempts in all.** Decided by the agent: about 90 minutes of waiting, which matches the merge queue's `checks_timeout`.
- **Skip a run whose branch has moved on or is gone.** Decided by the agent: a re-run for a merged pull request, or for a commit on `main` that a newer one replaced, asks for macOS runners nobody is waiting on.
- **Use the workflow's own token.** The alternative was the release bot's App token. Decided by the agent: it needs no secret. If a second failure in a row is not retried, the token is the first thing to change.
- **Ship the re-run alone.** The developer chose this after seeing the measurements below. Deferred: building and testing in one macOS job on pull requests, limiting `main` to one CI run at a time, and skipping macOS and Windows for changes that look portable.

## Learnings

- Of 25 failed pull request runs sampled from 23–24 December, 24 failed only because a macOS job got no runner. One was a real macOS build failure.
- GitHub cancels such a job about 15 minutes (901–902 s) after it first tries to start it, with "The job was not acquired by Runner of type hosted even after multiple attempts" and a notice about macOS arm64 capacity. Longer times before the cancel were time spent queued first.
- It is not the account's limit of five concurrent macOS jobs: jobs were dropped while only two macOS jobs were running.
- A pull request run needs two macOS runners in a row (build, then test) and a `main` run needs three, so one run can lose a runner more than once. One `main` run lost its build on the first attempt and both test jobs on the second and third.
- GitHub's newer controls for macOS runners (runner groups, concurrency limits) need a Team or Enterprise plan.
- A detector for platform-sensitive changes was measured against the last 400 commits on `main`. 81 already skip Rust CI. Of the other 319, it would skip macOS and Windows for 48 when it counts build and dependency files, crates the platform filter covers whole, shipped fixtures and changed files containing a platform gate; for 92 when it counts only build files and changed files containing a gate; and for 149 when it looks only at the changed lines. 146 of the 319 touch a `Cargo.toml` or `Cargo.lock`, which limits what any detector can skip.
- A run that someone cancels concludes `cancelled`, while a run whose only loss is a job with no runner concludes `failure`, because its `Result` job still runs and fails. That difference is what lets the workflow ignore cancelled runs.
