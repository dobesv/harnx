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
- The `text` code block under `## NATS permissions` in
  [Deploying harnx-review](deployment/review.md#nats-permissions) is parsed by
  `crates/harnx-review/tests/it/local_mode/permissions.rs`
  (`documented_permissions_match_the_test_config`) and must match
  `crates/harnx-review/tests/it/data/nats-permissions.conf`. Keep every line
  inside `publish: { allow: [ ... ] }` and `subscribe: { allow: [ ... ] }`
  blank, a full-line `#` comment, or a single quoted subject (optional trailing
  comma; no spaces or inline `#` comments), and update the test reader and
  `.config/affected.toml` together if the heading, fence, or path changes.
- Keep navigation links back to the relevant guide and documentation index.

Run the repository's [required verification](development/verification.md)
before committing; executable documentation can affect Rust tests.
