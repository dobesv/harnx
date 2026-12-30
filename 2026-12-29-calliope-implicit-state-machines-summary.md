# Call out implicit state machines in Aristarchus reviews: work summary

Written at delivery from the conversation, the branch's diff and the verification output; no plan was written before the work.

## Goal

Many features track their state with separate flags such as `isLoading` and `isSubmitting`, status strings, nullable fields and timers. The states and transitions are never written down, and nothing stops the pieces from holding a combination that makes no sense. The developer asked for Aristarchus reviews to detect this and call it out, in one appropriate place in the review configuration instead of in every agent.

## What was done

Calliope, the code quality and smells specialist, has a new "Implicit State Machines" section in `packages/pantheon/agents/shared/calliope.md`. It tells Calliope to:

- look for one feature's lifecycle spread across boolean flags, a status string, nullable fields that mark a phase, or a timer or pending request handle, where the diff adds or extends them;
- write out the states and transitions the code implies, find a combination the representation allows but the feature doesn't, and check whether a changed path reaches it;
- report the fields, the inferred states and the invalid combination;
- suggest one value that holds the state, in a form the codebase already uses;
- leave alone a lone boolean, independent flags whose every combination is valid, and values derived from one source of truth.

A `pantheon: patch` changeset describes the change. The Aristarchus coordinator prompt and the other Muses are unchanged.

## Verification

The repository's pipeline passed on the delivered tree: workspace build, `cargo fmt`, Clippy with warnings as errors, `cargo xtask test` (7,101 tests passed and 6 skipped across the five packages that read `packages/pantheon`), `cargo xtask quality` (nothing added or made worse) and the changeset check.

No test was added. The repository's rule is not to pin prompt prose in tests, and the existing rendering tests confirm the prompt still assembles. Whether Calliope raises these findings on a real diff was not tried; that needs a live review run.

The independent review through Open Code Review was skipped because it excludes Markdown, which is all this change contains.

## Decisions

- **The check lives in Calliope only.** Alternatives considered: the Aristarchus coordinator prompt, Urania (architecture), Nemesis (reliability) and Erato (UI states). The developer asked for one appropriate place; the agent chose Calliope because it already owns code smells such as primitive obsession, Aristarchus runs it on every code and test file, and the coordinator delegates all code examination.
- **A reachable invalid combination is reported as a defect with the path that reaches it; one that only scattered discipline prevents is non-blocking.** Decided by the agent, so the check doesn't block a pull request on a modelling preference alone.
- **Calliope suggests a form the codebase already uses, and never a state machine library the project doesn't use.** Decided by the agent, in line with Calliope's existing rule that a suggested fix must not bring in foreign patterns or dependencies.
- **Flags that predate the diff are context; adding another flag to the set counts as a change the diff makes.** Decided by the agent, to match the review's rule that only what the diff introduces or worsens is in scope.
- **Calliope's tool description and the other Muses' "NOT Your Concern" lists stay as they are.** Decided by the agent: the contributor docs ask for those to be aligned when ownership moves between specialists, and no ownership moved here.

## Learnings

- A change to a prompt under `packages/pantheon` selects the tests of five crates, because their tests load the package. Budget several minutes for `cargo xtask test` even for a one-paragraph prompt edit.
- Open Code Review treats Markdown as an unsupported extension, so prompt-only changes in this repository get no independent review from it.
