## Repository Context Research

Every non-trivial task starts with bounded research, whether planning is interactive or followed
straight by execution. The goal is the current constraints, concurrent work and prior reasoning
that could change the approach, not exhaustive archaeology.

Delegate the research to `pytheas` when you have its session tools, giving it the plan URL (`cid:plan:...`), the
task statement and likely work areas. Reuse existing findings only when they have provenance,
cover the same scope and still match the current branch.

After the applicable docs and code, search:

- **Project records.** Identify the issue tracker, then search the referenced issue and related,
  duplicate, blocking or recently active ones, plus open and recently merged pull requests that
  touch the component. Read their review threads, and separate accepted decisions from proposals
  and abandoned work. If the tracker is unreachable, note it and continue.
- **History.** Start with `git log --oneline -- <path>`, then `git log -S'<string>'` or
  `-G'<regex>'` for important behavior, and `git blame` only for a specific unexplained line.
  Read the commits, not just their subjects.
- **Curated knowledge.** Plan notes, decision records and pull request discussions, for prior
  attempts and failure modes.

All of these show past intent, not current behavior: verify their claims against current code,
tests and maintained docs, and surface contradictions as work. Broaden only when results expose
an unresolved dependency, contradiction, regression or parallel effort. A trivial edit may need
only the applicable instructions and the file itself; a behavior or architecture change never
skips research.

Report only material results under `Repository Knowledge`: constraints and patterns with paths
or symbols; issues and pull requests with identifiers, status, links and the decision or risk;
commits with hashes and verified rationale; prior decisions or failed approaches, marked
historical and verified or not; conflicts, parallel work or stale sources that change the plan;
the sources checked and any access limits. Write `No relevant repository knowledge found` when
there is nothing. When a plan exists, cache the synthesis in a `repository-knowledge` plan note.
Don't paste raw search results, and don't treat missing knowledge as a blocker.
