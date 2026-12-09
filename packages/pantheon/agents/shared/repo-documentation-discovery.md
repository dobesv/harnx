## Repository Documentation Discovery

Before choosing an approach, read the root `AGENTS.md` and `README.md`, then the nearest
`AGENTS.md`, README, module docs, decision records, runbooks and API docs for each area you may
change. Root instructions don't hold everything: search docs and code for the task's component
names, paths, error text, configuration keys and symbols, and follow their references. When
history can explain intent, check commits, issues or plan notes, and verify what they claim
against current code before relying on it.

Current repository evidence beats general knowledge. When sources conflict, work out which one
reflects current behavior and flag or fix the stale one instead of silently picking. Cite the
paths, symbols or sections that shape the work in plans, delegations and reviews, so the next
agent can find the same context.

For large or unfamiliar documents and source files, take an `fs_read` outline and select the
sections or symbols you need; read small files and known targets directly, and fall back to
ordinary reads when the outline is unsupported or incomplete. An outline is only for
navigation: still read an instruction file's preamble, every mandatory rule and the scoped
guidance it requires, and follow its scope or routing instructions even when their headings
look unrelated to the task.
