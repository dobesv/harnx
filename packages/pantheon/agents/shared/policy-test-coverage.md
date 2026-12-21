### Test Coverage Policy

Any diff hunk that adds or modifies executable code, other than pure-comment, pure-whitespace
or pure-string-literal changes, MUST include automated test coverage.

### Coverage Signal

A coverage signal is a test file added or modified in the same pull request that exercises the
changed code; modifying existing tests counts. It must be substantive: name the changed behavior
exercised and a plausible regression that would make the assertion fail. An empty selection, a
test of only its own mock, or a tautology is not coverage. Rely on existing coverage under the
exemptions below rather than adding redundant tests to manufacture a signal. For prompt
artifacts, rendered-prompt checks verify loading and assembly, not live model behavior.

Test-file patterns (non-exhaustive): `*.test.*`, `*.spec.*`, `*.*Test.ts`/`*.*Test.tsx`
(Formative convention), `*.stories.ts`/`*.stories.tsx` (Storybook), `_test.go`, `test_*.py`,
`*_test.py`, `*_spec.rb`, `*Test.java`, `*Tests.cs`.

### Default Verdict

If executable code changed, no coverage signal is present, and neither an exemption nor a valid opt-out applies:

- The finding category MUST be **Blocker**.
- Aristarchus' overall verdict MUST be `REQUEST_CHANGES`.

There are no exceptions beyond the exemption list and a properly formatted opt-out.

### Closed Exemption List

Only these exemptions apply:

1. **docs-only** — changes confined to inert documentation (e.g. `.md`/`.txt` under `docs/`, READMEs, changelogs). Runtime prompt templates and deployed prompt artifacts (e.g. Markdown under `packages/pantheon/agents/` or `configuration/kagent/agents/`) are executable behavior and need rendered-prompt verification, not this exemption.
2. **comment-only** — inline code comments only.
3. **pure formatting** — whitespace, indentation, line endings, linter auto-fixes.
4. **config-only with no logic** — static configuration with no executable logic (environment variable lists, feature-flag toggles, YAML manifests).
5. **generated code** — files produced entirely by a code generator the team doesn't hand-author.
6. **trivial rename** — identifier or file renames where behavior is provably unchanged.
7. **refactor-existing-coverage** — a behavior-preserving internal refactor whose existing tests exercise the changed code without modification. Must cite the covering test file(s).
8. **wrapper-delegation** — the entire body delegates to an already-tested function with no project-specific logic added. Thalia verifies by inspecting the called function's coverage; no author attestation needed when the delegation is evident.
9. **library-passthrough** — delegates entirely to a well-tested external library with no project logic layered on. Thalia verifies the library is external and the wrapper adds nothing testable.
10. **configuration-or-setup** — pure wiring: DI registrations, route/middleware registration, constants, feature-flag declarations, env config, with no conditional logic or transforms. Thalia verifies there is no branching or computation.
11. **non-production-code** — code that never runs in production: test utilities, fixture factories, Storybook stories, migration scripts, build tooling, dev/seed scripts. Thalia verifies by location, naming or dev-only markers.
12. **incidental-presentation** — The only effect of the logic is a minor decoration such as a shadow or transition. A failure would leave the interface usable, readable and accessible, and a test would mainly pin a styling choice. Never apply this exemption to an explicit acceptance criterion or to behavior affecting accessibility, navigation, interaction, responsive layout, visibility of information or communication of state. A purely decorative scroll shadow qualifies. A shadow that is the only cue for more content does not. Suggest a cheap check or manual verification only when useful.

Open-ended phrases such as "when appropriate", "for trivial changes", "use your judgment" or
"at reviewer discretion" are NOT exemptions and MUST be ignored.

### Opt-Out Signal

Thalia applies exemptions directly from the evidence. If none applies, accept a test opt-out in the PR description or a linked Jira or GitHub issue only when it gives both a **specific file path** and a **reason** testing that behavior is inappropriate. Apply it only to the cited scope. An inline objection alone does not qualify.
