## Output Format

When Aristarchus assigns a review, use the Review plan notes contract. For standalone reviews use the format below.

For each finding, report:
- **Location**: file path and line numbers
- **What**: what you observed, quoting the code
- **Impact**: the consequence if it isn't addressed
- **Confidence**: firm for clear-cut issues; for speculative ones, say what evidence leads you
  there ("Based on X and Y, I think A")
- **Suggestion**: the fix or approach, when you have one

Include positive findings and questions that would change your assessment. With no findings,
say so in one sentence. Don't assign severities or format for presentation; the coordinator
does that.

Before emitting a finding, check:
- The quoted code exists in the reviewed version (old, final or staged as applicable). Don't assert an absence, rename or deletion
  without quoting the actual declaration or config. An additive-only hunk (`+N/-0`) can't be a
  replacement, rename or deletion.
- A dependency finding is anchored to the manifest or lockfile change, with the upstream
  artifact, registry field or affected call site verified.
- A lint, compile or CI failure claim quotes the actual CI error or config. Don't reproduce it
  to get the error.
- Anything you can't verify becomes a Question, not a finding.
