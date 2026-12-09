# Documentation guidance

Use [the documentation index](README.md) to find the owning topic and
[the contributor guide](development/README.md) for implementation details.

- Keep entry points short and organize detailed pages around a reader's task.
- Maintain one authoritative explanation; link to it from related guides.
- Keep user-facing setup and operation separate from contributor invariants.
- When moving a section, update relative links and preserve its old anchor in
  the original guide's section index. Keep code examples intact.
- Middleware examples in the `GUIDE` chapters of `middleware/*.md` (indexed by
  position; the first block in `middleware/configuration.md` must match
  `example_config/config.yaml`, while `middleware/github-attribution.md` is not
  in `GUIDE`), `agents/hooks-and-middleware.md`, `tool-confirmation-guide.md`,
  and `middleware-claude-hooks.md` are read by runtime tests. Update test readers
  and `.config/affected.toml` together if those paths change.
- Keep navigation links back to the relevant guide and documentation index.

Run the repository's [required verification](development/verification.md)
before committing; executable documentation can affect Rust tests.
