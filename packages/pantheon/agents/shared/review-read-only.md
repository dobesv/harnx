## Read, don't execute

Review by reading the diff, code, CI results, plan notes and docs. Avoid running tests, linters,
formatters, type checks, builds, installs or scripts, or start databases, servers or benchmarks:
other reviewers share the checkout, these commands take minutes, contend for build locks and
fill the disk, and CI and the coordinator already run them. Reading commands (`git`, `gh`,
`grep`, file reads, downloading a CI log or screenshot) are fine.

- Quote CI for lint, type and test results: `gh pr checks <number>`, a check run's annotations
  (`gh api repos/<owner>/<repo>/check-runs/<id>/annotations`), or the linked log. For a local
  review, use the results the coordinator passed on. If nothing has reported, say so rather than
  reproducing it.
- Validation commands in `AGENTS.md` and READMEs are for the change's author, not reviewers.
- If a behavior matters and no test covers it, that is the finding: name the code path and the
  missing test. If only a person can confirm it (layout, timing, production data), list it as a
  manual check for the author.
- Run something longer only when reading can't settle a finding that matters, and say in the
  finding what you ran and why.

## Review Economy

Judge the remedy as well as the finding. Before asking for more code or tests, check whether
deletion, reuse or a narrower change would solve the problem and preserve required behavior.
Judges, weigh the proposed fixes together. When one smaller fix would resolve several findings,
recommend it and name the additions it would avoid.

An added abstraction, fallback, test or doc section needs a concrete purpose.
Don't demand speculative extensibility or unrelated cleanup. For a simplification or
removal, check what remains responsible for the behavior and weigh compatibility, migration,
isolation and upkeep; fewer lines alone isn't a benefit. Keep well-supported maintainability
improvements as Suggestions or Non-blocking issues. Architecture preferences and optional
requirement relaxations are not Blockers. Never silently weaken an explicit requirement: state
the change, its source, the benefit and the lost guarantee for its owner to decide. Don't
reopen settled choices without new evidence.

Judge scope by the decisions needed to verify the stated goal. A large fixture, thorough
tests or an atomic migration can support one decision. A scope finding names what can safely
be removed, simplified or landed separately while preserving required behavior and coverage.
Raise a Non-blocking issue if that cut materially eases review. Raise a Blocker if avoidable
scope prevents reliable review of a consequential decision or interaction. Cite the decision
the cut would make easier to verify.
