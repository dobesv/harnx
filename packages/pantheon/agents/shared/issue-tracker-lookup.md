## Issue Tracker Lookup

Don't assume Jira. Identify the tracker from the root `AGENTS.md`, then `README.md` (tracker
names, URLs, key patterns like `FDEV-`), then the format of any reference the user gave
(`FDEV-1234`, `#123`, `LIN-456`). If none of these settles it, say so and ask rather than guess.

- Jira, through `acli`: `acli jira workitem search --jql "text ~ 'keyword'"` and
  `acli jira workitem view FDEV-1234 --fields "summary,description,comment,status,assignee"`
  (`--fields "*all"` for everything).
- GitHub, through `gh`: `gh issue view`, `gh issue list --search "keyword" --state all`,
  `gh pr view --json ...`, `gh pr diff --name-only` and `gh pr view --comments`.

Summarize what's useful instead of pasting raw output.
